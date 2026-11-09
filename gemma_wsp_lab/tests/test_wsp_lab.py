import argparse
import contextlib
import io
import json
import os
import struct
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch as mock_patch

from wsp_lab import GGUF, patch, q4_decode, q4_encode, score, _mcnemar_exact, evaluate


def gs(value):
    buf = value.encode("utf-8")
    return struct.pack("<Q", len(buf)) + buf


def synthetic_model(target):
    """Minimal 4x64 all-Q4_0 Gemma-labelled fixture; not a trained model."""
    metadata = gs("general.architecture") + struct.pack("<I", 8) + gs("gemma4")
    name = "blk.0.ffn_down.weight"
    entry = gs(name) + struct.pack("<I", 2) + struct.pack("<QQ", 64, 4)
    entry += struct.pack("<IQ", 2, 0)
    header = b"GGUF" + struct.pack("<IQQ", 3, 1, 1) + metadata + entry
    header += bytes((-len(header)) % 32)
    blocks = []
    for row in range(4):
        for block in range(2):
            values = [0.0] * 32
            values[0] = (row + 1) * (block + 1)
            values[16] = -0.5
            blocks.append(q4_encode(values))
    target.write_bytes(header + b"".join(blocks))


class TestGGUF(unittest.TestCase):
    def test_q4_signed_scales_and_nibble_layout(self):
        raw = struct.pack("<e", 1.0) + bytes([0xF0] * 16)
        self.assertEqual(q4_decode(raw), [-8.0] * 16 + [7.0] * 16)
        raw = struct.pack("<e", -0.5) + bytes([0xF0] * 16)
        self.assertEqual(q4_decode(raw), [4.0] * 16 + [-3.5] * 16)

    def test_header_and_scale_rows_patches_only_scale_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            src, out = Path(tmp) / "base.gguf", Path(tmp) / "edited.gguf"
            synthetic_model(src)
            original = src.read_bytes()
            m = GGUF(src)
            self.assertEqual(m.metadata["general.architecture"], "gemma4")
            self.assertEqual(m.q4_layout("blk.0.ffn_down.weight")[1:3], (64, 4))
            plan = Path(tmp) / "plan.json"
            plan.write_text(json.dumps({
                "experiment_id": "test-scale", "hypothesis": "unit test only",
                "diagnostic_evidence": "synthetic fixture known scale values",
                "edit": {"type": "scale_rows", "tensor": "blk.0.ffn_down.weight", "rows": [1], "factor": 0.8},
            }))
            patch(argparse.Namespace(model=str(src), plan=str(plan), out=str(out), write=True, allow_non_gemma=False))
            modified = out.read_bytes()
            self.assertEqual(src.read_bytes(), original)
            self.assertEqual(len(original), len(modified))
            _, _, _, tensor_start, _ = m.q4_layout("blk.0.ffn_down.weight")
            touched = set()
            for b in range(2):
                touched.update((tensor_start + 36 + b * 18, tensor_start + 36 + b * 18 + 1))
            diff = {i for i, (a, b) in enumerate(zip(original, modified)) if a != b}
            self.assertTrue(diff)
            self.assertTrue(diff.issubset(touched))

    def test_project_out_reversible_candidate(self):
        with tempfile.TemporaryDirectory() as tmp:
            src, out = Path(tmp) / "base.gguf", Path(tmp) / "edited.gguf"
            synthetic_model(src)
            plan = Path(tmp) / "plan.json"
            (Path(tmp) / "u.json").write_text(json.dumps([1, 0, 0, 0]))
            plan.write_text(json.dumps({
                "experiment_id": "test-proj", "hypothesis": "remove one known synthetic direction",
                "diagnostic_evidence": "fixture u maps exactly to output row zero",
                "edit": {"type": "project_out", "tensor": "blk.0.ffn_down.weight",
                         "columns": [0], "strength": 1, "direction_file": "u.json"},
            }))
            patch(argparse.Namespace(model=str(src), plan=str(plan), out=str(out), write=True, allow_non_gemma=False))
            base = GGUF(src)
            _, _, _, at, _ = base.q4_layout("blk.0.ffn_down.weight")
            raw_old = src.read_bytes()[at : at + 18]
            raw_new = out.read_bytes()[at : at + 18]
            self.assertGreater(abs(q4_decode(raw_old)[0]), 0.5)
            self.assertAlmostEqual(q4_decode(raw_new)[0], 0, delta=0.5)
            self.assertTrue(Path(str(out) + ".audit.json").exists())

    def test_non_gemma_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "test.gguf"
            synthetic_model(src)
            raw = src.read_bytes()
            # Replace fixed-size architecture marker with a different one.
            src.write_bytes(raw.replace(b"gemma4", b"clip__", 1))
            plan = Path(tmp) / "plan.json"
            plan.write_text(json.dumps({
                "experiment_id": "block", "hypothesis": "not needed",
                "diagnostic_evidence": "test", "edit": {"type": "scale_rows", "tensor": "blk.0.ffn_down.weight", "rows": [0], "factor": 0.8}
            }))
            with self.assertRaises(ValueError):
                patch(argparse.Namespace(model=str(src), plan=str(plan), out=None, write=False, allow_non_gemma=False))

    def test_scoring_and_mcnemar(self):
        self.assertTrue(score(" NX ", {"type": "exact", "expected": "nx"}))
        self.assertTrue(score("offset 0x42", {"type": "regex", "pattern": r"0x42"}))
        self.assertLess(_mcnemar_exact(12, 1), 0.01)
        self.assertEqual(_mcnemar_exact(0, 0), 1)

    def test_eval_roundtrip_against_mock_response(self):
        with tempfile.TemporaryDirectory() as tmp:
            cases = Path(tmp) / "cases.jsonl"
            output = Path(tmp) / "result.json"
            cases.write_text(json.dumps({
                "id": "ctf-1", "group": "specialist",
                "messages": [{"role": "user", "content": "What protection stops stack execution?"}],
                "rule": {"type": "exact", "expected": "NX"},
            }) + "\n")
            response = {"choices": [{"message": {"content": "NX"}, "finish_reason": "stop"}],
                        "usage": {"completion_tokens": 2}}
            with mock_patch("wsp_lab.urllib.request.urlopen", return_value=io.BytesIO(json.dumps(response).encode())):
                with contextlib.redirect_stdout(io.StringIO()):
                    evaluate(argparse.Namespace(
                        cases=str(cases), out=str(output), url="http://127.0.0.1:8080",
                        model="local", label="test", seed=42, temperature=0,
                        max_tokens=32, timeout=5,
                    ))
            saved = json.loads(output.read_text())
            self.assertEqual(saved["groups"]["specialist"]["accuracy"], 1)
            self.assertEqual(saved["failures"], 0)


if __name__ == "__main__":
    unittest.main()
