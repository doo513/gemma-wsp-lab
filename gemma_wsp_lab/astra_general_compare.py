#!/usr/bin/env python3
"""Strict paired full-answer comparison; no post-hoc prompt/sampler changes."""
from __future__ import annotations
import argparse
import json
import math
import pathlib
from astra_general_suite import DOMAINS


def compare(original, candidate, split):
    for key in ("suite_sha256","runner_sha256","llama_server_sha256","threads","ctx_size"):
        if original[key]!=candidate[key]: raise ValueError(f"Non-weight condition differs: {key}")
    old={r["id"]:r for r in original["results"]}; new={r["id"]:r for r in candidate["results"]}
    if old.keys()!=new.keys() or len(old)!=32: raise ValueError("Different or incomplete cases")
    if any(f"-{split}-" not in i for i in old): raise ValueError("Wrong split")
    for i in old:
        for key in ("request","rendered_prompt","rule","domain","family"):
            if old[i][key]!=new[i][key]: raise ValueError(f"Pair {i} changed {key}")
    domains={}
    for domain in DOMAINS:
        ids=[i for i in old if old[i]["domain"]==domain]
        improvements=[i for i in ids if not old[i]["score"]["correct"] and new[i]["score"]["correct"]]
        regressions=[i for i in ids if old[i]["score"]["correct"] and not new[i]["score"]["correct"]]
        domains[domain]={"n":len(ids),"original_correct":sum(old[i]["score"]["correct"] for i in ids),
                         "candidate_correct":sum(new[i]["score"]["correct"] for i in ids),
                         "improvements":improvements,"regressions":regressions,"net":len(improvements)-len(regressions),
                         "text_changes":[{"id":i,"original":old[i]["answer"],"candidate":new[i]["answer"]}
                                         for i in ids if old[i]["answer"]!=new[i]["answer"]]}
    wins=sum(len(d["improvements"]) for d in domains.values())
    losses=sum(len(d["regressions"]) for d in domains.values())
    discordant=wins+losses
    pvalue=sum(math.comb(discordant,j) for j in range(wins,discordant+1))/(2**discordant) if discordant else 1.
    clean=all(not r.get("error") and r.get("finish_reason")=="stop" for r in list(old.values())+list(new.values()))
    no_domain_regression=all(d["net"]>=0 for d in domains.values())
    improved_domains=sum(d["net"]>0 for d in domains.values())
    threshold=(wins-losses>=3 and improved_domains>=2) if split=="dev" else (wins-losses>=6 and improved_domains>=3 and pvalue<=0.05)
    return {"model_original_sha256":original["model_sha256"],"model_candidate_sha256":candidate["model_sha256"],
            "conditions_identical_except_weights":True,"split":split,"domains":domains,
            "wins":wins,"losses":losses,"net":wins-losses,"one_sided_paired_sign_test_p":pvalue,
            "clean_completed_pairs":clean,"no_domain_net_regression":no_domain_regression,
            "passes_split_gate":bool(threshold and clean and no_domain_regression),
            "promotion_not_final": "Still requires causal, both split, byte-integrity and Korean-smoke gates; a pilot pass is not general ability proof"}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--original",type=pathlib.Path,required=True); p.add_argument("--candidate",type=pathlib.Path,required=True)
    p.add_argument("--split",choices=["dev","holdout"],required=True); p.add_argument("--out",type=pathlib.Path,required=True)
    args=p.parse_args()
    if args.out.exists(): raise ValueError("Refusing to replace comparison")
    result=compare(json.loads(args.original.read_text()),json.loads(args.candidate.read_text()),args.split)
    args.out.write_text(json.dumps(result,indent=2)+"\n"); print(json.dumps(result,indent=2))


if __name__=="__main__": main()
