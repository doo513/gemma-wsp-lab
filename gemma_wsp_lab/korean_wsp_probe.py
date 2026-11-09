#!/usr/bin/env python3
"""Experimental, gradient-free Korean orthography weight-space steering.

This is NOT training and cannot install grammar knowledge. It locates first-
layer FFN rows aligned with a contrast between two token-embedding averages,
then proposes a tiny Q4_0 scale edit. This contrast is a *proxy*, NOT proof
that a row causally implements a spelling rule. Pair with blinded tests.
"""

from __future__ import annotations

import argparse
import ast
import ctypes
import json
import os
import pathlib
import subprocess

import numpy as np

from wsp_lab import GGUF
from wsp_sparse import SOURCE_SHA_E4B, make_scale_plan


def tokenize(executable: pathlib.Path, model: pathlib.Path, text: str) -> list[int]:
    env = os.environ.copy()
    env["LD_LIBRARY_PATH"] = str(executable.parent) + os.pathsep + env.get("LD_LIBRARY_PATH", "")
    result = subprocess.run([str(executable), "-m", str(model), "-p", text,
                             "--no-bos", "--ids", "--offline"],
                            env=env, text=True, capture_output=True, check=True, timeout=60)
    lines = [line.strip() for line in result.stdout.splitlines() if line.strip().startswith("[")]
    if len(lines) != 1:
        raise ValueError(f"Tokenizer did not return one token list for {text!r}")
    ids = ast.literal_eval(lines[0])
    if not ids or any(type(i) is not int for i in ids):
        raise ValueError("Unexpected token ids")
    return ids


class Dequantizer:
    def __init__(self, shared_lib: pathlib.Path):
        ggml = ctypes.CDLL(str(shared_lib))
        self.block_size = ggml.ggml_blck_size
        self.block_size.argtypes = [ctypes.c_int]
        self.block_size.restype = ctypes.c_int64
        self.type_size = ggml.ggml_type_size
        self.type_size.argtypes = [ctypes.c_int]
        self.type_size.restype = ctypes.c_size_t
        self.q6 = ggml.dequantize_row_q6_K
        self.q4 = ggml.dequantize_row_q4_0
        for func in (self.q6, self.q4):
            func.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_float), ctypes.c_int64]
            func.restype = None
        if (self.block_size(14), self.type_size(14)) != (256, 210):
            raise ValueError("Unsupported Q6_K layout")
        if (self.block_size(2), self.type_size(2)) != (32, 18):
            raise ValueError("Unsupported Q4_0 layout")

    def vector(self, source: bytes, *, fmt: int, width: int) -> np.ndarray:
        values = np.empty(width, dtype=np.float32)
        raw = (ctypes.c_ubyte * len(source)).from_buffer_copy(source)
        (self.q6 if fmt == 14 else self.q4)(
            ctypes.cast(raw, ctypes.c_void_p),
            values.ctypes.data_as(ctypes.POINTER(ctypes.c_float)), width,
        )
        if not np.isfinite(values).all():
            raise ValueError("Decoded weight contains nonfinite values")
        return values


def embedding_mean(model: GGUF, quant: Dequantizer, ids: list[int]) -> np.ndarray:
    t = model.tensors["token_embd.weight"]
    if t.ggml_type != 14 or len(t.dims) != 2:
        raise ValueError("Expected Q6_K token embedding")
    width, vocab = t.dims
    if width % 256 or any(not 0 <= tid < vocab for tid in ids):
        raise ValueError("Invalid embedding dimensions/token id")
    row_size = (width // 256) * 210
    offset = model.data_offset + t.relative_offset
    values = []
    with model.path.open("rb") as fh:
        for tid in ids:
            fh.seek(offset + tid * row_size)
            raw = fh.read(row_size)
            if len(raw) != row_size:
                raise ValueError("Truncated token embedding")
            values.append(quant.vector(raw, fmt=14, width=width))
    return np.mean(values, axis=0)


def rank_contrast_rows(model: GGUF, quant: Dequantizer, name: str,
                       positive: np.ndarray, negative: np.ndarray, take: int,
                       direction: str = "promote_correct"):
    _, width, count, offset, _ = model.q4_layout(name)
    contrast = positive - negative
    if contrast.shape != (width,) or float(np.linalg.norm(contrast)) < 1e-9:
        raise ValueError("No nontrivial contrast")
    contrast /= np.linalg.norm(contrast)
    row_bytes = (width // 32) * 18
    scored = []
    with model.path.open("rb") as fh:
        fh.seek(offset)
        for idx in range(count):
            raw = fh.read(row_bytes)
            if len(raw) != row_bytes:
                raise ValueError("Truncated Q4 row")
            weight = quant.vector(raw, fmt=2, width=width)
            denom = float(np.linalg.norm(weight))
            alignment = float(np.dot(weight, contrast) / denom) if denom > 1e-8 else 0.0
            scored.append((alignment, idx))
    if direction == "promote_correct":
        scored.sort(key=lambda item: (-item[0], item[1]))
        if scored[0][0] <= 0:
            raise ValueError("No positively aligned FFN row")
    elif direction == "suppress_incorrect":
        scored.sort(key=lambda item: (item[0], item[1]))
        if scored[0][0] >= 0:
            raise ValueError("No negatively aligned FFN row")
    else:
        raise ValueError("Unknown targeting direction")
    return [{"row": int(idx), "alignment": round(alignment, 8)} for alignment, idx in scored[:take]]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", required=True, type=pathlib.Path)
    parser.add_argument("--tokenizer", required=True, type=pathlib.Path)
    parser.add_argument("--ggml-lib", required=True, type=pathlib.Path)
    parser.add_argument("--plan", required=True, type=pathlib.Path)
    parser.add_argument("--positive", default="왠지")
    parser.add_argument("--negative", default="웬지")
    parser.add_argument("--tensor", default="blk.0.ffn_up.weight")
    parser.add_argument("--rows", type=int, choices=(1, 2, 4), default=2)
    parser.add_argument("--factor", type=float, default=1.20)
    parser.add_argument("--direction", choices=("promote_correct", "suppress_incorrect"),
                        default="promote_correct")
    parser.add_argument("--expected-sha256", default=SOURCE_SHA_E4B)
    args = parser.parse_args()
    for path in (args.model, args.tokenizer, args.ggml_lib):
        if not path.is_file():
            parser.error(f"Missing file: {path}")
    if args.plan.exists():
        parser.error("Refusing to overwrite existing plan")
    if args.direction == "promote_correct" and args.factor <= 1:
        parser.error("Promoting a contrast requires factor > 1")
    if args.direction == "suppress_incorrect" and args.factor >= 1:
        parser.error("Suppressing a contrast requires factor < 1")
    model = GGUF(args.model)
    quant = Dequantizer(args.ggml_lib)
    pos_ids = tokenize(args.tokenizer, args.model, args.positive)
    neg_ids = tokenize(args.tokenizer, args.model, args.negative)
    ranked = rank_contrast_rows(model, quant, args.tensor,
                                embedding_mean(model, quant, pos_ids),
                                embedding_mean(model, quant, neg_ids), args.rows,
                                direction=args.direction)
    observed_failure = (
        "Official NIKL: 왠지 (not 웬지) is correct. Baseline Gemma E4B picked "
        "the wrong choice for nikl-06 in the 2026-11-09 held baseline. "
        "Hypothesis: a first-layer FFN row aligned with the embedding "
        f"contrast may respond to {args.direction} scaling; not proven causal."
    )
    plan = make_scale_plan(model, args.tensor, [x["row"] for x in ranked], args.factor,
                           expected_hash=args.expected_sha256, observed_failure=observed_failure)
    plan["selection_diagnostics"] = {
        "approach": "token embedding contrast dot normalized first-layer Q4_0 FFN-up rows",
        "positive": args.positive, "negative": args.negative,
        "positive_token_ids": pos_ids, "negative_token_ids": neg_ids,
        "ranked": ranked, "direction": args.direction, "causal_attribution": False,
        "not_training": True,
        "official_reference": "https://www.korean.go.kr/front/onlineQna/onlineQnaView.do?mn_id=216&qna_seq=304572",
    }
    args.plan.parent.mkdir(parents=True, exist_ok=True)
    args.plan.write_text(json.dumps(plan, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: v for k, v in plan.items() if k != "changes"}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
