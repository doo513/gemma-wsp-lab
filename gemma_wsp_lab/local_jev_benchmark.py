#!/usr/bin/env python3
"""Bounded CPU-only smoke benchmark for an independent local Jev-like server.

Runs the executable and its localhost client in the *same* process namespace.
The cases are diagnostics, not a representative accuracy or calibration study.
"""
from __future__ import annotations

import argparse
import json
import pathlib
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request


CASES = [
    {
        "id": "en_billing_yes", "language": "en", "expected": True,
        "state": "I was charged twice for the same order.",
        "questions": {"decision": {"type": "noul", "instructions": "Is this a billing issue?"}},
    },
    {
        "id": "en_billing_no", "language": "en", "expected": False,
        "state": "The laptop's battery will not charge after plugging it in.",
        "questions": {"decision": {"type": "noul", "instructions": "Is this a billing issue?"}},
    },
    {
        "id": "en_route_shipping", "language": "en", "expected": "shipping",
        "state": "My parcel never arrived, although the tracking says delivered.",
        "questions": {"decision": {"type": "choice", "instructions": "Which department should handle this message?", "criteria": {
            "billing": "payments, invoices or charges", "shipping": "parcels, delivery or missing packages",
            "technical": "broken electronics or software faults",
        }}},
    },
    {
        "id": "en_simple_entailment", "language": "en", "expected": True,
        "state": "Nora is a dax. Every dax is a wug.",
        "questions": {"decision": {"type": "noul", "instructions": "Does the stated information imply that Nora is a wug?"}},
    },
    {
        "id": "ko_billing_yes", "language": "ko", "expected": True,
        "state": "동일한 주문에서 카드 결제가 두 번 청구되었습니다.",
        "questions": {"decision": {"type": "noul", "instructions": "이 메시지는 결제 관련 문제인가요?"}},
    },
    {
        "id": "ko_shipping_no", "language": "ko", "expected": False,
        "state": "택배가 도착하지 않았는데 배송 완료로 표시됩니다.",
        "questions": {"decision": {"type": "noul", "instructions": "이 메시지는 결제 관련 문제인가요?"}},
    },
]


def request_json(url: str, payload: dict | None = None, timeout: float = 4.0):
    data = None if payload is None else json.dumps(payload, ensure_ascii=False).encode("utf-8")
    req = urllib.request.Request(url, data=data, headers={"Content-Type": "application/json"} if data else {})
    started = time.perf_counter()
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        output = json.load(resp)
    return output, (time.perf_counter() - started) * 1000


def rss_kib(pid: int):
    try:
        for line in pathlib.Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    except (OSError, ValueError):
        pass
    return None


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--install-dir", type=pathlib.Path, required=True)
    p.add_argument("--out", type=pathlib.Path)
    p.add_argument("--threads", type=int, default=2)
    p.add_argument("--port", type=int, default=18017)
    p.add_argument("--repeats", type=int, default=4)
    args = p.parse_args()
    install = args.install_dir.resolve()
    exe = install / "jev"
    if not exe.is_file() or not (install / "model" / "openvino_model.bin").is_file():
        p.error("Missing verified executable or INT8 model; first install the release artifacts")
    if not 1 <= args.repeats <= 10:
        p.error("--repeats must be between 1 and 10")
    base = f"http://127.0.0.1:{args.port}"
    with tempfile.TemporaryFile(mode="w+t", encoding="utf-8") as logs:
        proc = subprocess.Popen(
            [str(exe), "serve", "--model-dir", str(install / "model"),
             "--host", "127.0.0.1", "--port", str(args.port), "--threads", str(args.threads)],
            cwd=install, stdout=logs, stderr=subprocess.STDOUT,
        )
        try:
            started = time.monotonic()
            health = None
            while time.monotonic() - started < 35:
                if proc.poll() is not None:
                    raise RuntimeError(f"Server exited during startup: {proc.returncode}")
                try:
                    health, _ = request_json(base + "/health", timeout=1.0)
                    break
                except (urllib.error.URLError, TimeoutError, ValueError):
                    time.sleep(0.25)
            if health is None:
                raise TimeoutError("Server not ready within 35 seconds")
            rows = []
            for case in CASES:
                payload = {"model": "jev-latest", "state": case["state"], "questions": case["questions"]}
                results, times = [], []
                for _ in range(args.repeats):
                    reply, elapsed = request_json(base + "/v1/systemone", payload, timeout=30)
                    results.append(reply)
                    times.append(elapsed)
                answer = results[-1]["answers"]["decision"]
                raw = answer.get("noul", answer.get("choice"))
                predicted = raw >= 0.5 if isinstance(raw, (float, int)) else raw
                rows.append({
                    "id": case["id"], "language": case["language"],
                    "expected": case["expected"], "predicted": predicted,
                    "matched": predicted == case["expected"],
                    "answer": answer,
                    "median_latency_ms": round(statistics.median(times), 3),
                    "min_latency_ms": round(min(times), 3),
                    "max_latency_ms": round(max(times), 3),
                    "responses_identical": all(x["answers"] == results[0]["answers"] for x in results[1:]),
                })
            report = {
                "purpose": "local system-one smoke; tiny authored cases, not statistically significant",
                "source": "feder-cr/jev release jevos-v5",
                "health": health, "threads": args.threads,
                "repeats_per_case": args.repeats,
                "server_rss_kib_after_test": rss_kib(proc.pid),
                "rows": rows,
                "summary": {lang: {"n": sum(r["language"] == lang for r in rows),
                                    "matched": sum(r["language"] == lang and r["matched"] for r in rows)}
                            for lang in ("en", "ko")},
            }
            output = json.dumps(report, indent=2, ensure_ascii=False)
            if args.out:
                args.out.write_text(output + "\n", encoding="utf-8")
            print(output)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


if __name__ == "__main__":
    main()
