#!/usr/bin/env python3
"""Create one physically edited, explicitly rejected-by-default WSP candidate.

This command is a bounded falsification experiment, not an optimizer. It reads
the already completed causal test, writes a signed byte patch, and applies it
to a distinct GGUF using the existing original-preserving sparse patcher.
"""
from __future__ import annotations
import argparse
import json
import pathlib
import subprocess
import sys

from cpu_probe import file_sha256
from wsp_lab import GGUF
from wsp_sparse import SOURCE_SHA_E4B,make_scale_plan


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--observations",type=pathlib.Path,required=True)
    p.add_argument("--causal",type=pathlib.Path,required=True)
    p.add_argument("--plan",type=pathlib.Path,required=True)
    p.add_argument("--out",type=pathlib.Path,required=True)
    args=p.parse_args()
    if args.plan.exists() or args.out.exists():
        raise ValueError("Refusing to overwrite an experiment or original")
    obs=json.loads(args.observations.read_text()); causal=json.loads(args.causal.read_text())
    if causal["model_sha256"]!=SOURCE_SHA_E4B or obs["model_sha256"]!=SOURCE_SHA_E4B:
        raise ValueError("Model identity mismatch")
    if causal["layer"]!=41 or sorted(causal["channels"])!=[3460,7140,9930,10033] or causal["factor"]!=0.75:
        raise ValueError("Only the single hand-selected, already-tested group is authorized")
    if not causal["results"] or any(r["actual_intervened_activation_values"]<4 for r in causal["results"]):
        raise ValueError("The forward causal intervention was not actually applied")
    observed_failure=("Frozen development baseline had 0/8 exact math answers and 5/8 programming tasks correct. "
        "Actual quantized-model GEGLU activations and down-column/output-embedding contrasts nominated "
        "layer 41 channels 3460, 10033, 9930, 7140. Forward-only damping was tested at factor 0.75; "
        "this physical candidate is a falsification/negative-control experiment, NOT a known improvement. "
        "The hypothesis is reduced spurious numeric-token preference; it is not a loop-removal finding.")
    plan=make_scale_plan(GGUF(args.model),"blk.41.ffn_up.weight",causal["channels"],0.75,
                         expected_hash=SOURCE_SHA_E4B,observed_failure=observed_failure)
    plan["selection_diagnostics"]={"method":"actual forward activation x direct-logit-lens screening, then causal intervention",
          "observations_sha256":file_sha256(args.observations),"causal_sha256":file_sha256(args.causal),
          "causal_results":causal["results"],"no_gradient_or_training":True,
          "candidate_status":"exploratory_negative_control_do_not_deploy",
          "reconstructed_weights_affected":len(causal["channels"])*2560,
          "scope":"damping FFN-up channels; all original 4-bit codes and unrelated bytes preserved"}
    args.plan.write_text(json.dumps(plan,indent=2)+"\n")
    subprocess.run([sys.executable,str(pathlib.Path(__file__).with_name("wsp_sparse.py")),"apply",
                    "--model",str(args.model),"--plan",str(args.plan),"--out",str(args.out)],check=True)
    print(json.dumps({"plan":str(args.plan),"candidate":str(args.out),"status":"unvalidated; never default"}))


if __name__=="__main__":
    main()
