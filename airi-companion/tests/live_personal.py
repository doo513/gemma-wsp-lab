"""Exercise the private Windows acceptance app with a real loopback E4B and owned test window."""

import argparse
import base64
import io
import importlib.util
import json
import os
import shutil
import socket
import subprocess
import sys
import time
import uuid
from pathlib import Path
from urllib.parse import urlparse
from urllib.request import urlopen

from playwright.sync_api import sync_playwright
from PIL import Image

spec = importlib.util.spec_from_file_location(
    "companion_fixture", Path(__file__).with_name("live-companion.py")
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
TITLE = "AIRI controlled coding workspace - build.rs"
FLAGS = subprocess.CREATE_NO_WINDOW


def call(page, name, **args):
    return page.evaluate(
        "([name,args])=>window.__TAURI__.core.invoke(name,args)", [name, args]
    )


def wait(fn, seconds, name):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = fn()
        if value:
            return value
        time.sleep(0.15)
    raise AssertionError(name)


def board(target, state, phase, other="COMPLETE"):
    return f"CODE EDITOR    |    build.rs\nBuild stage: {phase}\n{target}     {state}\nORBIT.zip     {other}"


def send(page, text):
    page.locator("#draft").fill(text)
    page.locator("#draft").press("Enter")


def settled(page):
    return page.locator("#draft").is_enabled()


def new_chat(page):
    page.locator("#sessions-button").click()
    page.locator('[data-action="new-chat-session"]').click()
    wait(lambda: not page.locator("#chat-session-list").count(), 8, "new session")


def share(page, player):
    windows = call(page, "audio_sources")
    source = next(w for w in windows if w["pid"] == player.pid and w["title"] == TITLE)
    page.evaluate(
        "p=>window.__TAURI__.event.emit('companion-control',p)",
        dict(
            action="start_window_share",
            window=source["window"],
            pid=source["pid"],
            title=TITLE,
            watchMode="watch",
        ),
    )
    page.locator("#quick-share").click()
    page.locator("#save-scene-notes").check(timeout=25000)
    wait(
        lambda: "기록 중" in page.locator("#record-status").inner_text(),
        20,
        "archive start",
    )
    page.locator("#overlay .close").click()


def run_round(page, player, target, phase, outputs=None):
    page.evaluate("""() => {
      window.watchTrace=[]
      const core=window.__TAURI_INTERNALS__
      if (!core || window.tracingWatch || !Object.getOwnPropertyDescriptor(core,'invoke')?.writable) return
      const original=core.invoke.bind(core)
      core.invoke=async (cmd,args,options)=>{
        const result=await original(cmd,args,options)
        if(cmd==='interpret_user_turn') watchTrace.push([cmd,Date.now(),result?.ops?.map(o=>[o.kind,o.activity,o.scope]),result?.recall])
        if(cmd==='perceive_scene') watchTrace.push([cmd,Date.now(),result?.fact,result?.matches,result?.activity])
        if(cmd==='verify_watch_event') watchTrace.push([cmd,Date.now(),result?.verdict,result?.observedTarget,args.proof?.at])
        if(cmd==='deliver_session_notice') watchTrace.push([cmd,Date.now(),result?.message?.id])
        return result
      }
      window.tracingWatch=true
    }""")
    fixture.update_fixture(
        player,
        text=board(target, "IN PROGRESS", phase),
        foreground="#fdfbf4",
        background="#283546",
    )
    new_chat(page)
    session = call(page, "active_chat_session")["meta"]["sessionId"]
    memory = lambda: call(page, "session_personal_memory", sessionId=session)
    send(
        page,
        f"코딩 중에는 먼저 말하지 마. {target} 다운로드가 완료되면 이 채팅에 한 번 알려줘.",
    )
    wait(
        lambda: (
            settled(page) and len(call(page, "active_chat_session")["messages"]) >= 2
        ),
        65,
        "directive turn completed",
    )
    initial = memory()
    print(
        "registered",
        target,
        [(r["kind"], r["activity"], r["scope"]) for r in initial["rules"]],
        [(w["status"], w.get("targetName")) for w in initial["watches"]],
        flush=True,
    )
    assert any(
        r["kind"] == "mute" and r["activity"] == "coding" for r in initial["rules"]
    )
    assert (
        len(initial["watches"]) == 1
        and target.lower() in initial["watches"][0]["subject"].lower()
    )
    if "expectedOutcome" in initial["watches"][0]:
        assert initial["watches"][0]["expectedOutcome"] == "success", initial
    share(page, player)
    for label, color in [
        ("IN PROGRESS", "#20445a"),
        ("FAILED", "#71363a"),
        ("RETRYING 40%", "#38513d"),
    ]:
        fixture.update_fixture(
            player,
            text=board(target, label, phase),
            foreground="#ffffff",
            background=color,
        )
        page.wait_for_timeout(5000)
        assert memory()["watches"][0]["status"] == "waiting", (label, memory())
    page.evaluate("""async () => {
      for (const stop of window.traceListeners || []) stop()
      window.noticeObserver?.disconnect()
      window.trace = {tokens:[], ends:[], messages:[], submittedAt:0}
      window.noticeObserver = new MutationObserver(records => {
        for (const record of records) for (const node of record.addedNodes) {
          const bubble = node.querySelector?.('.bubble')
          if (bubble?.textContent) trace.messages.push({text:bubble.textContent, at:Date.now()})
        }
      })
      noticeObserver.observe(document.querySelector('#messages'), {childList:true})
      const form = document.querySelector('#chat-form')
      const markSend = () => { trace.submittedAt = Date.now() }
      form.querySelector('#draft').addEventListener('keydown', event => {
        if (event.key === 'Enter' && !event.shiftKey) markSend()
      }, {capture:true, once:true})
      const event=window.__TAURI__.event
      window.traceListeners = await Promise.all([
        event.listen('chat-delta',({payload})=>{if(payload.content) trace.tokens.push({...payload,at:Date.now()})}),
        event.listen('chat-finished',({payload})=>trace.ends.push({...payload,at:Date.now()}))])
    }""")
    started = int(time.time() * 1000)
    send(
        page,
        "현재 화면의 Build stage에 적힌 영어 단어 한 개를 답변 맨 첫 줄에 써줘. 그런 다음 소프트웨어 빌드 결과를 읽을 때 확인할 점 18가지를 번호순으로 각각 두 문장씩 자세히 설명해줘.",
    )
    wait(lambda: page.evaluate("trace.tokens.length"), 50, "stream first token")
    first = page.evaluate("trace.tokens[0].at")
    displayed = int(time.time() * 1000)
    fixture.update_fixture(
        player,
        text=board(target, "COMPLETE", "BLUE"),
        foreground="#121f2d",
        background="#eefaff",
    )
    wait(lambda: page.evaluate("trace.ends.length"), 65, "stream end")
    last = page.evaluate("trace.ends[0].at")
    try:
        delivered = wait(
            lambda: next(
                (w for w in memory()["watches"] if w["status"] == "delivered"), None
            ),
            50,
            "delivery",
        )
    except AssertionError:
        print(
            "state",
            json.dumps(memory(), ensure_ascii=False),
            page.locator("#mind-strip-text").inner_text(),
            page.evaluate("watchTrace.slice(-16)"),
            flush=True,
        )
        page.locator("#sessions-button").click()
        page.locator('[data-action="personal-memory"]').click()
        print("last check", page.locator("#personal-list").inner_text(), flush=True)
        raise
    proof = delivered["proof"]
    rec = call(page, "active_chat_session")
    reply = page.evaluate("trace.tokens.map(t=>t.content).join('')")
    print(
        "round",
        target,
        "screen",
        reply[:90],
        "times",
        first,
        displayed,
        proof["at"],
        proof["committedAt"],
        last,
        flush=True,
    )
    stored_reply = next(
        m
        for m in reversed(rec["messages"])
        if m["role"] == "assistant" and not str(m.get("id", "")).startswith("notice:")
    )
    assert (
        reply == stored_reply["content"]
        and reply.splitlines()[0].strip(" *").upper() == phase
    ), reply[:140]
    assert first <= displayed <= proof["observedAt"] <= proof["committedAt"] < last, (
        first,
        displayed,
        proof,
        last,
    )
    assert (
        delivered["deliveredAt"] >= last
        and target.lower() in delivered["message"].lower()
    ), delivered
    assert sum(str(m.get("id", "")).startswith("notice:") for m in rec["messages"]) == 1
    assert not any(m.get("activity") for m in rec["messages"]), rec["messages"]
    page.get_by_text(delivered["message"], exact=True).wait_for()
    shown = page.evaluate(
        "text => trace.messages.find(item => item.text === text)?.at",
        delivered["message"],
    )
    assert shown is not None and shown >= last
    if outputs:
        page.screenshot(path=outputs / (target + "-chat.png"))
    page.locator("#quick-share").click()
    stop = page.locator('#overlay [data-action="stop-share"]')
    stop.click()
    if page.locator("#overlay .close").count():
        page.locator("#overlay .close").click()
    wait(
        lambda: any(
            r["id"] == proof["recordId"] and r["status"] in ["saved", "cleanup"]
            for r in call(page, "list_session_records")
        ),
        65,
        "saved evidence",
    )
    page.locator("#messages button").filter(has_text="알림 근거").click()
    wait(
        lambda: page.locator("#overlay img").is_visible(),
        10,
        "clickable original evidence",
    )
    assert page.locator("#evidence-view img").evaluate(
        "(e)=>e.getBoundingClientRect().right<=e.closest('[role=dialog]').getBoundingClientRect().right"
    )
    pixels = page.locator("#overlay img").get_attribute("src").split(",", 1)[1]
    jpeg = base64.b64decode(pixels)
    archive = (
        Path(os.environ["LOCALAPPDATA"])
        / fixture.APP_ID
        / "screen-records/saved"
        / proof["recordId"]
    )
    saved_record = json.loads((archive / "record.json").read_text(encoding="utf-8"))
    assert not saved_record["frames"] and not list(archive.rglob("*.jpg"))
    observations = call(page, "load_conversation_events", sessionId=session)
    observed = next(event for event in observations if event["id"] == proof["eventId"])
    assert observed["visual"]["frameId"] == proof["frameId"]
    with Image.open(io.BytesIO(jpeg)) as frame:
        # A point inside the controlled Tk label avoids black Win32 frame padding.
        rgb = frame.convert("RGB").getpixel((frame.width // 8, frame.height // 8))
        assert max(abs(a - b) for a, b in zip(rgb, (238, 250, 255))) <= 8, rgb
    if outputs:
        page.screenshot(path=outputs / (target + "-evidence.png"))
    page.locator("#overlay .close").click()
    return {
        "session": session,
        "target": target,
        "firstTokenMs": first - started,
        "seenDuringAnswerMs": proof["committedAt"] - displayed,
        "afterReplyNoticeMs": delivered["deliveredAt"] - last,
        "submittedAt": page.evaluate("trace.submittedAt") or started,
        "firstTokenAt": first,
        "replyEndedAt": last,
        "noticeSavedAt": delivered["deliveredAt"],
        "noticeVisibleBy": shown,
        "observedAt": proof["committedAt"],
        "eventId": proof["eventId"],
        "recordId": proof["recordId"],
        "sceneId": proof["sceneId"],
        "frameId": proof["frameId"],
        "unsolicited": 0,
        "notices": 1,
    }


def check_recall(page, past):
    # Date only the controlled copy to yesterday so the normal UI can exercise calendar filtering.
    saved = Path(os.environ["LOCALAPPDATA"]) / fixture.APP_ID / "screen-records/saved"
    original = saved / past["recordId"]
    record = json.loads((original / "record.json").read_text(encoding="utf-8"))
    copied_id = "previous-day-" + uuid.uuid4().hex[:12]
    copy = saved / copied_id
    (copy / "frames").mkdir(parents=True)

    def yesterday(value):
        if isinstance(value, dict):
            return {k: yesterday(v) for k, v in value.items()}
        if isinstance(value, list):
            return [yesterday(v) for v in value]
        if isinstance(value, int) and value > 10**12:
            return value - 86_400_000
        return value

    record = yesterday(record)
    record["meta"]["id"] = copied_id
    for frame in record["frames"]:
        old = frame["file"]
        frame["file"] = f"{frame['at']}-{frame['id']}.jpg"
        shutil.copyfile(original / "frames" / old, copy / "frames" / frame["file"])
    for name, value in [("record.json", record), ("meta.json", record["meta"])]:
        (copy / name).write_text(
            json.dumps(value, ensure_ascii=False), encoding="utf-8"
        )
    page.locator("#tools-button").click()
    page.locator('[data-open="history"]').click()
    page.locator(f'[data-action="record-correct"][data-id="{copied_id}"]').click()
    page.locator('select[name="sceneId"]').select_option(past["sceneId"])
    page.locator("#record-correction textarea").fill(
        "빌드 상태 배지의 색상은 비취색으로 정정합니다."
    )
    page.locator('#record-correction button[type="submit"]').click()
    wait(lambda: page.locator("#record-list").count(), 10, "corrected record")
    page.locator("#overlay .close").click()
    new_chat(page)
    send(
        page,
        "어제 함께 본 화면에서 내가 정정한 빌드 상태 배지의 색상은 뭐였어? 저장된 장면으로 확인해 줘.",
    )
    wait(
        lambda: (
            settled(page) and len(call(page, "active_chat_session")["messages"]) >= 2
        ),
        60,
        "cross-chat recall",
    )
    reply = call(page, "active_chat_session")["messages"][-1]
    assert "비취" in reply["content"] and any(
        s["recordId"] == copied_id for s in reply.get("sources", [])
    ), reply
    page.locator("#messages button").filter(has_text="사용자 정정").first.click()
    assert "비취" in page.locator("#overlay .evidence-text").inner_text()
    assert page.locator("#overlay img").is_visible() == bool(record["frames"])
    page.locator("#overlay .close").click()
    page.locator("#tools-button").click()
    page.locator('[data-open="history"]').click()
    page.once("dialog", lambda dialog: dialog.accept())
    page.locator(f'[data-action="record-delete"][data-id="{copied_id}"]').click()
    wait(lambda: not copy.exists(), 10, "controlled deletion")
    page.locator("#overlay .close").click()
    assert (
        call(page, "search_session_memory", query="삼엽충", selected=past["recordId"])
        == []
    )
    assert call(page, "search_session_memory", query="비취색", selected=copied_id) == []
    return {
        "newChatYesterday": True,
        "latestCorrection": True,
        "clickableTextEvidence": True,
        "deletionAndZeroHits": True,
    }


def check_preferences(page):
    new_chat(page)
    owner = call(page, "active_chat_session")["meta"]["sessionId"]
    read = lambda id: call(page, "session_personal_memory", sessionId=id)
    send(page, "앞으로 모든 대화에서 게임 중에는 먼저 말하지 마.")
    wait(lambda: settled(page) and read(owner)["rules"], 50, "global directive")
    rule = read(owner)["rules"][0]
    assert (rule["scope"], rule["activity"], rule["kind"]) == (
        "global",
        "game",
        "mute",
    ), rule
    send(page, "오늘만 게임 중에는 먼저 말해도 돼.")
    wait(
        lambda: settled(page) and len(read(owner)["rules"]) == 2, 50, "today exception"
    )
    exception = read(owner)["rules"][-1]
    assert (
        exception["scope"] == "today"
        and exception["until"] > exception["createdAt"]
        and exception["kind"] == "allow"
    ), exception
    quoted = call(
        page,
        "interpret_user_turn",
        id=uuid.uuid4().hex,
        typed="배우가 “코딩할 때 먼저 말하지 마”라고 했어. 대사의 뜻이 뭐야?",
        entries=[],
    )
    assert not quoted["ops"], quoted
    new_chat(page)
    fresh = call(page, "active_chat_session")
    active = fresh["meta"]["sessionId"]
    shared = call(page, "other_session_preferences", sessionId=active)["rules"]
    assert any(r["id"] == rule["id"] for r in shared) and all(
        r["id"] != exception["id"] for r in shared
    )
    page.locator("#sessions-button").click()
    page.locator('[data-action="personal-memory"]').click()
    row = page.locator("#personal-list .provider").filter(has_text=rule["quote"]).last
    row.get_by_role("button", name="수정", exact=True).click()
    page.locator('#edit-personal [name="subject"]').fill(
        "게임 플레이 중에는 조용히 기다리기"
    )
    page.locator('#edit-personal button[type="submit"]').click()
    row = (
        page.locator("#personal-list .provider")
        .filter(has_text="게임 플레이 중에는 조용히 기다리기")
        .last
    )
    row.get_by_role("button", name="지시 철회", exact=True).click()
    wait(
        lambda: any(
            r.get("revoked") for r in read(owner)["rules"] if r["id"] == rule["id"]
        ),
        10,
        "cross-chat revoke",
    )
    assert call(page, "get_settings")["proactiveEnabled"]
    # A saved proactive message exercises the same feedback controls used for generated remarks.
    call(
        page,
        "save_session_messages",
        sessionId=active,
        messages=[
            {
                "id": "feedback-fixture",
                "role": "assistant",
                "content": "시험용 먼저 말하기",
                "activity": "coding",
            }
        ],
    )
    page.reload(wait_until="domcontentloaded")
    page.get_by_role("button", name="코딩 중 덜 말해", exact=True).click()
    wait(lambda: read(active)["feedback"].get("coding", 0) > 0, 8, "explicit reaction")
    new_chat(page)
    other = call(
        page,
        "other_session_preferences",
        sessionId=call(page, "active_chat_session")["meta"]["sessionId"],
    )
    assert (
        other["feedback"].get("coding", 0) > 0
        and read(active)["feedback"].get("video", 0) == 0
    )
    return {
        "globalRule": True,
        "todayException": True,
        "quoteIgnored": True,
        "editAndRevokeAcrossChats": True,
        "masterSwitchPreserved": True,
        "activityFeedbackPersisted": True,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--endpoint", default="http://127.0.0.1:19394")
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--result-dir", type=Path)
    parser.add_argument("--preferences-only", action="store_true")
    args = parser.parse_args()
    assert args.exe.name == "airi-companion-acceptance.exe"
    if args.result_dir:
        args.result_dir.mkdir(parents=True, exist_ok=True)
    endpoint = args.endpoint.rstrip("/")
    assert urlparse(endpoint).hostname == "127.0.0.1"
    with urlopen(endpoint + "/v1/models", timeout=5) as r:
        model = json.load(r)["data"][0]["id"]
    profile = Path(os.environ["APPDATA"]) / fixture.APP_ID
    profile.mkdir(exist_ok=True, parents=True)
    (profile / "settings.json").write_text(
        json.dumps(
            {
                "baseUrl": endpoint + "/v1",
                "model": model,
                "proactiveEnabled": True,
                "voiceEnabled": False,
                "desktopAwareness": False,
            }
        ),
        encoding="utf-8",
    )
    player = subprocess.Popen(
        [sys.executable, "-u", "-c", fixture.PLAYER, TITLE, "Loading", "", "37"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        creationflags=FLAGS,
    )
    app = None
    try:
        assert player.stdout.readline().strip() == "ready"
        with sync_playwright() as p:

            def open_app():
                nonlocal app
                with socket.socket() as s:
                    s.bind(("127.0.0.1", 0))
                    port = s.getsockname()[1]
                app = subprocess.Popen(
                    [str(args.exe.resolve())],
                    env=dict(
                        os.environ,
                        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}",
                    ),
                    creationflags=FLAGS,
                )
                browser = p.chromium.connect_over_cdp(fixture.wait_for_cdp(port, app))
                page = browser.contexts[0].pages[0]
                page.locator("#input-status").filter(has_text="연결됨").wait_for(
                    timeout=40_000
                )
                assert (
                    page.evaluate("()=>window.__TAURI__.app.getIdentifier()")
                    == fixture.APP_ID
                )
                return browser, page

            browser, page = open_app()
            page.on("pageerror", lambda e: print("PAGE ERROR", e, flush=True))
            if args.preferences_only:
                prefs = json.dumps(
                    check_preferences(page), ensure_ascii=False, indent=2
                )
                if args.result_dir:
                    (args.result_dir / "preferences.json").write_text(
                        prefs + "\n", encoding="utf-8"
                    )
                print(prefs, flush=True)
                browser.close()
                return
            results = []
            for i in range(args.rounds):
                results.append(
                    run_round(
                        page,
                        player,
                        ["ATLAS.zip", "NOVA.zip"][i % 2],
                        ["AMBER", "JADE"][i % 2],
                        args.result_dir,
                    )
                )
            browser.close()
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=10)
            browser, page = open_app()
            restored = call(page, "active_chat_session")
            assert restored["meta"]["sessionId"] == results[-1]["session"]
            assert any(r["kind"] == "mute" for r in restored["personal"]["rules"])
            assert (
                sum(
                    str(m.get("id", "")).startswith("notice:")
                    for m in restored["messages"]
                )
                == 1
            )
            recall = check_recall(page, results[-1])
            metrics = json.dumps(
                {"rounds": results, "processRestart": True, "archive": recall},
                ensure_ascii=False,
                indent=2,
            )
            if args.result_dir:
                (args.result_dir / "acceptance.json").write_text(
                    metrics + "\n", encoding="utf-8"
                )
            print(metrics, flush=True)
            browser.close()
    finally:
        for owned in [app, player]:
            if owned and owned.poll() is None:
                owned.terminate()
                owned.wait(timeout=10)


if __name__ == "__main__":
    main()
