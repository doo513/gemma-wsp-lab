#!/usr/bin/env python3
"""Sequentially execute the frozen, original-preserving quantized-code trial.

Run after astra_quant_experiment.py observe completes. No two model contexts
coexist. Stop on failed subprocesses; never silently overwrite any run result.
"""
from __future__ import annotations
import json
import os
import pathlib
import subprocess
import sys
import time

ROOT=pathlib.Path(__file__).resolve().parent
ORIGINAL=pathlib.Path("../gemma-models/gemma-4-E4B_q4_0-it.gguf")
CANDIDATE=pathlib.Path("../gemma-models/gemma-4-E4B_astra-attention-qcodes-v1.gguf")
SERVER=pathlib.Path("../llama-cpu/llama-b12211/llama-server")
SHA="676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee"


def main():
    os.chdir(ROOT)
    if not pathlib.Path("astra_quant_observations.json").is_file(): raise ValueError("Observe first")
    phases=[]; env=dict(os.environ,OPENBLAS_NUM_THREADS="1")
    def run(name,args):
        log=pathlib.Path(f"astra_quant_{name}.log")
        if log.exists(): raise ValueError(f"Refusing to overwrite {log}")
        print(json.dumps({"phase":"start","name":name,"command":[str(x) for x in args]}),flush=True)
        at=time.monotonic()
        with log.open("x") as out: subprocess.run([str(x) for x in args],env=env,stdout=out,stderr=subprocess.STDOUT,check=True)
        phases.append({"name":name,"elapsed_s":time.monotonic()-at,"log":str(log)})
        pathlib.Path("astra_quant_phases.json").write_text(json.dumps(phases,indent=2)+"\n")
        print(json.dumps({"phase":"complete",**phases[-1]}),flush=True)
    py=sys.executable
    run("causal",[py,"astra_quant_experiment.py","--model",ORIGINAL,"causal","--observations","astra_quant_observations.json","--out","astra_quant_causal.json"])
    run("construct",[py,"astra_quant_experiment.py","--model",ORIGINAL,"construct","--causal","astra_quant_causal.json","--candidate",CANDIDATE,"--out","astra_quant_patch_audit.json"])
    candidate_sha=json.loads(pathlib.Path("astra_quant_patch_audit.json").read_text())["audit"]["candidate_sha256"]
    run("physical_verify",[py,"astra_quant_experiment.py","--model",CANDIDATE,"verify","--causal","astra_quant_causal.json","--observations","astra_quant_observations.json","--audit","astra_quant_patch_audit.json","--out","astra_quant_physical_verify.json"])
    for name,model,sha,split in (("candidate_dev",CANDIDATE,candidate_sha,"dev"),("original_holdout",ORIGINAL,SHA,"holdout"),("candidate_holdout",CANDIDATE,candidate_sha,"holdout")):
        run(name,[py,"astra_general_benchmark.py","--model",model,"--server",SERVER,"--suite",f"astra_general_suites/{split}.jsonl","--outdir",f"astra_quant_{name}","--expected-sha256",sha,"--label",f"attention-qcodes-{name}"])
    for split,original in (("dev","astra_general_original_dev/results.json"),("holdout","astra_quant_original_holdout/results.json")):
        run(f"{split}_comparison",[py,"astra_general_compare.py","--original",original,"--candidate",f"astra_quant_candidate_{split}/results.json","--split",split,"--out",f"astra_quant_{split}_comparison.json"])
    for label,model,sha in (("original",ORIGINAL,SHA),("candidate",CANDIDATE,candidate_sha)):
        run(f"{label}_korean",[py,"cpu_probe.py","--model",model,"--server",SERVER,"--suite","benchmark/korean_output_language_smoke.jsonl","--outdir",f"astra_quant_{label}_korean","--expected-sha256",sha,"--label",f"attention-qcodes-{label}-korean","--mode","fast","--max-tokens","128"])
    print(json.dumps({"status":"all phases completed","candidate_sha256":candidate_sha}),flush=True)


if __name__=="__main__": main()
