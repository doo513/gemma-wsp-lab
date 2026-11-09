#!/usr/bin/env python3
"""End-to-end Korean trend evidence -> *real Gemma GGUF* fast/deep responses.

Run on GitHub Actions with a pinned CPU llama-server and model, or with a
local compatible executable. This validates integration, not frontier quality
or 8 GB GPU performance. RSS headlines are untrusted and not verified facts.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import platform
import subprocess
import sys
import time
from datetime import datetime, timezone

from cpu_probe import await_health, file_sha256, stop_server
from daily_assistant import SearchHit, ask_llama, build_messages, safe_text, safe_url
from korean_trends import search_trends


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", required=True, type=pathlib.Path)
    parser.add_argument("--server", required=True, type=pathlib.Path)
    parser.add_argument("--index", required=True, type=pathlib.Path)
    parser.add_argument("--out", required=True, type=pathlib.Path)
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument("--ctx-size", type=int, default=2048)
    parser.add_argument("--modes", choices=("both", "fast", "deep"), default="both",
                        help="Run both inference modes or retest just one mode")
    args = parser.parse_args()
    if args.out.exists():
        parser.error("Refusing to overwrite a prior E2E result")
    for path in (args.model, args.server, args.index):
        if not path.is_file():
            parser.error(f"Missing file: {path}")
    actual_sha = file_sha256(args.model)
    if actual_sha != args.expected_sha256.lower():
        parser.error(f"Refusing model identity mismatch: {actual_sha}")

    lookup = "요즘 한국의 최신 트렌드와 화제가 되는 주제"
    evidence, note = search_trends(lookup, args.index, limit=4, max_age_hours=24)
    hits = []
    for raw in evidence:
        url = safe_url(raw.get("url", ""))
        title = safe_text(raw.get("title", ""), 150)
        if url and title:
            hits.append(SearchHit(title, url, safe_text(raw.get("excerpt", ""), 700),
                                  safe_text(raw.get("provider", "trend-cache"), 40)))
    if not hits:
        raise SystemExit(f"No attributable fresh trend evidence; cannot run grounded model test: {note}")

    endpoint = "http://127.0.0.1:18082"
    args.out.parent.mkdir(parents=True, exist_ok=True)
    launched = time.monotonic()
    with args.out.with_suffix(".server.log").open("w", encoding="utf-8") as log:
        argv = [str(args.server), "--model", str(args.model), "--host", "127.0.0.1",
                "--port", "18082", "--ctx-size", str(args.ctx_size),
                "--threads", str(args.threads), "--n-gpu-layers", "0", "--parallel", "1",
                "--batch-size", "128", "--ubatch-size", "64"]
        proc = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL)
        try:
            await_health(endpoint, proc)
            startup = round(time.monotonic() - launched, 3)
            trials = []
            questions = [
                ("fast", "오늘 한국에서 주목받는 주제 두 가지를 근거에 나온 출처 번호와 함께 간결히 알려줘.", 180),
                ("deep", "제공된 한국 트렌드 자료만으로 두 가지 흐름을 비교해. 확인된 보도와 불확실한 해석을 구별해서 결론을 내려줘. 표 없이 4문장 이내로, 출처 번호를 붙여 답해.", 640),
            ]
            if args.modes != "both":
                questions = [item for item in questions if item[0] == args.modes]
            for mode, question, tokens in questions:
                messages = build_messages(question, [], hits=hits, search_note=note, mode=mode,
                                          evidence_budget=(1400 if mode == "fast" else 2400))
                result = ask_llama(endpoint, messages, mode=mode, max_tokens=tokens,
                                   temperature=0.3, seed=42, timeout=600)
                trials.append({"mode": mode, "question": question, "answer": result.answer,
                               "answer_nonempty": bool(result.answer.strip()),
                               "ttft_visible_s": result.ttft_s,
                               "wall_s": round(result.elapsed_s, 3),
                               "finish_reason": result.finish_reason,
                               "usage": result.usage,
                               "timings": result.timings})
        finally:
            stop_server(proc)

    report = {
        "status": "actual_model_and_live_feed_integration_smoke_not_quality_proof",
        "model_sha256": actual_sha,
        "engine_sha256": file_sha256(args.server),
        "index_sha256": file_sha256(args.index),
        "engine": platform.platform(), "python": sys.version.split()[0],
        "recorded_utc": datetime.now(timezone.utc).isoformat(),
        "retrieval_note": note,
        "evidence_count": len(hits),
        "evidence": [{"title": x.title, "url": x.url, "provider": x.provider} for x in hits],
        "server_startup_s": startup,
        "total_s": round(time.monotonic() - launched, 3),
        "trials": trials,
        "limitations": "CPU-only; live RSS headline snippets are not independently verified; no human ratings / 8GB GPU data",
    }
    args.out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"status": report["status"], "evidence_count": len(hits),
                      "trials": [{k: v for k, v in item.items() if k in ("mode", "answer", "ttft_visible_s", "wall_s")}
                                 for item in trials]}, ensure_ascii=False, indent=2))
    if any(not item["answer_nonempty"] or item["finish_reason"] == "length" for item in trials):
        raise SystemExit("An inference mode produced no visible answer or was truncated")


if __name__ == "__main__":
    main()
