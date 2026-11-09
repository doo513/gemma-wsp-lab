import argparse
import contextlib
import io
import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from daily_assistant import SearchHit, respond
from daily_bench import compare, run


class FakeModelHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_response(404)
            self.end_headers()
            return
        n = int(self.headers.get("Content-Length", "0"))
        payload = json.loads(self.rfile.read(n))
        assert payload["stream"] is True
        assert payload["messages"][-1]["role"] == "user"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        result = {"choices": [{"delta": {"content": "테스트"}, "finish_reason": "stop"}],
                  "usage": {"completion_tokens": 3},
                  "timings": {"predicted_per_second": 12.5}}
        self.wfile.write(("data: " + json.dumps(result, ensure_ascii=False) + "\n\n").encode("utf-8"))
        self.wfile.write(b"data: [DONE]\n\n")


class TestMockPipeline(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), FakeModelHandler)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.endpoint = f"http://127.0.0.1:{cls.server.server_port}"

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.thread.join(timeout=2)

    def test_search_injection_guard_and_sse_execution(self):
        def fixed_search(query, provider):
            return [SearchHit("가상 공지", "https://example.org/a", "실험용 자료", "fixture")], "fixture"
        model_result, hits, telemetry = respond(
            "최근 자료 검색해줘", endpoint=self.endpoint, provider="auto",
            search_policy="auto", mode="fast", history=[], max_tokens=32,
            search_impl=fixed_search,
        )
        self.assertEqual(model_result.answer, "테스트")
        self.assertGreaterEqual(model_result.elapsed_s, model_result.ttft_s)
        self.assertTrue(telemetry["search_requested"])
        self.assertEqual(len(hits), 1)

    def test_benchmark_roundtrip_and_same_suite_comparison(self):
        with tempfile.TemporaryDirectory() as tmp:
            suite = Path(tmp) / "suite.jsonl"
            suite.write_text(json.dumps({
                "id": "chat-mock", "category": "chat", "question": "안녕",
                "rule": {"type": "exact", "expected": "테스트"}
            }, ensure_ascii=False) + "\n")
            paths = []
            for profile in ("mock-a", "mock-b"):
                out = Path(tmp) / f"{profile}.json"
                with contextlib.redirect_stdout(io.StringIO()):
                    run(argparse.Namespace(endpoint=self.endpoint, cases=str(suite), out=str(out),
                                          profile=profile, model_identity="mock-server", search="off",
                                          mode="fast", reasoning_language="english",
                                          max_tokens=32, temperature=0, seed=42,
                                          timeout=5, evaluation_date="2026-11-09"))
                paths.append(str(out))
                report = json.loads(out.read_text())
                self.assertEqual(report["summary"]["chat"]["auto_accuracy"], 1.0)
                self.assertEqual(report["summary"]["chat"]["completed"], 1)
            with contextlib.redirect_stdout(io.StringIO()) as captured:
                compare(argparse.Namespace(reports=paths))
            self.assertIn('"experimental_winner": null', captured.getvalue())


if __name__ == "__main__":
    unittest.main()
