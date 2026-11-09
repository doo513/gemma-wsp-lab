import hashlib
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch as env_patch

from test_wsp_lab import synthetic_model
from wsp_lab import GGUF
from wsp_sparse import ephemeral_trial, make_scale_plan, rank_rows, sha256_file, _validate_plan


class TestSparseQ4(unittest.TestCase):
    def test_rank_and_scale_only_full_hash(self):
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder) / "base.gguf"
            synthetic_model(base)
            model = GGUF(base)
            original = base.read_bytes()
            hash_before = hashlib.sha256(original).hexdigest()
            self.assertEqual(rank_rows(model, "blk.0.ffn_down.weight", top=2)["top"][0]["row"], 3)
            plan = make_scale_plan(model, "blk.0.ffn_down.weight", [1], 0.875,
                                   expected_hash=hash_before,
                                   observed_failure="Synthetic amplitude deliberately too large")
            self.assertTrue(plan["preserves_nibbles"])
            self.assertTrue(plan["changed_bytes"] > 0)
            changes = _validate_plan(plan, model)
            with env_patch.dict(os.environ, {"GITHUB_ACTIONS": "true", "RUNNER_TEMP": folder}):
                with ephemeral_trial(model, plan) as candidate_hash:
                    current = base.read_bytes()
                    self.assertNotEqual(candidate_hash, hash_before)
                    permitted = {int(x["at"]) + j for x in changes for j in (0, 1)}
                    differing = {i for i, pair in enumerate(zip(original, current)) if pair[0] != pair[1]}
                    self.assertTrue(differing)
                    self.assertTrue(differing.issubset(permitted))
                    self.assertEqual(len(current), len(original))
            self.assertEqual(base.read_bytes(), original)
            self.assertEqual(sha256_file(base), hash_before)

    def test_trial_restores_on_failure_and_rejects_corruption(self):
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder) / "base.gguf"
            synthetic_model(base)
            model = GGUF(base)
            original = base.read_bytes()
            source_hash = sha256_file(base)
            plan = make_scale_plan(model, "blk.0.ffn_down.weight", [0], 0.75,
                                   expected_hash=source_hash, observed_failure="Test fixture")
            with env_patch.dict(os.environ, {"GITHUB_ACTIONS": "true", "RUNNER_TEMP": folder}):
                with self.assertRaisesRegex(RuntimeError, "inject"):
                    with ephemeral_trial(model, plan):
                        raise RuntimeError("inject")
                self.assertEqual(base.read_bytes(), original)
                plan["changes"][0]["at"] = model.size - 2
                with self.assertRaisesRegex(ValueError, "outside"):
                    with ephemeral_trial(model, plan):
                        self.fail("should never edit")
                self.assertEqual(base.read_bytes(), original)

    def test_ephemeral_requires_isolated_runner(self):
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder) / "base.gguf"
            synthetic_model(base)
            model = GGUF(base)
            plan = make_scale_plan(model, "blk.0.ffn_down.weight", [1], 1.2,
                                   expected_hash=sha256_file(base), observed_failure="Test")
            with env_patch.dict(os.environ, {"GITHUB_ACTIONS": "false", "RUNNER_TEMP": folder}):
                with self.assertRaisesRegex(ValueError, "RUNNER_TEMP"):
                    with ephemeral_trial(model, plan):
                        self.fail("should never edit")


if __name__ == "__main__":
    unittest.main()
