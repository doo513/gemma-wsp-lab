#!/usr/bin/env python3
"""Fresh original-model replay of the observed fix and three dev controls.

This is a post-selection reproducibility check, not extra candidate selection
or a new statistical test. Run only after the sequential model pipeline ends.
"""
import json
import pathlib
import subprocess
import time
from astra_general_benchmark import grade
from astra_wsp_benchmark import post
from cpu_probe import await_health, stop_server
from wsp_sparse import SOURCE_SHA_E4B, sha256_file


def main():
    root=pathlib.Path(__file__).resolve().parent
    out=root/"astra_quant_original_replay.json"
    if out.exists(): raise ValueError("Refusing to replace replay")
    model=(root/"../gemma-models/gemma-4-E4B_q4_0-it.gguf").resolve()
    server=(root/"../llama-cpu/llama-b12211/llama-server").resolve()
    if sha256_file(model)!=SOURCE_SHA_E4B: raise ValueError("Original changed")
    base=json.loads((root/"astra_general_original_dev/results.json").read_text())
    selected=("logic-dev-02","causal-dev-07","quant-dev-02","code-dev-02")
    cases={r["id"]:r for r in base["results"]}
    endpoint="http://127.0.0.1:18084"; rows=[]; started=time.monotonic()
    argv=[str(server),"--model",str(model),"--host","127.0.0.1","--port","18084","--ctx-size","2048","--threads","2","--n-gpu-layers","0","--parallel","1","--batch-size","128","--ubatch-size","64"]
    with (root/"astra_quant_original_replay_server.log").open("x") as log:
        proc=subprocess.Popen(argv,stdout=log,stderr=subprocess.STDOUT,stdin=subprocess.DEVNULL)
        try:
            await_health(endpoint,proc)
            for ident in selected:
                old=cases[ident]; request=old["request"]; t=time.monotonic()
                template=post(endpoint,"/apply-template",{"messages":request["messages"],"chat_template_kwargs":request["chat_template_kwargs"],"add_generation_prompt":True})
                if template["prompt"]!=old["rendered_prompt"]: raise ValueError("Original prompt changed")
                response=post(endpoint,"/v1/chat/completions",request)
                choice=response["choices"][0]; answer=choice["message"].get("content") or ""
                row={"id":ident,"request":request,"rendered_prompt":template["prompt"],"historical_original":old["answer"],
                     "fresh_original":answer,"identical":answer==old["answer"],"rule":old["rule"],"score":grade(answer,old["rule"]),
                     "response":response,"finish_reason":choice.get("finish_reason"),"elapsed_s":time.monotonic()-t}
                rows.append(row); print(json.dumps({k:row[k] for k in ("id","historical_original","fresh_original","identical")}),flush=True)
        finally: stop_server(proc)
    result={"source_sha256":SOURCE_SHA_E4B,"server_sha256":sha256_file(server),"results":rows,
            "identical_answers":sum(r["identical"] for r in rows),"elapsed_s":time.monotonic()-started,
            "scope":"Four post-selection original replays: observed substantive fix, formatting case, quantitative and code error controls"}
    out.write_text(json.dumps(result,indent=2)+"\n")


if __name__=="__main__": main()
