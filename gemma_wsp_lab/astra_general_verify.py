#!/usr/bin/env python3
"""Recheck frozen sources, outcomes, selection gates and original model identity.

This does not infer quality from hashes. It checks provenance and reproduces
reported scores/decisions from saved evidence without loading a model process.
"""
from __future__ import annotations
import argparse
import json
import pathlib
from datetime import datetime, timezone
from astra_general_activation import causal_gate, summarize_causal
from astra_general_benchmark import grade, summarize
from astra_general_suite import build
from cpu_probe import file_sha256


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--out",type=pathlib.Path,default=pathlib.Path("astra_general_integrity.json"))
    args=p.parse_args()
    if args.out.exists(): raise ValueError("Refusing to overwrite verification")
    root=pathlib.Path(__file__).resolve().parent
    reg=json.loads((root/"astra_general_preregistration.json").read_text())
    amendment=json.loads((root/"astra_general_amendment_01.json").read_text())
    hashes={}
    for name, expected in reg["frozen_files_sha256"].items():
        if name == "astra_general_activation.py": expected=amendment["amended_activation_script_sha256"]
        actual=file_sha256(root/name)
        if actual != expected: raise ValueError(f"Frozen source changed: {name}")
        hashes[name]=actual
    if file_sha256(root/"astra_general_amendment_01.md") != amendment["amendment_description_sha256"]:
        raise ValueError("Amendment documentation changed")
    for split in ("dev","holdout"):
        data=[json.loads(s) for s in (root/f"astra_general_suites/{split}.jsonl").read_text().splitlines()]
        if data != json.loads(json.dumps(build(split))): raise ValueError("Frozen suite not reproducible")
    base_path=root/"astra_general_original_dev/results.json"
    base=json.loads(base_path.read_text())
    if base["runner_sha256"] != hashes["astra_general_benchmark.py"] or base["suite_sha256"] != hashes["astra_general_suites/dev.jsonl"]:
        raise ValueError("Run used wrong frozen sources")
    for row in base["results"]:
        if grade(row["answer"],row["rule"]) != row["score"]: raise ValueError("Score not reproducible")
    if summarize(base["results"]) != base["summary"]: raise ValueError("Incorrect baseline summary")
    casing=[row["id"] for row in base["results"] if not row["score"]["correct"]
            and row["answer"].strip().casefold() == row["rule"]["expected"].casefold()]
    obs_path=root/"astra_general_observations.json"
    obs=json.loads(obs_path.read_text())
    if obs["baseline_sha256"] != file_sha256(base_path): raise ValueError("Observation baseline mismatch")
    if file_sha256(root/pathlib.Path(obs["trace_archive"]).name) != obs["trace_archive_sha256"]:
        raise ValueError("Activation archive hash mismatch")
    if len(obs["observations"]) != 32 or len(obs["groups"]) != 3: raise ValueError("Unexpected observation count")
    causal_path=root/"astra_general_causal.json"
    causal=json.loads(causal_path.read_text())
    if causal["observations_sha256"] != file_sha256(obs_path): raise ValueError("Causal observations mismatch")
    reports=causal["reports"]
    groups={g["layer"]:g for g in obs["groups"]}
    if len(reports) != 4 or sum(r["control"] for r in reports) != 1:
        raise ValueError("Bounded intervention budget violated")
    obs_by_id={r["id"]:r for r in obs["observations"]}
    for r in reports:
        group=groups[r["layer"]]
        channels=group["control_channels"] if r["control"] else group["channels"]
        if r["channels"] != channels or r["factor"] != 0.0: raise ValueError("Intervention changed after selection")
        if set(group["channels"]) & set(group["control_channels"]): raise ValueError("Control overlaps selected group")
        if summarize_causal(r["results"]) != r["summary"]: raise ValueError("Causal summary mismatch")
        if causal_gate(r["summary"]) != r["passes_discrete_gate"]: raise ValueError("Causal gate mismatch")
        if {row["id"] for row in r["results"]} != set(obs_by_id): raise ValueError("Causal case mismatch")
        for row in r["results"]:
            original=obs_by_id[row["id"]]
            if row["original_top_id"] != original["original_top_id"]: raise ValueError("Paired baseline differs")
            if abs(row["original_margin"]-original["original_margin"]) > 0.001: raise ValueError("Baseline margin differs")
            if row["actual_intervened_activation_values"] != 16*row["materialized_positions_intervened"]:
                raise ValueError("Intervention counter mismatch")
    eligible=[r for r in reports if not r["control"] and r["passes_discrete_gate"]]
    eligible.sort(key=lambda r:(-r["summary"]["net_discrete_fixes"],-r["summary"]["mean_margin_change"],r["layer"]))
    control=next(r for r in reports if r["control"])
    admitted=bool(eligible and eligible[0]["summary"]["net_discrete_fixes"] > control["summary"]["net_discrete_fixes"])
    if admitted != causal["physical_candidate_authorized"]: raise ValueError("Authorization not reproducible")
    substantive=[]
    if admitted:
        substantive=[row for row in eligible[0]["results"] if row["id"] not in casing and not row["server_answer_correct"]
                     and not row["original_top_correct"] and row["modified_top_correct"]]
    effective=admitted and len(substantive)>=2 and len({r["domain"] for r in substantive})>=2
    source_hash=file_sha256(args.model)
    if source_hash != reg["source_model_sha256"]: raise ValueError("Original model changed")
    result={"verified_utc":datetime.now(timezone.utc).isoformat(),
            "all_frozen_files_verified_with_versioned_amendment":True,
            "frozen_hashes":hashes,"source_model_sha256":source_hash,"original_model_unchanged":True,
            "scores_and_selection_reproduced":True,"strict_baseline":base["summary"],
            "capitalization_only_failures":casing,"case_insensitive_sensitivity_correct":base["summary"]["all"]["correct"]+len(casing),
            "probe_server_disagreement_ids":[r["id"] for r in obs["observations"] if not r["server_probe_first_error_agree"]],
            "observations":len(obs["observations"]),"causal_forward_evaluations":32+sum(len(r["results"]) for r in reports),
            "hypothesis_groups":3,"matched_control_groups":1,
            "causal_summaries":[{"layer":r["layer"],"control":r["control"],"passes_discrete_gate":r["passes_discrete_gate"],**r["summary"]} for r in reports],
            "mechanical_physical_candidate_gate":admitted,"effective_gate_after_capitalization_veto":bool(effective),
            "full_answer_generations":32,"holdout_outputs_queried":False if not effective else "Requires separate candidate/holdout evidence",
            "warning":"Provenance and negative-result integrity check; never an improvement claim"}
    args.out.write_text(json.dumps(result,indent=2)+"\n"); print(json.dumps(result,indent=2))


if __name__ == "__main__": main()
