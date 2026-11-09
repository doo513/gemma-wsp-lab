#!/usr/bin/env python3
"""Create at most one separate GGUF only after every measured causal gate passes.

No source model bytes are written. Every selected Q4_0 block retains its 16
packed-code bytes; only its two FP16 scale bytes may become +0. The independent
astra_wsp_audit.py can verify the resulting signed changes over the whole file.
"""
from __future__ import annotations
import argparse
import json
import os
import pathlib
import shutil
import struct
from astra_general_activation import CHANNEL_COUNT, LAYERS, causal_gate, summarize_causal
from cpu_probe import file_sha256
from wsp_lab import GGUF
from wsp_sparse import SOURCE_SHA_E4B


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--causal",type=pathlib.Path,required=True)
    p.add_argument("--observations",type=pathlib.Path,required=True)
    p.add_argument("--baseline",type=pathlib.Path,required=True)
    p.add_argument("--plan",type=pathlib.Path,required=True)
    p.add_argument("--out",type=pathlib.Path,required=True)
    args=p.parse_args()
    if args.plan.exists() or args.out.exists() or args.model.resolve()==args.out.resolve():
        raise ValueError("Candidate and plan must be new, separate files")
    causal=json.loads(args.causal.read_text()); obs=json.loads(args.observations.read_text())
    base=json.loads(args.baseline.read_text())
    if not causal["physical_candidate_authorized"]: raise ValueError("STOP: causal gate did not authorize a model")
    if causal["observations_sha256"] != file_sha256(args.observations) or obs["baseline_sha256"] != file_sha256(args.baseline):
        raise ValueError("Causal provenance mismatch")
    selected=causal["selected"]
    if selected["layer"] not in LAYERS or selected["factor"] != 0 or len(selected["channels"]) != CHANNEL_COUNT:
        raise ValueError("Non-preregistered edit")
    hypothesis=next(r for r in causal["reports"] if not r["control"] and r["layer"]==selected["layer"])
    control=next(r for r in causal["reports"] if r["control"])
    nominated=next(g for g in obs["groups"] if g["layer"]==selected["layer"])
    if selected["channels"] != hypothesis["channels"] or selected["channels"] != nominated["channels"]:
        raise ValueError("Selected channels differ from observed and causally tested group")
    if control["layer"] != selected["layer"] or control["channels"] != nominated["control_channels"]:
        raise ValueError("Wrong matched control")
    summary=summarize_causal(hypothesis["results"])
    if not causal_gate(summary) or summary["net_discrete_fixes"] <= summarize_causal(control["results"])["net_discrete_fixes"]:
        raise ValueError("Causal gate failed independent recomputation")
    baseline={r["id"]:r for r in base["results"]}
    fixes=[r for r in hypothesis["results"] if not r["server_answer_correct"] and not r["original_top_correct"] and r["modified_top_correct"]
           and baseline[r["id"]]["answer"].strip().casefold() != baseline[r["id"]]["rule"]["expected"].casefold()]
    if len(fixes)<2 or len({r["domain"] for r in fixes})<2:
        raise ValueError("Conservative capitalization veto: no two-domain substantive causal fixes")
    if file_sha256(args.model) != SOURCE_SHA_E4B: raise ValueError("Original hash mismatch")
    model=GGUF(args.model); name=f"blk.{selected['layer']}.ffn_up.weight"
    if model.metadata.get("general.architecture") != "gemma4": raise ValueError("Wrong architecture")
    _,width,rows,address,_=model.q4_layout(name)
    channels=sorted(selected["channels"])
    if len(set(channels))!=CHANNEL_COUNT or any(type(i) is not int or not 0<=i<rows for i in channels):
        raise ValueError("Invalid channel rows")
    row_bytes=width//32*18; changes=[]
    with args.model.open("rb") as source:
        for channel in channels:
            for block in range(width//32):
                at=address+channel*row_bytes+block*18; source.seek(at); before=source.read(2)
                if len(before)!=2: raise ValueError("Truncated source")
                struct.unpack("<e",before)
                after=b"\x00\x00"
                if before!=after: changes.append({"at":at,"before":before.hex(),"after":after.hex()})
    if not changes: raise ValueError("No physical bytes would change")
    plan={"schema":"astra-general-q4-zero-patch-v1","source_sha256":SOURCE_SHA_E4B,
          "source_size_bytes":model.size,"tensor":name,"gguf_dims":[width,rows],"rows":channels,"factor":0.0,
          "changes":changes,"preserves_nibbles":True,"causal_sha256":file_sha256(args.causal),
          "observations_sha256":file_sha256(args.observations),"baseline_sha256":file_sha256(args.baseline),
          "status":"Unvalidated standalone diagnostic candidate; not a measured improvement"}
    args.out.parent.mkdir(parents=True,exist_ok=True)
    if shutil.disk_usage(args.out.parent).free<model.size+128*1024*1024: raise ValueError("Insufficient disk")
    args.plan.write_text(json.dumps(plan,indent=2)+"\n")
    # Failures leave a clearly identified candidate partial, never alter source.
    shutil.copyfile(args.model,args.out)
    with args.out.open("r+b",buffering=0) as dest:
        for change in changes:
            dest.seek(change["at"])
            if dest.read(2)!=bytes.fromhex(change["before"]): raise ValueError("Copied source mismatch")
        for change in changes:
            dest.seek(change["at"]); dest.write(bytes.fromhex(change["after"]))
        os.fsync(dest.fileno())
    candidate=GGUF(args.out)
    if candidate.tensors!=model.tensors or candidate.size!=model.size: raise ValueError("GGUF layout changed")
    audit={"source_sha256":file_sha256(args.model),"candidate_sha256":file_sha256(args.out),
           "changed_q4_scale_fields":len(changes),"reconstructed_weights_affected":len(channels)*width,
           "candidate":str(args.out),"plan":str(args.plan),"quality_status":"Not yet evaluated"}
    if audit["source_sha256"]!=SOURCE_SHA_E4B: raise ValueError("Original changed unexpectedly")
    pathlib.Path(str(args.out)+".creation.json").write_text(json.dumps(audit,indent=2)+"\n")
    print(json.dumps(audit,indent=2))


if __name__ == "__main__": main()
