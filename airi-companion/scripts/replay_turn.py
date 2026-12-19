#!/usr/bin/env python3
"""
P0 Offline Replay & Responsibility Separation CLI for AIRI Companion v2.

Replays a recorded turn bundle (`logs/replay/<ts>_<mode>_<id>/`) directly against
a local OpenAI-compatible server (`llama-server`) OUTSIDE the Tauri app so we can
cleanly separate:
  1. Observation/Retrieval bug (wrong frames/timestamps/source collected or selected)
  2. Input formatting bug (wrong labels, media ordering, audio-overrides-vision)
  3. Model/Prompt/Parsing limit (exact same input fails standalone too)

Usage:
  python scripts/replay_turn.py --bundle <path/to/bundle_dir>
  python scripts/replay_turn.py --latest
  python scripts/replay_turn.py --latest --no-audio --temp 0.0
  python scripts/replay_turn.py --latest --override-model "unsloth/Mage-VL-V008_3-GGUF:Q4_K_M"
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.request
from pathlib import Path


def default_replay_root() -> Path:
    local_app = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
    return Path(local_app) / "com.local.airi-companion" / "logs" / "replay"


def find_latest_bundle(root: Path) -> Path:
    if not root.is_dir():
        raise FileNotFoundError(f"Replay root not found: {root}")
    dirs = sorted([p for p in root.iterdir() if p.is_dir()])
    if not dirs:
        raise FileNotFoundError(f"No replay bundles found under {root}")
    return dirs[-1]


def strip_audio_parts(messages: list[dict]) -> list[dict]:
    out = []
    for msg in messages:
        c = msg.get("content")
        if isinstance(c, list):
            filtered = [p for p in c if p.get("type") != "input_audio"]
            out.append({**msg, "content": filtered})
        else:
            out.append(msg)
    return out


def strip_image_parts(messages: list[dict]) -> list[dict]:
    out = []
    for msg in messages:
        c = msg.get("content")
        if isinstance(c, list):
            filtered = [p for p in c if p.get("type") != "image_url"]
            out.append({**msg, "content": filtered})
        else:
            out.append(msg)
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description="Replay an AIRI Companion P0 turn audit bundle outside the app.")
    ap.add_argument("--bundle", type=str, default="", help="Path to replay bundle directory")
    ap.add_argument("--latest", action="store_true", help="Use latest bundle in default replay log dir")
    ap.add_argument("--base-url", type=str, default="http://127.0.0.1:9931/v1", help="Local llama-server base URL")
    ap.add_argument("--override-model", type=str, default="", help="Override model ID when replaying")
    ap.add_argument("--temp", type=float, default=None, help="Override temperature (e.g. 0.0 for deterministic replay)")
    ap.add_argument("--no-audio", action="store_true", help="Ablate input_audio WAV from request payload")
    ap.add_argument("--no-images", action="store_true", help="Ablate image_url parts from request payload")
    ap.add_argument("--inspect-only", action="store_true", help="Print audit provenance without calling server")
    args = ap.parse_args()

    bundle = Path(args.bundle) if args.bundle else find_latest_bundle(default_replay_root())
    meta_path = bundle / "audit_meta.json"
    req_path = bundle / "request_body.json"
    if not meta_path.is_file() or not req_path.is_file():
        print(f"ERROR: Missing audit_meta.json or request_body.json in {bundle}", file=sys.stderr)
        return 2

    manifest = json.loads(meta_path.read_text(encoding="utf-8"))
    audit = manifest.get("audit") or manifest
    body = json.loads(req_path.read_text(encoding="utf-8"))

    print("=== P0 TURN AUDIT BUNDLE ===")
    print(f"Bundle        : {bundle}")
    print(f"Turn ID       : {audit.get('turnId')} | Mode: {audit.get('mode')} ({audit.get('promptMode')})")
    print(f"Intent / Evid : {audit.get('intentKind')} / {audit.get('evidenceStatus')}")
    print(f"Model         : {audit.get('model')} | Caps: {audit.get('capabilities')}")
    print(f"Collected IDs : {audit.get('collectedFrameIds')}")
    print(f"Selected      : {len(audit.get('selectedFrames', []))} frames")
    for sf in audit.get("selectedFrames", []):
        print(
            f"  [{sf.get('order')}] id={sf.get('id')} src={sf.get('source')} "
            f"wall={sf.get('wallMs')} mediaPos={sf.get('mediaPosMs')} "
            f"gen={sf.get('playbackGen')} label={sf.get('label')!r}"
        )
    print(f"Audio         : attached={audit.get('audioAttached')} dur={audit.get('audioMs')}ms win={audit.get('audioWindowMs')}")
    if audit.get("desktopErrorFingerprint"):
        print(f"Desktop ErrFP : {audit.get('desktopErrorFingerprint')}")
    print(f"App Raw Out   : {audit.get('rawOutput')!r}")
    print(f"App Final Out : {audit.get('finalReply')!r}")

    if args.inspect_only:
        return 0

    if args.override_model:
        body["model"] = args.override_model
    if args.temp is not None:
        body["temperature"] = args.temp
    if args.no_audio:
        body["messages"] = strip_audio_parts(body.get("messages", []))
    if args.no_images:
        body["messages"] = strip_image_parts(body.get("messages", []))
    body["stream"] = False
    body.pop("stream_options", None)

    url = args.base_url.rstrip("/") + "/chat/completions"
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    with urllib.request.urlopen(req, timeout=90) as resp:
        res = json.loads(resp.read().decode("utf-8"))
    wall_ms = int((time.perf_counter() - t0) * 1000)

    replay_raw = res["choices"][0]["message"]["content"]
    usage = res.get("usage", {})
    timings = res.get("timings", {})
    print("\n=== STANDALONE REPLAY RESULT (OUTSIDE APP) ===")
    print(f"Target URL    : {url} (model={body.get('model')}, no_audio={args.no_audio}, no_images={args.no_images})")
    print(f"Tokens / Wall : prompt={usage.get('prompt_tokens')} cache={timings.get('cache_n')} eval={timings.get('predicted_n')} wall={wall_ms}ms")
    print(f"Replay Raw    : {replay_raw!r}")
    same = replay_raw.strip() == str(audit.get("rawOutput", "")).strip()
    print(f"Exact Match   : {same}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
