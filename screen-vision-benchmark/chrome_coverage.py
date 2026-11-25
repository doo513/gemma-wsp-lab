"""Replay a fixed video in an isolated Chrome window while Companion streams a real answer."""

import argparse
import functools
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse
from urllib.request import urlopen

from coverage_metrics import capture_counts, contains_code, score

HERE = Path(__file__).resolve().parent
TITLE = "Companion observation benchmark"
FRESHNESS_QUESTION = "지금 공유 중인 화면에 표시된 내용을 한 문장으로 말해 줘."
PAGE = """<!doctype html><meta charset="utf-8"><title>Companion observation benchmark</title>
<style>*{margin:0}body{background:#10151b}video{display:block;width:100vw;height:100vh;object-fit:contain}</style>
<video id="player" muted preload="auto" src="/clip.webm"></video><script>
const v=document.querySelector('video'), samples=[];
let ended=0;
function frame(now, meta){
  samples.push({mediaMs:Math.round(meta.mediaTime*1000),at:Math.round(performance.timeOrigin+meta.expectedDisplayTime),
    visible:document.visibilityState==='visible'});
  if (!v.ended) v.requestVideoFrameCallback(frame);
}
async function startReplay(){v.requestVideoFrameCallback(frame);await v.play()}
v.addEventListener('ended',()=>{ended=Math.round(performance.timeOrigin+performance.now())});
</script>"""


def digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def save(path, value):
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


def validate_scenario(spec):
    if min(spec["width"], spec["height"], spec["fps"], spec["durationMs"]) <= 0:
        raise ValueError("Expected positive video dimensions and timing")
    ids, codes, end = set(), set(), 0
    for cue in spec["cues"]:
        code = cue["code"].strip().casefold()
        if not cue["id"] or cue["id"] in ids or not code or code in codes:
            raise ValueError("Give each cue a distinct ID and visual code")
        if not end <= cue["startMs"] < cue["endMs"] <= spec["durationMs"]:
            raise ValueError(
                "Put nonoverlapping cues in presentation order within the clip"
            )
        if contains_code(spec["question"], code):
            raise ValueError("The answer prompt must not disclose a ground-truth code")
        ids.add(cue["id"])
        codes.add(code)
        end = cue["endMs"]
    if not ids:
        raise ValueError("The replay needs annotated cues")


def prepare(spec, dest):
    from PIL import Image, ImageDraw, ImageFont

    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists():
        raise FileExistsError(dest)
    width, height, fps = spec["width"], spec["height"], spec["fps"]

    def slide(code, color):
        picture = Image.new("RGB", (width, height), color)
        painter = ImageDraw.Draw(picture)
        painter.text(
            (width // 2, height // 2),
            code,
            anchor="mm",
            font=ImageFont.load_default(size=80),
            fill="white",
        )
        return picture.tobytes()

    plates = {cue["id"]: slide(cue["code"], cue["color"]) for cue in spec["cues"]}
    idle = slide("STANDBY", "#222936")
    cmd = [
        "ffmpeg",
        "-v",
        "error",
        "-n",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "pipe:0",
        "-an",
        "-c:v",
        "libvpx",
        "-threads",
        "1",
        "-pix_fmt",
        "yuv420p",
        "-crf",
        "8",
        "-b:v",
        "1000k",
        "-flags:v",
        "+bitexact",
        "-fflags",
        "+bitexact",
        "-map_metadata",
        "-1",
        str(dest),
    ]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE) as proc:
        for index in range(round(spec["durationMs"] * fps / 1000)):
            at = index * 1000 / fps
            cue = next(
                (c for c in spec["cues"] if c["startMs"] <= at < c["endMs"]), None
            )
            proc.stdin.write(plates[cue["id"]] if cue else idle)
        proc.stdin.close()
        if proc.wait():
            raise RuntimeError("Video encoding failed")
    print(digest(dest), dest)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def isolated_settings(path):
    import msvcrt

    path.parent.mkdir(parents=True, exist_ok=True)
    with path.with_name("coverage-benchmark.lock").open("a+b") as lock:
        if lock.tell() == 0:
            lock.write(b"0")
            lock.flush()
        lock.seek(0)
        try:
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError as error:
            raise RuntimeError(
                "Another coverage replay is using the acceptance profile"
            ) from error
        original = path.read_bytes() if path.exists() else None
        try:
            yield
        finally:
            if original is None:
                path.unlink(missing_ok=True)
            else:
                path.write_bytes(original)


def stop_owned(child):
    if child is None or child.poll() is not None:
        return
    child.terminate()
    try:
        child.wait(timeout=12)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait(timeout=6)


def run(args, spec):
    sys.path.insert(0, str(HERE.parent / "airi-companion/tests"))
    from live_personal import (
        FLAGS,
        call,
        fixture,
        new_chat,
        send,
        sync_playwright,
        wait,
    )

    parsed = urlparse(args.endpoint)
    if parsed.scheme != "http" or parsed.hostname not in {
        "127.0.0.1",
        "localhost",
        "::1",
    }:
        raise ValueError("Use a loopback HTTP model endpoint")
    if args.exe.name != "airi-companion-acceptance.exe":
        raise ValueError("Build the isolated Windows acceptance executable first")
    base = args.endpoint.rstrip("/")
    with urlopen(base + "/v1/models", timeout=6) as response:
        ids = [m["id"] for m in json.load(response)["data"]]
    model = args.model or (ids[0] if len(ids) == 1 else None)
    if model not in ids:
        raise ValueError(f"Select one available --model from {ids}")
    try:
        with urlopen(base + "/props", timeout=3) as response:
            props = json.load(response)
    except OSError:
        props = {}
    args.out.mkdir(parents=True, exist_ok=True)
    if any(args.out.iterdir()):
        raise ValueError("Choose an empty run directory")
    settings = Path(os.environ["APPDATA"]) / fixture.APP_ID / "settings.json"
    with (
        isolated_settings(settings),
        tempfile.TemporaryDirectory(
            prefix="companion-coverage-", ignore_cleanup_errors=True
        ) as scratch,
    ):
        root = Path(scratch)
        site = root / "site"
        site.mkdir()
        shutil.copyfile(args.video, site / "clip.webm")
        (site / "index.html").write_text(PAGE, encoding="utf-8")
        handler = functools.partial(SimpleHTTPRequestHandler, directory=site)
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            chrome = app = None
            try:
                save(
                    settings,
                    {
                        "baseUrl": base + "/v1",
                        "model": model,
                        "proactiveEnabled": False,
                        "voiceEnabled": False,
                        "desktopAwareness": False,
                    },
                )
                cp = free_port()
                chrome = subprocess.Popen(
                    [
                        str(args.chrome),
                        "--user-data-dir=" + str(root / "profile"),
                        "--no-first-run",
                        "--no-default-browser-check",
                        "--disable-background-networking",
                        "--disable-background-timer-throttling",
                        "--disable-backgrounding-occluded-windows",
                        "--disable-renderer-backgrounding",
                        "--force-device-scale-factor=1",
                        "--autoplay-policy=no-user-gesture-required",
                        "--window-size=900,600",
                        f"--remote-debugging-port={cp}",
                        f"--app=http://127.0.0.1:{server.server_port}/",
                    ]
                )
                wp = free_port()
                app = subprocess.Popen(
                    [str(args.exe.resolve())],
                    creationflags=FLAGS,
                    env=dict(
                        os.environ,
                        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={wp}",
                    ),
                )
                with sync_playwright() as pw:
                    cb = pw.chromium.connect_over_cdp(fixture.wait_for_cdp(cp, chrome))
                    movie = wait(
                        lambda: next(
                            (
                                p
                                for p in cb.contexts[0].pages
                                if p.url.startswith(
                                    f"http://127.0.0.1:{server.server_port}/"
                                )
                            ),
                            None,
                        ),
                        10,
                        "fixture tab",
                    )
                    movie.wait_for_function(
                        "document.querySelector('video')?.readyState>=2"
                    )
                    geometry = movie.evaluate(
                        "({width:innerWidth,height:innerHeight,dpr:devicePixelRatio,mediaWidth:v.videoWidth,mediaHeight:v.videoHeight,durationMs:Math.round(v.duration*1000)})"
                    )
                    if (
                        geometry["mediaWidth"] != spec["width"]
                        or geometry["mediaHeight"] != spec["height"]
                        or abs(geometry["durationMs"] - spec["durationMs"])
                        > 1000 / spec["fps"]
                    ):
                        raise ValueError(
                            "The replay media does not match the annotation dimensions/duration"
                        )
                    ab = pw.chromium.connect_over_cdp(fixture.wait_for_cdp(wp, app))
                    page = ab.contexts[0].pages[0]
                    page.locator("#input-status").filter(has_text="연결됨").wait_for(
                        timeout=40000
                    )
                    assert (
                        page.evaluate("window.__TAURI__.app.getIdentifier()")
                        == fixture.APP_ID
                    )
                    new_chat(page)
                    session_id = call(page, "active_chat_session")["meta"]["sessionId"]
                    source = wait(
                        lambda: next(
                            (
                                w
                                for w in call(page, "audio_sources")
                                if w["pid"] == chrome.pid
                                and w["title"].startswith(TITLE)
                            ),
                            None,
                        ),
                        12,
                        "the owned Chrome window",
                    )
                    page.evaluate(
                        "s=>window.__TAURI__.event.emit('companion-control',s)",
                        {**source, "action": "start_window_share", "watchMode": "off"},
                    )
                    page.locator("#share-badge").filter(
                        has_text="화면 공유 중"
                    ).wait_for(timeout=16000)
                    page.evaluate("""async()=>{const clock=()=>Math.floor(performance.timeOrigin+performance.now());
                      window.trial={};
                      document.querySelector('#draft').addEventListener('keydown',e=>{
                        if(e.key==='Enter' && !e.shiftKey) window.trial={submittedAt:clock()}
                      },{capture:true});
                      const events=window.__TAURI__.event;
                      await events.listen('chat-delta',({payload:p})=>{
                        if(trial.submittedAt&&!trial.firstTextAt&&p.content){trial.id=p.requestId;trial.firstTextAt=clock()}
                      });
                      await events.listen('chat-finished',({payload:p})=>{
                        if(p.requestId===trial.id){trial.finishedAt=clock();trial.error=p.error}
                      })
                    }""")
                    page.wait_for_timeout(args.preroll)
                    send(page, spec["question"])
                    wait(
                        lambda: page.evaluate("window.trial.firstTextAt"),
                        90,
                        "first streamed text",
                    )
                    movie.evaluate("startReplay()")
                    movie.wait_for_function(
                        "ended>0", timeout=spec["durationMs"] + 20000
                    )
                    wait(
                        lambda: page.evaluate("window.trial.finishedAt"),
                        120,
                        "completed streamed response",
                    )
                    answer = page.evaluate("window.trial")
                    if answer.get("error"):
                        raise RuntimeError(answer["error"])
                    frames = movie.evaluate("samples")
                    ended = movie.evaluate("ended")
                    cutoff = answer["finishedAt"] + args.grace
                    page.wait_for_timeout(max(0, cutoff - int(time.time() * 1000)))
                    wait(
                        lambda: page.locator("#draft").is_enabled(),
                        10,
                        "chat ready after playback",
                    )
                    send(page, FRESHNESS_QUESTION)
                    wait(
                        lambda: page.evaluate("window.trial.finishedAt"),
                        90,
                        "post-playback screen answer",
                    )
                    followup = page.evaluate("window.trial")
                    if followup.get("error"):
                        raise RuntimeError(followup["error"])
                    # Exercise missing capture separately, after the scoring window.
                    cdp = movie.context.new_cdp_session(movie)
                    window = cdp.send("Browser.getWindowForTarget")["windowId"]
                    gap_start = int(time.time() * 1000)
                    cdp.send(
                        "Browser.setWindowBounds",
                        {"windowId": window, "bounds": {"windowState": "minimized"}},
                    )
                    try:
                        page.wait_for_timeout(1600)
                    finally:
                        cdp.send(
                            "Browser.setWindowBounds",
                            {"windowId": window, "bounds": {"windowState": "normal"}},
                        )
                    gap_end = int(time.time() * 1000)
                    movie.bring_to_front()
                    wait(
                        lambda: any(
                            (b.get("lastCaptureAt") or 0) > gap_end
                            for b in call(
                                page,
                                "load_observation_coverage",
                                sessionId=session_id,
                                recentOnly=True,
                            )
                        ),
                        15,
                        "capture resumed on the restored Chrome window",
                    )
                    page.locator('#share-badge [data-action="stop-share"]').click()
                    page.locator("#share-badge").filter(
                        has_text="화면 공유 중"
                    ).wait_for(state="hidden")
                    coverage = wait(
                        lambda: closed_blocks(
                            call(
                                page, "load_observation_coverage", sessionId=session_id
                            ),
                            source["title"],
                            frames[0]["at"],
                            ended,
                        ),
                        10,
                        "closed persistent coverage",
                    )
                    scope = next(b for b in coverage if b["closed"])
                    log_dir = Path(page.evaluate("window.__TAURI__.path.appLogDir()"))
                    receipts = wait(
                        lambda: answer_receipts(
                            log_dir, scope["shareId"], [answer["id"], followup["id"]]
                        ),
                        8,
                        "receipts for both real chat requests",
                    )
                    for turn in (answer, followup):
                        receipt = receipts[turn["id"]]
                        turn["keyDownAt"] = turn["submittedAt"]
                        turn["submittedAt"] = receipt["capturedAt"]
                        turn["firstTextAt"] = receipt.get(
                            "firstTextAt", turn["firstTextAt"]
                        )
                        turn["captureAtQuestion"] = receipt.get("questionCaptureAt")
                        turn["observationAtQuestion"] = receipt.get(
                            "questionObservationAt"
                        )
                        turn["inputRecordKeys"] = receipt["recordKeys"]
                    events = call(
                        page, "load_conversation_events", sessionId=session_id
                    )
                    protocol = {
                        "version": 2,
                        "followup": FRESHNESS_QUESTION,
                        "videoSha256": digest(args.video),
                        "scenarioSha256": digest(args.scenario),
                        "question": spec["question"],
                        "prerollMs": args.preroll,
                        "graceMs": args.grace,
                        "source": "Chrome app window",
                        "geometry": geometry,
                        "audio": False,
                        "proactive": False,
                    }
                    raw = {
                        "protocol": protocol,
                        "scenario": spec,
                        "model": args.label or model,
                        "runtime": {
                            "servedModel": model,
                            "slots": props.get("total_slots"),
                            "context": props.get("default_generation_settings", {}).get(
                                "n_ctx"
                            ),
                            "appSha256": digest(args.exe),
                        },
                        "shareId": scope["shareId"],
                        "scopeId": scope["scopeId"],
                        "answer": answer,
                        "followup": followup,
                        "events": events,
                        "presentation": frames,
                        "playbackEndedAt": ended,
                        "recoveryCutoff": cutoff,
                        "coverage": coverage,
                        "postTrialCaptureInterruption": [gap_start, gap_end],
                    }
                    save(args.out / "run.json", raw)
                    result = score(raw)
                    page.reload(wait_until="domcontentloaded")
                    page.locator("#input-status").filter(has_text="연결됨").wait_for(
                        timeout=20000
                    )
                    page.locator("#quick-share").click()
                    page.get_by_text("관찰 범위와 공백", exact=True).click()
                    page.locator("#screen-coverage").filter(
                        has_text="수신 후 미해석"
                    ).wait_for(timeout=6000)
                    assert (
                        page.locator("#screen-coverage-gaps")
                        .inner_text()
                        .startswith("마지막 수신")
                    )
                    by_minute = {b["minute"]: b["slots"] for b in coverage}
                    gap = capture_counts(
                        by_minute, (gap_start // 250 + 1) * 250, gap_end - 250
                    )
                    assert gap["unavailable"] > 0, (
                        "missing capture failure during minimization"
                    )
                    save(args.out / "score.json", result)
                    print(
                        json.dumps(
                            {
                                k: result[k]
                                for k in [
                                    "model",
                                    "eligible",
                                    "timely",
                                    "recovered",
                                    "questionObservationAgeMs",
                                    "freshnessDuringPlayback",
                                ]
                            },
                            ensure_ascii=False,
                        )
                    )
            finally:
                try:
                    stop_owned(app)
                finally:
                    try:
                        stop_owned(chrome)
                    finally:
                        server.shutdown()


def closed_blocks(rows, title, start, end):
    ids = {
        r["scopeId"]
        for r in rows
        if r["closed"]
        and r["source"] == title
        and r["start"] <= start
        and r["through"] >= end
    }
    if len(ids) > 1:
        raise ValueError("Source changed during the replay")
    return [r for r in rows if r["scopeId"] in ids] if ids else None


def answer_receipts(directory, share_id, request_ids):
    result = {}
    for name in ("proactive.previous.jsonl", "proactive.jsonl"):
        file = directory / name
        if not file.is_file():
            continue
        for line in file.read_text(encoding="utf-8").splitlines():
            try:
                row = json.loads(line)
            except json.JSONDecodeError:
                continue  # The last append may still be in progress.
            if (
                row.get("shareId") == share_id
                and row.get("eventId") in request_ids
                and row.get("stage") == "answer_input"
            ):
                result[row["eventId"]] = row
    return result if len(result) == len(request_ids) else None


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    prepare_cmd = commands.add_parser("prepare")
    run_cmd = commands.add_parser("run")
    for command in (prepare_cmd, run_cmd):
        command.add_argument(
            "--scenario", type=Path, default=HERE / "coverage-scenario.json"
        )
        command.add_argument("--video", type=Path, required=True)
    run_cmd.add_argument(
        "--endpoint",
        required=True,
        help="Local server base, e.g. http://127.0.0.1:9931",
    )
    run_cmd.add_argument("--model", help="A model ID returned by /v1/models")
    run_cmd.add_argument(
        "--label", help="Comparison label when model IDs are shared aliases"
    )
    run_cmd.add_argument("--exe", required=True, type=Path)
    run_cmd.add_argument(
        "--chrome",
        type=Path,
        default=Path("C:/Program Files/Google/Chrome/Application/chrome.exe"),
    )
    run_cmd.add_argument("--out", required=True, type=Path)
    run_cmd.add_argument("--preroll", type=int, default=5000)
    run_cmd.add_argument("--grace", type=int, default=15000)
    args = parser.parse_args()
    spec = json.loads(args.scenario.read_text(encoding="utf-8-sig"))
    validate_scenario(spec)
    if args.command == "prepare":
        prepare(spec, args.video)
    else:
        if args.preroll < 0 or args.grace < 0:
            parser.error("Timing budgets must be nonnegative")
        run(args, spec)
