#!/usr/bin/env python3
"""Deterministic, auditable paired full-answer benchmark for the general pilot."""
from __future__ import annotations
import argparse
import ast
import json
import pathlib
import subprocess
import time
from datetime import datetime, timezone
from astra_wsp_benchmark import post, strip_wrapper
from cpu_probe import await_health, stop_server, file_sha256
from astra_general_suite import DOMAINS

SYSTEM = ("Solve the requested reasoning task accurately. Follow all stated assumptions. "
          "Return only the requested answer, without explanation or Markdown.")


def grade(answer, rule):
    answer = strip_wrapper(answer).strip()
    if rule["type"] == "exact": return {"correct": answer == rule["expected"]}
    if rule["type"] != "literal": raise ValueError("Unknown scoring rule")
    if len(answer) > 2000: return {"correct": False, "error": "Answer too long"}
    try:
        actual, expected = ast.literal_eval(answer), ast.literal_eval(rule["expected"])
        return {"correct": type(actual) is type(expected) and actual == expected}
    except (ValueError, SyntaxError, RecursionError):
        return {"correct": False, "error": "Not a Python literal"}


def summarize(rows):
    result = {}
    for domain in (*DOMAINS, "all"):
        selected = [r for r in rows if domain == "all" or r["domain"] == domain]
        result[domain] = {"n": len(selected), "correct": sum(r["score"]["correct"] for r in selected),
                          "errors": sum(r.get("error") is not None for r in selected),
                          "truncated": sum(r.get("finish_reason") == "length" for r in selected)}
    return result


def run(args):
    args.outdir.mkdir(parents=True, exist_ok=True)
    out = args.outdir / "results.json"
    if out.exists() or (args.outdir / "checkpoint.json").exists(): raise ValueError("Refusing to replace results")
    identity = file_sha256(args.model)
    if identity != args.expected_sha256: raise ValueError("Wrong model identity")
    cases = [json.loads(s) for s in args.suite.read_text().splitlines() if s.strip()]
    endpoint = f"http://127.0.0.1:{args.port}"
    argv = [str(args.server.resolve()), "--model", str(args.model.resolve()), "--host", "127.0.0.1",
            "--port", str(args.port), "--ctx-size", "2048", "--threads", "2", "--n-gpu-layers", "0",
            "--parallel", "1", "--batch-size", "128", "--ubatch-size", "64"]
    started = time.monotonic(); rows = []
    with (args.outdir / "llama-server.log").open("w") as log:
        proc = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        try:
            await_health(endpoint, proc)
            for case in cases:
                messages = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": case["question"]}]
                payload = {"model": "local", "messages": messages, "max_tokens": 128,
                           "temperature": 0, "seed": 42, "stream": False,
                           "chat_template_kwargs": {"enable_thinking": False}, "thinking_budget_tokens": 0}
                entry = {"id": case["id"], "domain": case["domain"], "family": case["family"],
                         "request": payload, "rule": case["rule"]}
                t0 = time.monotonic()
                try:
                    rendered = post(endpoint, "/apply-template", {"messages": messages,
                                    "chat_template_kwargs": {"enable_thinking": False}, "add_generation_prompt": True})
                    entry["rendered_prompt"] = rendered["prompt"]
                    response = post(endpoint, "/v1/chat/completions", payload)
                    choice = response["choices"][0]
                    entry.update(answer=choice["message"].get("content") or "", response=response,
                                 finish_reason=choice.get("finish_reason"), error=None)
                    entry["score"] = grade(entry["answer"], case["rule"])
                except Exception as exc:
                    entry.update(answer="", error=f"{type(exc).__name__}: {exc}", score={"correct": False})
                entry["elapsed_s"] = round(time.monotonic()-t0, 4); rows.append(entry)
                (args.outdir / "checkpoint.json").write_text(json.dumps(rows, indent=2)+"\n")
                print(json.dumps({"id": case["id"], "answer": entry["answer"], "score": entry["score"],
                                  "error": entry["error"], "elapsed_s": entry["elapsed_s"]}), flush=True)
        finally: stop_server(proc)
    report = {"label": args.label, "model_sha256": identity, "suite_sha256": file_sha256(args.suite),
              "runner_sha256": file_sha256(__file__), "llama_server_sha256": file_sha256(args.server),
              "threads": 2, "ctx_size": 2048, "server_command": argv,
              "recorded_utc": datetime.now(timezone.utc).isoformat(),
              "total_seconds": round(time.monotonic()-started, 3), "summary": summarize(rows), "results": rows,
              "limitation": "32-case procedural/hand-authored in-family pilot, not a representative benchmark"}
    out.write_text(json.dumps(report, indent=2)+"\n")
    print(json.dumps({k:v for k,v in report.items() if k != "results"}, indent=2))


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model", type=pathlib.Path, required=True)
    p.add_argument("--server", type=pathlib.Path, required=True)
    p.add_argument("--suite", type=pathlib.Path, required=True)
    p.add_argument("--outdir", type=pathlib.Path, required=True)
    p.add_argument("--expected-sha256", required=True)
    p.add_argument("--label", required=True)
    p.add_argument("--port", type=int, default=18084)
    run(p.parse_args())


if __name__ == "__main__": main()
