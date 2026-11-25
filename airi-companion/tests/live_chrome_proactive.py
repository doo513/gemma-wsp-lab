"""Check a same-layout video change and a delayed comment in the Windows app."""

import argparse
import json
import os
import socket
import subprocess
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path

from live_event_memory import Model, handler
from live_personal import FLAGS, call, fixture, new_chat, sync_playwright, wait


TITLE = "AIRI Lecture Coverage"
LECTURE = r"""<!doctype html><meta charset=utf-8><title>AIRI Lecture Coverage</title>
<style>body{margin:0;background:#fcfbf0}video{display:block;width:100vw;height:100vh;object-fit:contain}</style>
<video autoplay muted playsinline></video>
<script>
const canvas = document.createElement("canvas");
canvas.width = 960;
canvas.height = 540;
const ctx = canvas.getContext("2d");
const player = document.querySelector("video");
let phase = 0;
function paint() {
  ctx.fillStyle = "#fcfbf0";
  ctx.fillRect(0, 0, 960, 540);
  ctx.fillStyle = "#172523";
  ctx.font = "bold 40px Arial";
  ctx.fillText("Studio schedule", 65, 95);
  ctx.font = "28px Arial";
  ctx.fillText("Release review", 65, 170);
  ctx.fillStyle = phase ? "#a73320" : "#2853a7";
  ctx.fillRect(475, 245, 28, 28);
  ctx.fillText(phase ? "Friday" : "Monday", 516, 269);
}
paint();
player.addEventListener("playing", () => { void fetch("/video-ready") }, { once: true });
player.srcObject = canvas.captureStream(12);
player.play().catch(() => {});
setInterval(paint, 90);
setInterval(async () => { phase = (await (await fetch("/phase")).json()).phase }, 350);
</script>
"""


class LectureModel(Model):
    colours = dict(
        zip(
            ["월요일 검토", "금요일 검토", "다음 항목", "잠깐 보인 항목"],
            Model.colours.values(),
        )
    )
    comment = "이번 검토 일정이 월요일에서 금요일로 바뀌었네."

    def __init__(self):
        super().__init__()
        self.continuity_test = True
        self.phase = 0
        self.video_ready = threading.Event()
        self.video_frames = 0
        self.decision_saw_nomination = False

    def embedding(self, _body):
        # Identical vectors hold the score below the early-review threshold.
        return {"data": [{"embedding": [1] + [0] * 767}]}

    def frame_marker(self, center):
        # The slide has one coloured square. Capture and VP8 can shift absolute RGB levels.
        # Require a patch of matching pixels, so a single coloured edge cannot pass.
        red_area = blue_area = 0
        for count, (red, green, blue) in center.getcolors(center.width * center.height):
            if red > max(green, blue) + 48:
                red_area += count
            elif blue > max(red, green) + 32:
                blue_area += count
        initial, changed, *_ = self.colours
        if red_area >= 8 and red_area > blue_area:
            return changed
        if blue_area >= 8 and blue_area > red_area:
            return initial
        return None

    def response(self, body):
        schema = body.get("response_format", {}).get("json_schema", {}).get("name")
        parts = body["messages"][-1]["content"]
        if schema == "spark_decision":
            self.decision_saw_nomination = (
                '"commentCandidate":true' in parts and list(self.colours)[1] in parts
            )
            return {
                "action": "speak" if self.decision_saw_nomination else "stay_silent",
                "reason": "새 일정",
                "message": self.comment if self.decision_saw_nomination else "",
                "thought": "",
                "watch_for": "",
            }
        result = super().response(body)
        if schema == "scene_perception" and result.get("fact") == list(self.colours)[1]:
            if self.last_input_kind == "video":
                self.video_frames = self.decoded_frames
                result["transition"] = {"before": "월요일 검토", "now": "금요일 검토"}
            else:
                result["before"] = "월요일 검토"
                result["needsMotion"] = True
                result["change"] = "new_content"
                time.sleep(4.4)
        return result


def lecture_handler(model):
    class Handler(handler(model)):
        def do_GET(self):
            if self.path == "/phase":
                self.send_json({"phase": model.phase})
            elif self.path == "/video-ready":
                model.video_ready.set()
                self.send_json({"ready": True})
            elif self.path == "/lecture":
                data = LECTURE.encode()
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            else:
                super().do_GET()

    return Handler


def check(page, chrome, model):
    new_chat(page)
    session_id = call(page, "active_chat_session")["meta"]["sessionId"]
    source = wait(
        lambda: next(
            (
                entry
                for entry in call(page, "audio_sources")
                if entry["pid"] == chrome.pid and entry["title"].startswith(TITLE)
            ),
            None,
        ),
        12,
        "the isolated Chrome lecture window",
    )
    page.evaluate(
        "source => window.__TAURI__.event.emit('companion-control', source)",
        {**source, "action": "start_window_share", "watchMode": "watch"},
    )
    page.locator("#share-badge").filter(has_text="화면 공유 중").wait_for(timeout=15000)
    page.locator("#quick-share").click()
    page.locator("#screen-memory-toggle").check()
    low_score = page.locator("#screen-importance").filter(
        has_text="장면 0점 · 내용 0점"
    )
    low_score.wait_for(timeout=12000)

    def seen(fact):
        return next(
            (
                event
                for event in call(
                    page, "load_conversation_events", sessionId=session_id
                )
                if (event["visual"] or {}).get("text") == fact
            ),
            None,
        )

    initial, changed, *_ = model.colours
    first = wait(lambda: seen(initial), 12, "initial Chrome video frame")
    model.phase = 1
    second = wait(lambda: seen(changed), 22, "same-layout video change")
    assert second["visual"]["at"] > first["visual"]["at"]
    assert second["committedAt"] - second["at"] > 3500
    assert second["commentCandidate"] is True and second["visual"]["coverage"]["frames"]
    wait(lambda: model.video_frames >= 2, 10, "ordered original video requested after a visual ambiguity")
    page.locator("#screen-observation-status").filter(has_text="마지막 관찰").wait_for()
    assert low_score.is_visible()
    page.get_by_text(model.comment, exact=True).wait_for(timeout=9500)
    assert model.decision_saw_nomination
    assert page.get_by_text(model.comment, exact=True).count() == 1
    page.locator('#overlay [data-action="stop-share"]').click()
    return {
        "sameLayoutVideo": True,
        "bothScoresLow": True,
        "encodedVideoFrames": model.video_frames,
        "lateCommentDelivered": True,
        "captureToRecordMs": second["committedAt"] - second["at"],
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--chrome", required=True, type=Path)
    parser.add_argument("--embedding-dir", required=True, type=Path)
    args = parser.parse_args()
    if args.exe.name != "airi-companion-acceptance.exe":
        parser.error("Use the isolated acceptance executable.")
    model = LectureModel()
    with (
        ThreadingHTTPServer(("127.0.0.1", 0), lecture_handler(model)) as server,
        tempfile.TemporaryDirectory(
            prefix="airi-chrome-lecture-", ignore_cleanup_errors=True
        ) as scratch,
    ):
        threading.Thread(target=server.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{server.server_port}"
        profile = Path(os.environ["APPDATA"]) / fixture.APP_ID
        profile.mkdir(parents=True, exist_ok=True)
        (profile / "settings.json").write_text(
            json.dumps(
                {
                    "baseUrl": base + "/v1",
                    "model": "event-fixture",
                    "proactiveEnabled": True,
                    "voiceEnabled": False,
                    "desktopAwareness": False,
                    "embeddingModelPath": str(
                        args.embedding_dir / "google-embeddinggemma-2-q8_0.gguf"
                    ),
                    "embeddingProjectorPath": str(
                        args.embedding_dir / "mmproj-google-embeddinggemma-2-bf16.gguf"
                    ),
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        with socket.socket() as debug:
            debug.bind(("127.0.0.1", 0))
            port = debug.getsockname()[1]
        chrome = app = None
        try:
            chrome = subprocess.Popen(
                [
                    str(args.chrome),
                    "--user-data-dir=" + scratch,
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-background-networking",
                    "--disable-background-timer-throttling",
                    "--disable-renderer-backgrounding",
                    "--disable-backgrounding-occluded-windows",
                    "--disable-features=Translate",
                    "--no-proxy-server",
                    "--window-size=960,620",
                    "--autoplay-policy=no-user-gesture-required",
                    base + "/lecture",
                ]
            )
            assert model.video_ready.wait(15), "the Chrome video started playing"
            app = subprocess.Popen(
                [str(args.exe)],
                creationflags=FLAGS,
                env=dict(
                    os.environ,
                    AIRI_ACCEPTANCE_EMBEDDING_PORT=str(server.server_port),
                    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}",
                ),
            )
            with sync_playwright() as playwright:
                browser = playwright.chromium.connect_over_cdp(
                    fixture.wait_for_cdp(port, app)
                )
                page = browser.contexts[0].pages[0]
                page.locator("#input-status").filter(has_text="연결됨").wait_for(
                    timeout=35000
                )
                assert (
                    page.evaluate("() => window.__TAURI__.app.getIdentifier()")
                    == fixture.APP_ID
                )
                print(json.dumps(check(page, chrome, model)), flush=True)
                browser.close()
        finally:
            for child in (app, chrome):
                if child is not None and child.poll() is None:
                    child.terminate()
                    child.wait(timeout=12)
            server.shutdown()


if __name__ == "__main__":
    main()
