#!/usr/bin/env python3
"""Auditable, quantization-preserving Q4_0 GGUF edits for WSP experiments.

Only FP16 scales of explicitly selected FFN up/down rows change; all learned
4-bit codes stay byte-identical. A signed sparse patch is small enough for Git.
Do NOT interpret a modified checksum as improved model quality.

`trial` changes an *ephemeral GitHub Actions file* while a subprocess loads the
candidate, then restores every old byte and checks the full source checksum.
The server must not have the source GGUF mapped during modification.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import math
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import time

from wsp_lab import GGUF, q4_decode


SOURCE_SHA_E4B = "676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee"
ALLOWED = re.compile(r"^blk\.(\d+)\.ffn_(up|down)\.weight$")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for data in iter(lambda: fh.read(4 * 1024 * 1024), b""):
            h.update(data)
    return h.hexdigest()


def _eligible(model: GGUF, name: str):
    if model.metadata.get("general.architecture") != "gemma4" or not ALLOWED.fullmatch(name):
        raise ValueError("Only genuine Gemma 4 blk.N.ffn_up/down.weight is supported")
    return model.q4_layout(name)


def rank_rows(model: GGUF, name: str, top: int = 8):
    """Stream all Q4 blocks for one matrix; report norm outliers, not neuron labels."""
    _, cols, rows, address, _ = _eligible(model, name)
    row_bytes = (cols // 32) * 18
    ranking = []
    with model.path.open("rb") as fh:
        fh.seek(address)
        for row in range(rows):
            squared = 0.0
            for _ in range(cols // 32):
                raw = fh.read(18)
                if len(raw) != 18:
                    raise ValueError("Truncated GGUF scale block")
                squared += sum(v * v for v in q4_decode(raw))
            ranking.append((squared, row))
    ranking.sort(key=lambda item: (-item[0], item[1]))
    return {
        "tensor": name, "gguf_dims": [cols, rows],
        "method": "highest Q4_0 decoded row L2 norm; heuristic, not causal attribution",
        "top": [{"row": i, "l2": round(math.sqrt(s), 6)} for s, i in ranking[:top]],
    }


def _verify_model_identity(model: GGUF, expected_hash: str):
    current = sha256_file(model.path)
    if current != expected_hash:
        raise ValueError(f"GGUF SHA mismatch. Expected {expected_hash}, got {current}")


def make_scale_plan(model: GGUF, name: str, rows: list[int], factor: float,
                    *, expected_hash: str, observed_failure: str):
    _verify_model_identity(model, expected_hash)
    _, cols, max_rows, address, _ = _eligible(model, name)
    if not 1 <= len(rows) <= 8 or len(set(rows)) != len(rows):
        raise ValueError("Select 1..8 unique output rows")
    if any(type(i) is not int or not 0 <= i < max_rows for i in rows):
        raise ValueError("Invalid row index")
    if not math.isfinite(factor) or not 0.75 <= factor <= 1.25 or factor == 1.0:
        raise ValueError("Factor must be nontrivial and within [0.75,1.25]")
    if not isinstance(observed_failure, str) or not observed_failure.strip():
        raise ValueError("Describe an actual observed baseline issue and experimental hypothesis")

    row_bytes = (cols // 32) * 18
    changes = []
    with model.path.open("rb") as fh:
        for row in sorted(rows):
            for block in range(cols // 32):
                offset = address + row * row_bytes + block * 18
                fh.seek(offset)
                old = fh.read(2)
                if len(old) != 2:
                    raise ValueError("Truncated Q4_0 scale")
                scale = struct.unpack("<e", old)[0]
                proposed = scale * factor
                if not math.isfinite(scale) or not math.isfinite(proposed) or abs(proposed) > 65504:
                    raise ValueError("Nonfinite or overflowing Q4_0 scale")
                new = struct.pack("<e", proposed)
                restored = struct.unpack("<e", new)[0]
                if scale != 0 and (restored == 0 or (scale > 0) != (restored > 0)):
                    raise ValueError("Scale underflow/sign reversal")
                if old != new:
                    changes.append({"at": offset, "before": old.hex(), "after": new.hex()})
    if not changes:
        raise ValueError("No scale bytes actually change")
    return {
        "schema": "gemma-q4-scale-patch-v1", "kind": "exploratory_weight_change_not_a_quality_claim",
        "source_sha256": expected_hash, "source_size_bytes": model.size,
        "architecture": "gemma4", "tensor": name, "gguf_dims": [cols, max_rows],
        "rows": sorted(rows), "factor": factor, "observed_failure": observed_failure,
        "changed_blocks": len(changes),
        "changed_bytes": sum(bytes.fromhex(x["before"])[j] != bytes.fromhex(x["after"])[j]
                             for x in changes for j in (0, 1)),
        "changes": changes,
        "preserves_nibbles": True,
        "note": "May damage ability; never deploy without independent blinded regression tests",
    }


def _validate_plan(plan: dict, model: GGUF):
    if plan.get("schema") != "gemma-q4-scale-patch-v1" or plan.get("source_size_bytes") != model.size:
        raise ValueError("Invalid patch schema or source size")
    _, cols, rows, address, _ = _eligible(model, plan["tensor"])
    if plan.get("gguf_dims") != [cols, rows]:
        raise ValueError("Patch tensor shape mismatch")
    selected = plan.get("rows")
    if (not isinstance(selected, list) or not 1 <= len(selected) <= 8
            or any(type(i) is not int or not 0 <= i < rows for i in selected)
            or len(set(selected)) != len(selected)):
        raise ValueError("Invalid plan row set")
    row_bytes = (cols // 32) * 18
    allowed = {address + row * row_bytes + b * 18 for row in selected for b in range(cols // 32)}
    changes = plan.get("changes")
    if not isinstance(changes, list) or not changes or len(changes) > 8 * (cols // 32):
        raise ValueError("Unbounded or empty scale modifications")
    seen = set()
    for delta in changes:
        at = delta.get("at")
        if type(at) is not int or at not in allowed or at in seen:
            raise ValueError("Patch points outside selected Q4_0 scale fields")
        seen.add(at)
        if (not isinstance(delta.get("before"), str) or not isinstance(delta.get("after"), str)
                or len(delta["before"]) != 4 or len(delta["after"]) != 4):
            raise ValueError("Patch byte encoding must be two bytes")
        bytes.fromhex(delta["before"])
        bytes.fromhex(delta["after"])
    return sorted(changes, key=lambda x: x["at"])


def _write_changes(path, changes, *, revert=False):
    """Fail closed if any old bytes do not match; never touch unlisted offsets."""
    key_before, key_after = ("after", "before") if revert else ("before", "after")
    with open(path, "r+b", buffering=0) as fh:
        for delta in changes:
            fh.seek(delta["at"])
            if fh.read(2) != bytes.fromhex(delta[key_before]):
                raise ValueError(f"Patch bytes mismatch at {delta['at']}")
        for delta in changes:
            fh.seek(delta["at"])
            fh.write(bytes.fromhex(delta[key_after]))
        os.fsync(fh.fileno())


@contextlib.contextmanager
def ephemeral_trial(model: GGUF, plan: dict):
    """For an isolated runner, not for a persistent user's downloaded model."""
    workspace = pathlib.Path(os.environ.get("RUNNER_TEMP", "/nonexistent-runner-temp")).resolve()
    if os.environ.get("GITHUB_ACTIONS") != "true" or workspace not in model.path.parents:
        raise ValueError("In-place edit allowed only under RUNNER_TEMP on GitHub Actions")
    if model.path.is_symlink() or model.path.stat().st_nlink != 1:
        raise ValueError("Refusing shared/symlinked model; ephemeral copy required")
    _verify_model_identity(model, plan["source_sha256"])
    changes = _validate_plan(plan, model)
    # The file is restored even if the invoked inference process fails.
    _write_changes(model.path, changes)
    try:
        candidate_hash = sha256_file(model.path)
        if candidate_hash == plan["source_sha256"]:
            raise ValueError("Weight edit had no observable full-file hash difference")
        yield candidate_hash
    finally:
        _write_changes(model.path, changes, revert=True)
        _verify_model_identity(model, plan["source_sha256"])


def cmd_rank(args):
    model = GGUF(args.model)
    candidates = []
    for name in model.tensors:
        match = ALLOWED.fullmatch(name)
        if match and match.group(2) == args.family:
            try:
                model.q4_layout(name)
            except ValueError:
                continue
            candidates.append((int(match.group(1)), name))
    if len(candidates) < 1:
        raise ValueError(f"No eligible Q4_0 FFN {args.family} layers")
    candidates.sort(reverse=True)
    if args.tensors > len(candidates):
        raise ValueError("Requested more FFN matrices than available")
    output = {"source_sha256": sha256_file(model.path),
              "family": args.family, "method": "pre-registered weight-norm heuristic (NOT a causal diagnosis)",
              "tensors": [rank_rows(model, name, args.top) for _, name in candidates[:args.tensors]]}
    pathlib.Path(args.out).write_text(json.dumps(output, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"out": args.out, "tensors": [x["tensor"] for x in output["tensors"]]}, indent=2))


def cmd_plan(args):
    model = GGUF(args.model)
    plan = make_scale_plan(model, args.tensor, args.rows, args.factor,
                           expected_hash=args.expected_sha256, observed_failure=args.observed_failure)
    path = pathlib.Path(args.out)
    if path.exists():
        raise ValueError("Refusing to overwrite existing patch plan")
    path.write_text(json.dumps(plan, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"out": str(path), "changed_blocks": plan["changed_blocks"],
                      "changed_bytes": plan["changed_bytes"]}, indent=2))


def cmd_apply(args):
    model = GGUF(args.model)
    plan = json.loads(pathlib.Path(args.plan).read_text(encoding="utf-8"))
    changes = _validate_plan(plan, model)
    _verify_model_identity(model, plan["source_sha256"])
    out = pathlib.Path(args.out).resolve()
    if out.exists() or out == model.path:
        raise ValueError("Output must not exist and must differ from original")
    if shutil.disk_usage(out.parent).free < model.size + 128 * 1024 * 1024:
        raise ValueError("Not enough disk space for independent immutable candidate")
    try:
        shutil.copyfile(model.path, out)
        _write_changes(out, changes)
        candidate = GGUF(out)
        if candidate.tensors != model.tensors or candidate.size != model.size:
            raise ValueError("Edited GGUF changed layout")
        output = {"base_sha256": plan["source_sha256"], "candidate_sha256": sha256_file(out),
                  "edited": str(out), "changed_blocks": len(changes),
                  "warning": "Physical weight edit only; not demonstrated to improve quality"}
        pathlib.Path(str(out) + ".audit.json").write_text(json.dumps(output, indent=2) + "\n")
        print(json.dumps(output, indent=2))
    except BaseException:
        if out.exists():
            out.unlink()
        raise


def cmd_trial(args):
    model = GGUF(args.model)
    plan = json.loads(pathlib.Path(args.plan).read_text(encoding="utf-8"))
    argv = args.command
    if argv and argv[0] == "--":
        argv = argv[1:]
    if not argv:
        raise ValueError("Specify a model-loading subprocess after --")
    started = time.monotonic()
    with ephemeral_trial(model, plan) as candidate_hash:
        command = [str(x).replace("{candidate_sha256}", candidate_hash) for x in argv]
        result = subprocess.run(command, check=False, timeout=args.timeout)
    audit = {"base_sha256": plan["source_sha256"], "candidate_sha256": candidate_hash,
             "restored_sha256": sha256_file(model.path), "changed_bytes": plan["changed_bytes"],
             "changed_blocks": len(plan["changes"]), "returncode": result.returncode,
             "wall_seconds": round(time.monotonic() - started, 3),
             "status": "ephemeral_model_restored_after_trial",
             "warning": "Not an established quality improvement"}
    pathlib.Path(args.out).write_text(json.dumps(audit, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(audit, indent=2))
    if result.returncode:
        raise SystemExit(result.returncode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="subcommand", required=True)
    p = sub.add_parser("rank", help="Rank real Q4_0 rows; a heuristic, not causal evidence")
    p.add_argument("--model", required=True)
    p.add_argument("--family", choices=["up", "down"], default="up")
    p.add_argument("--tensors", type=int, choices=[1, 2], default=2)
    p.add_argument("--top", type=int, choices=[1, 4, 8], default=8)
    p.add_argument("--out", required=True)
    p.set_defaults(func=cmd_rank)
    p = sub.add_parser("plan", help="Make a small, fully auditable genuine weight patch")
    p.add_argument("--model", required=True)
    p.add_argument("--tensor", required=True)
    p.add_argument("--rows", nargs="+", type=int, required=True)
    p.add_argument("--factor", type=float, required=True)
    p.add_argument("--expected-sha256", required=True)
    p.add_argument("--observed-failure", required=True)
    p.add_argument("--out", required=True)
    p.set_defaults(func=cmd_plan)
    p = sub.add_parser("apply", help="Write a distinct full-size modified model (requires disk)")
    p.add_argument("--model", required=True)
    p.add_argument("--plan", required=True)
    p.add_argument("--out", required=True)
    p.set_defaults(func=cmd_apply)
    p = sub.add_parser("trial", help="Temporary edit on Actions only; restore exact source afterward")
    p.add_argument("--model", required=True)
    p.add_argument("--plan", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--timeout", type=int, default=1800)
    p.add_argument("command", nargs=argparse.REMAINDER)
    p.set_defaults(func=cmd_trial)
    args = parser.parse_args()
    try:
        args.func(args)
    except (ValueError, KeyError, OSError, TypeError, subprocess.TimeoutExpired) as exc:
        parser.exit(2, f"ERROR: {exc}\n")


if __name__ == "__main__":
    main()
