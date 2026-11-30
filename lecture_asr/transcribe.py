#!/usr/bin/env python3
"""Raw Korean lecture ASR. No summarization, correction, or topic classification."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
from datetime import timedelta

from faster_whisper import WhisperModel

TECH_PROMPT = (
    "한국어 정보보안 강의. 시스템 보안, 시스템 해킹, 네트워크 보안, 운영체제, 리눅스, "
    "커널, 프로세스, 메모리, 스택, 힙, 버퍼 오버플로우, ROP, ASLR, NX, PIE, GOT, PLT, ELF, "
    "어셈블리, 시스템 콜, 권한 상승, TCP/IP, UDP, DNS, HTTP, HTTPS, TLS, 패킷, "
    "포트 스캔, 방화벽, IDS, IPS, Wireshark, Burp Suite, Nmap, Metasploit, SSH."
)

def stamp(seconds: float) -> str:
    whole = int(seconds)
    return str(timedelta(seconds=whole))

def srt_stamp(seconds: float) -> str:
    ms = int(round((seconds - int(seconds)) * 1000))
    whole = int(seconds)
    h, rem = divmod(whole, 3600)
    m, s = divmod(rem, 60)
    if ms == 1000:
        s += 1
        ms = 0
        if s == 60:
            s = 0
            m += 1
        if m == 60:
            m = 0
            h += 1
    return f"{h:02}:{m:02}:{s:02},{ms:03}"

def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--input-dir", required=True)
    ap.add_argument("--output-dir", required=True)
    ap.add_argument("--files", required=True, help="Comma-separated M4A basenames")
    ap.add_argument("--day", required=True)
    ap.add_argument("--model", default="large-v3-turbo")
    ap.add_argument("--threads", type=int, default=4)
    args = ap.parse_args()

    input_dir = Path(args.input_dir)
    output_dir = Path(args.output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    names = [n.strip() for n in args.files.split(",") if n.strip()]

    model = WhisperModel(
        args.model,
        device="cpu",
        compute_type="int8",
        cpu_threads=args.threads,
        num_workers=1,
    )

    batch_parts = [
        f"# {args.day} 강의 원문 전사",
        f"# ASR model: {args.model}",
        "# 자동 음성 인식 원문이며 요약·교정·주제 분류를 적용하지 않음.",
        "",
    ]

    manifest = {
        "day": args.day,
        "model": args.model,
        "language": "ko",
        "files": [],
    }

    for name in names:
        source = input_dir / name
        if not source.is_file():
            raise FileNotFoundError(f"Audio file not found: {source}")

        segments_iter, info = model.transcribe(
            str(source),
            language="ko",
            task="transcribe",
            beam_size=5,
            temperature=0.0,
            initial_prompt=TECH_PROMPT,
            condition_on_previous_text=True,
            vad_filter=True,
            vad_parameters={"min_silence_duration_ms": 500, "speech_pad_ms": 350},
            word_timestamps=False,
        )

        segments = []
        for seg in segments_iter:
            text = (seg.text or "").strip()
            if not text:
                continue
            segments.append({
                "start": float(seg.start),
                "end": float(seg.end),
                "text": text,
                "avg_logprob": float(seg.avg_logprob) if seg.avg_logprob is not None else None,
                "no_speech_prob": float(seg.no_speech_prob) if seg.no_speech_prob is not None else None,
            })

        stem = source.stem
        txt_path = output_dir / f"{stem}.txt"
        srt_path = output_dir / f"{stem}.srt"
        json_path = output_dir / f"{stem}.json"

        lines = [
            f"파일: {name}",
            f"요일: {args.day}",
            f"전사 모델: {args.model}",
            f"언어: {getattr(info, 'language', 'ko')}",
            "",
            "[전사 원문]",
        ]
        for seg in segments:
            lines.append(f"[{stamp(seg['start'])} - {stamp(seg['end'])}] {seg['text']}")
        txt = "\n".join(lines).rstrip() + "\n"
        txt_path.write_text(txt, encoding="utf-8")

        srt_lines = []
        for idx, seg in enumerate(segments, 1):
            srt_lines.extend([
                str(idx),
                f"{srt_stamp(seg['start'])} --> {srt_stamp(seg['end'])}",
                seg["text"],
                "",
            ])
        srt_path.write_text("\n".join(srt_lines), encoding="utf-8")

        json_path.write_text(
            json.dumps({
                "file": name,
                "day": args.day,
                "model": args.model,
                "language": getattr(info, "language", "ko"),
                "duration_seconds": getattr(info, "duration", None),
                "segments": segments,
            }, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )

        batch_parts.extend(["=" * 72, txt.strip(), ""])
        manifest["files"].append({
            "file": name,
            "duration_seconds": getattr(info, "duration", None),
            "segments": len(segments),
            "txt": txt_path.name,
            "srt": srt_path.name,
            "json": json_path.name,
        })
        print(f"TRANSCRIBED {name}: {len(segments)} segments", flush=True)

    combined = output_dir / f"{args.day}_원문전사.txt"
    combined.write_text("\n".join(batch_parts).rstrip() + "\n", encoding="utf-8")
    (output_dir / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
