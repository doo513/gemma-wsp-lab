"""Reconstruct AIRI inference timings without exporting messages or prompts.

With no arguments this reads only the public CSV files in the repository.
--logs <dir> rebuilds the derived CSV for this study from the original two logs.
The server clock is relative. Match strictly by request window, completion time
and exact aggregate uncached prompt-token counts. Reject ambiguous restarts.
"""
import argparse
import csv
import json
import math
import re
from collections import defaultdict
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parents[1] / "docs" / "agent-runtime"
RESULTS = DOCS / "2026-12-24-performance"
OLD = DOCS / "2026-12-23-interim"
NEW = DOCS / "2026-12-24-study"
TIMING = re.compile(
    r"^(\d+)\.(\d+)\.(\d+)\.(\d+).*?slot print_timing: id\s+(\d+) \| task (\d+) "
    r"\|\s+(prompt eval|eval|total) time\s*=\s*([\d.]+) ms /\s+(\d+) tokens"
)


def read_csv(path):
    with path.open(encoding="utf-8-sig", newline="") as f:
        return list(csv.DictReader(f))


def questions(folder, mode):
    return read_csv(next(folder.glob(mode + "*-questions.csv")))


def server_sessions(path):
    sessions = []
    with path.open(encoding="utf-8", errors="replace") as f:
        for line in f:
            if "server_run_i: model loaded" in line:
                sessions.append(defaultdict(dict))
            m = TIMING.match(line)
            if not m or not sessions:
                continue
            mm, ss, ms, _, lane, task, op, duration, count = m.groups()
            event = sessions[-1][(int(lane), task)]
            event["end"] = int(mm)*60000 + int(ss)*1000 + int(ms)
            event[op] = float(duration)
            event[op+"_tokens"] = int(count)
    return [s for s in sessions if s]


def align(rows, sessions):
    """Allow small scheduling jitter. No cross-restart stitching or imputation."""
    options = []
    for session in sessions:
        stages = [r for (lane, _), r in session.items() if lane == 0 and "total" in r]
        for anchor in stages:
            offset = rows[0]["at"] - anchor["end"]
            joined = []
            for r in rows:
                window = [s for s in stages if r["started"] <= offset+s["end"] <= r["at"]+25]
                if not window or abs(window[-1]["end"] + offset - r["at"]) > 50:
                    break
                if r.get("planTokens") and (len(window) < 2 or
                                            window[0]["prompt eval_tokens"] > r["planTokens"]):
                    break
                if sum(s["prompt eval_tokens"] for s in window) != r["tokens"]-r["cached"]:
                    break
                joined.append(window)
            if len(joined) == len(rows):
                options.append((offset, session, joined))
    if len(options) != 1:
        raise ValueError(f"Expected a unique server session, found {len(options)}")
    return options[0]


def collect(logs):
    sessions = server_sessions(logs / "llama-server.log")
    with (logs / "agent-metrics.jsonl").open(encoding="utf-8") as f:
        metrics = [json.loads(line) for line in f if line.strip()]
    completed = [r for r in metrics if r.get("lane") == 0 and "started" in r]
    results = []
    for version, folder in [("0.2.1", OLD), ("0.3.0", NEW), ("0.3.2", None)]:
        targets = []
        if folder:
            for mode in ["live", "vod"]:
                for q in questions(folder, mode):
                    if q["failed"] == "True":
                        continue
                    one, = [r for r in completed if str(r["readSeq"]) == q["readSeq"]
                            and 0 <= int(q["at"]) - r["at"] < 1500]
                    targets.append((mode, int(q["minute"]), one))
        else:
            # Single post-patch retrieval test, not part of either timed run.
            one, = [r for r in completed if r["at"] == 1798041370165]
            targets.append(("spot", 0, one))
        offset, session, calls = align([r for _, _, r in targets], sessions)
        for (mode, minute, r), stages in zip(targets, calls):
            planner = stages[0] if r.get("planTokens") else None
            results.append({
                "version": version, "mode": mode, "minute": minute,
                "app_ms": r["elapsedMs"], "first_ms": r["firstMs"],
                "passes": len(stages), "prompt_tokens_sum": r["tokens"],
                "cached_sum": r["cached"], "planner_ms": planner["total"] if planner else 0,
                "planner_out": planner["eval_tokens"] if planner else 0,
                "last_out": stages[-1]["eval_tokens"],
                "prefill_ms": round(sum(s["prompt eval"] for s in stages), 2),
                "decode_ms": round(sum(s["eval"] for s in stages), 2),
                "end_delta_ms": stages[-1]["end"] + offset - r["at"],
            })
        if version == "0.3.2":
            gate = []
            for o in read_csv(NEW / "patch-032-frames.csv"):
                if not o["event"]:
                    continue
                one, = [r for r in metrics if r.get("event") and r["at"] == int(o["at"])
                        and r.get("lane") == 1 and r["event"] == int(o["event"])]
                stages = [s for (lane, _), s in session.items() if lane == 1 and
                          one["started"] <= offset + s["end"] <= one["at"] + 25]
                if (len(stages) != one["calls"] or abs(stages[-1]["end"] + offset - one["at"]) > 50
                        or sum(s["prompt eval_tokens"] for s in stages) != one["tokens"]-one["cached"]):
                    raise ValueError("Unmatched observer timing")
                gate.append(dict(media_ms=one["mediaPosMs"], passes=len(stages),
                                 decision_ms=stages[0]["total"] if one["visualDecision"] else 0,
                                 observation_ms=one["elapsedMs"], image=int(one["frameReturned"])))
    RESULTS.mkdir(exist_ok=True)
    for path, records in (("model-stages.csv", results), ("observer-stages.csv", gate)):
        with (RESULTS / path).open("w", encoding="utf-8", newline="") as f:
            writer = csv.DictWriter(f, fieldnames=records[0].keys(), lineterminator="\n")
            writer.writeheader()
            writer.writerows(records)


def report():
    rows = read_csv(RESULTS / "model-stages.csv")
    for version, folder in [("0.2.1", OLD), ("0.3.0", NEW)]:
        for mode in ["live", "vod"]:
            qs = questions(folder, mode)
            costs = [r for r in rows if r["version"] == version and r["mode"] == mode]
            if [r["minute"] for r in costs] != [q["minute"] for q in qs if q["failed"] != "True"]:
                raise ValueError("Missing completed questions")
            common = costs[:3] if mode == "vod" else costs
            print(version, mode, "common completed", len(common),
                  "first p50", median(int(r["first_ms"]) for r in common),
                  "passes", sum(int(r["passes"]) for r in common),
                  "sum prompt", sum(int(r["prompt_tokens_sum"]) for r in common),
                  "uncached", sum(int(r["prompt_tokens_sum"])-int(r["cached_sum"]) for r in common))
    new = [r for r in rows if r["version"] == "0.3.0"]
    print("0.3.0 planner p50", median(float(r["planner_ms"]) for r in new),
          "share", round(sum(float(r["planner_ms"]) for r in new) / sum(int(r["app_ms"]) for r in new), 4))
    for field in ["app_ms", "prefill_ms", "decode_ms", "planner_ms", "passes"]:
        print(field, round(sum(float(r[field]) for r in new), 2))
    gate = read_csv(RESULTS / "observer-stages.csv")
    t = [float(r["decision_ms"]) for r in gate if float(r["decision_ms"])]
    print("0.3.2 observer samples", len(gate), "decisions", len(t), "image", sum(int(r["image"]) for r in gate),
          "decision p50", median(t), "sum", round(sum(t), 2),
          "observation sum", sum(int(r["observation_ms"]) for r in gate))
    # Replay only the 1x, unseeked VOD. Live and player clocks have different origins.
    beats = read_csv(NEW / "vod-beats.csv")
    zero = int(beats[0]["at"]) - int(beats[0]["positionMs"])
    drift = max(abs(int(r["at"]) - int(r["positionMs"]) - zero) for r in beats)
    if drift > 50:
        raise ValueError("Player position drifted; do not use a single clock origin")
    vod = read_csv(NEW / "vod-observations.csv")
    for field in ("started", "at"):
        age = sorted(int(r[field]) - zero - int(r["mediaPosMs"]) for r in vod)
        print("VOD age ms", field, "p50", median(age), "p95", age[math.ceil(.95*len(age))-1],
              "max", max(age), "clock drift up to", drift)
    for mode in ("live", "vod"):
        obs = read_csv(NEW / (mode + "-observations.csv"))
        speech = read_csv(NEW / (mode + "-speech.csv"))
        length = int(read_csv(NEW / (mode + "-beats.csv"))[-1]["elapsedMs"])
        print(mode, "projected minutes for 4096 records (excluding other events)",
              round(4096*length / (len(obs)+len(speech)) / 60000, 1))
    print("max absolute alignment residual ms", max(abs(int(r["end_delta_ms"])) for r in rows))
    print("0.3.0 display vs completion within 1 ms",
          sum(abs(int(r["app_ms"])-int(r["first_ms"])) <= 1 for r in new))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--logs", type=Path, help="original local study logs (optional)")
    args = parser.parse_args()
    if args.logs:
        collect(args.logs)
    report()
