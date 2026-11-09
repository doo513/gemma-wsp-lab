#!/usr/bin/env python3
"""Forward-only llama.cpp activation observations and bounded causal checks.

Logit-lens attribution is a screening heuristic, not a gradient or proof.
Every intervention is a deterministic operation chosen after human inspection.
"""
from __future__ import annotations
import argparse
import ctypes as C
import json
import pathlib
import time
import numpy as np

from cpu_probe import file_sha256
from korean_wsp_probe import Dequantizer, embedding_mean
from wsp_lab import GGUF


class Probe:
    def __init__(self, library, model, backend, threads=2):
        self.lib = C.CDLL(str(pathlib.Path(library).resolve()))
        specifications = {
            "open": ([C.c_char_p, C.c_char_p, C.c_int], C.c_void_p),
            "close": ([C.c_void_p], None),
            "tokenize": ([C.c_void_p, C.c_char_p, C.POINTER(C.c_int32), C.c_int, C.c_bool], C.c_int),
            "piece": ([C.c_void_p, C.c_int, C.c_char_p, C.c_int], C.c_int),
            "vocab_size": ([C.c_void_p], C.c_int),
            "intervene": ([C.c_void_p, C.c_int, C.POINTER(C.c_int32), C.c_int, C.c_float], None),
            "eval": ([C.c_void_p, C.POINTER(C.c_int32), C.c_int, C.POINTER(C.c_float), C.c_int], C.c_int),
            "trace": ([C.c_void_p, C.c_char_p, C.POINTER(C.c_float), C.c_int], C.c_int),
            "trace_names": ([C.c_void_p, C.c_char_p, C.c_int], C.c_int),
            "changes": ([C.c_void_p], C.c_int),
        }
        for name, (args, result) in specifications.items():
            f = getattr(self.lib, "astra_" + name)
            f.argtypes, f.restype = args, result
        self.ptr = self.lib.astra_open(str(pathlib.Path(model).resolve()).encode(),
                                       str(pathlib.Path(backend).resolve()).encode(), threads)
        if not self.ptr:
            raise RuntimeError("Probe failed to load model")
        self.n_vocab = self.lib.astra_vocab_size(self.ptr)

    def close(self):
        if self.ptr:
            self.lib.astra_close(self.ptr)
            self.ptr = None

    def tokenize(self, text, add_special=False):
        buf = (C.c_int32 * 4096)()
        n = self.lib.astra_tokenize(self.ptr, text.encode(), buf, len(buf), add_special)
        if n < 0:
            raise ValueError(f"Tokenization failed: {n}")
        return list(buf[:n])

    def piece(self, token):
        out = C.create_string_buffer(1024)
        n = self.lib.astra_piece(self.ptr, token, out, len(out))
        return out.raw[:n].decode("utf-8", "replace") if n >= 0 else "<too-long>"

    def intervene(self, layer=-1, channels=(), factor=1):
        ids = (C.c_int32 * len(channels))(*channels)
        self.lib.astra_intervene(self.ptr, layer, ids, len(channels), factor)

    def evaluate(self, tokens):
        ids = (C.c_int32 * len(tokens))(*tokens)
        logits = np.zeros(self.n_vocab, dtype=np.float32)
        code = self.lib.astra_eval(self.ptr, ids, len(tokens),
                                  logits.ctypes.data_as(C.POINTER(C.c_float)), self.n_vocab)
        if code:
            raise RuntimeError(f"llama_decode error {code}")
        return logits

    def trace(self, name):
        values = np.empty(32768, dtype=np.float32)
        n = self.lib.astra_trace(self.ptr, name.encode(), values.ctypes.data_as(C.POINTER(C.c_float)), len(values))
        if n < 0:
            raise RuntimeError(f"Trace missing or too long: {name}: {n}")
        return values[:n].copy()

    def names(self):
        out = C.create_string_buffer(32000)
        n = self.lib.astra_trace_names(self.ptr, out, len(out))
        if n < 0:
            raise RuntimeError("Trace names overflow")
        return out.value.decode().splitlines()


def down_matrix(model, quant, layer):
    name = f"blk.{layer}.ffn_down.weight"
    _, width, count, offset, _ = model.q4_layout(name)
    row_bytes = width // 32 * 18
    result = np.empty((count, width), np.float32)
    with model.path.open("rb") as f:
        f.seek(offset)
        for i in range(count):
            result[i] = quant.vector(f.read(row_bytes), fmt=2, width=width)
    return result


def observe(args):
    report = json.loads(args.baseline.read_text())
    if "holdout" in str(args.baseline).lower() or any("holdout" in r["id"] for r in report["results"]):
        raise ValueError("Holdout may not inform activation selection")
    if args.out.exists():
        raise ValueError("Refusing to replace observations")
    model = GGUF(args.model)
    if file_sha256(args.model) != report["model_sha256"]:
        raise ValueError("Wrong model")
    quant = Dequantizer(args.backend / "libggml-base.so")
    probe = Probe(args.library, args.model, args.backend)
    rows = []
    traces = {}
    try:
        for row in report["results"]:
            if row["rule"]["type"] != "exact":
                continue
            correct = probe.tokenize(row["rule"]["expected"])
            observed = probe.tokenize(row["answer"])
            prefix = []
            for good, bad in zip(correct, observed):
                if good != bad:
                    break
                prefix.append(good)
            if len(prefix) >= min(len(correct), len(observed)):
                # Successful exact cases are evaluated at the first answer token.
                prefix = []
            at = len(prefix)
            if at >= len(correct) or at >= len(observed):
                continue
            tokens = probe.tokenize(row["rendered_prompt"], add_special=True) + prefix
            logits = probe.evaluate(tokens)
            tid_good, tid_bad = correct[at], observed[at]
            top_ids = np.argsort(logits)[-8:][::-1]
            info = {"id": row["id"], "domain": row["domain"], "tokens": tokens,
                    "correct_token": tid_good, "observed_token": tid_bad,
                    "correct_piece": probe.piece(tid_good), "observed_piece": probe.piece(tid_bad),
                    "margin": float(logits[tid_good] - logits[tid_bad]),
                    "top": [{"id": int(i), "piece": probe.piece(int(i)), "logit": float(logits[i])} for i in top_ids],
                    "baseline_correct": row["score"]["correct"], "trace_names": probe.names()}
            traces[row["id"]] = {str(layer): probe.trace(f"ffn_geglu-{layer}") for layer in args.layers}
            rows.append(info)
            print(json.dumps({k:v for k,v in info.items() if k not in ("tokens","trace_names")}), flush=True)
    finally:
        probe.close()
    # The dequantized matrices need not coexist with the 5GB model in memory.
    rankings = []
    for layer in args.layers:
        down = down_matrix(model, quant, layer)
        scores = []
        failed_ids = []
        per_case = {}
        for row in rows:
            if row["baseline_correct"] or row["domain"] != "math":
                continue
            contrast = (embedding_mean(model, quant, [row["correct_token"]]) -
                        embedding_mean(model, quant, [row["observed_token"]]))
            # Negative value: this active channel directly writes toward the observed wrong token.
            value = traces[row["id"]][str(layer)] * (contrast @ down)
            per_case[row["id"]] = value
            scores.append(value)
            failed_ids.append(row["id"])
        if not scores:
            continue
        stack = np.stack(scores)
        scale = np.maximum(np.linalg.norm(stack, axis=1, keepdims=True), 1e-9)
        normalized = stack / scale
        ranking = np.argsort(normalized.mean(axis=0))[:12]
        for channel in ranking:
            rankings.append({"layer": layer, "channel": int(channel),
                             "mean_normalized_attribution": float(normalized[:,channel].mean()),
                             "negative_cases": int((stack[:,channel] < 0).sum()),
                             "case_contributions": {k: float(v[channel]) for k,v in per_case.items()}})
        del down
    rankings.sort(key=lambda r:r["mean_normalized_attribution"])
    output = {"method": "forward-only FFN GEGLU activations x direct final-embedding contrast projection; NOT a gradient or causal proof",
              "model_sha256": report["model_sha256"], "baseline_sha256": file_sha256(args.baseline),
              "layers": args.layers, "observations": rows, "rankings": rankings}
    args.out.write_text(json.dumps(output, indent=2) + "\n")
    print(json.dumps({"top": rankings[:12], "output": str(args.out)}, indent=2))


def causal(args):
    observations = json.loads(args.observations.read_text())
    if args.out.exists():
        raise ValueError("Refusing to replace causal run")
    if file_sha256(args.model) != observations["model_sha256"]:
        raise ValueError("Wrong model")
    probe = Probe(args.library, args.model, args.backend)
    rows = []
    try:
        for row in observations["observations"]:
            probe.intervene()
            original = probe.evaluate(row["tokens"])
            probe.intervene(args.layer,args.channels,args.factor)
            modified = probe.evaluate(row["tokens"])
            good,bad = row["correct_token"],row["observed_token"]
            item = {"id":row["id"],"domain":row["domain"],"baseline_correct":row["baseline_correct"],
                    "correct_token":good,"observed_token":bad,
                    "original_margin":float(original[good]-original[bad]),
                    "modified_margin":float(modified[good]-modified[bad]),
                    "margin_change":float((modified[good]-modified[bad])-(original[good]-original[bad])),
                    "original_top":probe.piece(int(original.argmax())),
                    "modified_top":probe.piece(int(modified.argmax())),
                    "modified_top_correct":int(modified.argmax())==good,
                    "actual_intervened_activation_values":probe.lib.astra_changes(probe.ptr)}
            rows.append(item)
            print(json.dumps(item),flush=True)
    finally:
        probe.close()
    args.out.write_text(json.dumps({"model_sha256":observations["model_sha256"],
                                  "layer":args.layer,"channels":args.channels,"factor":args.factor,
                                  "scope":"activation intervention, not a weight edit or quality score",
                                  "results":rows},indent=2)+"\n")


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--backend",type=pathlib.Path,required=True)
    p.add_argument("--library",type=pathlib.Path,required=True)
    sub=p.add_subparsers(dest="command",required=True)
    o=sub.add_parser("observe")
    o.add_argument("--baseline",type=pathlib.Path,required=True)
    o.add_argument("--layers",type=int,nargs="+",default=[39,40,41])
    o.add_argument("--out",type=pathlib.Path,required=True)
    o.set_defaults(fn=observe)
    c=sub.add_parser("causal")
    c.add_argument("--observations",type=pathlib.Path,required=True)
    c.add_argument("--layer",type=int,required=True)
    c.add_argument("--channels",type=int,nargs="+",required=True)
    c.add_argument("--factor",type=float,choices=[0.75,0.875],required=True)
    c.add_argument("--out",type=pathlib.Path,required=True)
    c.set_defaults(fn=causal)
    args=p.parse_args(); args.fn(args)


if __name__=="__main__":
    main()
