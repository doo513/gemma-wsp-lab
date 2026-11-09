#!/usr/bin/env python3
"""Reproducible local Gemma daily-chat / search-grounding / reasoning pilot.

Search inputs are frozen fixtures. No model is tested in this environment; the
user runs this on their RTX 4060 and later blind-rates open-ended responses.
"""

import argparse
import hashlib
import json
import math
import random
import re
import statistics
import sys
from pathlib import Path

from daily_assistant import SearchHit, ask_llama, build_messages


def sha256_json(obj):
    data = json.dumps(obj, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(data.encode("utf-8")).hexdigest()


def read_cases(path):
    cases = []
    seen = set()
    for number, line in enumerate(Path(path).read_text(encoding="utf-8").splitlines(), start=1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        c = json.loads(line)
        if not isinstance(c, dict) or c.get("id") in seen or not c.get("id"):
            raise ValueError(f"Invalid/duplicate case id at line {number}")
        if c.get("category") not in ("chat", "reasoning", "search"):
            raise ValueError(f"Unknown category at line {number}")
        if not isinstance(c.get("question"), str) or not isinstance(c.get("history", []), list):
            raise ValueError(f"Invalid question/history at line {number}")
        if c.get("category") == "search" and not isinstance(c.get("search_hits", []), list):
            raise ValueError(f"Invalid search fixtures at line {number}")
        if c.get("rule", {}).get("type") not in ("exact", "one_of", "manual"):
            raise ValueError(f"Only exact, one_of, manual rules accepted at line {number}")
        seen.add(c["id"])
        cases.append(c)
    if not cases:
        raise ValueError("No evaluation cases")
    return cases


def grade(answer, rule):
    typ = rule["type"]
    if typ == "manual":
        return None
    normalized = re.sub(r"\s+", " ", answer).strip().casefold()
    if typ == "exact":
        return normalized == str(rule["expected"]).strip().casefold()
    if typ == "one_of":
        return normalized in {str(x).strip().casefold() for x in rule["accepted"]}
    raise ValueError(f"Unsupported rule: {typ}")


def percentile(data, proportion):
    if not data:
        return None
    values = sorted(data)
    at = (len(values) - 1) * proportion
    low = math.floor(at)
    high = math.ceil(at)
    return round(values[low] * (high - at) + values[high] * (at - low), 4) if low != high else round(values[low], 4)


def summarise(rows):
    out = {}
    for category in ("chat", "reasoning", "search"):
        current = [r for r in rows if r["category"] == category]
        if not current:
            continue
        measured = [r for r in current if r["error"] is None]
        # Score failed/errored auto-gradeable cases as incorrect, not silently
        # discard them: exclusion would reward a model that fails harder items.
        judged = [r for r in current if r.get("auto_gradeable", r["auto_correct"] is not None)]
        out[category] = {
            "cases": len(current), "completed": len(measured), "errored": len(current) - len(measured),
            "auto_graded": len(judged),
            "auto_accuracy": round(sum(r["auto_correct"] is True for r in judged) / len(judged), 4) if judged else None,
            "ttft_visible_p50_s": percentile([r["ttft_s"] for r in measured if r["ttft_s"] is not None], 0.5),
            "ttft_visible_p95_s": percentile([r["ttft_s"] for r in measured if r["ttft_s"] is not None], 0.95),
            "wall_p50_s": percentile([r["elapsed_s"] for r in measured], 0.5),
            "wall_p95_s": percentile([r["elapsed_s"] for r in measured], 0.95),
        }
    return out


def run(args):
    if Path(args.out).exists():
        raise ValueError("Output already exists; choose a new path to preserve comparisons")
    cases = read_cases(args.cases)
    # Freeze the complete prompt, including simulated search results, for A/B/C.
    suite_hash = sha256_json(cases)
    chosen = cases[:]
    random.Random(42).shuffle(chosen)
    rows = []
    for pos, c in enumerate(chosen, start=1):
        hits = [SearchHit(**h) for h in c.get("search_hits", [])] if args.search == "on" else []
        note = "검색 문서가 없음/미확인" if c["category"] == "search" and args.search == "on" and not hits else ""
        messages = build_messages(c["question"], c.get("history", []), hits=hits,
                                  search_note=note, mode=args.mode, today=args.evaluation_date,
                                  reasoning_language=args.reasoning_language)
        prompt_hash = sha256_json(messages)
        try:
            output = ask_llama(args.endpoint, messages, mode=args.mode, max_tokens=args.max_tokens,
                               temperature=args.temperature, seed=args.seed, timeout=args.timeout)
            entry = {"id": c["id"], "category": c["category"], "input_hash": sha256_json(c),
                     "prompt_hash": prompt_hash, "answer": output.answer,
                     "ttft_s": output.ttft_s, "elapsed_s": round(output.elapsed_s, 4),
                     "finish_reason": output.finish_reason, "server_timings": output.timings,
                     "usage": output.usage, "auto_gradeable": c["rule"]["type"] != "manual",
                     "auto_correct": grade(output.answer, c["rule"]), "error": None}
        except Exception as exc:
            entry = {"id": c["id"], "category": c["category"], "input_hash": sha256_json(c),
                     "prompt_hash": prompt_hash, "answer": "", "ttft_s": None,
                     "elapsed_s": None, "finish_reason": None, "server_timings": {},
                     "usage": {}, "auto_gradeable": c["rule"]["type"] != "manual",
                     "auto_correct": None, "error": f"{type(exc).__name__}: {exc}"}
        rows.append(entry)
        print(f"{pos}/{len(chosen)} {c['id']}: {'ERROR' if entry['error'] else 'DONE'}", file=sys.stderr)
    report = {
        "profile": args.profile, "suite_hash": suite_hash,
        "endpoint": args.endpoint, "model_identity": args.model_identity,
        "search_fixtures": args.search, "mode": args.mode, "evaluation_date": args.evaluation_date,
        "reasoning_language": args.reasoning_language,
        "sampling": {"temperature": args.temperature, "max_tokens": args.max_tokens, "seed": args.seed},
        "summary": summarise(rows), "results": rows,
        "limitations": "Offline frozen search fixtures; manual scoring needed for open-ended quality; no external search latency",
    }
    Path(args.out).write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: v for k, v in report.items() if k != "results"}, ensure_ascii=False, indent=2))


def compare(args):
    reports = [json.loads(Path(p).read_text(encoding="utf-8")) for p in args.reports]
    if len({r["suite_hash"] for r in reports}) != 1:
        raise ValueError("Evaluation suite mismatch")
    if len({json.dumps(r["sampling"], sort_keys=True) for r in reports}) != 1:
        raise ValueError("Sampling mismatch")
    if len({r["mode"] for r in reports}) != 1:
        raise ValueError("Thinking mode mismatch")
    if len({r["evaluation_date"] for r in reports}) != 1:
        raise ValueError("Reference date mismatch")
    baseline_ids = {r["id"]: r["input_hash"] for r in reports[0]["results"]}
    for report in reports[1:]:
        if {r["id"]: r["input_hash"] for r in report["results"]} != baseline_ids:
            raise ValueError("Per-case content hash mismatch")
        if (report["search_fixtures"] == reports[0]["search_fixtures"]
                and report.get("reasoning_language") == reports[0].get("reasoning_language")):
            if {r["id"]: r["prompt_hash"] for r in report["results"]} != {r["id"]: r["prompt_hash"] for r in reports[0]["results"]}:
                raise ValueError("Actual prompts differ despite identical search condition")
    comparison = [{"profile": r["profile"], "model_identity": r["model_identity"],
                   "search": r["search_fixtures"],
                   "reasoning_language": r.get("reasoning_language", "legacy-unspecified"),
                   "summary": r["summary"]} for r in reports]
    print(json.dumps({"comparison": comparison, "experimental_winner": None,
                      "why": "No blinded human ratings or actual hardware data were supplied; auto-graded pilot does not establish frontier capability"},
                     ensure_ascii=False, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("run")
    p.add_argument("--endpoint", default="http://127.0.0.1:8080")
    p.add_argument("--cases", default="benchmark/daily_dev.jsonl")
    p.add_argument("--out", required=True)
    p.add_argument("--profile", required=True)
    p.add_argument("--model-identity", required=True, help="Exact model filename/hash or stable identifier")
    p.add_argument("--search", choices=["on", "off"], default="on", help="Use frozen search fixtures")
    p.add_argument("--mode", choices=["fast", "reason", "deep"], default="fast")
    p.add_argument("--reasoning-language", choices=["english", "auto", "korean"], default="english")
    p.add_argument("--temperature", type=float, default=0.0)
    p.add_argument("--seed", type=int, default=42)
    p.add_argument("--max-tokens", type=int, default=384)
    p.add_argument("--timeout", type=int, default=180)
    p.add_argument("--evaluation-date", default="2026-11-09", help="Freeze date in the prompt across all candidates")
    p.set_defaults(func=run)
    p = sub.add_parser("compare")
    p.add_argument("reports", nargs="+", help="2 or more JSON results from 'run'")
    p.set_defaults(func=compare)
    args = parser.parse_args()
    if args.command == "compare" and len(args.reports) < 2:
        parser.error("compare requires at least two result files")
    try:
        args.func(args)
    except (ValueError, KeyError, OSError) as exc:
        parser.exit(2, f"ERROR: {exc}\n")


if __name__ == "__main__":
    main()
