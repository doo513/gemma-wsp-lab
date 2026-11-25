import copy
import unittest

from coverage_metrics import compare, contains_code, score


def fixture():
    cues = [
        {"id": "a", "code": "SIGN 42", "startMs": 1000, "endMs": 1500},
        {"id": "b", "code": "PORT 51", "startMs": 2000, "endMs": 2500},
    ]
    return {
        "protocol": {"version": 1, "videoSha256": "same"},
        "scenario": {"cues": cues},
        "model": "fixture",
        "scopeId": "epoch",
        "shareId": "share",
        "answer": {"submittedAt": 9500, "firstTextAt": 10000, "finishedAt": 12500},
        "presentation": [
            {"at": 10000 + t, "mediaMs": t, "visible": True}
            for t in range(0, 3000, 250)
        ],
        "playbackEndedAt": 13000,
        "recoveryCutoff": 14500,
        "coverage": [
            {"minute": 0, "scopeId": "epoch", "shareId": "share", "slots": [1] * 240}
        ],
        "events": [],
    }


def note(key, at, known, text):
    return {
        "id": key,
        "at": at,
        "committedAt": known,
        "shareId": "share",
        "visual": {"scopeId": "epoch", "at": at, "text": text},
    }


class CoverageMetrics(unittest.TestCase):
    def test_scope_capture_clock_and_completion_cutoff(self):
        run = fixture()
        future = note("other", 11100, 11200, "SIGN 42")
        future["visual"]["scopeId"] = "old-crop"
        pair = note("one", 11600, 12000, "ordinary scene")
        pair["visual"].update(
            changeFrom="SIGN-42", coverage={"frames": [{"at": 11250}, {"at": 11600}]}
        )
        run["events"] = [
            future,
            pair,
            note("late", 12250, 13500, "PORT 51"),
            note("too-late", 12250, 15000, "PORT 51"),
        ]
        r = score(run)
        self.assertEqual((r["eligible"], r["timely"], r["recovered"]), (2, 1, 2))
        self.assertEqual(r["cues"][0]["matchedEventIds"], ["one"])
        self.assertEqual(r["cues"][1]["matchedEventIds"], ["late"])
        self.assertIsNone(r["questionObservationAgeMs"])
        self.assertEqual(r["freshnessDuringPlayback"]["withoutRecord"], 2)
        self.assertEqual(r["freshnessDuringPlayback"]["medianMs"], 400)

    def test_unshown_hidden_and_boundary_cases_have_no_invented_denominator(self):
        run = fixture()
        run["answer"]["firstTextAt"] = 11100
        run["presentation"] = [
            f for f in run["presentation"] if not 2000 <= f["mediaMs"] < 2500
        ]
        r = score(run)
        self.assertEqual(
            [c["eligibility"] for c in r["cues"]],
            ["outside-or-crossing-reply", "not-presented"],
        )
        self.assertIsNone(r["duringReplyRecall"])
        run = fixture()
        run["presentation"][4]["visible"] = False
        self.assertEqual(score(run)["cues"][0]["eligibility"], "hidden")

    def test_stale_content_and_prefix_matches_do_not_credit_an_event(self):
        run = fixture()
        run["events"] = [
            note("previous", 9900, 9950, "SIGN 42"),
            note("longer", 11020, 12000, "SIGN 420"),
            note("progress", 12100, 12150, ""),
        ]
        self.assertFalse(contains_code("XSIGN 42", "SIGN 42"))
        self.assertEqual(score(run)["recovered"], 0)
        self.assertEqual(score(run)["freshnessDuringPlayback"]["samples"], 3)

    def test_comparison_intersects_real_reply_windows_and_rejects_a_different_clip(
        self,
    ):
        a = score(fixture())
        shorter = fixture()
        shorter["answer"]["finishedAt"] = 11600
        b = score(shorter)
        self.assertEqual(compare([a, b])["commonCueIds"], ["a"])
        bad = copy.deepcopy(b)
        bad["protocol"]["videoSha256"] = "different"
        with self.assertRaises(ValueError):
            compare([a, bad])


if __name__ == "__main__":
    unittest.main()
