"""Contract examples in an isolated in-memory database, never the AIRI profile."""
import json
import sqlite3
import unittest
from copy import deepcopy
from pathlib import Path

from jsonschema import Draft202012Validator, ValidationError

ROOT = Path(__file__).resolve().parent
def load(name):
    return (ROOT / name).read_text(encoding="utf-8")

schema = json.loads(load("record.schema.json"))
Draft202012Validator.check_schema(schema)
validate = Draft202012Validator(schema).validate
examples = [json.loads(line) for line in load("examples.jsonl").splitlines()]
rows = {r["id"]: r for r in examples}
ddl, read = load("reference.sql"), load("read.sql")


def append(db, r, *, approval=False):
    """The approval flag represents an independent host decision in this fixture."""
    validate(r)
    body = json.dumps(r, sort_keys=True, ensure_ascii=False, allow_nan=False)
    old = db.execute("SELECT seq,body FROM record WHERE id=?", (r["id"],)).fetchone()
    if old:
        if old[1] != body:
            raise ValueError("ID conflict")
        return old[0]

    def get(parent):
        res = db.execute("SELECT body FROM record WHERE id=?", (parent,)).fetchone()
        if not res:
            raise ValueError("missing reference")
        row = json.loads(res[0])
        if row["scope"]["sessionId"] != r["scope"]["sessionId"]:
            raise ValueError("foreign thread")
        return row

    kind, data = r["kind"], r["data"]
    refs = [get(p) for p in r["refs"]]
    if "replaces" in r:
        prior = get(r["replaces"])
        if kind != prior["kind"] or r["scope"] != prior["scope"]:
            raise ValueError("replacement scope")
        for field in ("channel", "key", "subject", "field"):
            if prior["data"].get(field) != data.get(field):
                raise ValueError("different target")
    if kind in ("observation", "summary"):
        allowed = {"input"} if kind == "observation" else {"input", "observation"}
        if any(p["scope"] != r["scope"] or p["kind"] not in allowed for p in refs):
            raise ValueError("invalid evidence")
        pos = r["time"].get("position")
        if pos is not None:
            for p in refs:
                basis = p["time"].get("position")
                if not basis or pos["axis"] != basis["axis"]:
                    raise ValueError("wrong time axis")
                if not pos["startMs"] <= basis["startMs"] < pos.get("endMs", pos["startMs"]+1):
                    raise ValueError("wrong evidence time")
    if kind == "note":
        if any(p["producer"] != "user" or p["kind"] != "message" for p in refs):
            raise ValueError("not a user statement")
        if data["decision"] in ("approved", "revoked") and not approval:
            raise ValueError("host decision required")
        if data["decision"] == "revoked" and (
            "replaces" not in r or prior["data"]["decision"] != "approved"
        ):
            raise ValueError("revocation must target the approval")
    with db:
        seq = db.execute("INSERT INTO record(body) VALUES(?)", (body,)).lastrowid
        if kind == "input" and data["channel"] == "frame":
            db.execute("INSERT INTO asset VALUES(?,?,'available')", (data["assetId"], r["id"]))
    return seq


class MemoryContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.initial = sqlite3.connect(":memory:")
        cls.initial.executescript(ddl)
        cls.seq = {r["id"]: append(cls.initial, r, approval=r["id"] == "n2") for r in examples}

    @classmethod
    def tearDownClass(cls):
        cls.initial.close()

    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.initial.backup(self.db)
        self.db.execute("PRAGMA foreign_keys=ON")

    def ids(self, **override):
        args = dict(session="chat-A", run="watch-1", source="video-A", gen=1,
                    axis="media", start=0, stop=60000, term="", cutoff=10000, kind="observation")
        args.update(override)
        if args["start"] >= args["stop"]:
            raise ValueError("empty range")
        return [r[1] for r in self.db.execute(read, args)]

    def test_input_shape_and_integrity(self):
        self.assertEqual(len(self.seq), len(examples))
        self.assertEqual(self.db.execute("PRAGMA foreign_key_check").fetchall(), [])
        self.assertEqual(len(set(r["kind"] for r in examples)), 8)
        self.assertNotIn("position", rows["ui1"]["time"])
        self.assertNotIn("runId", rows["q3"]["scope"])

    def test_late_frame_and_frozen_question(self):
        before = self.ids(cutoff=self.seq["q1"] - 1, stop=17001)
        after = self.ids(cutoff=self.seq["q2"] - 1, stop=17001)
        self.assertEqual(before, ["o10", "o16"])
        self.assertEqual(after, ["o10", "o12", "o16"])
        self.assertEqual([rows[k]["data"]["value"] for k in after], [False, True, False])
        self.assertEqual(before[-1], after[-1])

    def test_time_term_and_interval(self):
        self.assertEqual(self.ids(start=11000, stop=16000, term="켜져"), ["o12"])
        self.assertEqual(self.ids(start=11000, stop=16000, term="없음"), [])
        self.assertEqual(self.ids(kind="input", start=14000, stop=14600, term="잠깐"), ["c2"])
        self.assertEqual(self.ids(kind="input", start=14600, stop=16000), [])

    def test_correction_as_of(self):
        self.assertEqual(self.ids(kind="input", cutoff=self.seq["c1"], term="스위치"), ["c1"])
        self.assertEqual(self.ids(kind="input", term="스위치"), ["c2"])
        self.assertEqual(self.ids(kind="gap"), ["g1"])

    def test_other_coordinate_spaces(self):
        for key, other in dict(session="chat-B", run="watch-2", source="video-B", gen=2, axis="watch").items():
            self.assertEqual(self.ids(**{key: other}), [])

    def test_stale_summary_is_suppressed(self):
        fix = deepcopy(rows["o12"])
        fix.update(id="o12b", replaces="o12")
        fix["data"].update(value=False, text="판독 정정", basis="uncertain")
        fix["time"]["recordedAtMs"] += 30000
        append(self.db, fix)
        self.assertEqual(self.ids(kind="summary", cutoff=self.seq["a5"]), ["s1"])
        self.assertEqual(self.ids(kind="summary"), [])
        self.assertEqual(self.ids(), ["o10", "o12b", "o16"])

    def test_asset_expiry_does_not_erase_the_observation(self):
        self.db.execute("UPDATE asset SET state='expired' WHERE id='asset-12'")
        self.assertIn("o12", self.ids())
        state = self.db.execute("""SELECT a.state FROM link l JOIN asset a
                                   ON l.parent=a.source_record WHERE l.child='o12'""").fetchone()
        self.assertEqual(state[0], "expired")

    def test_retry_and_conflict(self):
        self.assertEqual(append(self.db, rows["o12"]), self.seq["o12"])
        with self.assertRaises(ValueError):
            append(self.db, dict(rows["o12"], refs=["f10"]))

    def test_block_wrong_references(self):
        for refs in [["not-present"], ["doc1"], ["a1"], ["r1"], ["f10"]]:
            with self.assertRaises(ValueError):
                append(self.db, dict(rows["o12"], id="invalid", refs=refs))

    def test_same_position_in_another_generation(self):
        frame, obs = deepcopy(rows["f12"]), deepcopy(rows["o12"])
        frame.update(id="rewatched")
        frame["data"]["assetId"] = "different-asset"
        obs.update(id="rewatched-obs", refs=["rewatched"])
        for item in (frame, obs):
            item["scope"]["generation"] = 2
            append(self.db, item)
        self.assertEqual(self.ids(gen=2), ["rewatched-obs"])
        self.assertEqual(self.ids(start=12000, stop=12001), ["o12"])

    def test_zero_is_valid_unknown_is_not_zero(self):
        first = deepcopy(rows["f10"])
        first.update(id="first")
        first["data"] = dict(channel="frame", assetId="opening", presentedMs=0, playerMs=0)
        first["time"]["position"]["startMs"] = 0
        append(self.db, first)
        other = deepcopy(first)
        other.update(id="unknown")
        other["data"] = dict(channel="frame", assetId="unknown-img")
        del other["time"]["position"]
        append(self.db, other)
        self.assertEqual(self.ids(kind="input", stop=1), ["first"])
        self.assertIsNone(self.db.execute("SELECT t0 FROM record WHERE id='unknown'").fetchone()[0])

    def test_approval_and_revocation_apply_to_old_snapshots(self):
        def recall(**updates):
            args = dict(cutoff=self.seq["n2"], key="document.order", can_read=1,
                        now_ms=rows["a5"]["time"]["recordedAtMs"]+1)
            return self.db.execute(load("approved.sql"), {**args, **updates}).fetchall()
        self.assertFalse(recall(can_read=0))
        self.assertFalse(recall(cutoff=self.seq["n1"]))
        self.assertFalse(recall(key="another.preference"))
        self.assertEqual(recall(), [("n2", "conclusion-first")])
        revoke = dict(rows["n2"], id="n3", replaces="n2",
                      time=rows["a5"]["time"], data=dict(key="document.order", decision="revoked"))
        append(self.db, revoke, approval=True)
        self.assertFalse(recall())

    def test_memory_approval(self):
        with self.assertRaises(ValueError):
            append(self.db, dict(rows["n2"], id="untested", refs=["c2"]), approval=True)
        with self.assertRaises(ValueError):
            append(self.db, dict(rows["n2"], id="unapproved"))

    def test_time_and_version_guards(self):
        with self.assertRaises(ValidationError):
            append(self.db, dict(rows["f10"], id="bad", schema="unknown"))
        with self.assertRaises(ValidationError):
            append(self.db, dict(rows["f10"], id="bad", scope={"sessionId":"chat-A"}))
        bad = deepcopy(rows["c2"])
        bad.update(id="bad")
        bad.pop("replaces")
        bad["time"]["position"]["endMs"] = 12000
        with self.assertRaises(sqlite3.IntegrityError):
            append(self.db, bad)


if __name__ == "__main__":
    unittest.main(verbosity=2)
