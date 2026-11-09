#!/usr/bin/env python3
"""Forward-only attention screening followed by a real Q4_0 code edit.

Use only development cases for observe/causal. Construction is exploratory,
not a promotion gate. The physical head deletion changes packed q codes, not
FP16 scales, and is audited against the full immutable original file.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import os
import pathlib
import shutil
import struct
import time
import numpy as np
from astra_wsp_activation import Probe
from astra_general_suite import DOMAINS
from korean_wsp_probe import Dequantizer, embedding_mean
from wsp_lab import GGUF
from wsp_sparse import SOURCE_SHA_E4B, sha256_file

LAYERS = (35, 38, 41)
FORMAT_ONLY = {"logic-dev-08", "causal-dev-07"}


def save(path, data):
    path.write_text(json.dumps(data, indent=2)+"\n")


def fresh(path):
    if path.exists(): raise ValueError(f"Refusing to replace {path}")


def identity(path):
    if sha256_file(path) != SOURCE_SHA_E4B: raise ValueError("Wrong original SHA256")
    model = GGUF(path)
    if model.metadata.get("general.architecture") != "gemma4": raise ValueError("Not Gemma4")
    return model


def head_layout(model, layer):
    name = f"blk.{layer}.attn_output.weight"
    _, cols, rows, address, nbytes = model.q4_layout(name)
    norm = model.tensors[f"blk.{layer}.attn_q_norm.weight"]
    if len(norm.dims) != 1: raise ValueError("Invalid Q norm width")
    width = norm.dims[0]
    if cols % width or width % 32 or cols//width != 8: raise ValueError("Unexpected head layout")
    return dict(tensor=name, layer=layer, cols=cols, rows=rows, address=address,
                nbytes=nbytes, head_width=width, heads=cols//width)


def read_matrix(model, quant, layout):
    rb = layout["cols"]//32*18
    matrix = np.empty((layout["rows"],layout["cols"]),np.float32)
    with model.path.open("rb") as f:
        f.seek(layout["address"])
        for r in range(layout["rows"]): matrix[r]=quant.vector(f.read(rb),fmt=2,width=layout["cols"])
    return matrix


def observe(args):
    fresh(args.out); fresh(args.out.with_suffix(".npz"))
    model=identity(args.model)
    old=json.loads(args.observations.read_text())
    rows=old["observations"]
    if len(rows)!=32 or any("-dev-" not in r["id"] for r in rows): raise ValueError("Development only")
    start=time.monotonic(); traces={}; verified=[]
    probe=Probe(args.library,args.model,args.backend)
    try:
        for r in rows:
            logits=probe.evaluate(r["tokens"])
            margin=float(logits[r["correct_token"]]-logits[r["contrast_token"]])
            if int(logits.argmax())!=r["original_top_id"] or abs(margin-r["original_margin"])>0.001:
                raise ValueError(f"Original replay mismatch {r['id']}")
            verified.append(dict(id=r["id"],top=int(logits.argmax()),margin=margin))
            for layer in LAYERS:
                trace=probe.trace(f"kqv_out-{layer}")
                if len(trace)!=head_layout(model,layer)["cols"]: raise ValueError("Wrong activation shape")
                traces[f"{r['id']}__{layer}"]=trace
            print(json.dumps({"observed":r["id"],"top":probe.piece(int(logits.argmax()))}),flush=True)
    finally: probe.close()
    np.savez_compressed(args.out.with_suffix(".npz"),**traces)
    quant=Dequantizer(args.backend/"libggml-base.so")
    groups=[]
    for layer in LAYERS:
        layout=head_layout(model,layer); matrix=read_matrix(model,quant,layout); values=[]
        for r in rows:
            contrast=embedding_mean(model,quant,[r["correct_token"]])-embedding_mean(model,quant,[r["contrast_token"]])
            raw=traces[f"{r['id']}__{layer}"]*(contrast@matrix)
            values.append(raw.reshape(layout["heads"],layout["head_width"]).sum(axis=1))
        stacked=np.stack(values)
        normalized=stacked/np.maximum(np.linalg.norm(stacked,axis=1,keepdims=True),1e-9)
        score=np.mean([normalized[[i for i,r in enumerate(rows) if r["domain"]==d]].mean(axis=0) for d in DOMAINS],axis=0)
        order=np.argsort(score,kind="stable")
        groups.append({**layout,"nominated_heads":[int(x) for x in order[:2]],"control_head":int(order[-1]),
                       "ranking":[{"head":int(h),"mean_normalized_contribution":float(score[h]),
                                   "negative_cases":int((stacked[:,h]<0).sum()),
                                   "contributions":{r["id"]:float(stacked[i,h]) for i,r in enumerate(rows)}} for h in order]})
        del matrix
    result={"method":"actual attention-head activations x direct output-embedding contrast; not causal proof",
            "source_sha256":SOURCE_SHA_E4B,"previous_observations_sha256":sha256_file(args.observations),
            "probe_library_sha256":sha256_file(args.library),"script_sha256":sha256_file(__file__),
            "protocol_sha256":sha256_file(pathlib.Path(__file__).with_name("astra_quant_protocol.md")),
            "trace_archive_sha256":sha256_file(args.out.with_suffix(".npz")),
            "observations":rows,"replay":verified,"groups":groups,"elapsed_s":time.monotonic()-start}
    save(args.out,result)
    print(json.dumps({"nominated":[{k:g[k] for k in ("layer","nominated_heads","control_head")} for g in groups],"elapsed_s":result["elapsed_s"]}),flush=True)


def summarize(rows):
    fixed=[r["id"] for r in rows if not r["original_top_correct"] and r["modified_top_correct"] and r["id"] not in FORMAT_ONLY]
    lost=[r["id"] for r in rows if r["original_top_correct"] and not r["modified_top_correct"]]
    return {"substantive_fixed":fixed,"lost":lost,"net":len(fixed)-len(lost),
            "changed":[r["id"] for r in rows if r["original_top_id"]!=r["modified_top_id"]],
            "mean_margin_change":float(np.mean([r["margin_change"] for r in rows]))}


def causal(args):
    fresh(args.out); model=identity(args.model)
    obs=json.loads(args.observations.read_text())
    if sha256_file(args.library)!=obs["probe_library_sha256"]: raise ValueError("Probe changed")
    if any("-dev-" not in r["id"] for r in obs["observations"]): raise ValueError("Development only")
    start=time.monotonic(); reports=[]; probe=Probe(args.library,args.model,args.backend)
    def trial(group,head,control=False):
        width=group["head_width"]; probe.intervene(group["layer"],range(head*width,(head+1)*width),0)
        results=[]
        for r in obs["observations"]:
            logits=probe.evaluate(r["tokens"]); good=r["correct_token"]; bad=r["contrast_token"]
            changes=probe.lib.astra_changes(probe.ptr)
            if changes<width or changes>len(r["tokens"])*width or changes%width:
                raise ValueError("Causal callback did not change the full head")
            top=int(logits.argmax()); margin=float(logits[good]-logits[bad])
            result={"id":r["id"],"domain":r["domain"],"original_top_correct":r["original_top_correct"],
                    "modified_top_correct":top==good,"original_top_id":r["original_top_id"],"modified_top_id":top,
                    "modified_top_piece":probe.piece(top),"original_margin":r["original_margin"],
                    "modified_margin":margin,"margin_change":margin-r["original_margin"],
                    "materialized_positions":changes//width,"intervened_values":changes,"input_tokens":len(r["tokens"])}
            results.append(result)
            print(json.dumps({"layer":group["layer"],"head":head,"control":control,**result}),flush=True)
        report={"layer":group["layer"],"head":head,"head_width":width,"control":control,
                "results":results,"summary":summarize(results)}
        reports.append(report); save(args.out.with_suffix(".checkpoint.json"),reports)
        return report
    try:
        for g in obs["groups"]:
            for h in g["nominated_heads"]: trial(g,h)
        ordered=sorted(reports,key=lambda x:(-x["summary"]["net"],len(x["summary"]["lost"]),-x["summary"]["mean_margin_change"],x["layer"],x["head"]))
        selected=ordered[0]
        g=next(x for x in obs["groups"] if x["layer"]==selected["layer"])
        control=trial(g,g["control_head"],True)
    finally: probe.close()
    out={"source_sha256":SOURCE_SHA_E4B,"observations_sha256":sha256_file(args.observations),
         "probe_library_sha256":sha256_file(args.library),"selected":{"layer":selected["layer"],"head":selected["head"],"head_width":selected["head_width"]},
         "reports":reports,"selected_summary":selected["summary"],"control_summary":control["summary"],
         "decision":"Create exactly one exploratory Q4_0 code-deletion candidate; complete-answer tests decide quality",
         "elapsed_s":time.monotonic()-start}
    save(args.out,out); print(json.dumps({k:v for k,v in out.items() if k!="reports"}),flush=True)


def zero_codes(block):
    if len(block)!=18: raise ValueError("Wrong Q4_0 block size")
    if not np.isfinite(struct.unpack("<e",block[:2])[0]): raise ValueError("Nonfinite Q4_0 scale")
    return block[:2]+b"\x88"*16


def audit_files(source,candidate,layout,head):
    """Independently verify every changed byte is inside selected qs fields."""
    if source.stat().st_size!=candidate.stat().st_size: raise ValueError("Size mismatch")
    sha0=hashlib.sha256(); sha1=hashlib.sha256(); changed=0; at=0
    rb=layout["cols"]//32*18; b0=head*layout["head_width"]//32; b1=b0+layout["head_width"]//32
    with source.open("rb") as f,candidate.open("rb") as g:
        while True:
            a=f.read(8<<20); b=g.read(8<<20)
            if not a: break
            sha0.update(a); sha1.update(b)
            aa=np.frombuffer(a,dtype=np.uint8); bb=np.frombuffer(b,dtype=np.uint8)
            delta=np.flatnonzero(aa!=bb); changed+=len(delta)
            if len(delta):
                rel=delta.astype(np.int64)+at-layout["address"]
                if np.any(rel<0) or np.any(rel>=layout["nbytes"]): raise ValueError("Change outside target tensor")
                within_row=rel%rb; block=within_row//18; byte=within_row%18
                if np.any(block<b0) or np.any(block>=b1) or np.any(byte<2) or np.any(bb[delta]!=0x88):
                    raise ValueError("Change outside selected qs codes")
            at+=len(a)
    if sha0.hexdigest()!=SOURCE_SHA_E4B: raise ValueError("Original modified")
    return dict(source_sha256=sha0.hexdigest(),candidate_sha256=sha1.hexdigest(),changed_bytes=changed,
                differences_outside_selected_qs_fields=0,all_fp16_scales_byte_identical=True,
                audited_bytes=at,source_unchanged=True)


def construct(args):
    fresh(args.out); fresh(args.candidate)
    model=identity(args.model); causal=json.loads(args.causal.read_text()); sel=causal["selected"]
    layout=head_layout(model,sel["layer"]); head=sel["head"]
    if not 0<=head<layout["heads"] or layout["head_width"]!=sel["head_width"]: raise ValueError("Bad head")
    if args.candidate.resolve()==model.path: raise ValueError("Cannot overwrite source")
    if shutil.disk_usage(args.candidate.parent).free<model.size+128*1024*1024: raise ValueError("Insufficient disk")
    start=time.monotonic(); shutil.copyfile(model.path,args.candidate)
    rb=layout["cols"]//32*18; b0=head*layout["head_width"]//32; blocks=layout["head_width"]//32
    decoded_squared=0.; max_delta=0.; changed_codes=0; selected_blocks=0; source_spans=[]
    with model.path.open("rb") as original,args.candidate.open("r+b") as dest:
        for row in range(layout["rows"]):
            at=layout["address"]+row*rb+b0*18; original.seek(at); old=original.read(blocks*18)
            if len(old)!=blocks*18: raise ValueError("Truncated source")
            new=bytearray(old)
            for off in range(0,len(old),18):
                block=old[off:off+18]; new[off:off+18]=zero_codes(block)
                d=struct.unpack("<e",block[:2])[0]; codes=np.frombuffer(block[2:],dtype=np.uint8)
                codes=np.concatenate([codes&15,codes>>4]).astype(np.int16)-8
                values=d*codes.astype(np.float64)
                changed_codes+=int(np.count_nonzero(codes)); decoded_squared+=float(values@values)
                max_delta=max(max_delta,float(np.max(np.abs(values)))); selected_blocks+=1
            dest.seek(at)
            if dest.read(len(old))!=old: raise ValueError("Candidate no longer equals original")
            dest.seek(at); dest.write(new)
            source_spans.append({"row":row,"at":at,"length":len(old),"before_sha256":hashlib.sha256(old).hexdigest(),"after_sha256":hashlib.sha256(new).hexdigest()})
        dest.flush(); os.fsync(dest.fileno())
    audit=audit_files(model.path,args.candidate,layout,head)
    if not audit["changed_bytes"] or not changed_codes: raise ValueError("No genuine code edit")
    report={"schema":"gemma4-q4_0-attention-code-deletion-v1","kind":"experimental_not_a_quality_claim",
            "source_size_bytes":model.size,"candidate_path":str(args.candidate.resolve()),
            "causal_result_sha256":sha256_file(args.causal),"selected":sel,"tensor_layout":layout,
            "edit":"Set all packed qs nibbles in one attention output head-column slice to code 8; keep d unchanged",
            "input_columns_inclusive":[head*layout["head_width"],(head+1)*layout["head_width"]-1],
            "selected_q4_blocks":selected_blocks,"selected_weights":selected_blocks*32,
            "changed_4bit_codes":changed_codes,"decoded_delta_l2":float(np.sqrt(decoded_squared)),
            "decoded_delta_abs_max":max_delta,"post_edit_selected_weights_exactly_zero":True,
            "spans":source_spans,"audit":audit,"elapsed_s":time.monotonic()-start}
    save(args.out,report); print(json.dumps({k:v for k,v in report.items() if k!="spans"}),flush=True)


def verify_physical(args):
    fresh(args.out); c=json.loads(args.causal.read_text()); obs=json.loads(args.observations.read_text())
    audit=json.loads(args.audit.read_text()); expected=audit["audit"]["candidate_sha256"]
    if sha256_file(args.model)!=expected: raise ValueError("Candidate checksum mismatch")
    s=c["selected"]; chosen=next(r for r in c["reports"] if not r["control"] and r["layer"]==s["layer"] and r["head"]==s["head"])
    expected_rows={r["id"]:r for r in chosen["results"]}; results=[]
    start=time.monotonic(); probe=Probe(args.library,args.model,args.backend)
    try:
        for r in obs["observations"]:
            logits=probe.evaluate(r["tokens"]); e=expected_rows[r["id"]]
            margin=float(logits[r["correct_token"]]-logits[r["contrast_token"]]); top=int(logits.argmax())
            results.append({"id":r["id"],"physical_top_id":top,"causal_top_id":e["modified_top_id"],
                            "top_agrees":top==e["modified_top_id"],"physical_margin":margin,
                            "causal_margin":e["modified_margin"],"margin_discrepancy":margin-e["modified_margin"]})
            print(json.dumps(results[-1]),flush=True)
    finally: probe.close()
    out={"candidate_sha256":expected,"results":results,"top_agreements":sum(r["top_agrees"] for r in results),
         "max_abs_margin_discrepancy":max(abs(r["margin_discrepancy"]) for r in results),
         "note":"CPU Q4_0 matmul internally quantizes activations; zeroing activations and zeroing weights can produce small numerical differences",
         "elapsed_s":time.monotonic()-start}
    save(args.out,out); print(json.dumps({k:v for k,v in out.items() if k!="results"}),flush=True)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--backend",type=pathlib.Path,default=pathlib.Path("../llama-cpu/llama-b12211"))
    p.add_argument("--library",type=pathlib.Path,default=pathlib.Path("../astra_quant_probe.so"))
    sub=p.add_subparsers(dest="command",required=True)
    o=sub.add_parser("observe"); o.add_argument("--observations",type=pathlib.Path,default=pathlib.Path("astra_general_observations.json")); o.set_defaults(fn=observe)
    c=sub.add_parser("causal"); c.add_argument("--observations",type=pathlib.Path,required=True); c.set_defaults(fn=causal)
    b=sub.add_parser("construct"); b.add_argument("--causal",type=pathlib.Path,required=True); b.add_argument("--candidate",type=pathlib.Path,required=True); b.set_defaults(fn=construct)
    v=sub.add_parser("verify"); v.add_argument("--causal",type=pathlib.Path,required=True); v.add_argument("--observations",type=pathlib.Path,required=True); v.add_argument("--audit",type=pathlib.Path,required=True); v.set_defaults(fn=verify_physical)
    for cmd in (o,c,b,v): cmd.add_argument("--out",type=pathlib.Path,required=True)
    args=p.parse_args(); args.fn(args)


if __name__=="__main__": main()
