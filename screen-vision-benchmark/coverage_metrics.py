"""Score capture-time evidence from the shared Chrome replay; no model or grader is required."""

import argparse
import json
import math
import re
import statistics
from itertools import pairwise
from pathlib import Path


def distribution(values):
    values = sorted(values)
    if not values:
        return {"samples": 0, "medianMs": None, "p95Ms": None}
    return {
        "samples": len(values),
        "medianMs": statistics.median(values),
        "p95Ms": values[math.ceil(len(values) * 0.95) - 1],
    }


def latest_age(views, clock):
    latest = max(
        (v["at"] for v in views if v["at"] <= clock and v["committedAt"] <= clock),
        default=None,
    )
    return None if latest is None else clock - latest


def contains_code(text, code):
    words = re.findall(r"[a-z0-9]+", code, flags=re.IGNORECASE)
    if not words:
        raise ValueError("Expected a nonempty Latin/digit visual marker")
    pattern = (
        r"(?<![a-z0-9])" + r"[\s_–—:-]*".join(map(re.escape, words)) + r"(?![a-z0-9])"
    )
    return bool(re.search(pattern, text or "", flags=re.IGNORECASE))


def read_cue(event, interval, code):
    start, end = interval
    v = event["visual"]
    frames = (v.get("coverage") or {}).get("frames", [])
    for text, at in [
        (v.get("changeFrom"), frames[0]["at"] if len(frames) >= 2 else None),
        (v.get("text"), v["at"]) if not v.get("video") else (None, None),
    ]:
        if at is not None and start <= at < end and contains_code(text, code):
            return True
    quote = v.get("quote")
    if quote and start <= quote["at"] < end and contains_code(quote["text"], code):
        return True
    clip = v.get("video")
    return bool(
        clip
        and clip["start"] < end
        and start < clip["end"]
        and contains_code(v["text"], code)
    )


def capture_counts(blocks, start, end):
    result = {
        "bins": 0,
        "received": 0,
        "image": 0,
        "same": 0,
        "videoSpan": 0,
        "skipped": 0,
        "unreviewed": 0,
        "unavailable": 0,
        "noSample": 0,
    }
    for at in range(start // 250 * 250, end, 250):
        minute = at // 60000 * 60000
        bits = blocks[minute][(at - minute) // 250] if minute in blocks else 0
        result["bins"] += 1
        if bits & 1:
            result["received"] += 1
            status = (
                "image"
                if bits & 2
                else "same"
                if bits & 4
                else "videoSpan"
                if bits & 8
                else "skipped"
                if bits & 16
                else "unreviewed"
            )
            result[status] += 1
        elif bits & 32:
            result["unavailable"] += 1
        else:
            result["noSample"] += 1
    return result


def score(run):
    spec, answer = run["scenario"], run["answer"]
    frames = run["presentation"]
    if (
        not frames
        or not answer["submittedAt"] <= answer["firstTextAt"] <= answer["finishedAt"]
    ):
        raise ValueError("Missing media presentation or a completed streamed response")
    if any(
        b["at"] < a["at"] or b["mediaMs"] < a["mediaMs"] for a, b in pairwise(frames)
    ):
        raise ValueError("The replay clock jumped or the video was seeked")
    blocks = {
        b["minute"]: b["slots"]
        for b in run["coverage"]
        if b["shareId"] == run["shareId"] and b["scopeId"] == run["scopeId"]
    }
    scoped = [
        e
        for e in run["events"]
        if e["shareId"] == run["shareId"]
        and e.get("visual")
        and e["visual"].get("scopeId") == run["scopeId"]
        and (e["visual"].get("text") or "").strip()
    ]
    views = [e for e in scoped if e["committedAt"] <= run["recoveryCutoff"]]
    stop = run["playbackEndedAt"]
    ages = [latest_age(views, t) for t in range(frames[0]["at"], stop, 1000)]
    cues = []
    for cue in spec["cues"]:
        shown = [
            i
            for i, f in enumerate(frames)
            if cue["startMs"] <= f["mediaMs"] < cue["endMs"]
        ]
        item = {
            "id": cue["id"],
            "code": cue["code"],
            "eligible": False,
            "eligibility": "not-presented",
            "recordedDuringReply": False,
            "recovered": False,
        }
        if shown:
            first, last = shown[0], shown[-1]
            start = frames[first]["at"]
            end = frames[last + 1]["at"] if last + 1 < len(frames) else stop
            visible = all(frames[i]["visible"] for i in shown)
            eligible = (
                visible
                and start < end
                and answer["firstTextAt"] <= start
                and end <= answer["finishedAt"]
            )
            matches = sorted(
                (
                    e
                    for e in views
                    if e["committedAt"] <= run["recoveryCutoff"]
                    and read_cue(e, (start, end), cue["code"])
                ),
                key=lambda e: e["committedAt"],
            )
            reason = (
                "during-reply"
                if eligible
                else "hidden"
                if not visible
                else "outside-or-crossing-reply"
            )
            item.update(
                start=start,
                end=end,
                eligible=eligible,
                eligibility=reason,
                presentedFrames=len(shown),
                capture=capture_counts(blocks, start, end),
                recordedDuringReply=eligible
                and any(e["committedAt"] <= answer["finishedAt"] for e in matches),
                recovered=bool(matches),
                matchedEventIds=[e["id"] for e in matches],
            )
        cues.append(item)
    eligible = [c for c in cues if c["eligible"]]
    timely = sum(c["recordedDuringReply"] for c in eligible)
    recovered = sum(c["recovered"] for c in eligible)
    usable = [a for a in ages if a is not None]
    return {
        "protocol": run["protocol"],
        "model": run["model"],
        "runId": run["shareId"],
        "runtime": run.get("runtime", {}),
        "cues": cues,
        "eligible": len(eligible),
        "timely": timely,
        "recovered": recovered,
        "duringReplyRecall": timely / len(eligible) if eligible else None,
        "afterGraceRecall": recovered / len(eligible) if eligible else None,
        "freshnessDuringPlayback": {
            **distribution(usable),
            "ticks": len(ages),
            "withoutRecord": len(ages) - len(usable),
        },
        "captureDuringPlayback": capture_counts(blocks, frames[0]["at"], stop),
        "questionObservationAgeMs": latest_age(views, answer["submittedAt"]),
        "actualQuestions": [
            {
                "position": name,
                "submittedAt": turn["submittedAt"],
                "ageMs": latest_age(scoped, turn["submittedAt"]),
                "captureAgeMs": turn["submittedAt"] - turn["captureAtQuestion"]
                if turn.get("captureAtQuestion") is not None
                else None,
                "inputRecordCount": len(turn.get("inputRecordKeys", [])),
                "firstTextMs": turn["firstTextAt"] - turn["submittedAt"],
            }
            for name, turn in [
                ("beforePlayback", answer),
                ("afterPlayback", run.get("followup")),
            ]
            if turn
        ],
        "firstTextMs": answer["firstTextAt"] - answer["submittedAt"],
        "captureToRecord": distribution([e["committedAt"] - e["at"] for e in views]),
    }


def compare(reports):
    if len(reports) < 2 or any(
        r["protocol"] != reports[0]["protocol"] for r in reports[1:]
    ):
        raise ValueError(
            "Compare at least two runs with identical video, cues, question and scoring settings"
        )
    common = set.intersection(
        *[{c["id"] for c in r["cues"] if c["eligible"]} for r in reports]
    )
    rows = []
    for r in reports:
        cues = [c for c in r["cues"] if c["id"] in common]
        timely = sum(c["recordedDuringReply"] for c in cues)
        recovered = sum(c["recovered"] for c in cues)
        rows.append(
            {
                "model": r["model"],
                "runId": r["runId"],
                "eligibleInRun": r["eligible"],
                "commonCues": len(cues),
                "timelyOnCommon": timely,
                "recoveredOnCommon": recovered,
                "duringReplyRecallOnCommon": timely / len(cues) if cues else None,
                "afterGraceRecallOnCommon": recovered / len(cues) if cues else None,
                "playbackFreshness": r["freshnessDuringPlayback"],
                "questionAgeMs": r["questionObservationAgeMs"],
                "actualQuestions": r["actualQuestions"],
            }
        )
    return {"commonCueIds": sorted(common), "runs": rows}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["score", "compare"])
    parser.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    documents = [json.loads(p.read_text(encoding="utf-8-sig")) for p in args.files]
    if args.action == "score" and len(documents) != 1:
        parser.error("score expects one run.json")
    print(
        json.dumps(
            score(documents[0]) if args.action == "score" else compare(documents),
            ensure_ascii=False,
            indent=2,
        )
    )
