#!/usr/bin/env python3
"""Run a short, reproducible Gemma 4 GGUF CPU baseline with llama-server.

GitHub-hosted runners have no target GPU. This probes actual *generation*, not
8 GB VRAM performance or weight improvement. The server is always stopped.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import platform
import subprocess
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for block in iter(lambda: fh.read(4 * 1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def await_health(endpoint: str, proc: subprocess.Popen, timeout: float = 240):
    deadline = time.monotonic() + timeout
    last_error = "not yet checked"
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"llama-server exited before ready (code {proc.returncode})")
        try:
            with urllib.request.urlopen(endpoint.rstrip("/") + "/health", timeout=2) as response:
                payload = json.load(response)
                if isinstance(payload, dict) and payload.get("status") in ("ok", "ready"):
                    return payload
                last_error = f"health={payload!r}"
        except (urllib.error.URLError, TimeoutError, ValueError) as exc:
            last_error = f"{type(exc).__name__}: {exc}"
        time.sleep(1)
    raise TimeoutError(f"llama-server did not become ready in {timeout}s: {last_error}")


def stop_server(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=pathlib.Path, required=True)
    parser.add_argument("--server", type=pathlib.Path, required=True)
    parser.add_argument("--suite", type=pathlib.Path, required=True)
    parser.add_argument("--outdir", type=pathlib.Path, required=True)
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--label", default="official-e4b-cpu-baseline")
    parser.add_argument("--mode", choices=["fast", "reason", "deep"], default="fast")
    parser.add_argument("--max-tokens", type=int, default=64)
    parser.add_argument("--ctx-size", type=int, default=2048)
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument("--request-timeout", type=int, default=240)
    args = parser.parse_args()

    if args.ctx_size < 512 or args.max_tokens < 1 or args.max_tokens > 256:
        parser.error("Context must be >=512, and generated tokens must be 1..256")
    for path in (args.model, args.server, args.suite):
        if not path.is_file():
            parser.error(f"File not found: {path}")
    args.outdir.mkdir(parents=True, exist_ok=True)
    model_hash = file_sha256(args.model)
    if model_hash != args.expected_sha256.lower():
        raise SystemExit(f"Refusing wrong baseline GGUF hash: {model_hash}")

    endpoint = "http://127.0.0.1:18081"
    log_path = args.outdir / "llama-server.log"
    report_path = args.outdir / "cpu_baseline.json"
    started = time.monotonic()
    argv = [str(args.server), "--model", str(args.model), "--host", "127.0.0.1",
            "--port", "18081", "--ctx-size", str(args.ctx_size), "--threads", str(args.threads),
            "--n-gpu-layers", "0", "--parallel", "1", "--batch-size", "128",
            "--ubatch-size", "64"]
    with log_path.open("w", encoding="utf-8") as log:
        proc = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL)
        try:
            await_health(endpoint, proc)
            warmup = round(time.monotonic() - started, 3)
            benchmark = [sys.executable, str(pathlib.Path(__file__).with_name("daily_bench.py")),
                         "run", "--endpoint", endpoint, "--cases", str(args.suite),
                         "--out", str(report_path), "--profile", args.label,
                         "--model-identity", model_hash, "--search", "on", "--mode", args.mode,
                         "--max-tokens", str(args.max_tokens), "--temperature", "0", "--seed", "42",
                         "--timeout", str(args.request_timeout), "--evaluation-date", "2026-11-09"]
            result = subprocess.run(benchmark, check=False, timeout=1800)
            if result.returncode != 0:
                raise RuntimeError(f"Daily benchmark exited with code {result.returncode}")
        finally:
            stop_server(proc)

    manifest = {
        "kind": "CPU baseline generation only; not a weight improvement or GPU benchmark",
        "label": args.label,
        "model_sha256": model_hash,
        "model_bytes": args.model.stat().st_size,
        "suite_sha256": file_sha256(args.suite),
        "llama_server_sha256": file_sha256(args.server),
        "python": sys.version.split()[0],
        "platform": platform.platform(),
        "ctx_size": args.ctx_size, "threads": args.threads,
        "max_tokens": args.max_tokens, "mode": args.mode, "server_startup_seconds": warmup,
        "total_seconds": round(time.monotonic() - started, 3),
        "recorded_utc": datetime.now(timezone.utc).isoformat(),
    }
    (args.outdir / "cpu_environment.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(manifest, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
