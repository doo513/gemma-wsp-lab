#!/usr/bin/env python3
"""Reproduce the audited Q4_0 nibble edit without inference or training.

Standard library plus the repository's GGUF parser. Never edits the source.
The recorded candidate checksum must match exactly before success is reported.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import math
import os
import pathlib
import shutil
import struct
from wsp_lab import GGUF


def sha256(path):
    h=hashlib.sha256()
    with path.open("rb") as f:
        while b:=f.read(4<<20): h.update(b)
    return h.hexdigest()


def validate(model,plan):
    if plan.get("schema")!="gemma4-q4_0-attention-code-deletion-v1": raise ValueError("Wrong plan schema")
    if model.metadata.get("general.architecture")!="gemma4": raise ValueError("Wrong model architecture")
    selected=plan["selected"]; layer=selected["layer"]; head=selected["head"]
    if type(layer) is not int or not 0<=layer<42 or type(head) is not int: raise ValueError("Bad selected layer/head")
    name=f"blk.{layer}.attn_output.weight"
    _,cols,rows,address,nbytes=model.q4_layout(name)
    norm=model.tensors[f"blk.{layer}.attn_q_norm.weight"]
    if len(norm.dims)!=1: raise ValueError("Bad Q norm")
    width=norm.dims[0]
    if width%32 or cols%width or not 0<=head<cols//width: raise ValueError("Invalid head geometry")
    layout=dict(tensor=name,layer=layer,cols=cols,rows=rows,address=address,nbytes=nbytes,head_width=width,heads=cols//width)
    if layout!=plan["tensor_layout"] or selected["head_width"]!=width: raise ValueError("Parsed tensor differs from audited plan")
    if model.size!=plan["source_size_bytes"]: raise ValueError("Wrong source size")
    if sha256(model.path)!=plan["audit"]["source_sha256"]: raise ValueError("Source full checksum mismatch")
    spans=plan["spans"]
    if len(spans)!=rows: raise ValueError("Incomplete row span plan")
    with model.path.open("rb") as f:
        for row,span in enumerate(spans):
            expected_at=address+row*(cols//32*18)+(head*width//32)*18
            if span["row"]!=row or span["at"]!=expected_at or span["length"]!=width//32*18:
                raise ValueError("A span is not the parser-derived head-column region")
            f.seek(expected_at); before=f.read(span["length"])
            if hashlib.sha256(before).hexdigest()!=span["before_sha256"]: raise ValueError("Wrong original row bytes")
            after=convert(before)
            if hashlib.sha256(after).hexdigest()!=span["after_sha256"]: raise ValueError("Plan not exact Q4_0 code deletion")
    return spans


def convert(before):
    if not before or len(before)%18: raise ValueError("Incomplete Q4_0 blocks")
    after=bytearray(before)
    for at in range(0,len(before),18):
        if not math.isfinite(struct.unpack("<e",before[at:at+2])[0]): raise ValueError("Nonfinite scale")
        after[at+2:at+18]=b"\x88"*16
    return after


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--plan",type=pathlib.Path,default=pathlib.Path(__file__).with_name("astra_quant_patch_audit.json"))
    p.add_argument("--candidate",type=pathlib.Path)
    p.add_argument("--verify-only",action="store_true")
    args=p.parse_args(); model=GGUF(args.model); plan=json.loads(args.plan.read_text())
    spans=validate(model,plan)
    if args.verify_only:
        print(json.dumps({"source_checksum_and_all_parser_derived_spans_verified":True,"rows":len(spans)})); return
    if args.candidate is None: p.error("--candidate required unless --verify-only")
    out=args.candidate.resolve()
    if args.candidate.exists() or args.candidate.is_symlink() or out==model.path: raise ValueError("Candidate must be a new independent path")
    if not out.parent.is_dir() or shutil.disk_usage(out.parent).free<model.size+128*(1<<20): raise ValueError("Insufficient existing output directory/free space")
    shutil.copyfile(model.path,out)
    with out.open("r+b") as f:
        for span in spans:
            f.seek(span["at"]); before=f.read(span["length"])
            if hashlib.sha256(before).hexdigest()!=span["before_sha256"]: raise ValueError("Candidate copy differs before edit")
            f.seek(span["at"]); f.write(convert(before))
        f.flush(); os.fsync(f.fileno())
    candidate_hash=sha256(out)
    if candidate_hash!=plan["audit"]["candidate_sha256"]: raise ValueError("Reproduction checksum mismatch; do not use candidate")
    if sha256(model.path)!=plan["audit"]["source_sha256"]: raise ValueError("Original changed unexpectedly")
    print(json.dumps({"candidate":str(out),"candidate_sha256":candidate_hash,"original_unchanged":True,
                      "warning":"Experimental candidate. A reproduced checksum does not establish improved quality."},indent=2))


if __name__=="__main__": main()
