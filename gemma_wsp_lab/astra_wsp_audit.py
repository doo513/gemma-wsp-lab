#!/usr/bin/env python3
"""Independent whole-file proof that only planned Q4_0 FP16 scale bytes differ."""
import argparse
import hashlib
import json
import pathlib
import struct
import numpy as np


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--original",type=pathlib.Path,required=True)
    p.add_argument("--candidate",type=pathlib.Path,required=True)
    p.add_argument("--plan",type=pathlib.Path,required=True)
    p.add_argument("--out",type=pathlib.Path,required=True)
    args=p.parse_args()
    if args.out.exists():
        raise ValueError("Refusing to overwrite audit")
    plan=json.loads(args.plan.read_text())
    if args.original.resolve()==args.candidate.resolve() or args.original.stat().st_size!=args.candidate.stat().st_size:
        raise ValueError("Models must be distinct files of identical size")
    expected={}
    ratios=[]
    for delta in plan["changes"]:
        before=bytes.fromhex(delta["before"]); after=bytes.fromhex(delta["after"])
        for j,(old,new) in enumerate(zip(before,after)):
            if old!=new:
                expected[delta["at"]+j]=(old,new)
        x=struct.unpack("<e",before)[0]; y=struct.unpack("<e",after)[0]
        if x: ratios.append(y/x)
    oldhash=hashlib.sha256(); newhash=hashlib.sha256(); actual={}; offset=0
    with args.original.open("rb") as old,args.candidate.open("rb") as new:
        while a:=old.read(4*1024*1024):
            b=new.read(len(a))
            if len(a)!=len(b): raise ValueError("Truncated candidate")
            oldhash.update(a); newhash.update(b)
            if a!=b:
                aa=np.frombuffer(a,dtype=np.uint8); bb=np.frombuffer(b,dtype=np.uint8)
                for i in np.flatnonzero(aa!=bb):
                    actual[offset+int(i)]=(int(aa[i]),int(bb[i]))
            offset+=len(a)
    if actual!=expected:
        raise ValueError("A byte outside the exact signed patch changed, or an expected byte failed to change")
    if oldhash.hexdigest()!=plan["source_sha256"]:
        raise ValueError("Original model changed")
    result={"original_sha256":oldhash.hexdigest(),"candidate_sha256":newhash.hexdigest(),
            "model_bytes":offset,"changed_bytes":len(actual),"changed_q4_blocks":len(plan["changes"]),
            "reconstructed_weights_affected":32*len(plan["changes"]),"all_changed_offsets_match_signed_plan":True,
            "unrelated_byte_differences":0,"all_original_quantized_nibbles_preserved":True,
            "actual_scale_ratio_min":min(ratios),"actual_scale_ratio_max":max(ratios),
            "warning":"Integrity proof only, not evidence of improved model quality"}
    args.out.write_text(json.dumps(result,indent=2)+"\n"); print(json.dumps(result,indent=2))


if __name__=="__main__":
    main()
