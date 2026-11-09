#!/usr/bin/env python3
"""Frozen CPU math/programming pilot, reusing cpu_probe lifecycle helpers.

Independent of daily_assistant.py. No generated program can import or access
files: AST-limited expressions run in a time/memory-limited child interpreter.
This is not an industry benchmark or a production code sandbox.
"""
from __future__ import annotations

import argparse
import ast
import contextlib
import json
import math
import pathlib
import re
import resource
import statistics
import subprocess
import sys
import time
import urllib.request
from datetime import datetime, timezone

SYSTEM = ("Solve the requested math or Python task accurately. Return only the requested answer, "
          "without explanation or Markdown. Python lambda expressions may use ordinary Python "
          "built-ins but no imports.")
SAFE = {n: getattr(__builtins__, n) if not isinstance(__builtins__, dict) else __builtins__[n]
        for n in ("abs", "all", "any", "bin", "bool", "dict", "divmod", "enumerate", "filter",
                  "float", "int", "iter", "len", "list", "map", "max", "min", "next", "pow",
                  "range", "reversed", "round", "set", "sorted", "str", "sum", "tuple", "zip")}
METHODS = {"count", "index", "find", "startswith", "endswith", "lower", "upper", "isdigit",
           "join", "keys", "values", "items", "fromkeys", "bit_count"}
ALLOWED_AST = (ast.Expression, ast.Lambda, ast.arguments, ast.arg, ast.Constant, ast.Name, ast.Load,
               ast.Store, ast.List, ast.Tuple, ast.Set, ast.Dict, ast.BinOp, ast.UnaryOp, ast.BoolOp,
               ast.Compare, ast.IfExp, ast.Call, ast.keyword, ast.Attribute, ast.Subscript, ast.Slice,
               ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp, ast.comprehension,
               ast.operator, ast.unaryop, ast.boolop, ast.cmpop)


def strip_wrapper(s):
    s = s.strip()
    match = re.fullmatch(r"```(?:python|py)?\s*\n?(.*?)\n?```", s, re.S)
    return match.group(1).strip() if match else s


def lambda_child(payload):
    resource.setrlimit(resource.RLIMIT_CPU, (2, 2))
    resource.setrlimit(resource.RLIMIT_AS, (192 * 1024 * 1024, 192 * 1024 * 1024))
    resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))
    source = strip_wrapper(payload["answer"])
    if len(source) > 6000:
        raise ValueError("Expression too long")
    tree = ast.parse(source, mode="eval")
    if not isinstance(tree.body, ast.Lambda):
        raise ValueError("Expected a lambda expression")
    for node in ast.walk(tree):
        if not isinstance(node, ALLOWED_AST):
            raise ValueError(f"Disallowed AST {type(node).__name__}")
        if isinstance(node, (ast.Name, ast.arg)) and getattr(node, "id", getattr(node, "arg", "")).startswith("_"):
            raise ValueError("Private names prohibited")
        if isinstance(node, ast.Attribute) and node.attr not in METHODS:
            raise ValueError(f"Method not allowed: {node.attr}")
        if isinstance(node, ast.comprehension) and node.is_async:
            raise ValueError("Async prohibited")
    fn = eval(compile(tree, "<generated-lambda>", "eval"), {"__builtins__": {}, **SAFE}, {})
    details = []
    for test in payload["tests"]:
        result = fn(*test["args"])
        ok = result == test["expected"]
        if isinstance(test["expected"], bool):
            ok = ok and type(result) is bool
        details.append({"correct": bool(ok), "actual": result, "expected": test["expected"]})
    return {"correct": all(x["correct"] for x in details), "tests": details}


def grade(answer, rule):
    if rule["type"] == "exact":
        return {"correct": strip_wrapper(answer).strip() == rule["expected"]}
    proc = subprocess.run([sys.executable, "-I", str(pathlib.Path(__file__).resolve()), "grade-child"],
                          input=json.dumps({"answer": answer, "tests": rule["tests"]}),
                          text=True, capture_output=True, timeout=5)
    if proc.returncode:
        return {"correct": False, "error": (proc.stderr or proc.stdout)[-2000:]}
    try:
        return json.loads(proc.stdout)
    except ValueError:
        return {"correct": False, "error": "Invalid evaluator response"}


def post(endpoint, route, payload, timeout=240):
    req = urllib.request.Request(endpoint + route, json.dumps(payload).encode(),
                                 {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as response:
        return json.load(response)


def summarize(rows):
    return {domain: {"n": len(selected), "correct": sum(r["score"]["correct"] for r in selected),
                     "errors": sum(r.get("error") is not None for r in selected),
                     "truncated": sum(r.get("finish_reason") == "length" for r in selected)}
            for domain in ("math", "code") if (selected := [r for r in rows if r["domain"] == domain])}


def run(args):
    from cpu_probe import await_health, stop_server, file_sha256
    args.outdir.mkdir(parents=True, exist_ok=True)
    out = args.outdir / "results.json"
    if out.exists():
        raise ValueError("Refusing to replace prior results")
    identity = file_sha256(args.model)
    if identity != args.expected_sha256:
        raise ValueError("Model identity mismatch")
    cases = [json.loads(line) for line in args.suite.read_text().splitlines() if line.strip()]
    endpoint = f"http://127.0.0.1:{args.port}"
    argv = [str(args.server.resolve()), "--model", str(args.model.resolve()), "--host", "127.0.0.1",
            "--port", str(args.port), "--ctx-size", "2048", "--threads", str(args.threads),
            "--n-gpu-layers", "0", "--parallel", "1", "--batch-size", "128", "--ubatch-size", "64"]
    started = time.monotonic()
    rows = []
    with (args.outdir / "llama-server.log").open("w") as log:
        proc = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        try:
            await_health(endpoint, proc)
            for case in cases:
                messages = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": case["question"]}]
                payload = {"model": "local", "messages": messages, "max_tokens": 160,
                           "temperature": 0, "seed": 42, "stream": False,
                           "chat_template_kwargs": {"enable_thinking": False}, "thinking_budget_tokens": 0}
                entry = {"id": case["id"], "domain": case["domain"], "request": payload, "rule": case["rule"]}
                t0 = time.monotonic()
                try:
                    rendered = post(endpoint, "/apply-template", {"messages": messages,
                                    "chat_template_kwargs": {"enable_thinking": False},
                                    "add_generation_prompt": True})
                    entry["rendered_prompt"] = rendered["prompt"]
                    response = post(endpoint, "/v1/chat/completions", payload)
                    choice = response["choices"][0]
                    entry.update(answer=choice["message"].get("content") or "",
                                 finish_reason=choice.get("finish_reason"), response=response, error=None)
                    entry["score"] = grade(entry["answer"], case["rule"])
                except Exception as exc:
                    entry.update(answer="", error=f"{type(exc).__name__}: {exc}", score={"correct": False})
                entry["elapsed_s"] = round(time.monotonic() - t0, 4)
                rows.append(entry)
                (args.outdir / "checkpoint.json").write_text(json.dumps(rows, ensure_ascii=False, indent=2) + "\n")
                print(json.dumps({"id": case["id"], "answer": entry["answer"], "score": entry["score"],
                                  "error": entry["error"], "elapsed": entry["elapsed_s"]}, ensure_ascii=False), flush=True)
        finally:
            stop_server(proc)
    report = {"label": args.label, "model_sha256": identity, "suite_sha256": file_sha256(args.suite),
              "runner_sha256": file_sha256(__file__), "llama_server_sha256": file_sha256(args.server),
              "threads": args.threads, "ctx_size": 2048, "server_command": argv,
              "recorded_utc": datetime.now(timezone.utc).isoformat(),
              "total_seconds": round(time.monotonic() - started, 3), "summary": summarize(rows), "results": rows,
              "limitation": "Handcrafted small pilot, not MATH-500/HumanEval or evidence of general ability; CPU only"}
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps({k: v for k, v in report.items() if k != "results"}, ensure_ascii=False, indent=2))


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "grade-child":
        try:
            print(json.dumps(lambda_child(json.load(sys.stdin))))
        except Exception as exc:
            print(json.dumps({"correct": False, "error": f"{type(exc).__name__}: {exc}"}))
        return
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model", type=pathlib.Path, required=True)
    p.add_argument("--server", type=pathlib.Path, required=True)
    p.add_argument("--suite", type=pathlib.Path, required=True)
    p.add_argument("--outdir", type=pathlib.Path, required=True)
    p.add_argument("--expected-sha256", required=True)
    p.add_argument("--label", required=True)
    p.add_argument("--threads", type=int, default=2)
    p.add_argument("--port", type=int, default=18083)
    run(p.parse_args())


if __name__ == "__main__":
    main()
