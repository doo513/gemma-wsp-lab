#!/usr/bin/env python3
"""Development-only, unchanged-weight thinking control; explicitly NOT WSP.

Reuses the frozen tasks/system prompt/scorer. Only thinking enablement and
its separately disclosed total token budget differ from the WSP A/B condition.
"""
from __future__ import annotations
import argparse
import json
import pathlib
import subprocess
import time
from datetime import datetime,timezone

from astra_wsp_benchmark import SYSTEM,post,grade,summarize
from cpu_probe import await_health,stop_server,file_sha256


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--server",type=pathlib.Path,required=True)
    p.add_argument("--baseline",type=pathlib.Path,required=True)
    p.add_argument("--outdir",type=pathlib.Path,required=True)
    p.add_argument("--thinking-budget",type=int,default=128)
    args=p.parse_args()
    original=json.loads(args.baseline.read_text())
    if any("holdout" in r["id"] for r in original["results"]):
        raise ValueError("This control is development-only")
    if file_sha256(args.model)!=original["model_sha256"]:
        raise ValueError("Model changed")
    args.outdir.mkdir(parents=True,exist_ok=True)
    output=args.outdir/"results.json"
    if output.exists():
        raise ValueError("Refusing to overwrite control")
    argv=original["server_command"][:]
    argv[0]=str(args.server.resolve())
    argv[argv.index("--model")+1]=str(args.model.resolve())
    endpoint="http://127.0.0.1:"+argv[argv.index("--port")+1]
    started=time.monotonic(); rows=[]
    with (args.outdir/"llama-server.log").open("w") as log:
        proc=subprocess.Popen(argv,stdout=log,stderr=subprocess.STDOUT,stdin=subprocess.DEVNULL)
        try:
            await_health(endpoint,proc)
            for prior in original["results"]:
                request=json.loads(json.dumps(prior["request"]))
                request["chat_template_kwargs"]={"enable_thinking":True}
                request["thinking_budget_tokens"]=args.thinking_budget
                request["max_tokens"]=160+args.thinking_budget+32
                row={"id":prior["id"],"domain":prior["domain"],"rule":prior["rule"],"request":request}
                t0=time.monotonic()
                try:
                    response=post(endpoint,"/v1/chat/completions",request,timeout=300)
                    choice=response["choices"][0]
                    row.update(answer=choice["message"].get("content") or "",response=response,
                               finish_reason=choice["finish_reason"],error=None)
                    row["score"]=grade(row["answer"],row["rule"])
                except Exception as exc:
                    row.update(answer="",error=f"{type(exc).__name__}: {exc}",score={"correct":False})
                row["elapsed_s"]=round(time.monotonic()-t0,3)
                rows.append(row)
                (args.outdir/"checkpoint.json").write_text(json.dumps(rows,ensure_ascii=False,indent=2)+"\n")
                print(json.dumps({"id":row["id"],"answer":row["answer"],"score":row["score"],"elapsed_s":row["elapsed_s"]}),flush=True)
        finally:
            stop_server(proc)
    report={"kind":"Unchanged-weight configuration control; NOT WSP",
            "model_sha256":original["model_sha256"],"original_baseline_sha256":file_sha256(args.baseline),
            "suite_sha256":original["suite_sha256"],"thinking_budget_tokens":args.thinking_budget,
            "max_tokens":160+args.thinking_budget+32,"summary":summarize(rows),"results":rows,
            "total_seconds":round(time.monotonic()-started,3),"recorded_utc":datetime.now(timezone.utc).isoformat()}
    output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n")
    print(json.dumps({k:v for k,v in report.items() if k!="results"},indent=2))


if __name__=="__main__":
    main()
