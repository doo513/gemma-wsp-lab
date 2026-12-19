"""Standalone local Gemma 4 E4B multimodal input & temporal-order evaluator.

Runs on local RTX 4060 via the exact llama-server.exe & Gemma 4 E4B Q4_K_M flags
used by airi-companion (zero new models, zero cloud calls):
  1) Forward vs Reverse temporal order test ([t0,t1,t2,t3] vs [t3,t2,t1,t0],
     both multi-image and 2x2 numbered grid, pure visual without audio).
  2) 4-Arm Input Comparison across 24 questions (8 clips x 3 Qs: 행동/순서/인과):
     - A: 1-2 frames (1024px) + 6s WAV (current airi-companion)
     - B: 4 frames (768px, 1 FPS) + 6s WAV
     - C: 2x2 grid (1024px single image of same 4 timestamps) + 6s WAV
     - D_A / D_C: Arm A or C + clean local Whisper (ggml-small-q5_1.bin) transcript
  3) Automatically dumps exact JPEG(s), WAV, prompt, and raw response for every
     failed item into failures/<arm>/<item_id>/ for visual root-cause inspection.
"""

import argparse
import base64
import io
import json
import os
import re
import subprocess
import sys
import time
import wave
from pathlib import Path
from statistics import median

import cv2
import numpy as np
import requests
from PIL import Image, ImageDraw

LLAMA_SERVER = Path(
    r"C:\Users\doo33\OneDrive\문서\ChatGPT\personal_mento\screen-vision-benchmark\artifacts\runtime\cuda\llama-server.exe"
)
GEMMA_DIR = Path(
    r"C:\Users\doo33\.cache\huggingface\hub\models--unsloth--gemma-4-E4B-it-GGUF\snapshots\bfc15c382204943c3a8fff0c750b94ae2364d7a3"
)
GEMMA_MODEL = GEMMA_DIR / "gemma-4-E4B-it-Q4_K_M.gguf"
GEMMA_MMPROJ = GEMMA_DIR / "mmproj-BF16.gguf"
PORT = 9933
BASE_URL = f"http://127.0.0.1:{PORT}/v1"

SYSTEM_PROMPT = (
    "너는 영상을 함께 보며 질문에 정확하고 간결하게 답하는 한국어 어시스턴트다.\n"
    "주어진 이미지(시간 순서대로 배치됨)와 오디오(또는 자막/전사)에서 실제로 확인된 사실만 근거로 1~2문장으로 명확히 답해라.\n"
    "추측하거나 없는 내용을 지어내지 마라."
)

ORDER_SYSTEM_PROMPT = (
    "너는 연속된 4개 장면의 시간 순서를 판별하는 평가기다.\n"
    "이미지들은 시간 순서(1번→2번→3번→4번, 왼쪽 위→오른쪽 위→왼쪽 아래→오른쪽 아래)로 주어졌다.\n"
    "반드시 '먼저: A / 나중: B' 또는 '먼저: B / 나중: A' 형식으로 첫 줄에 답하고, 근거를 짧게 1문장 적어라."
)


def start_llama_server(log_path: Path):
    cmd = [
        str(LLAMA_SERVER),
        "-m", str(GEMMA_MODEL),
        "--mmproj", str(GEMMA_MMPROJ),
        "--host", "127.0.0.1",
        "--port", str(PORT),
        "-c", "6144",
        "-np", "1",
        "--cache-type-k", "q8_0",
        "--cache-type-v", "q8_0",
        "--flash-attn", "on",
        "--fit", "on",
        "-kvu",
        "--reasoning", "off",
        "--reasoning-budget", "0",
        "--image-min-tokens", "140",
        "--image-max-tokens", "560",
    ]
    log_file = open(log_path, "w", encoding="utf-8", errors="ignore")
    proc = subprocess.Popen(
        cmd,
        stdout=log_file,
        stderr=subprocess.STDOUT,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
    )
    deadline = time.time() + 90
    while time.time() < deadline:
        if proc.poll() is not None:
            log_file.close()
            raise RuntimeError(f"llama-server exited early (code {proc.returncode}). Check {log_path}")
        try:
            r = requests.get(f"http://127.0.0.1:{PORT}/health", timeout=2)
            if r.status_code == 200:
                return proc, log_file
        except Exception:
            pass
        time.sleep(0.5)
    proc.terminate()
    log_file.close()
    raise RuntimeError("llama-server health timeout")


def extract_frame_rgb(mp4_path: str, sec: float) -> Image.Image:
    cap = cv2.VideoCapture(mp4_path)
    fps = cap.get(cv2.CAP_PROP_FPS) or 30.0
    total = cap.get(cv2.CAP_PROP_FRAME_COUNT) or 0
    max_s = max(0.2, (total / fps) - 0.15) if fps > 0 and total > 0 else sec
    t = max(0.05, min(sec, max_s))
    cap.set(cv2.CAP_PROP_POS_MSEC, t * 1000.0)
    ok, frame = cap.read()
    cap.release()
    if not ok or frame is None:
        raise RuntimeError(f"Failed reading frame at {t}s from {mp4_path}")
    return Image.fromarray(cv2.cvtColor(frame, cv2.COLOR_BGR2RGB))


def resize_bilinear(im: Image.Image, max_edge: int) -> Image.Image:
    w, h = im.size
    scale = min(1.0, max_edge / max(w, h))
    nw, nh = max(2, round(w * scale)), max(2, round(h * scale))
    if (nw, nh) == (w, h):
        return im
    return im.resize((nw, nh), Image.Resampling.BILINEAR)


def encode_jpeg_bytes(im: Image.Image, quality: int = 85) -> bytes:
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=quality)
    return buf.getvalue()


def make_2x2_grid(images: list[Image.Image], max_edge: int = 1024) -> Image.Image:
    assert len(images) == 4
    w0, h0 = images[0].size
    cell_max = max_edge // 2
    scale = min(1.0, cell_max / max(w0, h0))
    cw, ch = max(2, round(w0 * scale)), max(2, round(h0 * scale))
    gap = 4
    canvas = Image.new("RGB", (cw * 2 + gap, ch * 2 + gap), (16, 16, 16))
    draw = ImageDraw.Draw(canvas)
    positions = [(0, 0), (cw + gap, 0), (0, ch + gap), (cw + gap, ch + gap)]
    for idx, (im, (px, py)) in enumerate(zip(images, positions), start=1):
        resized = im.resize((cw, ch), Image.Resampling.BILINEAR)
        canvas.paste(resized, (px, py))
        # High-contrast corner sequence badge (1, 2, 3, 4)
        draw.rectangle([px + 4, py + 4, px + 30, py + 28], fill=(0, 0, 0))
        draw.text((px + 12, py + 9), str(idx), fill=(255, 235, 60))
    return canvas


def slice_wav_bytes(wav_path: str, start_s: float, end_s: float) -> bytes | None:
    if not wav_path or not Path(wav_path).is_file():
        return None
    with wave.open(wav_path, "rb") as wf:
        rate = wf.getframerate()
        nch = wf.getnchannels()
        sw = wf.getsampwidth()
        total_frames = wf.getnframes()
        s_idx = max(0, int(start_s * rate))
        e_idx = min(total_frames, int(end_s * rate))
        if e_idx - s_idx < int(0.4 * rate):
            return None
        wf.setpos(s_idx)
        raw = wf.readframes(e_idx - s_idx)
    # Check if clip has any audible energy (same floor as airi-companion)
    samples = np.frombuffer(raw, dtype=np.int16)
    if len(samples) == 0 or float(np.sqrt(np.mean(samples.astype(np.float64) ** 2))) < 25.0:
        return None
    out = io.BytesIO()
    with wave.open(out, "wb") as wf:
        wf.setnchannels(nch)
        wf.setsampwidth(sw)
        wf.setframerate(rate)
        wf.writeframes(raw)
    return out.getvalue()


def frames_are_nearly_identical(im_a: Image.Image, im_b: Image.Image) -> bool:
    a = np.asarray(im_a.resize((64, 36)), dtype=np.int16)
    b = np.asarray(im_b.resize((64, 36)), dtype=np.int16)
    mad = float(np.mean(np.abs(a - b)))
    return mad < 4.0


def query_gemma(system_prompt: str, jpeg_list: list[bytes], wav_bytes: bytes | None, user_text: str, max_tokens: int = 120):
    parts = []
    for jb in jpeg_list:
        b64 = base64.b64encode(jb).decode("ascii")
        parts.append({"type": "image_url", "image_url": {"url": f"data:image/jpeg;base64,{b64}"}})
    if wav_bytes:
        ab64 = base64.b64encode(wav_bytes).decode("ascii")
        parts.append({"type": "input_audio", "input_audio": {"data": ab64, "format": "wav"}})
    parts.append({"type": "text", "text": user_text})

    body = {
        "model": "gemma-4-E4B-it-Q4_K_M",
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": parts},
        ],
        "stream": False,
        "cache_prompt": True,
        "temperature": 0.15,
        "repeat_penalty": 1.08,
        "max_tokens": max_tokens,
        "reasoning_budget_tokens": 0,
        "chat_template_kwargs": {"enable_thinking": False},
    }
    t0 = time.perf_counter()
    resp = requests.post(f"{BASE_URL}/chat/completions", json=body, timeout=60)
    wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)
    resp.raise_for_status()
    data = resp.json()
    content = (data.get("choices", [{}])[0].get("message", {}).get("content") or "").strip()
    timings = data.get("timings") or {}
    usage = data.get("usage") or {}
    return {
        "reply": content,
        "wall_ms": wall_ms,
        "prompt_ms": round(float(timings.get("prompt_ms") or 0.0), 1),
        "eval_ms": round(float(timings.get("predicted_ms") or 0.0), 1),
        "prompt_tokens": int(usage.get("prompt_tokens") or timings.get("prompt_n") or 0),
        "cached_tokens": int(timings.get("cache_n") or 0),
        "eval_tokens": int(timings.get("predicted_n") or usage.get("completion_tokens") or 0),
    }


def parse_ab_order(text: str):
    # Look for "먼저: A ... 나중: B" or "먼저: B ... 나중: A"
    m_first = re.search(r"먼저\s*[:：]?\s*([ABab])\b", text)
    m_second = re.search(r"나중\s*[:：]?\s*([ABab])\b", text)
    if m_first and m_second:
        return m_first.group(1).upper(), m_second.group(1).upper()
    m_arrow = re.search(r"\b([ABab])\s*(?:->|→|다음에|이후|후에)\s*([ABab])\b", text)
    if m_arrow:
        return m_arrow.group(1).upper(), m_arrow.group(2).upper()
    if m_first:
        f = m_first.group(1).upper()
        return f, ("B" if f == "A" else "A")
    return None, None


def heuristic_grade(reply: str, q_item: dict) -> tuple[bool, str]:
    low = reply.lower()
    # Reject explicit disqualifiers
    for bad in q_item.get("reject_any", []):
        if bad.lower() in low:
            return False, f"hit_reject:{bad}"
    # Every required concept group must have at least one synonym matched
    groups = q_item.get("must_match_groups", [])
    matched_groups = 0
    missing = []
    for grp in groups:
        if any(tok.lower() in low for tok in grp):
            matched_groups += 1
        else:
            missing.append("/".join(grp[:2]))
    min_req = q_item.get("min_groups", len(groups))
    ok = matched_groups >= min_req
    reason = "pass" if ok else f"missing:{','.join(missing)}"
    return ok, reason


def dump_failure(out_dir: Path, arm: str, item_id: str, jpegs: list[bytes], wav_bytes: bytes | None, payload_meta: dict):
    d = out_dir / "failures" / arm / item_id
    d.mkdir(parents=True, exist_ok=True)
    for idx, jb in enumerate(jpegs, start=1):
        (d / f"frame_{idx}.jpg").write_bytes(jb)
    if wav_bytes:
        (d / "audio.wav").write_bytes(wav_bytes)
    (d / "snapshot.json").write_text(json.dumps(payload_meta, ensure_ascii=False, indent=2), encoding="utf-8")


def collect_whisper_window(clip_meta: dict, start_s: float, end_s: float) -> str:
    segs = clip_meta.get("whisper_ko") or []
    lines = []
    for s in segs:
        if s["t1"] >= start_s and s["t0"] <= end_s:
            txt = s["text"].strip()
            if txt and txt not in lines:
                lines.append(txt)
    return " / ".join(lines[-5:])


def run_eval(dataset_path: Path, inspected_path: Path, out_dir: Path):
    dataset = json.loads(dataset_path.read_text(encoding="utf-8"))
    inspected_list = json.loads(inspected_path.read_text(encoding="utf-8"))
    inspected_map = {x["id"]: x for x in inspected_list}

    out_dir.mkdir(parents=True, exist_ok=True)
    server_log = out_dir / "eval_llama_server.log"
    print("Starting local llama-server (Gemma 4 E4B Q4_K_M)...", flush=True)
    proc, log_file = start_llama_server(server_log)
    try:
        # 1 warm-up turn so cold shader/graph init never skews measurements
        first_clip = inspected_map[dataset["clips"][0]["id"]]
        warm_im = resize_bilinear(extract_frame_rgb(first_clip["mp4"], 1.0), 768)
        _ = query_gemma(SYSTEM_PROMPT, [encode_jpeg_bytes(warm_im)], None, "준비 확인: 한 단어로 답해라.", max_tokens=10)
        print("Server warm-up complete.\n", flush=True)

        # =====================================================================
        # EXPERIMENT 1: Forward vs Reverse Temporal Order (Multi-frame & 2x2 Grid)
        # =====================================================================
        print("=== EXPERIMENT 1: FORWARD vs REVERSE TEMPORAL ORDER ===", flush=True)
        order_results = []
        for clip in dataset["clips"]:
            cid = clip["id"]
            cm = inspected_map[cid]
            ot = clip["order_test"]
            ts = ot["timestamps"]  # 4 ascending timestamps [t0, t1, t2, t3]
            raw_frames = [extract_frame_rgb(cm["mp4"], t) for t in ts]
            q_text = (
                f"다음 4장(또는 2x2 격자 1→2→3→4)은 시간 순서대로 놓여 있다.\n"
                f"A: {ot['event_a']}\n"
                f"B: {ot['event_b']}\n"
                f"A와 B 중 어느 것이 먼저 나오고 어느 것이 나중에 나왔는가? 반드시 '먼저: A / 나중: B' 또는 '먼저: B / 나중: A'로 답해라."
            )

            for fmt in ["multi4_768", "grid2x2_1024"]:
                for direction in ["forward", "reverse"]:
                    seq_imgs = raw_frames if direction == "forward" else list(reversed(raw_frames))
                    expected = ("A", "B") if direction == "forward" else ("B", "A")
                    if fmt == "multi4_768":
                        jpegs = [encode_jpeg_bytes(resize_bilinear(im, 768)) for im in seq_imgs]
                    else:
                        jpegs = [encode_jpeg_bytes(make_2x2_grid(seq_imgs, 1024))]
                    res = query_gemma(ORDER_SYSTEM_PROMPT, jpegs, None, q_text, max_tokens=64)
                    got = parse_ab_order(res["reply"])
                    ok = got == expected
                    rec = {
                        "clip_id": cid,
                        "category": clip["category"],
                        "format": fmt,
                        "direction": direction,
                        "timestamps": ts if direction == "forward" else list(reversed(ts)),
                        "expected": expected,
                        "parsed": got,
                        "correct": ok,
                        **res,
                    }
                    order_results.append(rec)
                    if not ok:
                        dump_failure(
                            out_dir,
                            f"order_{fmt}",
                            f"{cid}_{direction}",
                            jpegs,
                            None,
                            {"prompt": q_text, **rec},
                        )
                fwd = order_results[-2]
                rev = order_results[-1]
                both = fwd["correct"] and rev["correct"]
                print(
                    f"  [{fmt:12s}] {cid:16s} | fwd={fwd['correct']}({fwd['parsed']}) rev={rev['correct']}({rev['parsed']}) "
                    f"-> FLIP_OK={both} | wall={fwd['wall_ms']:.0f}/{rev['wall_ms']:.0f}ms",
                    flush=True,
                )

        # =====================================================================
        # EXPERIMENT 2: 4-Arm Input Comparison (A, B, C, D_A, D_C) on 24 Qs
        # =====================================================================
        print("\n=== EXPERIMENT 2: 4-ARM INPUT COMPARISON (24 QUESTIONS) ===", flush=True)
        arms = ["A_cur_1_2f_1024", "B_4f_768_1fps", "C_grid2x2_1024", "D_A_whisper", "D_C_whisper"]
        qa_results = {a: [] for a in arms}

        for arm in arms:
            print(f"\n--- Running Arm: {arm} ---", flush=True)
            for clip in dataset["clips"]:
                cid = clip["id"]
                cm = inspected_map[cid]
                for q_idx, q in enumerate(clip["questions"], start=1):
                    end_s = float(q["event_end_s"])
                    wav_start = max(0.0, end_s - 6.0)
                    wav_bytes = slice_wav_bytes(cm["wav"], wav_start, end_s)

                    # Frame timestamps per arm
                    if arm in ("A_cur_1_2f_1024", "D_A_whisper"):
                        t_prev = max(0.1, end_s - 3.5)
                        im_prev = resize_bilinear(extract_frame_rgb(cm["mp4"], t_prev), 1024)
                        im_now = resize_bilinear(extract_frame_rgb(cm["mp4"], end_s), 1024)
                        if frames_are_nearly_identical(im_prev, im_now):
                            jpegs = [encode_jpeg_bytes(im_now)]
                            frame_ts = [round(end_s, 2)]
                        else:
                            jpegs = [encode_jpeg_bytes(im_prev), encode_jpeg_bytes(im_now)]
                            frame_ts = [round(t_prev, 2), round(end_s, 2)]
                    else:
                        # 4 fixed-interval 1 FPS timestamps ending at end_s
                        t4 = [round(max(0.1, end_s - d), 2) for d in (3.0, 2.0, 1.0, 0.0)]
                        ims4 = [extract_frame_rgb(cm["mp4"], t) for t in t4]
                        frame_ts = t4
                        if arm == "B_4f_768_1fps":
                            jpegs = [encode_jpeg_bytes(resize_bilinear(im, 768)) for im in ims4]
                        else:
                            # C_grid2x2_1024 or D_C_whisper
                            jpegs = [encode_jpeg_bytes(make_2x2_grid(ims4, 1024))]

                    user_blocks = []
                    if arm in ("C_grid2x2_1024", "D_C_whisper"):
                        user_blocks.append("[안내] 이미지는 1초 간격 4시점을 1→2→3→4(좌상→우상→좌하→우하) 순서로 묶은 2x2 격자다.")
                    whisper_text = ""
                    if arm in ("D_A_whisper", "D_C_whisper"):
                        whisper_text = collect_whisper_window(cm, max(0.0, end_s - 10.0), end_s + 0.5)
                        if whisper_text:
                            user_blocks.append(f"[음성 전사(Whisper)] {whisper_text}")
                    user_blocks.append(f"질문: {q['question']}")
                    prompt_text = "\n".join(user_blocks)

                    res = query_gemma(SYSTEM_PROMPT, jpegs, wav_bytes, prompt_text, max_tokens=110)
                    ok, grade_reason = heuristic_grade(res["reply"], q)
                    rec = {
                        "item_id": f"{cid}_q{q_idx}_{q['type']}",
                        "clip_id": cid,
                        "category": clip["category"],
                        "q_type": q["type"],
                        "question": q["question"],
                        "answer_gt": q["answer_gt"],
                        "frame_ts": frame_ts,
                        "num_images": len(jpegs),
                        "audio_attached": wav_bytes is not None,
                        "whisper_text": whisper_text,
                        "auto_correct": ok,
                        "grade_reason": grade_reason,
                        **res,
                    }
                    qa_results[arm].append(rec)
                    if not ok:
                        dump_failure(
                            out_dir,
                            arm,
                            rec["item_id"],
                            jpegs,
                            wav_bytes,
                            {"prompt": prompt_text, **rec},
                        )
                    mark = "OK" if ok else "FAIL"
                    print(
                        f"  [{mark:4s}] {rec['item_id']:24s} | {res['wall_ms']:6.0f}ms (pp={res['prompt_ms']:5.0f} ev={res['eval_ms']:4.0f} tok={res['prompt_tokens']:4d}) | {res['reply'][:62]}",
                        flush=True,
                    )

        # Aggregate summary
        summary = {"order_summary": {}, "arm_summary": {}}
        for fmt in ["multi4_768", "grid2x2_1024"]:
            sub = [r for r in order_results if r["format"] == fmt]
            fwd_ok = sum(1 for r in sub if r["direction"] == "forward" and r["correct"])
            rev_ok = sum(1 for r in sub if r["direction"] == "reverse" and r["correct"])
            by_clip = {}
            for r in sub:
                by_clip.setdefault(r["clip_id"], {})[r["direction"]] = r["correct"]
            flip_ok = sum(1 for v in by_clip.values() if v.get("forward") and v.get("reverse"))
            summary["order_summary"][fmt] = {
                "clips": len(by_clip),
                "forward_acc": f"{fwd_ok}/{len(by_clip)}",
                "reverse_acc": f"{rev_ok}/{len(by_clip)}",
                "strict_flip_acc": f"{flip_ok}/{len(by_clip)}",
                "strict_flip_pct": round(100.0 * flip_ok / max(1, len(by_clip)), 1),
                "median_wall_ms": round(median([r["wall_ms"] for r in sub]), 1),
            }

        for arm in arms:
            rows = qa_results[arm]
            n = len(rows)
            correct = sum(1 for r in rows if r["auto_correct"])
            walls = sorted(r["wall_ms"] for r in rows)
            by_type = {}
            for qt in ["행동", "순서", "인과"]:
                t_rows = [r for r in rows if r["q_type"] == qt]
                by_type[qt] = f"{sum(1 for r in t_rows if r['auto_correct'])}/{len(t_rows)}"
            by_cat = {}
            for cat in sorted(set(r["category"] for r in rows)):
                c_rows = [r for r in rows if r["category"] == cat]
                by_cat[cat] = f"{sum(1 for r in c_rows if r['auto_correct'])}/{len(c_rows)}"
            summary["arm_summary"][arm] = {
                "correct": correct,
                "total": n,
                "acc_pct": round(100.0 * correct / max(1, n), 1),
                "median_wall_ms": round(median(walls), 1),
                "p95_wall_ms": round(walls[int(0.95 * (n - 1))], 1),
                "mean_prompt_ms": round(sum(r["prompt_ms"] for r in rows) / max(1, n), 1),
                "mean_prompt_tokens": round(sum(r["prompt_tokens"] for r in rows) / max(1, n), 1),
                "by_type": by_type,
                "by_category": by_cat,
            }

        full_out = {
            "summary": summary,
            "order_results": order_results,
            "qa_results": qa_results,
        }
        (out_dir / "eval_results.json").write_text(json.dumps(full_out, ensure_ascii=False, indent=2), encoding="utf-8")
        print("\n=== SUMMARY ===", flush=True)
        print(json.dumps(summary, ensure_ascii=False, indent=2), flush=True)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
        log_file.close()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dataset", required=True)
    parser.add_argument("--inspected", required=True)
    parser.add_argument("--out-dir", required=True)
    args = parser.parse_args()
    run_eval(Path(args.dataset), Path(args.inspected), Path(args.out_dir))


if __name__ == "__main__":
    main()
