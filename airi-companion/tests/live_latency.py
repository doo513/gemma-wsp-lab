"""Split native acceptance latency into app time and local llama.cpp request time."""

import argparse
import json
import math
import subprocess
import sys
import threading
import time
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from statistics import median


def request_kind(body):
    schema = body.get("response_format", {}).get("json_schema", {})
    keys = schema.get("schema", {}).get("properties", {})
    name = schema.get("name")
    if name == "companion_result":
        if "verdict" in keys or "result" in keys:
            return "watch_verify"
        if "0" in keys or "evidence" in keys:
            return "turn_route"
        return "turn_details"
    if name:
        return name
    if body.get("stream"):
        return "answer"
    if "tools" in body:
        return "tool_reply"
    if body.get("response_format", {}).get("type") == "json_object":
        return "tool_grants"
    return {220: "share_note"}.get(body.get("max_tokens"), "other")


def media_counts(body):
    parts = [
        part
        for message in body.get("messages", [])
        if isinstance(message.get("content"), list)
        for part in message["content"]
    ]
    return [
        sum(p["type"] == kind for p in parts) for kind in ("image_url", "input_audio")
    ]


def watch_event(body):
    for message in body.get("messages", []):
        parts = message.get("content")
        if not isinstance(parts, list) or not parts:
            continue
        try:
            return (
                json.loads(parts[0].get("text", ""))
                .get("observation", {})
                .get("eventId")
            )
        except (ValueError, AttributeError):
            continue
    return None


def now():
    return time.time_ns() / 1_000_000


def make_handler(server_port, requests):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            self.forward()

        def do_POST(self):
            self.forward()

        def forward(self):
            data = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            body = (
                json.loads(data) if self.path == "/v1/chat/completions" and data else {}
            )
            record = None
            stream = body.get("stream", False)
            if body:
                images, audio = media_counts(body)
                kind = request_kind(body)
                record = {"kind": kind, "images": images, "audio": audio}
                if kind == "watch_verify":
                    record["eventId"] = watch_event(body)
                if stream:
                    body["timings_per_token"] = True
                    data = json.dumps(body, ensure_ascii=False).encode()
            upstream = HTTPConnection("127.0.0.1", server_port, timeout=100)
            try:
                if record is not None:
                    record["sentAt"] = now()
                upstream.request(
                    self.command, self.path, data, {"Content-Type": "application/json"}
                )
                response = upstream.getresponse()
                self.send_response(response.status)
                self.send_header(
                    "Content-Type",
                    response.getheader("Content-Type", "application/json"),
                )
                if stream and response.status == 200:
                    self.end_headers()
                    while line := response.readline():
                        if line.startswith(b"data: {") and record is not None:
                            item = json.loads(line[6:])
                            if item.get("timings"):
                                record["timings"] = item["timings"]
                            content = (
                                next(iter(item.get("choices", [])), {})
                                .get("delta", {})
                                .get("content")
                            )
                            if content and "firstAt" not in record:
                                record["firstAt"] = now()
                                record["firstTimings"] = item.get("timings")
                        self.wfile.write(line)
                        self.wfile.flush()
                else:
                    data = response.read()
                    if record is not None:
                        record["timings"] = json.loads(data).get("timings")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                # Label a request that the app cancelled without restarting it.
                if record is not None:
                    record["cancelled"] = True
            finally:
                upstream.close()
                if record is not None:
                    record["endedAt"] = now()
                    requests.append(record)

    return Handler


def overlap(row, start, end):
    return max(0, min(end, row["endedAt"]) - max(start, row["sentAt"]))


def report(metrics, requests):
    stages = []
    for run in metrics["rounds"]:
        start, first, end = (
            run[key] for key in ("submittedAt", "firstTokenAt", "replyEndedAt")
        )
        answer = next(
            row
            for row in requests
            if row["kind"] == "answer" and start <= row["sentAt"] <= first + 5
        )
        prep = [
            row
            for row in requests
            if start <= row["sentAt"] < answer["sentAt"]
            and row["kind"]
            in (
                "turn_route",
                "turn_details",
                "tool_grants",
                "question_time",
                "share_note",
            )
        ]
        shown = run["noticeVisibleBy"]
        verdicts = [
            row
            for row in requests
            if row["kind"] == "watch_verify"
            and run["observedAt"] - 5 <= row["sentAt"] <= shown
        ]
        final = next(
            (
                row
                for row in verdicts
                if row.get("eventId") == run["eventId"] and not row.get("cancelled")
            ),
            None,
        )
        if not final:
            raise AssertionError(
                "Captured completion verification was missing from the llama.cpp trace"
            )
        prep_ms = sum(overlap(row, start, first) for row in prep)
        model_first = answer["firstAt"] - answer["sentAt"]
        after_answer = sum(overlap(row, end, shown) for row in verdicts)
        stages.append(
            {
                "target": run["target"],
                "firstMs": first - start,
                "answerGenerationMs": end - first,
                "preAnswerModelMs": round(prep_ms, 1),
                "preAnswerStages": [
                    {
                        "kind": row["kind"],
                        "ms": round(row["endedAt"] - row["sentAt"], 1),
                    }
                    for row in prep
                ],
                "answerRequestToFirstMs": round(model_first, 1),
                "firstAnswerServerTiming": answer.get("firstTimings"),
                "firstAnswerImages": answer["images"],
                "firstAppAndTransportMs": round(
                    first - start - prep_ms - model_first, 1
                ),
                "noticeAfterAnswerMs": shown - end,
                "noticeVerificationAfterAnswerMs": round(after_answer, 1),
                "noticeAppAndTransportMs": round(shown - end - after_answer, 1),
                "finalVerificationMs": round(final["endedAt"] - final["sentAt"], 1),
                "finalVerificationServerTiming": final.get("timings"),
                "noticeConfirmedBeforeAnswerEnd": final["endedAt"] < end,
                "seenDuringAnswerMs": run["seenDuringAnswerMs"],
            }
        )
    return {"rounds": stages}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--result-dir", type=Path, required=True)
    parser.add_argument("--port", type=int, default=19394)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    args.result_dir.mkdir(parents=True, exist_ok=True)
    requests = []
    with ThreadingHTTPServer(
        ("127.0.0.1", 0), make_handler(args.port, requests)
    ) as proxy:
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        try:
            subprocess.run(
                [
                    sys.executable,
                    "-u",
                    str(Path(__file__).with_name("live_personal.py")),
                    "--exe",
                    str(args.exe),
                    "--endpoint",
                    f"http://127.0.0.1:{proxy.server_port}",
                    "--rounds",
                    str(args.rounds),
                    "--result-dir",
                    str(args.result_dir),
                ],
                check=True,
            )
        finally:
            proxy.shutdown()
            (args.result_dir / "model-requests.json").write_text(
                json.dumps(requests, ensure_ascii=False, indent=2), encoding="utf-8"
            )
    metrics = json.loads(
        (args.result_dir / "acceptance.json").read_text(encoding="utf-8")
    )
    summary = report(metrics, requests)
    (args.result_dir / "latency.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    for key in (
        "firstMs",
        "preAnswerModelMs",
        "answerRequestToFirstMs",
        "firstAppAndTransportMs",
        "noticeAfterAnswerMs",
        "noticeVerificationAfterAnswerMs",
        "noticeAppAndTransportMs",
    ):
        values = sorted(row[key] for row in summary["rounds"])
        print(
            f"{key}: median={median(values):.1f} ms, p95={values[math.ceil(len(values) * 0.95) - 1]:.1f} ms (n={len(values)})"
        )


if __name__ == "__main__":
    main()
