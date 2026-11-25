"""Windows acceptance check against the packaged app and an existing loopback E4B.

Build with identifier com.local.airi-companion.acceptance and name its executable
airi-companion-acceptance.exe so the fixture has its own profile and preferences.
Pass a short, locally generated speech WAV to cover the shutdown and recall paths.
"""

import argparse
import json
import math
import os
import random
import re
import socket
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import urlparse
from urllib.request import urlopen

from playwright.sync_api import sync_playwright

APP_ID = "com.local.airi-companion.acceptance"
FIXTURE = "AIRI controlled screen and audio fixture"
PLAYER = r"""
import json, queue, sys, threading, tkinter as tk, winsound
inbox = queue.Queue()
root = tk.Tk()
root.title(sys.argv[1])
root.geometry("940x400+25+25" if len(sys.argv) > 4 else "820x360+25+25")
root.attributes("-topmost", True)
label = tk.Label(root, text=sys.argv[2], font=("Segoe UI", int(sys.argv[4]) if len(sys.argv) > 4 else 110, "bold"),
                 background="#fcfbf0", foreground="#102018")
label.pack(fill="both", expand=True)
wav = sys.argv[3]
def receive():
    for line in sys.stdin:
        inbox.put(json.loads(line))
    inbox.put({"stop": True})
def update():
    while not inbox.empty():
        event = inbox.get()
        if event.get("stop"):
            root.destroy()
            return
        if event.get("text") is not None:
            label.configure(text=event["text"], background=event["background"],
                            foreground=event["foreground"])
            root.update_idletasks()
        if event.get("audio"):
            winsound.PlaySound(wav, winsound.SND_FILENAME | winsound.SND_ASYNC)
        print("applied", flush=True)
    root.after(20, update)
root.after(20, update)
threading.Thread(target=receive, daemon=True).start()
root.update_idletasks()
print("ready", flush=True)
root.mainloop()
"""


def wait_for_cdp(port, app):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline and app.poll() is None:
        try:
            with urlopen(f"http://127.0.0.1:{port}/json/version", timeout=1) as reply:
                return json.load(reply)["webSocketDebuggerUrl"].replace("localhost", "127.0.0.1")
        except OSError:
            time.sleep(0.2)
    raise RuntimeError("The isolated WebView2 did not expose its test endpoint")


def update_fixture(player, **data):
    player.stdin.write(json.dumps(data) + "\n")
    player.stdin.flush()
    assert player.stdout.readline().strip() == "applied"


def until(page, condition, *, arg=None, timeout=15_000):
    deadline = time.monotonic() + timeout / 1000
    while time.monotonic() < deadline:
        if page.evaluate(condition, arg):
            return
        time.sleep(0.08)
    mind = page.locator("#mind-strip-text").text_content()
    text = page.locator("body").inner_text()[-1000:]
    raise AssertionError(f"Timed out waiting for {condition} ({arg!r})\n{mind}\n{text}")


def check(page, player, a, b, audio, quick_questions):
    until(page, "document.querySelector('#input-status')?.textContent.includes('연결됨')", timeout=30_000)
    assert page.evaluate("(id) => window.__TAURI__.app.getIdentifier().then(value => value === id)", APP_ID)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    base = Path(os.environ["LOCALAPPDATA"]) / APP_ID / "screen-records"
    existing_drafts = set((base / "drafts").glob("*"))
    before = page.evaluate("() => window.__TAURI__.core.invoke('list_session_records').then(rows => rows.map(row => row.id))")
    page.evaluate("""async ({ pid, title }) => {
      const api = window.__TAURI__
      const list = await api.core.invoke('audio_sources')
      const source = list.find(value => value.pid === pid && value.title === title)
      if (!source) throw Error('Controlled window missing')
      await api.event.emit('companion-control', {
        action: 'start_window_share', window: source.window, pid, title, watchMode: 'off',
      })
    }""", {"pid": player.pid, "title": FIXTURE})
    page.locator("[data-open=share]").first.click()
    page.locator("#save-scene-notes").check()
    until(page, "document.querySelector('#record-status')?.textContent.includes('기록 중')")
    draft = next(path for path in (base / "drafts").iterdir() if path not in existing_drafts)
    assert not page.locator("#initiative-toggle").is_checked()

    if audio:
        page.locator("#audio-toggle").check()
        until(page, "document.querySelector('#audio-status')?.textContent.includes('선택 앱 소리')")
    page.locator("#overlay .close").click()
    until(page, "code => document.querySelector('#mind-strip-text')?.textContent.includes(code)", arg=a, timeout=18_000)
    page.evaluate("""async () => {
      window.verification = { tokens: [], ends: [], observations: [] }
      const clock = () => Math.floor(performance.timeOrigin + performance.now())
      const api = window.__TAURI__.event
      await api.listen('chat-delta', ({ payload }) => {
        if (payload.content) verification.tokens.push({ at: clock(), ...payload })
      })
      await api.listen('chat-finished', ({ payload }) => verification.ends.push({ at: clock(), ...payload }))
      const element = document.querySelector('#mind-strip-text')
      new MutationObserver(() => {
        verification.observations.push({ at: clock(), text: element.textContent })
      }).observe(element, { subtree: true, childList: true, characterData: true })
    }""")
    page.locator("#draft").fill(
        "현재 화면 중앙에 표시된 다섯 자리 숫자만 첫 줄에 써 주세요. "
        "그다음 화면에서 숫자를 쉽게 읽게 만드는 디자인 원리 열두 가지를 "
        "각각 두 문장씩 길게 설명해 주세요. 둘째 줄부터는 화면 숫자를 다시 쓰지 마세요."
    )
    page.locator("#draft").press("Enter")
    until(page, "verification.tokens.length > 0", timeout=24_000)
    update_fixture(player, text=b, background="#102737", foreground="#fbf9e6")
    displayed = int(time.time() * 1000)
    until(page, "code => verification.observations.some(item => item.text.includes(code))", arg=b, timeout=18_000)
    until(page, "verification.ends.length > 0 && !document.querySelector('#draft').disabled", timeout=45_000)
    trace = page.evaluate("verification")
    first = trace["tokens"][0]["at"]
    finish = trace["ends"][0]["at"]
    interpreted = next(item["at"] for item in trace["observations"] if b in item["text"])
    reply = "".join(token["content"] for token in trace["tokens"])
    assert first <= displayed <= interpreted < finish, (first, displayed, interpreted, finish)
    assert a in reply.splitlines()[0] and b not in reply, reply[:350]

    update_fixture(player, text="‒", background="#fcfbf0", foreground="#102018")
    page.locator("[data-open=share]").first.click()
    page.wait_for_timeout(850)
    page.locator("#overlay .close").click()
    page.locator("#draft").fill("첫 답변을 쓰는 도중에 새로 나타났다가 사라진 다섯 자리 숫자만 알려주세요.")
    page.locator("#draft").press("Enter")
    until(page, "verification.ends.length > 1 && !document.querySelector('#draft').disabled", timeout=22_000)
    recalled = page.locator("#messages .bubble").last.inner_text()
    codes = set(re.findall(r"(?<!\d)\d{5}(?!\d)", recalled))
    assert codes == {b} and "?" not in recalled and "？" not in recalled, recalled
    latencies = []
    correct = 0
    for _ in range(quick_questions):
        code = str(random.SystemRandom().randrange(10000, 99999))
        page.locator("[data-open=share]").first.click()
        previous_preview = page.locator("#screen-preview").get_attribute("src")
        update_fixture(player, text=code, background="#18242d", foreground="#fcfbf0")
        until(page, "src => document.querySelector('#screen-preview')?.getAttribute('src') !== src", arg=previous_preview)
        page.locator("#overlay .close").click()
        counts = page.evaluate("({tokens: verification.tokens.length, ends: verification.ends.length})")
        page.locator("#draft").fill("지금 화면 중앙의 다섯 자리 숫자만 알려줘.")
        sent = page.evaluate("Math.floor(performance.timeOrigin + performance.now())")
        page.locator("#draft").press("Enter")
        until(page, "n => verification.ends.length > n && !document.querySelector('#draft').disabled", arg=counts["ends"], timeout=20_000)
        first_token = page.evaluate("n => verification.tokens[n].at", counts["tokens"])
        latencies.append(first_token - sent)
        correct += code in page.locator("#messages .bubble").last.inner_text()
    if audio:
        update_fixture(player, audio=True)
        # Stop close to the end of the supplied clip, before the live utterance timer needs to fire.
        import wave
        with wave.open(str(audio), "rb") as wav:
            length = wav.getnframes() * 1000 / wav.getframerate()
        page.wait_for_timeout(length + 80)
    # Make publication fail once, with an obstacle created inside the isolated profile.
    blocked = base / "saved" / draft.name
    blocked.parent.mkdir(parents=True, exist_ok=True)
    blocked.write_text("fixture", encoding="utf-8")
    try:
        page.locator("#share-badge [data-action=stop-share]").click()
        until(page, "document.querySelector('#record-status')?.textContent.includes('정리 대기')", timeout=100_000)
        assert draft.is_dir() and (draft / "snapshot.json").is_file()
        assert not list(draft.rglob("*.jpg"))
        if audio:
            assert (draft / "audio.pcm").stat().st_size > 0
    finally:
        blocked.unlink()
    page.locator("[data-action=records]").first.click()
    page.locator(f'[data-action="record-retry"][data-id="{draft.name}"]').click()
    until(page, """async before => {
        const records = await window.__TAURI__.core.invoke('list_session_records')
        return records.some(record => !before.includes(record.id) && record.status === 'saved')
    }""", arg=before, timeout=120_000)
    records = page.evaluate("() => window.__TAURI__.core.invoke('list_session_records')")
    record = next(row for row in records if row["id"] not in before and row["status"] == "saved")
    report = base / "saved" / record["id"]
    saved = json.loads((report / "record.json").read_text(encoding="utf-8"))
    markdown = (report / "기록.md").read_text(encoding="utf-8")
    assert b in markdown
    assert not (base / "drafts" / record["id"]).exists()
    assert not saved["frames"] and not list(report.rglob("*.jpg"))
    if audio:
        assert saved["transcript"], saved["snapshot"]
    scene = next(entry for entry in saved["snapshot"]["scenes"]
                 if any(b in view["text"] for view in entry["observations"]))
    views = scene["observations"]
    event = next(item for item in views if b in item["text"])
    assert event["committedAt"] < finish and event["frameId"]
    page.locator(f'[data-action="record-correct"][data-id="{draft.name}"]').click()
    page.locator('#record-correction select').select_option(scene["id"])
    page.locator('#record-correction textarea').fill(f"사용자 검증에서 새로 나타난 숫자는 {b}였습니다.")
    page.locator('#record-correction button[type=submit]').click()
    recall = page.locator(f'[data-action="record-recall"][data-id="{draft.name}"]')
    recall.click()
    done = page.evaluate("verification.ends.length")
    page.locator("#draft").fill("연결한 저장 기록의 사용자 정정에서 확인한 다섯 자리 숫자만 답해 줘.")
    page.locator("#draft").press("Enter")
    until(page, "number => verification.ends.length > number && !document.querySelector('#draft').disabled", arg=done, timeout=22_000)
    archived_recall = page.locator("#messages .bubble").last.inner_text()
    assert b in archived_recall and "사용자 정정" in (report / "기록.md").read_text(encoding="utf-8"), archived_recall
    # Delete a separate, disposable record in the isolated profile.
    probe = base / "saved" / ("delete-" + draft.name)
    probe.mkdir()
    saved["meta"]["id"] = probe.name
    saved["meta"]["source"] = "Delete fixture"
    (probe / "meta.json").write_text(json.dumps(saved["meta"]), encoding="utf-8")
    (probe / "record.json").write_text(json.dumps(saved), encoding="utf-8")
    (probe / "기록.md").write_text("Delete fixture", encoding="utf-8")
    page.locator("#tools-button").click()
    page.locator('[data-open="history"]').click()
    page.once("dialog", lambda dialog: dialog.accept())
    page.locator(f'[data-action="record-delete"][data-id="{probe.name}"]').click()
    until(page, """async id => {
        const records = await window.__TAURI__.core.invoke('list_session_records')
        return records.every(record => record.id !== id)
    }""", arg=probe.name)
    assert not probe.exists()
    evidence = {"firstAnswer": a, "newObservation": b, "recall": recalled[:100],
                "firstTokenToNewObservationMs": interpreted - first,
                "newObservationBeforeLastTokenMs": finish - interpreted,
                "representativeImages": len(saved["frames"]),
                "offlineTranscriptLines": len(saved["transcript"]), "recordRetry": True,
                "recordCorrectionAndRecall": archived_recall[:100], "record": str(report),
                "recordDeletion": True,
                "pageErrors": errors}
    assert not errors, errors
    if latencies:
        evidence["shortScreenQuestionMs"] = latencies
        evidence["shortScreenQuestionP95Ms"] = sorted(latencies)[math.ceil(0.95 * len(latencies)) - 1]
        evidence["shortScreenQuestionsCorrect"] = correct
    return evidence


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--endpoint", default="http://127.0.0.1:19394")
    parser.add_argument("--wav", type=Path)
    parser.add_argument("--quick-questions", type=int, default=0)
    args = parser.parse_args()
    if args.exe.name != "airi-companion-acceptance.exe":
        parser.error("Use the separately named acceptance executable")
    if urlparse(args.endpoint).hostname != "127.0.0.1":
        parser.error("Use a local test server")
    with urlopen(args.endpoint + "/v1/models", timeout=5) as reply:
        model = json.load(reply)["data"][0]["id"]
    profile = Path(os.environ["APPDATA"]) / APP_ID
    profile.mkdir(parents=True, exist_ok=True)
    (profile / "settings.json").write_text(
        json.dumps({"baseUrl": args.endpoint + "/v1", "model": model,
                    "proactiveEnabled": False, "voiceEnabled": False, "desktopAwareness": False}),
        encoding="utf-8",
    )
    (profile / "chat-history.json").write_text("[]", encoding="utf-8")
    # Distinct five-digit readings generated by the controlled window.
    a, b = map(str, random.SystemRandom().sample(range(20_000, 90_000), 2))
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    flags = subprocess.CREATE_NO_WINDOW
    player = subprocess.Popen([sys.executable, "-u", "-c", PLAYER, FIXTURE, a, str(args.wav or "")],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, creationflags=flags)
    app = None
    try:
        assert player.stdout.readline().strip() == "ready"
        env = dict(os.environ, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}")
        app = subprocess.Popen([str(args.exe.resolve())], env=env, creationflags=flags)
        endpoint = wait_for_cdp(port, app)
        with sync_playwright() as playwright:
            browser = playwright.chromium.connect_over_cdp(endpoint)
            page = browser.contexts[0].pages[0]
            print(json.dumps(check(page, player, a, b, args.wav, args.quick_questions), ensure_ascii=False, indent=2), flush=True)
            browser.close()
    finally:
        for owned in [app, player]:
            if owned is not None and owned.poll() is None:
                owned.terminate()
                owned.wait(timeout=10)


if __name__ == "__main__":
    main()
