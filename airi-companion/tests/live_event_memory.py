"""Drive the Windows app with a controlled window, app loopback and a deterministic model."""

import argparse
from datetime import datetime
import base64
import io
import json
import math
import os
import socket
import subprocess
import sys
import threading
import time
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from PIL import Image
from live_personal import (
    FLAGS,
    TITLE,
    call,
    fixture,
    new_chat,
    send,
    share,
    sync_playwright,
    wait,
)


class Model:
    subject = "초반에 금요일 출시 일정 제안"
    scene = "현재 출시 안건을 설명하는 슬라이드"
    heard = "앞서 제안한 일정으로 확정합니다"
    notice = "앞서 제안했던 금요일 출시 일정이 확정됐어."
    range_question = "30퍼센트에서 50%까지 무슨 내용이었어?"
    flow_question = "지금까지 어떤 순서로 설명했어?"
    range_answer = "리듬과 박자의 차이부터 후렴의 박자 변화까지 설명했어."
    flow_answer = "박자 기호부터 시작해서 끝에는 음악사 책을 소개했어."
    video_question = "아까 본 영상 자체를 인용해서 설명해 줘."
    video_answer = "본편에는 네 박으로 나누는 예가 있었어."
    paused_question = "전송 시점의 화면에 보이는 상태를 알려줘."
    paused_answer = "전송 시점의 확인 표시를 봤어."
    during_reply_question = "답변하는 사이에 지나간 표시는 뭐였어?"
    during_reply_answer = "응답 도중에 확인한 표시는 세 번째였어."
    audio_question = "방금 발언을 들어서 이유를 설명해 줘."
    audio_answer = "보관한 소리 구간을 확인했어."
    record_question = "방금 기록된 발언의 요지만 알려줘."
    record_answer = "저장된 발화 요지를 확인했어."
    colours = {
        "첫 번째 확인 표시": (40, 83, 167),
        "두 번째 확인 표시": (167, 51, 32),
        "세 번째 확인 표시": (20, 119, 51),
        "잠깐 나타난 확인 표시": (165, 38, 180),
    }

    def __init__(self):
        self.sound_calls = []
        self.audio_started = threading.Event()
        self.release_audio = threading.Event()
        self.decisions = []
        self.flow_requests = {}
        self.answer_waiting = threading.Event()
        self.allow_first_delta = threading.Event()
        self.allow_finish = threading.Event()
        self.continuity_test = False
        self.observed_images = {}
        self.recovery_check = False
        self.held_view = threading.Event()
        self.release_view = threading.Event()
        self.before_truncation = threading.Event()
        self.release_truncation = threading.Event()
        self.recovery_inputs = []
        self.importance_requests = []

    def embedding(self, body):
        part = body["input"][0]["content"][0]
        if part["type"] == "text":
            self.importance_requests.append("context")
            head = [0, 1, 0]
        else:
            url = part["image_url"]["url"]
            with Image.open(
                io.BytesIO(base64.b64decode(url.split(",", 1)[1]))
            ) as decoded:
                rgb = decoded.convert("RGB")
            center = rgb.crop(
                (
                    rgb.width // 3,
                    rgb.height // 3,
                    rgb.width * 2 // 3,
                    rgb.height * 2 // 3,
                )
            )
            color_found = lambda color: any(
                max(abs(a - b) for a, b in zip(pixel, color)) <= 10
                for pixel in center.getdata()
            )
            first, second, third, _ = self.colours
            if color_found(self.colours[third]):
                head = [0, 0.3, math.sqrt(0.91)]
            elif color_found(self.colours[second]):
                head = [math.sqrt(0.91), 0.3, 0]
            else:
                head = [math.sqrt(0.96), 0.2, 0]
            self.importance_requests.append(tuple(head))
        return {"data": [{"embedding": head + [0] * (768 - len(head))}]}

    def frame_marker(self, center):
        for fact, colour in self.colours.items():
            if any(
                max(abs(a - b) for a, b in zip(pixel, colour)) <= 15
                for pixel in center.getdata()
            ):
                return fact
        return None

    def response(self, body):
        format = body.get("response_format", {}).get("json_schema", {})
        schema = format.get("name")
        parts = body["messages"][-1]["content"]
        if schema == "companion_result":
            if "verdict" in format["schema"].get("properties", {}):
                return {"verdict": "observed_event"}
            if "referenceIndex" in format["schema"].get("properties", {}):
                item = json.loads(parts)
                index = next(
                    (
                        v["index"]
                        for v in item["views"]
                        if v["observation"] == self.scene and item["gist"] == self.heard
                    ),
                    None,
                )
                return {"referenceIndex": index}
            if "evidence" in format["schema"].get("properties", {}):
                # A range must still survive an overly narrow current-screen route.
                evidence = (
                    "current_view"
                    if any(
                        q in parts
                        for q in (
                            self.range_question,
                            self.paused_question,
                            self.audio_question,
                            self.record_question,
                        )
                    )
                    else "flow"
                )
                return {
                    "action": False,
                    "evidence": "video_flow"
                    if self.video_question in parts
                    else "previous_reply"
                    if self.during_reply_question in parts
                    else evidence,
                    "needsAudio": self.audio_question in parts,
                }
        if body.get("stream"):
            if (
                isinstance(parts, list)
                and self.during_reply_question in parts[0]["text"]
            ):
                self.flow_requests[self.during_reply_question] = parts
                return self.during_reply_answer
            if isinstance(parts, list) and self.audio_question in parts[0]["text"]:
                self.flow_requests[self.audio_question] = parts
                return self.audio_answer
            if isinstance(parts, list) and self.paused_question in parts[0]["text"]:
                self.flow_requests[self.paused_question] = parts
                return self.paused_answer
            for question, answer in (
                (self.range_question, self.range_answer),
                (self.flow_question, self.flow_answer),
                (self.video_question, self.video_answer),
                (self.record_question, self.record_answer),
            ):
                if isinstance(parts, list) and question in parts[0]["text"]:
                    self.flow_requests[question] = parts
                    return answer
        if schema == "scene_perception":
            kinds = {part["type"] for part in parts}
            if "input_audio" in kinds:
                self.sound_calls.append(parts)
                self.audio_started.set()
                self.release_audio.wait(8)
                return {
                    "heard": self.heard,
                    "transcriptCandidate": "일정을 확정합니다",
                    "sentenceStatus": "complete",
                    "change": "turning_point",
                    "topic": "출시 일정",
                    "state": "confirmed",
                    "importance": "high",
                }
            size = (384, 216)
            images = [p for p in parts if p["type"] == "image_url"]
            if images:
                assert len(images) in (1, 2) and kinds == {"text", "image_url"}
                frames = []
                for part in images:
                    raw = base64.b64decode(part["image_url"]["url"].split(",", 1)[1], validate=True)
                    with Image.open(io.BytesIO(raw)) as original:
                        frames.append(original.convert("RGB").resize(size, Image.Resampling.BILINEAR))
                self.last_input_kind = "pair" if len(images) == 2 else "image"
            else:
                media = [part for part in parts if part["type"] == "input_video"]
                assert len(media) == 1 and kinds == {"text", "input_video"}, kinds
                raw = base64.b64decode(media[0]["input_video"]["data"].split(",", 1)[1], validate=True)
                assert raw.startswith(bytes.fromhex("1a45dfa3"))
                rgb_data = subprocess.run(
                    ["ffmpeg", "-v", "error", "-i", "pipe:0", "-map", "0:v:0", "-vf", "scale=384:216",
                     "-fps_mode", "passthrough", "-pix_fmt", "rgb24", "-threads", "1", "-f", "rawvideo", "pipe:1"],
                    input=raw, capture_output=True, check=True, timeout=5, creationflags=FLAGS,
                ).stdout
                stride = size[0] * size[1] * 3
                assert rgb_data and len(rgb_data) % stride == 0
                frames = [Image.frombytes("RGB", size, rgb_data[i:i+stride]) for i in range(0, len(rgb_data), stride)]
                self.last_input_kind = "video"
            width, height = size
            self.decoded_frames = len(frames)
            seen = []
            for rgb in frames:
                if self.continuity_test:
                    center = rgb.crop(
                        (width // 3, height // 3, width * 2 // 3, height * 2 // 3)
                    )
                    fact = self.frame_marker(center)
                    if fact:
                        self.observed_images[fact] = rgb.resize(
                            (96, 54), Image.Resampling.BILINEAR
                        )
                        seen.append(fact)
            if seen:
                transient = list(self.colours)[-1]
                return {
                    "fact": transient if not images and transient in seen else seen[-1],
                    "change": "minor",
                    "activity": "other",
                }
            px = rgb.getpixel((width // 8, height // 8))
            if max(abs(a - b) for a, b in zip(px, (20, 111, 66))) < 15:
                return {
                    "fact": "출시 일정 확정이 화면에 표시됨",
                    "topic": "출시 일정",
                    "state": "confirmed",
                    "change": "turning_point",
                    "activity": "video",
                    "transition": {
                        "before": "출시 일정 제안",
                        "now": "출시 일정 확정",
                    },
                }
            changed = max(abs(a - b) for a, b in zip(px, (35, 85, 161))) <= 12
            return {
                "fact": self.scene if changed else "회의 첫 화면",
                "change": "minor",
                "topic": "출시 일정",
                "activity": "video",
                "state": "observed",
                "importance": "high" if changed else "normal",
                "commentCandidate": False,
            }
        if schema == "spark_decision":
            self.decisions.append(parts)
            found = (
                "earlier-proposal" in parts
                and self.subject in parts
                and self.heard in parts
            )
            return {
                "action": "speak" if found else "stay_silent",
                "reason": "이전 안건과 현재 발언",
                "message": self.notice if found else "",
                "thought": "",
                "watch_for": "",
            }
        if schema == "scene_note":
            return {"note": "시험 회의의 출시 안건"}
        return "시험 기록"


def handler(model):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def send_json(self, body):
            data = json.dumps(body, ensure_ascii=False).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/props":
                self.send_json(
                    {"total_slots": 2, "default_generation_settings": {"n_ctx": 6144}}
                )
            else:
                self.send_json({"data": [{"id": "event-fixture"}]})

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if self.path == "/v1/embeddings":
                self.send_json(model.embedding(body))
                return
            value = model.response(body)
            if (
                model.recovery_check
                and isinstance(value, dict)
                and value.get("fact") in model.colours
            ):
                fact = value["fact"]
                images = model.decoded_frames
                model.recovery_inputs.append((fact, images))
                first, _, _, transient = model.colours
                if fact == first and not model.held_view.is_set():
                    model.held_view.set()
                    model.release_view.wait(10)
                if (
                    fact == transient
                    and sum(name == transient for name, _ in model.recovery_inputs) == 1
                ):
                    model.before_truncation.set()
                    model.release_truncation.wait(8)
                    self.send_json(
                        {
                            "choices": [
                                {"finish_reason": "length", "message": {"content": "{"}}
                            ]
                        }
                    )
                    return
            if body.get("stream"):
                delta = json.dumps({"choices": [{"delta": {"content": value}}]})
                first = f"data: {delta}\n\n".encode("utf-8")
                end = b"data: [DONE]\n\n"
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(first) + len(end)))
                self.end_headers()
                if value == model.paused_answer:
                    model.answer_waiting.set()
                    model.allow_first_delta.wait(22)
                self.wfile.write(first)
                self.wfile.flush()
                if value == model.paused_answer:
                    model.allow_finish.wait(22)
                self.wfile.write(end)
                return
            self.send_json(
                {
                    "choices": [
                        {
                            "finish_reason": "stop",
                            "message": {
                                "content": value
                                if isinstance(value, str)
                                else json.dumps(value, ensure_ascii=False)
                            },
                        }
                    ]
                }
            )

    return Handler


def synthesize_fixture(path, line=Model.heard):
    script = """
Add-Type -AssemblyName System.Speech
$speaker = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
    $speaker.SelectVoice('Microsoft Heami Desktop')
    $speaker.SetOutputToWaveFile($env:AIRI_EVENT_FIXTURE_WAV)
    $speaker.Speak($env:AIRI_EVENT_FIXTURE_LINE)
} finally { $speaker.Dispose() }
"""
    subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        env=dict(
            os.environ,
            AIRI_EVENT_FIXTURE_WAV=str(path),
            AIRI_EVENT_FIXTURE_LINE=line,
        ),
        creationflags=FLAGS,
        check=True,
        timeout=20,
    )


def test_flow(page, player, model):
    session_id = call(page, "active_chat_session")["meta"]["sessionId"]
    prior_at = int(time.time() * 1000) - 1_200_000
    call(
        page,
        "save_conversation_events",
        sessionId=session_id,
        updates=[
            {
                "id": "earlier-proposal",
                "shareId": "older-share",
                "source": TITLE,
                "at": prior_at,
                "committedAt": prior_at + 80,
                "revision": 1,
                "topic": "출시 일정",
                "state": "proposal",
                "important": False,
                "visual": {
                    "frameId": "old-frame",
                    "at": prior_at,
                    "text": model.subject,
                    "state": "proposal",
                },
                "audio": [],
            }
        ],
    )
    page.reload(wait_until="domcontentloaded")
    page.locator("#input-status").filter(has_text="연결됨").wait_for(timeout=35000)
    share(page, player)
    page.locator("#quick-share").click()
    page.locator("#audio-toggle").check()
    page.locator("#audio-status").filter(has_text="선택 앱 소리").wait_for(
        timeout=10000
    )
    page.locator("#overlay .close").click()

    fixture.update_fixture(
        player, text="CURRENT TOPIC", foreground="#ffffff", background="#2355a1"
    )

    def stored():
        return call(page, "load_conversation_events", sessionId=session_id)

    visual = wait(
        lambda: next(
            (
                row
                for row in stored()
                if (row["visual"] or {}).get("text") == model.scene
            ),
            None,
        ),
        18,
        "screen persisted while audio is pending",
    )
    assert visual["revision"] == 1 and not visual["audio"] and not model.sound_calls
    fixture.update_fixture(player, audio=True)
    assert model.audio_started.wait(14), "the observer received the audio"
    try:
        send(page, model.audio_question)
        page.get_by_text(model.audio_answer, exact=True).wait_for(timeout=7000)
        packet = model.flow_requests[model.audio_question]
        assert any(p["type"] == "image_url" for p in packet)
        raw = next(p["input_audio"] for p in packet if p["type"] == "input_audio")
        assert base64.b64decode(raw["data"]).startswith(b"RIFF")
        label = next(
            p["text"]
            for p in packet
            if p.get("text", "").startswith("Captured audio from ")
        )
        start, end = (
            label.removeprefix("Captured audio from ").split(". ", 1)[0].split(" to ")
        )
        interval = [
            round(datetime.fromisoformat(t).timestamp() * 1000) for t in (start, end)
        ]
        summary = next(
            p["text"]
            for p in packet
            if p.get("text", "").startswith("[질문 전송 시점의 상황]")
        )
        boundary = json.loads(summary.split("] ", 1)[1].splitlines()[0])
        assert (
            interval in boundary["pendingAudio"] and interval[1] <= boundary["cutoff"]
        )
    finally:
        model.release_audio.set()

    def timed_listening():
        rows = stored()
        for row in rows:
            for line in row["audio"]:
                if line["text"] != model.heard:
                    continue
                for candidate in rows:
                    if candidate.get("visual") and line.get("referenceEventId") == candidate["id"]:
                        return candidate, line
                    video = (candidate.get("visual") or {}).get("video")
                    if (
                        video
                        and video["start"] < line["end"]
                        and line["start"] < video["end"]
                        and candidate["source"] == row["source"]
                    ):
                        return candidate, line
        return None

    matched_view, listening = wait(
        timed_listening, 16, "visual interval with supplemental original audio"
    )
    assert matched_view["visual"]["text"] == model.scene
    assert listening["transcriptCandidate"] == "일정을 확정합니다"
    assert (
        listening["sentenceStatus"] == "complete" and listening["state"] == "observed"
    )
    assert all(model.scene not in part.get("text", "") for part in model.sound_calls[0])
    assert {part["type"] for part in model.sound_calls[0]} == {"text", "input_audio"}
    # Let a new visual cue nominate a comment after the supporting audio arrives.
    assert not page.get_by_text(model.notice, exact=True).count()
    fixture.update_fixture(
        player, text="CONFIRMED", foreground="#ffffff", background="#146f42"
    )
    page.get_by_text(model.notice, exact=True).wait_for(timeout=22000)
    assert any(
        "earlier-proposal" in prompt and model.subject in prompt
        for prompt in model.decisions
    )
    send(page, model.record_question)
    page.get_by_text(model.record_answer, exact=True).wait_for(timeout=8000)
    record_packet = model.flow_requests[model.record_question]
    assert not any(part["type"] == "input_audio" for part in record_packet)
    assert any(model.heard in part.get("text", "") for part in record_packet)

    def saved_inputs(answer):
        return next(
            (
                m.get("replyInputs")
                for m in call(page, "active_chat_session")["messages"]
                if m["content"] == answer
            ),
            None,
        )

    assert wait(lambda: saved_inputs(model.audio_answer), 5, "raw audio receipt")[
        "audio"
    ]
    receipt = wait(lambda: saved_inputs(model.record_answer), 5, "JSON receipt")
    assert receipt["speechRecord"] and receipt["situation"] and not receipt["audio"]
    assert (
        page.get_by_text(
            "응답 모델 입력 · 원음 미첨부 · 발화 기록", exact=False
        ).count()
        > 0
    )
    page.locator("#quick-share").click()
    page.locator('#overlay [data-action="stop-share"]').click()
    page.locator("#overlay .close").click()

    exported = wait(
        lambda: next(
            (
                record
                for record in call(page, "list_session_records")
                if record.get("conversationId") == session_id
                and record["status"] == "saved"
            ),
            None,
        ),
        20,
        "published text record",
    )
    archive = (
        Path(os.environ["LOCALAPPDATA"])
        / fixture.APP_ID
        / "screen-records"
        / "saved"
        / exported["id"]
    )
    assert not list(archive.rglob("*.jpg"))
    notice_node = page.locator("#messages .message").filter(has_text=model.notice)
    notice_node.get_by_role("button", name="사건 근거", exact=False).first.click()
    assert page.locator("#evidence-view img").is_visible()
    page.locator("#overlay .close").click()
    new_chat(page)
    page.locator("#sessions-button").click()
    page.locator(f'[data-action="select-chat-session"][data-id="{session_id}"]').click()
    page.get_by_text(model.notice, exact=True).wait_for(timeout=8000)
    sources = notice_node.get_by_role("button", name="사건 근거", exact=False)
    found_sound = found_expired_frame = False
    for index in range(sources.count()):
        sources.nth(index).click()
        page.locator("#evidence-view").wait_for()
        found_sound |= model.heard in page.locator("#evidence-view .evidence-text").inner_text()
        found_expired_frame |= "보관이 끝났습니다" in page.locator("#evidence-view .image-time").inner_text()
        assert not page.locator("#evidence-view img").is_visible()
        page.locator("#overlay .close").click()
    assert found_sound and found_expired_frame, "the comment retained both its visual and listening sources"
    assert "data:image" not in json.dumps(stored())
    return {
        "screenBeforeAudio": True,
        "audioAlignedByTime": True,
        "proactiveRecall": True,
        "temporaryViewAfterShare": True,
        "expiredOnConversationSwitch": True,
        "persistedTextOnly": True,
    }


def test_saved_flow(page, model):
    new_chat(page)
    session_id = call(page, "active_chat_session")["meta"]["sessionId"]
    start = int(time.time() * 1000) - 180_000
    facts = [
        ("r-start", "박자 기호를 읽는 법", {"progressPercent": 14}),
        ("r-early", "리듬과 박자의 차이 · 32%", {}),
        ("r-middle", "한 마디를 네 박으로 나누는 예", {}),
        ("r-late", "후렴의 시작에서 박자가 바뀜", {"progressPercent": 48}),
        ("r-end", "음악사 책 소개", {"progressPercent": 78}),
    ]
    updates = []
    for index, (event_id, fact, progress) in enumerate(facts):
        at = start + 5_000 * index
        updates.append(
            {
                "id": event_id,
                "shareId": "music-fixture-share",
                "source": "음악 강의",
                "at": at,
                "committedAt": at + 30,
                "revision": 1,
                "topic": "음악",
                "state": "observed",
                "important": False,
                "visual": {
                    "frameId": f"frame-{event_id}",
                    "at": at,
                    "text": fact,
                    "activity": "video" if 1 <= index <= 3 else "other",
                    **progress,
                },
                "audio": [],
            }
        )
    call(page, "save_conversation_events", sessionId=session_id, updates=updates)
    page.reload(wait_until="domcontentloaded")
    page.locator("#input-status").filter(has_text="연결됨").wait_for(timeout=35000)
    for question, answer, selected in (
        (model.range_question, model.range_answer, facts[1:4]),
        (model.flow_question, model.flow_answer, facts),
        (model.video_question, model.video_answer, facts[1:4]),
    ):
        send(page, question)
        page.get_by_text(answer, exact=True).wait_for(timeout=12000)
        parts = model.flow_requests[question]
        context = next(
            part["text"]
            for part in parts
            if part["type"] == "text" and part["text"].startswith("[대화 흐름 근거")
        )
        order = [context.index(fact) for _, fact, _ in selected]
        assert order == sorted(order)
        if question == model.video_question:
            assert all(fact not in context for _, fact, _ in (facts[0], facts[-1]))
            assert "최근 영상 본편" in context
        if question == model.range_question:
            assert "30%~50%" in context and "저장된 청취·전사가 없다" in context
            assert all(fact not in context for _, fact, _ in (facts[0], facts[-1]))
            assert all(part["type"] == "text" for part in parts)

        def persisted_reply():
            messages = call(page, "active_chat_session")["messages"]
            return next((m for m in messages if m["content"] == answer), None)

        reply = wait(persisted_reply, 8, "saved flow answer")
        assert [source["conversationEventId"] for source in reply["sources"]] == [
            event_id for event_id, _, _ in selected
        ]
    return {"rangeAfterReload": True, "chronologyAfterReload": True}


def test_continuous_observation(page, player, model):
    new_chat(page)
    session_id = call(page, "active_chat_session")["meta"]["sessionId"]
    model.continuity_test = True
    first, second, third, transient = model.colours

    def show(fact):
        colour = "#%02x%02x%02x" % model.colours[fact]
        fixture.update_fixture(
            player, text="7", foreground=colour, background="#fcfbf0"
        )

    def stored(fact):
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

    show(first)
    share(page, player)
    try:
        wait(lambda: stored(first), 12, "initial visual observation")
        send(page, model.paused_question)
        assert model.answer_waiting.wait(8), "the chat model began its response"
        packet = model.flow_requests[model.paused_question]
        assert any(
            p.get("text", "").startswith("[질문 전송 시점의 상황]") for p in packet
        )
        assert any(first in p.get("text", "") for p in packet)
        assert any(p["type"] == "image_url" for p in packet)
        show(second)
        before_delta = wait(
            lambda: stored(second), 11, "new view saved before the first reply token"
        )
        assert not page.get_by_text(model.paused_answer, exact=True).count()
        model.allow_first_delta.set()
        page.get_by_text(model.paused_answer, exact=True).wait_for(timeout=8000)
        show(third)
        during_reply = wait(
            lambda: stored(third), 11, "new view saved while the reply was still open"
        )
        assert not page.locator("#draft").is_enabled()
        assert during_reply["at"] > before_delta["at"]
        for earlier, later in ((first, second), (second, third)):
            changed = sum(
                sum(abs(a - b) for a, b in zip(left, right)) > 90
                for left, right in zip(
                    model.observed_images[earlier].getdata(),
                    model.observed_images[later].getdata(),
                )
            )
            assert 0 < changed / (96 * 54) < 0.02, changed
    finally:
        model.allow_first_delta.set()
        model.allow_finish.set()
    wait(lambda: page.locator("#draft").is_enabled(), 8, "reply finished")
    evidence = during_reply["visual"]
    assert 1 <= len(evidence["coverage"]["frames"]) <= 2
    assert evidence["coverage"]["frames"][-1]["at"] == evidence["at"]
    send(page, model.during_reply_question)
    page.get_by_text(model.during_reply_answer, exact=True).wait_for(timeout=8000)
    recalled_parts = model.flow_requests[model.during_reply_question]
    assert any(third in p.get("text", "") for p in recalled_parts)
    assert not any(first in p.get("text", "") for p in recalled_parts)
    wait(lambda: page.locator("#draft").is_enabled(), 8, "recall finished")
    page.locator("#quick-share").click()
    page.locator("#screen-observation-status").filter(has_text="마지막 관찰").wait_for()
    model.recovery_check = True
    show(first)
    assert model.held_view.wait(9), "the observer holds the preceding scene"
    preview = page.locator("#screen-preview")
    original = preview.get_attribute("src")
    try:
        show(transient)
        wait(
            lambda: preview.get_attribute("src") != original,
            4,
            "the brief scene was captured",
        )
        show(first)
        wait(
            lambda: preview.get_attribute("src") == original,
            4,
            "the previous screen returned",
        )
    finally:
        model.release_view.set()
    assert model.before_truncation.wait(10), (
        "the short scene reached the first analysis attempt"
    )
    try:
        show(third)
        wait(
            lambda: preview.get_attribute("src") != original,
            4,
            "a new live scene arrived",
        )
    finally:
        model.release_truncation.set()
    recovered = wait(
        lambda: stored(transient),
        20,
        "the brief source was recovered after one failed analysis",
    )
    assert recovered["committedAt"] > recovered["at"]
    targets = [fact for fact, _ in model.recovery_inputs]
    before = targets.index(transient)
    after = targets.index(transient, before + 1)
    assert third in targets[before + 1 : after], targets
    attempts = [count for fact, count in model.recovery_inputs if fact == transient]
    assert len(attempts) == 2 and attempts[0] == attempts[1] and 1 <= attempts[0] <= 2, attempts
    page.locator('#overlay [data-action="stop-share"]').click()
    page.locator("#overlay .close").click()
    return {
        "screenBeforeFirstToken": True,
        "screenWhileReplyOpen": True,
        "smallChangesObserved": True,
        "briefSceneRecoveredAfterTruncation": True,
    }


def test_importance(page, player, model):
    session_id = call(page, "active_chat_session")["meta"]["sessionId"]
    model.continuity_test = True
    first, second, third, _ = model.colours

    def show(fact):
        fixture.update_fixture(
            player,
            text="7",
            foreground="#%02x%02x%02x" % model.colours[fact],
            background="#fcfbf0",
        )

    def stored(fact):
        return any(
            (event["visual"] or {}).get("text") == fact
            for event in call(page, "load_conversation_events", sessionId=session_id)
        )

    show(first)
    share(page, player)
    wait(lambda: stored(first), 12, "video observation while retrieval is disabled")
    assert not model.importance_requests
    page.locator("#quick-share").click()
    assert not page.locator("#screen-memory-toggle").is_checked()
    page.locator("#screen-memory-toggle").check()
    wait(
        lambda: "context" in model.importance_requests,
        12,
        "search model received its content cue",
    )
    show(second)
    page.locator("#screen-importance").filter(has_text="내용 100점").wait_for(
        timeout=12000
    )
    content = page.locator("#screen-importance").inner_text()
    assert int(content.split("장면 ")[1].split("점")[0]) < 75
    wait(lambda: stored(second), 12, "content-only candidate reached the observer")
    show(third)
    page.locator("#screen-importance").filter(has_text="장면 100점").wait_for(
        timeout=12000
    )
    scene = page.locator("#screen-importance").inner_text()
    assert int(scene.split("내용 ")[1].split("점")[0]) < 75
    wait(lambda: stored(third), 12, "scene-only candidate reached the observer")
    page.locator('#overlay [data-action="stop-share"]').click()
    return {
        "contentOnlyObserved": True,
        "sceneOnlyObserved": True,
        "observedBeforeRetrievalEnabled": True,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--embedding-dir", type=Path)
    args = parser.parse_args()
    assert args.exe.name == "airi-companion-acceptance.exe"
    model = Model()
    with (
        ThreadingHTTPServer(
            ("127.0.0.1", 9933 if args.embedding_dir else 0), handler(model)
        ) as server,
        tempfile.TemporaryDirectory(prefix="airi-event-fixture-") as scratch,
    ):
        threading.Thread(target=server.serve_forever, daemon=True).start()
        profile = Path(os.environ["APPDATA"]) / fixture.APP_ID
        profile.mkdir(exist_ok=True, parents=True)
        (profile / "settings.json").write_text(
            json.dumps(
                {
                    "baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
                    "model": "event-fixture",
                    "proactiveEnabled": True,
                    "voiceEnabled": False,
                    "desktopAwareness": False,
                    **(
                        {
                            "embeddingModelPath": str(
                                args.embedding_dir / "google-embeddinggemma-2-q8_0.gguf"
                            ),
                            "embeddingProjectorPath": str(
                                args.embedding_dir
                                / "mmproj-google-embeddinggemma-2-bf16.gguf"
                            ),
                        }
                        if args.embedding_dir
                        else {}
                    ),
                }
            ),
            encoding="utf-8",
        )
        with socket.socket() as test_socket:
            test_socket.bind(("127.0.0.1", 0))
            port = test_socket.getsockname()[1]
        wav = Path(scratch) / "speech.wav"
        synthesize_fixture(wav)
        player = subprocess.Popen(
            [
                sys.executable,
                "-u",
                "-c",
                fixture.PLAYER,
                TITLE,
                "START",
                str(wav),
                "34",
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            creationflags=FLAGS,
        )
        app = None
        try:
            assert player.stdout.readline().strip() == "ready"
            app = subprocess.Popen(
                [str(args.exe.resolve())],
                creationflags=FLAGS,
                env=dict(
                    os.environ,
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
                    page.evaluate("()=>window.__TAURI__.app.getIdentifier()")
                    == fixture.APP_ID
                )
                new_chat(page)
                if args.embedding_dir:
                    print(json.dumps(test_importance(page, player, model)), flush=True)
                    browser.close()
                    return
                results = test_flow(page, player, model)
                print(
                    json.dumps(
                        {
                            **results,
                            **test_saved_flow(page, model),
                            **test_continuous_observation(page, player, model),
                        },
                        ensure_ascii=False,
                    ),
                    flush=True,
                )
                browser.close()
        finally:
            for process in (app, player):
                if process is not None and process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)
            server.shutdown()


if __name__ == "__main__":
    main()
