#!/usr/bin/env python3
"""Conservative, gradient-free GGUF weight-edit and evaluation lab.

This is an experimental harness, NOT an automatically improved Gemma checkpoint.
It deliberately refuses to edit an arbitrary model without an explicit plan.
Standard-library only; Q4_0 editing support is intentionally narrow.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import shutil
import statistics
import struct
import sys
import tempfile
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass
from pathlib import Path


GGUF_TYPE_SIZES = {0: 1, 1: 1, 2: 2, 3: 2, 4: 4, 5: 4, 6: 4, 7: 1, 10: 8, 11: 8, 12: 8}
GGUF_FORMATS = {0: "B", 1: "b", 2: "H", 3: "h", 4: "I", 5: "i", 6: "f", 7: "?", 10: "Q", 11: "q", 12: "d"}
Q4_0 = 2
Q4_0_BLOCK_WEIGHTS = 32
Q4_0_BLOCK_BYTES = 18


def product(items):
    result = 1
    for x in items:
        result *= x
    return result


@dataclass(frozen=True)
class Tensor:
    name: str
    dims: tuple[int, ...]
    ggml_type: int
    relative_offset: int


class GGUF:
    """Read only what is needed from GGUF v3 metadata and tensor directories."""

    def __init__(self, path: str | Path):
        self.path = Path(path).resolve(strict=True)
        self.size = self.path.stat().st_size
        self.metadata = {}
        self.tensors = {}
        with self.path.open("rb") as fh:
            if fh.read(4) != b"GGUF":
                raise ValueError("Not a GGUF file")
            self.version = self._unpack(fh, "I")
            if self.version != 3:
                raise ValueError(f"Expected GGUF v3; got v{self.version}")
            tensor_count = self._unpack(fh, "Q")
            kv_count = self._unpack(fh, "Q")
            if tensor_count > 200_000 or kv_count > 500_000:
                raise ValueError("Unreasonable header counts")
            for _ in range(kv_count):
                key = self._read_string(fh)
                tag = self._unpack(fh, "I")
                if key.startswith("general.") or key in ("tokenizer.ggml.model",):
                    self.metadata[key] = self._value(fh, tag, retain=True)
                else:
                    self._value(fh, tag, retain=False)
            for _ in range(tensor_count):
                name = self._read_string(fh)
                dim_count = self._unpack(fh, "I")
                if not 1 <= dim_count <= 4:
                    raise ValueError(f"Bad tensor rank: {name}: {dim_count}")
                dims = tuple(self._unpack(fh, "Q") for _ in range(dim_count))
                if 0 in dims:
                    raise ValueError(f"Zero dimension tensor {name}")
                typ = self._unpack(fh, "I")
                off = self._unpack(fh, "Q")
                if name in self.tensors:
                    raise ValueError(f"Duplicate tensor: {name}")
                self.tensors[name] = Tensor(name, dims, typ, off)
            alignment = self.metadata.get("general.alignment", 32)
            if not isinstance(alignment, int) or alignment < 1 or alignment > 4096:
                raise ValueError("Invalid GGUF alignment")
            self.data_offset = (fh.tell() + alignment - 1) // alignment * alignment
            if self.data_offset >= self.size:
                raise ValueError("Missing GGUF tensor data")
        for tensor in self.tensors.values():
            if self.data_offset + tensor.relative_offset >= self.size:
                raise ValueError(f"Tensor outside file: {tensor.name}")

    @staticmethod
    def _unpack(fh, fmt):
        n = struct.calcsize("<" + fmt)
        buf = fh.read(n)
        if len(buf) != n:
            raise ValueError("Truncated GGUF header")
        return struct.unpack("<" + fmt, buf)[0]

    @classmethod
    def _read_string(cls, fh):
        n = cls._unpack(fh, "Q")
        if n > 100_000_000:
            raise ValueError("Unreasonable GGUF string length")
        buf = fh.read(n)
        if len(buf) != n:
            raise ValueError("Truncated GGUF string")
        return buf.decode("utf-8", errors="replace")

    @classmethod
    def _value(cls, fh, tag, retain=False):
        if tag in GGUF_TYPE_SIZES:
            if retain:
                return cls._unpack(fh, GGUF_FORMATS[tag])
            fh.seek(GGUF_TYPE_SIZES[tag], os.SEEK_CUR)
            return None
        if tag == 8:  # STRING
            if retain:
                return cls._read_string(fh)
            n = cls._unpack(fh, "Q")
            fh.seek(n, os.SEEK_CUR)
            return None
        if tag == 9:  # ARRAY
            element_type = cls._unpack(fh, "I")
            n = cls._unpack(fh, "Q")
            if n > 20_000_000:
                raise ValueError("Unreasonable array length")
            if element_type in GGUF_TYPE_SIZES:
                fh.seek(n * GGUF_TYPE_SIZES[element_type], os.SEEK_CUR)
            elif element_type == 8:
                for _ in range(n):
                    length = cls._unpack(fh, "Q")
                    fh.seek(length, os.SEEK_CUR)
            else:
                raise ValueError(f"Unsupported GGUF array type {element_type}")
            return f"<array {n} x type {element_type}>" if retain else None
        raise ValueError(f"Unsupported GGUF metadata type {tag}")

    def q4_layout(self, name):
        if name not in self.tensors:
            raise KeyError(f"Tensor not present: {name}")
        t = self.tensors[name]
        if t.ggml_type != Q4_0:
            raise ValueError(f"{name} has GGML type {t.ggml_type}, not Q4_0")
        if len(t.dims) != 2 or t.dims[0] % 32:
            raise ValueError(f"{name} must be a 2D Q4_0 matrix with row width divisible by 32")
        cols, rows = t.dims
        address = self.data_offset + t.relative_offset
        needed = rows * (cols // 32) * Q4_0_BLOCK_BYTES
        if address + needed > self.size:
            raise ValueError(f"Truncated Q4_0 tensor: {name}")
        for other in self.tensors.values():
            other_addr = self.data_offset + other.relative_offset
            if other.name != name and address <= other_addr < address + needed:
                raise ValueError(f"Tensor {other.name} starts inside {name}: corrupt GGUF")
        return t, cols, rows, address, needed


def q4_decode(raw):
    if len(raw) != 18:
        raise ValueError("Wrong Q4_0 block size")
    d = struct.unpack_from("<e", raw)[0]
    qs = raw[2:]
    return [(v & 15) * d - 8 * d for v in qs] + [(v >> 4) * d - 8 * d for v in qs]


def q4_encode(values):
    """Quantize one block to valid ggml Q4_0. This can perturb neighbor values."""
    if len(values) != 32 or any(not math.isfinite(x) for x in values):
        raise ValueError("Expected 32 finite values")
    extreme = max(values, key=lambda x: abs(x))
    if extreme == 0:
        return b"\x00\x00" + bytes([0x88] * 16)
    d = -extreme / 8.0  # ggml Q4_0 uses the signed largest-magnitude value.
    if not math.isfinite(d) or abs(d) > 65504 or abs(d) < 2**-24:
        raise ValueError("Q4_0 scale not representable as FP16")
    raw_d = struct.pack("<e", d)
    actual_d = struct.unpack("<e", raw_d)[0]
    q = [min(15, max(0, math.floor(x / actual_d + 8.5))) for x in values]
    packed = bytes(q[i] | (q[i + 16] << 4) for i in range(16))
    return raw_d + packed


def first_last_fingerprint(path, window=1 << 20):
    p = Path(path)
    with p.open("rb") as fh:
        head = fh.read(window)
        fh.seek(max(0, p.stat().st_size - window))
        tail = fh.read(window)
    return {
        "size_bytes": p.stat().st_size,
        "head_sha256": hashlib.sha256(head).hexdigest(),
        "tail_sha256": hashlib.sha256(tail).hexdigest(),
        "note": "Quick fingerprint only, not a full-model integrity hash",
    }


def inspect(args):
    model = GGUF(args.model)
    matches = [asdict(t) for t in model.tensors.values() if not args.filter or re.search(args.filter, t.name)]
    output = {
        "file": str(model.path),
        "version": model.version,
        "size_bytes": model.size,
        "architecture": model.metadata.get("general.architecture"),
        "name": model.metadata.get("general.name"),
        "tensor_count": len(model.tensors),
        "matching_tensors": matches[: args.limit],
        "truncated": len(matches) > args.limit,
    }
    print(json.dumps(output, ensure_ascii=False, indent=2))


def _load_plan(path):
    plan = json.loads(Path(path).read_text(encoding="utf-8"))
    required = ("experiment_id", "hypothesis", "diagnostic_evidence", "edit")
    if not isinstance(plan, dict) or any(not plan.get(k) for k in required):
        raise ValueError(f"Plan requires: {', '.join(required)}")
    edit = plan["edit"]
    if not isinstance(edit, dict) or edit.get("type") not in {"scale_rows", "project_out"}:
        raise ValueError("Only explicit scale_rows or project_out edits are supported")
    if "TODO" in str(plan["diagnostic_evidence"]).upper():
        raise ValueError("Document observed failure evidence before writing weights")
    return plan


def _load_direction(edit, plan_path, rows):
    direction_path = Path(edit["direction_file"])
    if not direction_path.is_absolute():
        direction_path = Path(plan_path).resolve().parent / direction_path
    values = json.loads(direction_path.read_text(encoding="utf-8"))
    if isinstance(values, dict):
        values = values.get("direction")
    if not isinstance(values, list) or len(values) != rows:
        raise ValueError(f"Direction must contain {rows} values (GGUF output rows)")
    if any(not isinstance(v, (int, float)) or not math.isfinite(v) for v in values):
        raise ValueError("Direction has nonnumeric or nonfinite values")
    length = math.sqrt(sum(v * v for v in values))
    if length < 1e-10:
        raise ValueError("Direction norm is zero")
    return [v / length for v in values], str(direction_path)


def patch(args):
    model = GGUF(args.model)
    arch = str(model.metadata.get("general.architecture", ""))
    if "gemma" not in arch.lower() and not args.allow_non_gemma:
        raise ValueError(f"Refusing non-Gemma GGUF ({arch!r}); multimodal projector != backbone")
    plan = _load_plan(args.plan)
    edit = plan["edit"]
    tensor, cols, rows, address, _ = model.q4_layout(edit["tensor"])
    if not re.fullmatch(r"blk\.\d+\.ffn_down\.weight", tensor.name) and not args.allow_non_gemma:
        raise ValueError("Initial WSP safety allowlist: only blk.N.ffn_down.weight")
    kind = edit["type"]
    detail = {"type": kind, "tensor": tensor.name, "shape_gguf_dims": tensor.dims}
    if kind == "scale_rows":
        selected = edit.get("rows")
        factor = float(edit.get("factor", 0))
        if not isinstance(selected, list) or not 1 <= len(selected) <= 8 or any(not isinstance(i, int) or isinstance(i, bool) or not 0 <= i < rows for i in selected):
            raise ValueError("rows must be 1..8 integer GGUF output row indices")
        if len(set(selected)) != len(selected) or not 0.75 <= factor <= 1.25 or factor == 1:
            raise ValueError("Unique rows and bounded, nontrivial factor 0.75..1.25 required")
        detail.update(rows=selected, factor=factor, quantized_blocks=len(selected) * (cols // 32))
    else:
        selected = edit.get("columns")
        strength = float(edit.get("strength", 0))
        if not isinstance(selected, list) or not 1 <= len(selected) <= 64 or any(not isinstance(i, int) or isinstance(i, bool) or not 0 <= i < cols for i in selected):
            raise ValueError("columns must be 1..64 integer GGUF input column indices")
        if len(set(selected)) != len(selected) or not 0 < strength <= 1.5:
            raise ValueError("Unique columns and bounded strength (0,1.5] required")
        direction, direction_path = _load_direction(edit, args.plan, rows)
        block_ids = set(c // 32 for c in selected)
        if rows * len(block_ids) > 40000:
            raise ValueError("Patch exceeds 40,000 modified Q4_0 blocks")
        detail.update(columns=selected, strength=strength, direction_file=direction_path,
                      quantized_blocks=rows * len(block_ids), intended_weights=rows * len(selected))
    result = {
        "experiment_id": plan["experiment_id"], "hypothesis": plan["hypothesis"],
        "diagnostic_evidence": plan["diagnostic_evidence"],
        "source": str(model.path), "source_quick_fingerprint": first_last_fingerprint(model.path),
        "operation": detail, "status": "dry_run",
        "warning": "A changed model is NOT an improved model until blinded, paired evaluation passes",
    }
    if not args.write:
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return
    if not args.out:
        raise ValueError("--out is required with --write")
    dest = Path(args.out).resolve()
    if dest == model.path or dest.exists():
        raise ValueError("Output must be a new path; source and existing files are never overwritten")
    if Path(str(dest) + ".audit.json").exists():
        raise ValueError("Refusing to overwrite an existing candidate audit file")
    if shutil.disk_usage(dest.parent).free < model.size + 64 * 1024 * 1024:
        raise ValueError("Not enough free disk space for a complete reversible candidate copy")
    handle, temp_path = tempfile.mkstemp(prefix=".wsp-", suffix=".gguf", dir=dest.parent)
    os.close(handle)
    try:
        shutil.copyfile(model.path, temp_path)
        with open(temp_path, "r+b", buffering=0) as fh:
            row_bytes = (cols // 32) * 18
            if kind == "scale_rows":
                for row in selected:
                    for b in range(cols // 32):
                        at = address + row * row_bytes + b * 18
                        fh.seek(at)
                        old = fh.read(2)
                        old_d = struct.unpack("<e", old)[0]
                        new_d = old_d * factor
                        if not math.isfinite(new_d) or abs(new_d) > 65504:
                            raise ValueError("Edited FP16 scale out of range")
                        packed = struct.pack("<e", new_d)
                        if old_d != 0 and struct.unpack("<e", packed)[0] == 0:
                            raise ValueError("Edited FP16 scale would underflow to zero")
                        fh.seek(at)
                        fh.write(packed)
            else:
                # Direct WSP: W'[:,j] = W[:,j] - lambda*u*(u.T @ W[:,j]).
                # Reads just selected GGUF blocks, with no gradients or optimizer.
                col_to_block = {c: c // 32 for c in selected}
                block_cache = {}
                dots = {c: 0.0 for c in selected}
                for row in range(rows):
                    for b in block_ids:
                        at = address + row * row_bytes + b * 18
                        fh.seek(at)
                        raw = fh.read(18)
                        block_cache[(row, b)] = q4_decode(raw)
                    for c in selected:
                        dots[c] += direction[row] * block_cache[(row, col_to_block[c])][c % 32]
                detail["removed_projection_l2"] = math.sqrt(sum(v * v for v in dots.values())) * strength
                squared_dequant_error = 0.0
                squared_changed_weights = 0.0
                squared_original_weights = 0.0
                changed_decoded_weights = 0
                collateral_changed_weights = 0
                for row in range(rows):
                    for b in block_ids:
                        orig = block_cache[(row, b)]
                        values = orig[:]
                        for c in selected:
                            if col_to_block[c] == b:
                                values[c % 32] -= strength * direction[row] * dots[c]
                        encoded = q4_encode(values)
                        restored = q4_decode(encoded)
                        squared_dequant_error += sum((x - y) ** 2 for x, y in zip(values, restored))
                        selected_in_block = {c % 32 for c in selected if col_to_block[c] == b}
                        for j, (before, after) in enumerate(zip(orig, restored)):
                            delta = after - before
                            squared_changed_weights += delta * delta
                            squared_original_weights += before * before
                            if abs(delta) > 1e-6:
                                changed_decoded_weights += 1
                                if j not in selected_in_block:
                                    collateral_changed_weights += 1
                        at = address + row * row_bytes + b * 18
                        fh.seek(at)
                        fh.write(encoded)
                detail["requantization_l2_error"] = math.sqrt(squared_dequant_error)
                detail["actual_changed_dequantized_weights"] = changed_decoded_weights
                detail["collateral_changed_dequantized_weights"] = collateral_changed_weights
                detail["relative_l2_change_within_touched_blocks"] = round(
                    math.sqrt(squared_changed_weights / max(squared_original_weights, 1e-20)), 8
                )
        candidate_check = GGUF(temp_path)
        if candidate_check.size != model.size or candidate_check.tensors != model.tensors:
            raise ValueError("Candidate GGUF integrity validation failed")
        os.replace(temp_path, dest)
        result["status"] = "candidate_written_unverified"
        result["candidate"] = str(dest)
        result["candidate_quick_fingerprint"] = first_last_fingerprint(dest)
        audit = Path(str(dest) + ".audit.json")
        audit.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(result, ensure_ascii=False, indent=2))
    finally:
        if os.path.exists(temp_path):
            os.unlink(temp_path)


def score(answer, rule):
    kind = rule["type"]
    value = answer.strip()
    if kind == "exact":
        return value.casefold() == str(rule["expected"]).strip().casefold()
    if kind == "contains":
        return str(rule["expected"]).casefold() in value.casefold()
    if kind == "regex":
        return bool(re.search(rule["pattern"], value, flags=re.IGNORECASE | re.MULTILINE))
    if kind == "one_of":
        return value.casefold() in {str(x).strip().casefold() for x in rule["accepted"]}
    raise ValueError(f"Unknown scoring rule: {kind}")


def load_cases(path):
    cases = []
    seen = set()
    with Path(path).open(encoding="utf-8") as fh:
        for lineno, line in enumerate(fh, start=1):
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            case = json.loads(line)
            if case.get("id") in seen or not case.get("id"):
                raise ValueError(f"Duplicate/blank case ID, line {lineno}")
            seen.add(case["id"])
            if case.get("group") not in ("specialist", "regression"):
                raise ValueError(f"Invalid group on line {lineno}")
            if not isinstance(case.get("messages"), list) or not case.get("rule"):
                raise ValueError(f"Missing messages/rule on line {lineno}")
            cases.append(case)
    if not cases:
        raise ValueError("Empty evaluation suite")
    return cases


def evaluate(args):
    cases = load_cases(args.cases)
    # Evaluation intentionally keeps prompts and settings identical between runs.
    req_url = args.url.rstrip("/") + "/v1/chat/completions"
    results = []
    for ix, case in enumerate(cases):
        payload = {
            "model": args.model,
            "messages": case["messages"],
            "temperature": args.temperature,
            "max_tokens": args.max_tokens,
            "seed": args.seed,
            "stream": False,
        }
        post = urllib.request.Request(req_url, data=json.dumps(payload).encode("utf-8"),
                                      headers={"Content-Type": "application/json"}, method="POST")
        started = time.monotonic()
        try:
            with urllib.request.urlopen(post, timeout=args.timeout) as resp:
                obj = json.load(resp)
            elapsed = time.monotonic() - started
            choice = obj["choices"][0]
            raw = choice["message"].get("content", "")
            answer = raw if isinstance(raw, str) else json.dumps(raw, ensure_ascii=False)
            usage = obj.get("usage", {})
            row = {"id": case["id"], "group": case["group"], "pass": score(answer, case["rule"]),
                   "answer": answer, "latency_s": round(elapsed, 4),
                   "completion_tokens": usage.get("completion_tokens"),
                   "finish_reason": choice.get("finish_reason"), "error": None}
        except (urllib.error.URLError, TimeoutError, KeyError, ValueError, json.JSONDecodeError) as exc:
            row = {"id": case["id"], "group": case["group"], "pass": False,
                   "answer": "", "latency_s": round(time.monotonic() - started, 4),
                   "completion_tokens": None, "finish_reason": None, "error": str(exc)}
        results.append(row)
        print(f"[{ix+1}/{len(cases)}] {case['id']}: {'PASS' if row['pass'] else 'FAIL'}", file=sys.stderr)
    groups = {}
    for group in ("specialist", "regression"):
        subset = [r for r in results if r["group"] == group]
        if subset:
            groups[group] = {"passed": sum(r["pass"] for r in subset), "total": len(subset),
                             "accuracy": round(sum(r["pass"] for r in subset) / len(subset), 6)}
    latencies = [r["latency_s"] for r in results]
    total_generated = sum(r["completion_tokens"] or 0 for r in results)
    total_latency = sum(latencies)
    output = {
        "label": args.label, "url": args.url, "model": args.model, "cases_file": str(Path(args.cases).resolve()),
        "settings": {"temperature": args.temperature, "seed": args.seed, "max_tokens": args.max_tokens},
        "groups": groups, "median_latency_s": statistics.median(latencies),
        "effective_completion_tokens_per_wall_second": round(total_generated / total_latency, 3) if total_latency else None,
        "failures": sum(bool(r["error"]) for r in results), "results": results,
    }
    Path(args.out).write_text(json.dumps(output, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: v for k, v in output.items() if k != "results"}, ensure_ascii=False, indent=2))


def _mcnemar_exact(b, c):
    n = b + c
    if n == 0:
        return 1.0
    # Exact two-sided binomial test for paired discordant outcomes.
    k = min(b, c)
    return min(1.0, 2 * sum(math.comb(n, i) for i in range(k + 1)) / (2 ** n))


def compare(args):
    base = json.loads(Path(args.baseline).read_text(encoding="utf-8"))
    cand = json.loads(Path(args.candidate).read_text(encoding="utf-8"))
    if base["settings"] != cand["settings"]:
        raise ValueError("Sampling settings differ between baseline and candidate")
    old = {r["id"]: r for r in base["results"]}
    new = {r["id"]: r for r in cand["results"]}
    if set(old) != set(new):
        raise ValueError("Evaluation cases do not match")
    groups = {}
    for name in ("specialist", "regression"):
        ids = [i for i in old if old[i]["group"] == name]
        if not ids:
            continue
        if any(new[i]["group"] != name for i in ids):
            raise ValueError("Group mismatch")
        b = sum(not old[i]["pass"] and new[i]["pass"] for i in ids)
        c = sum(old[i]["pass"] and not new[i]["pass"] for i in ids)
        delta = (b - c) / len(ids)
        groups[name] = {"count": len(ids), "fixes": b, "regressions": c,
                        "accuracy_delta": round(delta, 6), "mcnemar_exact_p": round(_mcnemar_exact(b, c), 6)}
    print(json.dumps({"comparison": groups,
                      "candidate_median_latency_s": cand["median_latency_s"],
                      "baseline_median_latency_s": base["median_latency_s"],
                      "can_claim_verified_improvement": False,
                      "note": "A positive pilot delta alone is not proof; expand independent held-out suite and repeat on real target hardware."},
                     ensure_ascii=False, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("inspect", help="Read GGUF header and list tensors")
    p.add_argument("--model", required=True)
    p.add_argument("--filter", default="")
    p.add_argument("--limit", type=int, default=20)
    p.set_defaults(func=inspect)
    p = sub.add_parser("patch", help="Explicit bounded Q4_0 edit (dry-run unless --write)")
    p.add_argument("--model", required=True)
    p.add_argument("--plan", required=True)
    p.add_argument("--out")
    p.add_argument("--write", action="store_true")
    p.add_argument("--allow-non-gemma", action="store_true", help="Testing with synthetic GGUF only")
    p.set_defaults(func=patch)
    p = sub.add_parser("eval", help="Run identical A/B prompts against a llama.cpp server")
    p.add_argument("--url", default="http://127.0.0.1:8080")
    p.add_argument("--model", default="local")
    p.add_argument("--cases", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--label", required=True)
    p.add_argument("--seed", type=int, default=42)
    p.add_argument("--temperature", type=float, default=0.0)
    p.add_argument("--max-tokens", type=int, default=128)
    p.add_argument("--timeout", type=int, default=180)
    p.set_defaults(func=evaluate)
    p = sub.add_parser("compare", help="Paired score differences and exact McNemar test")
    p.add_argument("--baseline", required=True)
    p.add_argument("--candidate", required=True)
    p.set_defaults(func=compare)
    args = parser.parse_args()
    try:
        args.func(args)
    except (ValueError, KeyError, FileNotFoundError, OSError) as exc:
        parser.exit(2, f"ERROR: {exc}\n")


if __name__ == "__main__":
    main()
