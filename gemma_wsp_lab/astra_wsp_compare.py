#!/usr/bin/env python3
"""Strictly paired comparison of the frozen original/candidate runs."""
import argparse
import json
import pathlib


def compare(base,candidate):
    for key in ("suite_sha256","runner_sha256","llama_server_sha256","threads","ctx_size"):
        if base[key]!=candidate[key]:
            raise ValueError(f"Non-weight condition changed: {key}")
    old={r["id"]:r for r in base["results"]}; new={r["id"]:r for r in candidate["results"]}
    if old.keys()!=new.keys(): raise ValueError("Case sets differ")
    result={}
    for domain in ("math","code"):
        ids=[i for i,r in old.items() if r["domain"]==domain]
        for i in ids:
            for key in ("request","rendered_prompt","rule"):
                if old[i][key]!=new[i][key]: raise ValueError(f"Case {i} changed {key}")
        result[domain]={"cases":len(ids),"original_correct":sum(old[i]["score"]["correct"] for i in ids),
                        "candidate_correct":sum(new[i]["score"]["correct"] for i in ids),
                        "improvements":[i for i in ids if not old[i]["score"]["correct"] and new[i]["score"]["correct"]],
                        "regressions":[i for i in ids if old[i]["score"]["correct"] and not new[i]["score"]["correct"]],
                        "text_changes":[{"id":i,"original":old[i]["answer"],"candidate":new[i]["answer"]}
                                        for i in ids if old[i]["answer"]!=new[i]["answer"]]}
    return {"model_original_sha256":base["model_sha256"],"model_candidate_sha256":candidate["model_sha256"],
            "conditions_identical_except_weights":True,"domains":result}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--original",type=pathlib.Path,required=True)
    p.add_argument("--candidate",type=pathlib.Path,required=True)
    p.add_argument("--out",type=pathlib.Path,required=True)
    args=p.parse_args()
    if args.out.exists(): raise ValueError("Refusing to overwrite comparison")
    result=compare(json.loads(args.original.read_text()),json.loads(args.candidate.read_text()))
    args.out.write_text(json.dumps(result,ensure_ascii=False,indent=2)+"\n")
    print(json.dumps(result,ensure_ascii=False,indent=2))


if __name__=="__main__":
    main()
