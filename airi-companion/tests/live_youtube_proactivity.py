"""Observe a selected, independently operated real Chrome player with local E4B.

The operator selects the Chrome window, controls playback and writes the stop marker.
Optional ask-N markers submit the corresponding question using the isolated app's normal chat UI.
All assistant messages and observations come from the configured local E4B.
"""

import argparse
import json
import os
import socket
import subprocess
import time
from collections import Counter
from pathlib import Path
from urllib.parse import urlparse
from urllib.request import urlopen

from live_personal import FLAGS, call, fixture, new_chat, send, sync_playwright, wait


def save(path, value):
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--endpoint", required=True)
    parser.add_argument("--window", required=True, type=int)
    parser.add_argument("--pid", required=True, type=int)
    parser.add_argument("--title", required=True)
    parser.add_argument("--region", required=True, nargs=4, type=float)
    parser.add_argument("--audio", action="store_true")
    parser.add_argument("--enable-in-share", action="store_true")
    parser.add_argument("--question", action="append", default=[], help="Send through the chat UI when ask-1, ask-2, ... appears")
    args = parser.parse_args()
    assert args.exe.name == "airi-companion-acceptance.exe"
    assert urlparse(args.endpoint).hostname == "127.0.0.1"
    with urlopen(args.endpoint + "/v1/models", timeout=5) as response:
        model = json.load(response)["data"][0]["id"]
    args.out.mkdir(parents=True, exist_ok=True)
    if any(args.out.iterdir()):
        raise FileExistsError(f"Use an empty directory for this run: {args.out}")
    profile = Path(os.environ["APPDATA"]) / fixture.APP_ID
    profile.mkdir(parents=True, exist_ok=True)
    config = profile / "settings.json"
    previous = config.read_bytes() if config.exists() else None
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        debug = listener.getsockname()[1]
    app = None
    try:
        save(
            config,
            dict(
                baseUrl=args.endpoint + "/v1",
                model=model,
                proactiveEnabled=False,
                desktopAwareness=False,
                voiceEnabled=False,
            ),
        )
        app = subprocess.Popen(
            [str(args.exe.resolve())],
            creationflags=FLAGS,
            env=dict(
                os.environ,
                WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={debug}",
            ),
        )
        with sync_playwright() as engine:
            browser = engine.chromium.connect_over_cdp(fixture.wait_for_cdp(debug, app))
            page = browser.contexts[0].pages[0]
            page.on("pageerror", lambda e: print("APP ERROR", str(e)[:180], flush=True))
            page.locator("#input-status").filter(has_text="연결됨").wait_for(
                timeout=40000
            )
            assert (
                page.evaluate("() => window.__TAURI__.app.getIdentifier()")
                == fixture.APP_ID
            )
            new_chat(page)
            session_id = call(page, "active_chat_session")["meta"]["sessionId"]

            def selected():
                return next(
                    (
                        w
                        for w in call(page, "audio_sources")
                        if w["window"] == args.window
                        and w["pid"] == args.pid
                        and w["title"] == args.title
                    ),
                    None,
                )

            source = wait(selected, 10, "specified Chrome video window")
            page.locator("#quick-share").click()
            if not args.enable_in_share:
                page.locator("#initiative-toggle").check()
                wait(
                    lambda: call(page, "get_settings")["proactiveEnabled"],
                    6,
                    "saved proactive setting",
                )
            page.locator("#overlay .close").click()
            page.evaluate(
                "source=>window.__TAURI__.event.emit('companion-control', source)",
                {
                    **source,
                    "action": "start_window_share",
                    "watchMode": "off" if args.enable_in_share else "watch",
                },
            )
            page.locator("#share-badge").filter(has_text="화면 공유 중").wait_for(
                timeout=20000
            )
            page.locator("#quick-share").click()
            if args.enable_in_share:
                assert not page.locator("#initiative-toggle").is_checked()
                page.locator("#initiative-toggle").check()
            wait(
                lambda: (
                    page.locator("#initiative-toggle").is_checked()
                    and call(page, "get_settings")["proactiveEnabled"]
                ),
                6,
                "enabled share switch and saved setting",
            )
            preview = page.locator("#screen-preview")
            try:
                wait(lambda: preview.evaluate("e=>e.naturalWidth>0"), 16, "window preview")
            except AssertionError:
                print("Capture status:", page.locator("#screen-capture-status").inner_text(), flush=True)
                raise
            page.locator('[data-action="video-region"]').click()
            preview.scroll_into_view_if_needed()
            box = preview.evaluate("""e=>{const b=e.getBoundingClientRect(), k=Math.min(b.width/e.naturalWidth,b.height/e.naturalHeight);
              const w=k*e.naturalWidth,h=k*e.naturalHeight;return [b.left+(b.width-w)/2,b.top+(b.height-h)/2,w,h]}""")
            x1, y1, x2, y2 = args.region
            page.mouse.move(box[0] + box[2] * x1, box[1] + box[3] * y1)
            page.mouse.down()
            page.mouse.move(box[0] + box[2] * x2, box[1] + box[3] * y2, steps=5)
            page.mouse.up()
            page.get_by_text("선택 영역 관찰 중", exact=True).wait_for(timeout=5000)
            if args.audio:
                page.locator("#audio-toggle").check()
                page.locator("#audio-status").filter(has_text="선택 앱 소리").wait_for(
                    timeout=12000
                )
            log_dir = Path(page.evaluate("() => window.__TAURI__.path.appLogDir()"))
            armed = int(time.time() * 1000)
            meta = dict(
                sessionId=session_id,
                armedAt=armed,
                source=args.title,
                proactiveEnabled=True,
                mode="autonomous",
                audio=args.audio,
                region=args.region,
                logDirectory=str(log_dir),
            )
            save(args.out / "armed.json", meta)
            print("ARMED", session_id, log_dir, flush=True)
            sent = 0
            if args.question:
                page.locator("#overlay .close").click()
            until = time.monotonic() + 360
            try:
                while time.monotonic() < until and not (args.out / "stop").exists():
                    if not selected():
                        raise RuntimeError(
                            "The selected video is no longer the visible tab in this window."
                        )
                    if (sent < len(args.question) and (args.out / f"ask-{sent+1}").exists()
                        and page.locator("#draft").is_enabled()):
                        send(page, args.question[sent])
                        sent += 1
                    page.wait_for_timeout(500)
            finally:
                # The local test app can close its panel while the conversation remains visible.
                page.evaluate("""() => {
                  const stop = document.querySelector('#overlay [data-action="stop-share"]')
                    || document.querySelector('#share-badge [data-action="stop-share"]');
                  stop?.click()
                }""")
                page.locator("#share-badge").filter(has_text="화면 공유 중").wait_for(
                    state="hidden", timeout=6000
                )
                page.wait_for_timeout(700)
                rows = call(page, "load_conversation_events", sessionId=session_id)
                current = call(page, "active_chat_session")
                ids = {v["shareId"] for v in rows if v["source"] == args.title}
                trace = []
                for name in ("proactive.previous.jsonl", "proactive.jsonl"):
                    path = log_dir / name
                    if path.is_file():
                        trace.extend(
                            entry
                            for line in path.read_text("utf-8").splitlines()
                            if (entry := json.loads(line))["shareId"] in ids
                        )
                messages = [
                    m
                    for m in current["messages"]
                    if m["role"] == "assistant" and m.get("activity")
                ]
                save(
                    args.out / "run.json",
                    dict(
                        **meta,
                        endedAt=int(time.time() * 1000),
                        events=rows,
                        trace=trace,
                        messages=messages,
                        chat=current["messages"] if args.question else [],
                        userTurns=sum(m["role"] == "user" for m in current["messages"]),
                    ),
                )
                print(
                    "observations",
                    sum(e["stage"] == "observation" for e in trace),
                    "terminal",
                    dict(Counter(e["reason"] for e in trace if e["stage"] == "end")),
                    "sent",
                    len(messages),
                    flush=True,
                )
                browser.close()
                tested = {e["eventId"] for e in trace if e["stage"] == "observation" and e.get("cropped")}
                persisted = {e["id"] for e in rows if e.get("visual")}
                assert tested and tested <= persisted, "missing saved visual record"
                observed = [
                    e
                    for e in trace
                    if e["stage"] == "observation" and e["eventId"] in tested
                ]
                assert tested and {e["eventId"] for e in observed} == tested, (
                    "missing observation audit"
                )
                assert all(e["enabled"] for e in observed), (
                    "checkbox on but initiative ineffective"
                )
                ends = Counter(
                    e["eventId"]
                    for e in trace
                    if e["stage"] == "end" and e["eventId"] in tested
                )
                assert ends == Counter(tested), "missing or duplicated terminal result"
                cuts = {e["eventId"] for e in trace if e["stage"] == "change_signal"}
                assert Counter(
                    e["eventId"] for e in trace if e["stage"] == "end" and e["eventId"] in cuts
                ) == Counter(cuts), "missing or duplicated cut outcome"
                assert [m["content"] for m in current["messages"] if m["role"] == "user"] == args.question
                if args.question:
                    receipts = [e for e in trace if e["stage"] == "answer_input"]
                    assert len(receipts) == len(args.question) and all(e["recordKeys"] for e in receipts), "missing response-model record receipts"
                delivered = {
                    e["messageId"]
                    for e in trace
                    if e["stage"] == "end" and e["reason"] == "delivered"
                }
                assert delivered.issubset({m["id"] for m in messages}), (
                    "delivery absent from the conversation"
                )
    finally:
        if app is not None and app.poll() is None:
            app.terminate()
            app.wait(10)
        if previous is None:
            config.unlink(missing_ok=True)
        else:
            config.write_bytes(previous)


if __name__ == "__main__":
    main()
