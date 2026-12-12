"""Merge `microsoft/Mage-VL` + `v008_3_dpo_adapter` and convert to `llama.cpp` GGUF.

Performs low-RAM shard-by-shard RS-LoRA merging (`scale = lora_alpha / sqrt(r)` when
`use_rslora=true`, else `lora_alpha / r`) and remaps `MageVLForConditionalGeneration`
tensor prefixes & `config.json` to `LlavaOnevision2ForConditionalGeneration` so
`llama.cpp` (`conversion/magevl.py`, PR #31819) converts both the Qwen3-4B LLM and
the Mage-ViT `mmproj` directly with exact 1:1 tensor correspondence.

Once converted into `~/duduairi-local/models/mage-vl-v008_3/`:
  - `Mage-VL-V008_3-Q4_K_M.gguf`
  - `mmproj-Mage-VL-V008_3-Q8_0.gguf`
`sidecars/mage_vl_perception_server.py` automatically detects them and runs in
Zero-PyTorch `llama.cpp` CUDA mode.

Usage examples:
  1. Merge BF16 (LlavaOnevision2 layout) only:
     python scripts/convert_mage_vl_v008_3_to_gguf.py --merge-only

  2. Full shard-by-shard merge + GGUF + Q4_K_M quantization:
     python scripts/convert_mage_vl_v008_3_to_gguf.py ^
       --llama-cpp-dir C:\\tools\\llama.cpp ^
       --llama-quantize C:\\tools\\llama.cpp\\build\\bin\\Release\\llama-quantize.exe

  3. Convert an already-merged V008.3 BF16 folder:
     python scripts/convert_mage_vl_v008_3_to_gguf.py ^
       --merged-dir C:\\Users\\doo33\\Downloads\\v008_3_merged_bf16 ^
       --skip-merge ^
       --llama-cpp-dir C:\\tools\\llama.cpp ^
       --llama-quantize C:\\tools\\llama.cpp\\build\\bin\\Release\\llama-quantize.exe
"""

from __future__ import annotations

import argparse
import gc
import json
import math
import os
import shutil
import subprocess
import sys
from pathlib import Path


def default_paths() -> dict[str, Path]:
    home = Path(os.environ.get("USERPROFILE") or os.environ.get("HOME") or ".")
    downloads = home / "Downloads"
    adapter_candidates = [
        downloads / "v008_3_dpo_adapter",
        *sorted(downloads.glob("v008_3_dpo_adapter*/v008_3_dpo_adapter"), reverse=True),
        *sorted(downloads.glob("v008_3_dpo_adapter*"), reverse=True),
    ]
    adapter_dir = next(
        (p for p in adapter_candidates if (p / "adapter_config.json").is_file()),
        downloads / "v008_3_dpo_adapter",
    )
    out_dir = home / "duduairi-local" / "models" / "mage-vl-v008_3"
    return {
        "hf_dir": downloads / "hf_mage_vl",
        "adapter_dir": adapter_dir,
        "merged_dir": out_dir / "merged_llava_ov2",
        "out_dir": out_dir,
    }


def remap_mage_vl_key_to_llava_ov2(key: str) -> str:
    """Map `microsoft/Mage-VL` tensor names to `LlavaOnevision2ForConditionalGeneration`."""
    if key.startswith("model.language_model."):
        return "model." + key[len("model.language_model.") :]
    if key.startswith("model.visual."):
        return "visual." + key[len("model.visual.") :]
    return key


def build_llava_ov2_config(base_cfg: dict) -> dict:
    """Convert `MageVLForConditionalGeneration` config.json for `conversion/magevl.py`."""
    cfg = json.loads(json.dumps(base_cfg))
    cfg.pop("auto_map", None)
    cfg["architectures"] = ["LlavaOnevision2ForConditionalGeneration"]
    cfg["model_type"] = "llava_onevision2"

    text_cfg = cfg.get("text_config")
    if isinstance(text_cfg, dict):
        text_cfg["architectures"] = ["LlavaOnevision2ForConditionalGeneration"]
        rope_params = text_cfg.pop("rope_parameters", None)
        if "rope_theta" not in text_cfg and isinstance(rope_params, dict) and "rope_theta" in rope_params:
            text_cfg["rope_theta"] = rope_params["rope_theta"]

    vision_cfg = cfg.get("vision_config")
    if isinstance(vision_cfg, dict):
        vision_cfg["model_type"] = "llava_onevision2"
    return cfg


def merge_v008_3_bf16(hf_dir: Path, adapter_dir: Path, merged_dir: Path) -> None:
    """Stream-merge base shards + V008.3 RS-LoRA into LlavaOnevision2 BF16 layout."""
    import torch
    from safetensors import safe_open
    from safetensors.torch import save_file

    if not (hf_dir / "config.json").is_file():
        raise FileNotFoundError(f"Base Mage-VL checkpoint not found: {hf_dir}")
    if not (adapter_dir / "adapter_config.json").is_file():
        raise FileNotFoundError(f"V008.3 DPO adapter not found: {adapter_dir}")
    adapter_weights_path = adapter_dir / "adapter_model.safetensors"
    if not adapter_weights_path.is_file():
        raise FileNotFoundError(f"Adapter safetensors not found: {adapter_weights_path}")

    adapter_cfg = json.loads((adapter_dir / "adapter_config.json").read_text(encoding="utf-8"))
    if adapter_cfg.get("use_dora"):
        raise NotImplementedError("DoRA merge is not implemented in shard-streaming merger.")
    if adapter_cfg.get("fan_in_fan_out"):
        raise NotImplementedError("fan_in_fan_out=True is not implemented in shard-streaming merger.")
    if adapter_cfg.get("rank_pattern") or adapter_cfg.get("alpha_pattern"):
        raise NotImplementedError("Per-module rank/alpha patterns are not implemented.")

    rank = int(adapter_cfg["r"])
    alpha = float(adapter_cfg["lora_alpha"])
    use_rslora = bool(adapter_cfg.get("use_rslora", False))
    scale = alpha / math.sqrt(rank) if use_rslora else alpha / float(rank)
    print(
        f"[1/4] Loading V008.3 adapter ({adapter_weights_path.name}): "
        f"r={rank}, alpha={alpha}, use_rslora={use_rslora} -> scale={scale:.6f}",
        flush=True,
    )

    lora_pairs: dict[str, dict[str, torch.Tensor]] = {}
    with safe_open(str(adapter_weights_path), framework="pt", device="cpu") as af:
        for k in af.keys():
            if not k.startswith("base_model.model."):
                raise ValueError(f"Unexpected adapter key prefix: {k}")
            stripped = k[len("base_model.model.") :]
            if stripped.endswith(".lora_A.weight"):
                base_w = stripped[: -len(".lora_A.weight")] + ".weight"
                lora_pairs.setdefault(base_w, {})["A"] = af.get_tensor(k)
            elif stripped.endswith(".lora_B.weight"):
                base_w = stripped[: -len(".lora_B.weight")] + ".weight"
                lora_pairs.setdefault(base_w, {})["B"] = af.get_tensor(k)
            else:
                raise ValueError(f"Unexpected adapter key suffix: {k}")

    for bk, pair in lora_pairs.items():
        if "A" not in pair or "B" not in pair:
            raise ValueError(f"Incomplete LoRA A/B pair for {bk}: {list(pair.keys())}")
    print(f"      Loaded {len(lora_pairs)} LoRA A/B pairs.", flush=True)

    index_path = hf_dir / "model.safetensors.index.json"
    if index_path.is_file():
        orig_index = json.loads(index_path.read_text(encoding="utf-8"))
        shard_files = sorted(set(orig_index["weight_map"].values()))
    else:
        shard_files = ["model.safetensors"]

    merged_dir.mkdir(parents=True, exist_ok=True)
    new_weight_map: dict[str, str] = {}
    total_size = 0
    applied_lora: set[str] = set()

    for idx, shard_name in enumerate(shard_files, start=1):
        src_shard = hf_dir / shard_name
        dst_shard = merged_dir / shard_name
        print(f"[2/4] Merging shard {idx}/{len(shard_files)}: {shard_name} ...", flush=True)
        out_tensors: dict[str, torch.Tensor] = {}
        with safe_open(str(src_shard), framework="pt", device="cpu") as sf:
            for orig_key in sf.keys():
                tensor = sf.get_tensor(orig_key)
                if orig_key in lora_pairs:
                    pair = lora_pairs[orig_key]
                    delta = torch.matmul(pair["B"].float(), pair["A"].float()) * scale
                    if delta.shape != tensor.shape:
                        raise ValueError(
                            f"Shape mismatch merging {orig_key}: base={tuple(tensor.shape)} vs delta={tuple(delta.shape)}"
                        )
                    tensor = (tensor.float() + delta).to(tensor.dtype)
                    applied_lora.add(orig_key)
                    del delta
                new_key = remap_mage_vl_key_to_llava_ov2(orig_key)
                out_tensors[new_key] = tensor
                new_weight_map[new_key] = shard_name
                total_size += tensor.numel() * tensor.element_size()
        save_file(out_tensors, str(dst_shard), metadata={"format": "pt"})
        del out_tensors
        gc.collect()

    unapplied = set(lora_pairs.keys()) - applied_lora
    if unapplied:
        raise RuntimeError(f"Unapplied LoRA weights ({len(unapplied)}): {sorted(unapplied)[:5]}")
    print(f"[3/4] Verified 100% of {len(applied_lora)} LoRA pairs merged and remapped ({len(new_weight_map)} total tensors).", flush=True)

    if len(shard_files) > 1 or index_path.is_file():
        (merged_dir / "model.safetensors.index.json").write_text(
            json.dumps(
                {
                    "metadata": {"total_size": total_size},
                    "weight_map": new_weight_map,
                },
                indent=2,
            ),
            encoding="utf-8",
        )

    base_cfg = json.loads((hf_dir / "config.json").read_text(encoding="utf-8"))
    ov2_cfg = build_llava_ov2_config(base_cfg)
    (merged_dir / "config.json").write_text(json.dumps(ov2_cfg, indent=2), encoding="utf-8")

    # Copy tokenizer, processor, and chat_template files; embed chat_template.jinja into tokenizer_config.json
    copy_names = (
        "preprocessor_config.json",
        "tokenizer.json",
        "tokenizer_config.json",
        "vocab.json",
        "merges.txt",
        "added_tokens.json",
        "special_tokens_map.json",
        "generation_config.json",
        "chat_template.jinja",
    )
    for name in copy_names:
        src = hf_dir / name
        if src.is_file():
            shutil.copy2(src, merged_dir / name)

    jinja_path = merged_dir / "chat_template.jinja"
    tok_cfg_path = merged_dir / "tokenizer_config.json"
    if jinja_path.is_file() and tok_cfg_path.is_file():
        tok_cfg = json.loads(tok_cfg_path.read_text(encoding="utf-8"))
        if not tok_cfg.get("chat_template"):
            tok_cfg["chat_template"] = jinja_path.read_text(encoding="utf-8")
            tok_cfg_path.write_text(json.dumps(tok_cfg, indent=2, ensure_ascii=False), encoding="utf-8")

    print(f"[4/4] Merged LlavaOnevision2 BF16 checkpoint ready at: {merged_dir}", flush=True)


def run_cmd(cmd: list[str], env: dict[str, str] | None = None) -> None:
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True, env=env)


def convert_to_gguf(
    merged_dir: Path,
    out_dir: Path,
    llama_cpp_dir: Path,
    llama_quantize: str,
    quant_type: str,
    mmproj_type: str,
    keep_f16: bool,
) -> tuple[Path, Path]:
    converter = llama_cpp_dir / "convert_hf_to_gguf.py"
    if not converter.is_file():
        raise FileNotFoundError(
            f"convert_hf_to_gguf.py not found in {llama_cpp_dir}. "
            "Clone latest llama.cpp (with PR #31819 MageVL support) and pass --llama-cpp-dir."
        )
    quant_exe = llama_quantize or shutil.which("llama-quantize") or ""
    if not quant_exe or not Path(quant_exe).is_file():
        raise FileNotFoundError(
            "llama-quantize executable not found. Pass --llama-quantize <path-to-llama-quantize.exe>."
        )

    out_dir.mkdir(parents=True, exist_ok=True)
    f16_gguf = out_dir / "Mage-VL-V008_3-F16.gguf"
    quant_gguf = out_dir / f"Mage-VL-V008_3-{quant_type}.gguf"
    mmproj_gguf = out_dir / f"mmproj-Mage-VL-V008_3-{mmproj_type.upper()}.gguf"

    env = os.environ.copy()
    gguf_py = llama_cpp_dir / "gguf-py"
    if gguf_py.is_dir():
        existing_pp = env.get("PYTHONPATH", "")
        env["PYTHONPATH"] = f"{gguf_py}{os.pathsep}{existing_pp}" if existing_pp else str(gguf_py)

    # 1. Text/LLM GGUF -> F16 -> quantized (default Q4_K_M)
    run_cmd(
        [sys.executable, str(converter), str(merged_dir), "--outtype", "f16", "--outfile", str(f16_gguf)],
        env=env,
    )
    run_cmd([quant_exe, str(f16_gguf), str(quant_gguf), quant_type])
    if not keep_f16 and f16_gguf.is_file():
        f16_gguf.unlink()

    # 2. Vision projector mmproj GGUF (default q8_0)
    run_cmd(
        [
            sys.executable,
            str(converter),
            str(merged_dir),
            "--mmproj",
            "--outtype",
            mmproj_type.lower(),
            "--outfile",
            str(mmproj_gguf),
        ],
        env=env,
    )
    print(f"[DONE] Mage-VL GGUF ready for airi-companion:\n  LLM   : {quant_gguf}\n  mmproj: {mmproj_gguf}", flush=True)
    return quant_gguf, mmproj_gguf


def main() -> None:
    defs = default_paths()
    parser = argparse.ArgumentParser(description="Merge and convert Mage-VL V008.3 DPO to llama.cpp GGUF")
    parser.add_argument("--hf-dir", type=Path, default=defs["hf_dir"])
    parser.add_argument("--adapter-dir", type=Path, default=defs["adapter_dir"])
    parser.add_argument("--merged-dir", type=Path, default=defs["merged_dir"])
    parser.add_argument("--out-dir", type=Path, default=defs["out_dir"])
    parser.add_argument("--llama-cpp-dir", type=Path, default=Path(""))
    parser.add_argument("--llama-quantize", default="")
    parser.add_argument("--quant-type", default="Q4_K_M")
    parser.add_argument("--mmproj-type", default="q8_0")
    parser.add_argument("--skip-merge", action="store_true")
    parser.add_argument("--merge-only", action="store_true")
    parser.add_argument("--keep-f16", action="store_true")
    parser.add_argument("--delete-merged-after", action="store_true")
    args = parser.parse_args()

    if not args.skip_merge:
        merge_v008_3_bf16(args.hf_dir, args.adapter_dir, args.merged_dir)
    if args.merge_only:
        return
    if not str(args.llama_cpp_dir):
        raise SystemExit(
            "Pass --llama-cpp-dir <path-to-llama.cpp-repo> (or use --merge-only to stop after BF16 merge)."
        )
    convert_to_gguf(
        merged_dir=args.merged_dir,
        out_dir=args.out_dir,
        llama_cpp_dir=args.llama_cpp_dir,
        llama_quantize=args.llama_quantize,
        quant_type=args.quant_type,
        mmproj_type=args.mmproj_type,
        keep_f16=args.keep_f16,
    )
    if args.delete_merged_after and args.merged_dir.is_dir():
        shutil.rmtree(args.merged_dir)
        print(f"[CLEANUP] Deleted temporary merged folder: {args.merged_dir}", flush=True)


if __name__ == "__main__":
    main()
