#!/usr/bin/env python3
"""Independently replay scores/provenance and summarize the completed trial."""
from __future__ import annotations
import json
import pathlib
import statistics
import struct
from datetime import datetime, timezone
import numpy as np
from astra_general_benchmark import grade, summarize
from astra_general_compare import compare
from astra_wsp_benchmark import strip_wrapper
from astra_quant_experiment import audit_files, head_layout
from wsp_lab import GGUF, q4_decode
from wsp_sparse import sha256_file, SOURCE_SHA_E4B

ROOT=pathlib.Path(__file__).resolve().parent


def read(name): return json.loads((ROOT/name).read_text())


def sensitivity(row):
    return bool(row["score"]["correct"] or (row["rule"]["type"]=="exact" and
                strip_wrapper(row["answer"]).strip().casefold()==row["rule"]["expected"].casefold()))


def latency(run):
    values=np.array([r["elapsed_s"] for r in run["results"]],dtype=float)
    timings=[r["response"].get("timings",{}) for r in run["results"] if r.get("response")]
    return {"answer_latency_median_s":float(np.median(values)),"answer_latency_p95_s":float(np.quantile(values,.95)),
            "answer_latency_sum_s":float(values.sum()),"full_run_seconds":run["total_seconds"],
            "completion_tokens":sum(r.get("response",{}).get("usage",{}).get("completion_tokens",0) for r in run["results"]),
            "median_reported_decode_tokens_per_second":statistics.median([t["predicted_per_second"] for t in timings if t.get("predicted_per_second")])}


def main():
    result_path=ROOT/"astra_quant_final_summary.json"
    if result_path.exists(): raise ValueError("Refusing to overwrite summary")
    obs=read("astra_quant_observations.json"); causal=read("astra_quant_causal.json")
    patch=read("astra_quant_patch_audit.json"); physical=read("astra_quant_physical_verify.json")
    assert obs["protocol_sha256"]==sha256_file(ROOT/"astra_quant_protocol.md")
    assert obs["script_sha256"]==sha256_file(ROOT/"astra_quant_experiment.py")
    assert obs["trace_archive_sha256"]==sha256_file(ROOT/"astra_quant_observations.npz")
    assert obs["previous_observations_sha256"]==sha256_file(ROOT/"astra_general_observations.json")
    assert obs["probe_library_sha256"]==sha256_file(ROOT/"../astra_quant_probe.so")
    assert causal["observations_sha256"]==sha256_file(ROOT/"astra_quant_observations.json")
    assert patch["causal_result_sha256"]==sha256_file(ROOT/"astra_quant_causal.json")
    assert patch["selected"]==causal["selected"]
    original=ROOT/"../gemma-models/gemma-4-E4B_q4_0-it.gguf"
    candidate=pathlib.Path(patch["candidate_path"])
    parsed=GGUF(original); layout=head_layout(parsed,patch["selected"]["layer"])
    assert layout==patch["tensor_layout"]
    audit=audit_files(original,candidate,layout,patch["selected"]["head"])
    assert audit==patch["audit"]
    # Re-read every selected block from both files. Verify all intended zeroes,
    # every preserved scale and each recorded source/after span hash, not merely
    # the location of differences observed by the independent whole-file pass.
    import hashlib
    actual_code_changes=0; actual_decoded_changes=0; delta_squared=0.; delta_max=0.
    with original.open("rb") as a,candidate.open("rb") as b:
        for span in patch["spans"]:
            a.seek(span["at"]); b.seek(span["at"])
            old=a.read(span["length"]); new=b.read(span["length"])
            assert hashlib.sha256(old).hexdigest()==span["before_sha256"]
            assert hashlib.sha256(new).hexdigest()==span["after_sha256"]
            for at in range(0,len(new),18):
                assert new[at:at+2]==old[at:at+2]
                assert new[at+2:at+18]==b"\x88"*16
                assert q4_decode(new[at:at+18])==[0.]*32
                actual_code_changes+=sum(int((q&15)!=8)+int((q>>4)!=8) for q in old[at+2:at+18])
                values=q4_decode(old[at:at+18])
                actual_decoded_changes+=sum(v!=0 for v in values)
                delta_squared+=sum(v*v for v in values)
                delta_max=max(delta_max,max(abs(v) for v in values))
    assert actual_code_changes==patch["changed_4bit_codes"]
    assert abs(delta_squared**.5-patch["decoded_delta_l2"])<1e-6
    assert delta_max==patch["decoded_delta_abs_max"]
    splits={}
    for split in ("dev","holdout"):
        original_path="astra_general_original_dev/results.json" if split=="dev" else "astra_quant_original_holdout/results.json"
        old=read(original_path); new=read(f"astra_quant_candidate_{split}/results.json")
        assert old["model_sha256"]==SOURCE_SHA_E4B
        assert new["model_sha256"]==audit["candidate_sha256"]
        for run in (old,new):
            assert summarize(run["results"])==run["summary"]
            for r in run["results"]: assert grade(r["answer"],r["rule"])==r["score"]
        paired=compare(old,new,split)
        assert paired==read(f"astra_quant_{split}_comparison.json")
        oldmap={r["id"]:r for r in old["results"]}; newmap={r["id"]:r for r in new["results"]}
        changes=[]
        for i,a in oldmap.items():
            b=newmap[i]
            if a["answer"]!=b["answer"]:
                changes.append({"id":i,"gold":a["rule"]["expected"],"original":a["answer"],"candidate":b["answer"],
                                "original_correct":a["score"]["correct"],"candidate_correct":b["score"]["correct"],
                                "substantive_fix":not sensitivity(a) and sensitivity(b),
                                "substantive_regression":sensitivity(a) and not sensitivity(b)})
        splits[split]={"strict_original":old["summary"],"strict_candidate":new["summary"],
                       "case_insensitive_original":sum(sensitivity(r) for r in old["results"]),
                       "case_insensitive_candidate":sum(sensitivity(r) for r in new["results"]),
                       "comparison":paired,"changed_outputs":changes,"latency_original":latency(old),"latency_candidate":latency(new)}
    ko0=read("astra_quant_original_korean/cpu_baseline.json")
    ko1=read("astra_quant_candidate_korean/cpu_baseline.json")
    for k in ("suite_hash","sampling","mode","evaluation_date","reasoning_language","search_fixtures"):
        assert ko0[k]==ko1[k]
    a={r["id"]:r for r in ko0["results"]}; b={r["id"]:r for r in ko1["results"]}; assert a.keys()==b.keys()
    korean=[]
    for i in a:
        for key in ("input_hash","prompt_hash"): assert a[i][key]==b[i][key]
        korean.append({"id":i,"original":a[i]["answer"],"candidate":b[i]["answer"],
                       "original_error":a[i]["error"],"candidate_error":b[i]["error"],
                       "original_finish":a[i]["finish_reason"],"candidate_finish":b[i]["finish_reason"],
                       "output_identical":a[i]["answer"]==b[i]["answer"]})
    result={"recorded_utc":datetime.now(timezone.utc).isoformat(),"source_sha256":SOURCE_SHA_E4B,
            "candidate_sha256":audit["candidate_sha256"],"original_unchanged":True,
            "all_intended_codes_verified_zero":True,"selected":patch["selected"],"audit":audit,
            "changed_4bit_codes":patch["changed_4bit_codes"],"decoded_delta_l2":patch["decoded_delta_l2"],
            "independently_verified_changed_dequantized_weights":actual_decoded_changes,
            "decoded_delta_abs_max":patch["decoded_delta_abs_max"],"physical_prefix_top_agreements":physical["top_agreements"],
            "physical_prefix_max_abs_margin_discrepancy":physical["max_abs_margin_discrepancy"],
            "causal_hypotheses":[{"layer":r["layer"],"head":r["head"],"control":r["control"],**r["summary"]} for r in causal["reports"]],
            "splits":splits,"korean_smoke":korean,
            "decision":"Keep the original as default; this single development-selected head edit is experimental and does not establish broad reasoning improvement",
            "limitations":["32+32 author-created in-family tasks, not a representative or independently authored benchmark",
                           "Candidate selected using development answers; only frozen holdout generations test transfer",
                           "Holdout model outputs remain unseen until candidate freeze; the shared procedural suite generator is available, so this is not analyst-blind task authorship",
                           "Single greedy seed and thinking-disabled operating point",
                           "Control is a contrasting attribution head, not norm-matched or randomly selected",
                           "Latency is one sequential CPU run, without randomized repeat trials; no GPU or speedup claim",
                           "Korean smoke is manual inspection, not a language benchmark or new NIKL validation"]}
    replay_path=ROOT/"astra_quant_original_replay.json"
    if replay_path.exists():
        replay=json.loads(replay_path.read_text())
        assert replay["source_sha256"]==SOURCE_SHA_E4B
        result["fresh_original_dev_replay"]={"n":len(replay["results"]),"identical_answers":replay["identical_answers"],
                                             "scope":replay["scope"],"answers":[{k:r[k] for k in ("id","historical_original","fresh_original","identical")} for r in replay["results"]]}
    result["artifact_sha256"]={p.name:sha256_file(p) for p in sorted(ROOT.glob("astra_quant_*.py"))}
    result["artifact_sha256"]["astra_quant_probe.cpp"]=sha256_file(ROOT/"astra_quant_probe.cpp")
    result["artifact_sha256"]["astra_quant_protocol.md"]=sha256_file(ROOT/"astra_quant_protocol.md")
    result_path.write_text(json.dumps(result,ensure_ascii=False,indent=2)+"\n")
    print(json.dumps({k:v for k,v in result.items() if k not in ("splits","korean_smoke","causal_hypotheses")},ensure_ascii=False,indent=2))
    for split,r in splits.items():
        print(split,json.dumps({"original":r["strict_original"]["all"],"candidate":r["strict_candidate"]["all"],"changed_outputs":r["changed_outputs"]},ensure_ascii=False))


if __name__=="__main__": main()
