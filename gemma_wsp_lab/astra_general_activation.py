#!/usr/bin/env python3
"""Bounded forward-only cross-domain channel screening and causal falsification.

Exactly one 16-channel zeroing hypothesis in each of layers 35, 38, 41. All
selection uses development only. A physical edit is forbidden unless at least
two failed first-error decisions improve across at least two domains, no
originally correct probe decisions are lost, and the selected intervention
strictly exceeds its norm-matched control's net discrete improvements.
"""
from __future__ import annotations
import argparse
import json
import pathlib
import time
import numpy as np
from astra_general_suite import DOMAINS
from astra_wsp_activation import Probe, down_matrix
from cpu_probe import file_sha256
from korean_wsp_probe import Dequantizer, embedding_mean
from wsp_lab import GGUF
from wsp_sparse import SOURCE_SHA_E4B

LAYERS = (35, 38, 41)
CHANNEL_COUNT = 16


def row_norms(model, quant, layer):
    _, width, count, offset, _ = model.q4_layout(f"blk.{layer}.ffn_up.weight")
    row_bytes = width // 32 * 18
    result = np.empty(count, np.float32)
    with model.path.open("rb") as f:
        f.seek(offset)
        for i in range(count): result[i] = np.linalg.norm(quant.vector(f.read(row_bytes), fmt=2, width=width))
    return result


def matched_control(selected, norms):
    """Greedy nearest FFN-up row L2 norm, deterministic index tie-break."""
    excluded = set(selected); control = []; ratios = []
    for channel in selected:
        distance = np.abs(np.log(np.maximum(norms, 1e-12)/max(float(norms[channel]), 1e-12)))
        distance[list(excluded)] = np.inf
        match = int(np.argmin(distance)); excluded.add(match); control.append(match)
        ratios.append(float(norms[match]/norms[channel]))
    return control, ratios


def observe(args):
    if args.out.exists(): raise ValueError("Refusing to overwrite observations")
    baseline = json.loads(args.baseline.read_text())
    if any("holdout" in row["id"] for row in baseline["results"]): raise ValueError("Holdout selection prohibited")
    if baseline["model_sha256"] != SOURCE_SHA_E4B or file_sha256(args.model) != SOURCE_SHA_E4B:
        raise ValueError("Wrong original model")
    if len(baseline["results"]) != 32 or baseline["summary"]["all"]["errors"] or baseline["summary"]["all"]["truncated"]:
        raise ValueError("Require completed, untruncated 32-case original development baseline")
    model = GGUF(args.model); quant = Dequantizer(args.backend / "libggml-base.so")
    probe = Probe(args.library, args.model, args.backend)
    rows = []; traces = {}; started = time.monotonic()
    try:
        for row in baseline["results"]:
            correct, observed = probe.tokenize(row["rule"]["expected"]), probe.tokenize(row["answer"])
            if not correct or not observed: raise ValueError("Empty token sequence")
            prefix = []
            if not row["score"]["correct"]:
                for good, bad in zip(correct, observed):
                    if good != bad: break
                    prefix.append(good)
                if len(prefix) >= min(len(correct), len(observed)):
                    raise ValueError("Prefix-only error needs an EOS-aware protocol; stop rather than silently substitute")
            at = len(prefix); good = correct[at]
            tokens = probe.tokenize(row["rendered_prompt"], add_special=True)+prefix
            logits = probe.evaluate(tokens)
            order = np.argsort(logits)[::-1]
            bad = observed[at] if not row["score"]["correct"] else int(next(i for i in order if i != good))
            info = {"id": row["id"], "domain": row["domain"], "tokens": tokens,
                    "prefix_tokens": prefix, "correct_token": good, "contrast_token": bad,
                    "correct_piece": probe.piece(good), "contrast_piece": probe.piece(bad),
                    "original_margin": float(logits[good]-logits[bad]),
                    "original_top_id": int(logits.argmax()), "original_top_piece": probe.piece(int(logits.argmax())),
                    "original_top_correct": int(logits.argmax()) == good,
                    "server_answer_correct": row["score"]["correct"],
                    "server_probe_first_error_agree": int(logits.argmax()) == observed[at],
                    "top": [{"id":int(i), "piece":probe.piece(int(i)), "logit":float(logits[i])} for i in order[:6]]}
            rows.append(info)
            for layer in LAYERS: traces[f"{row['id']}__{layer}"] = probe.trace(f"ffn_geglu-{layer}")
            print(json.dumps({k:v for k,v in info.items() if k not in ("tokens","top","prefix_tokens")}), flush=True)
    finally: probe.close()
    trace_path = args.out.with_suffix(".npz")
    if trace_path.exists(): raise ValueError("Refusing to replace trace archive")
    np.savez_compressed(trace_path, **traces)
    # All matrix operations occur after the large inference context is closed.
    groups = []
    for layer in LAYERS:
        down = down_matrix(model, quant, layer)
        contributions = []
        for row in rows:
            contrast = embedding_mean(model, quant, [row["correct_token"]])-embedding_mean(model, quant, [row["contrast_token"]])
            value = traces[f"{row['id']}__{layer}"]*(contrast @ down)
            contributions.append(value)
        stack = np.stack(contributions)
        normalized = stack/np.maximum(np.linalg.norm(stack, axis=1, keepdims=True), 1e-9)
        # Equal domains (each has 8 cases), including already correct cases.
        score = np.mean([normalized[[i for i,r in enumerate(rows) if r["domain"] == d]].mean(axis=0)
                         for d in DOMAINS], axis=0)
        selected = np.argsort(score, kind="stable")[:CHANNEL_COUNT].astype(int).tolist()
        norms = row_norms(model, quant, layer)
        control, ratios = matched_control(selected, norms)
        group = {"layer": layer, "channels": selected, "factor": 0.0,
                 "control_channels": control, "control_up_row_norm_ratios": ratios,
                 "selection": [{"channel": channel, "mean_normalized_attribution": float(score[channel]),
                                "negative_cases": int((stack[:,channel] < 0).sum()),
                                "case_contributions": {r["id"]:float(stack[i,channel]) for i,r in enumerate(rows)}}
                               for channel in selected]}
        groups.append(group); del down
    output = {"method": "actual GEGLU activation x direct output embedding contrast; screening heuristic, NOT gradients or causal proof",
              "model_sha256": SOURCE_SHA_E4B, "baseline_sha256": file_sha256(args.baseline),
              "probe_library_sha256": file_sha256(args.library), "probe_source_sha256": file_sha256(pathlib.Path(__file__).with_name("astra_wsp_probe.cpp")),
              "trace_archive": str(trace_path), "trace_archive_sha256": file_sha256(trace_path),
              "layers": list(LAYERS), "channels_per_group": CHANNEL_COUNT, "factor": 0.0,
              "observations": rows, "groups": groups, "elapsed_s": round(time.monotonic()-started, 3)}
    args.out.write_text(json.dumps(output, indent=2)+"\n")
    print(json.dumps({"groups": [{k:v for k,v in g.items() if k != "selection"} for g in groups], "output": str(args.out)}, indent=2))


def summarize_causal(rows):
    fixed = [r for r in rows if not r["original_top_correct"] and r["modified_top_correct"]]
    lost = [r for r in rows if r["original_top_correct"] and not r["modified_top_correct"]]
    server_failed_fixes = [r for r in fixed if not r["server_answer_correct"]]
    return {"fixed_ids": [r["id"] for r in fixed], "lost_ids": [r["id"] for r in lost],
            "server_failed_fix_ids": [r["id"] for r in server_failed_fixes],
            "fixed_domains": sorted({r["domain"] for r in server_failed_fixes}),
            "net_discrete_fixes": len(fixed)-len(lost),
            "mean_margin_change": float(np.mean([r["margin_change"] for r in rows])),
            "changed_top_ids": [r["id"] for r in rows if r["original_top_id"] != r["modified_top_id"]]}


def causal_gate(summary):
    return (len(summary["server_failed_fix_ids"]) >= 2 and len(summary["fixed_domains"]) >= 2
            and not summary["lost_ids"] and summary["net_discrete_fixes"] >= 2)


def causal(args):
    if args.out.exists(): raise ValueError("Refusing to replace causal results")
    observations = json.loads(args.observations.read_text())
    if observations["layers"] != list(LAYERS) or observations["factor"] != 0.0: raise ValueError("Non-preregistered intervention")
    if file_sha256(args.model) != SOURCE_SHA_E4B or file_sha256(args.library) != observations["probe_library_sha256"]:
        raise ValueError("Wrong original or probe")
    started = time.monotonic(); probe = Probe(args.library, args.model, args.backend); reports = []
    checkpoint = args.out.with_suffix(".checkpoint.json")
    baseline = {}
    try:
        # Re-establish numerical agreement with the recorded baseline after reload.
        for row in observations["observations"]:
            probe.intervene(); logits = probe.evaluate(row["tokens"])
            good, bad = row["correct_token"], row["contrast_token"]
            margin = float(logits[good]-logits[bad])
            if int(logits.argmax()) != row["original_top_id"] or abs(margin-row["original_margin"]) > 0.001:
                raise ValueError(f"Probe reload disagreement for {row['id']}")
            baseline[row["id"]] = (int(logits.argmax()), margin)

        def evaluate(group, control=False):
            channels = group["control_channels"] if control else group["channels"]
            results = []; probe.intervene(group["layer"], channels, 0.0)
            for row in observations["observations"]:
                logits = probe.evaluate(row["tokens"])
                good, bad = row["correct_token"], row["contrast_token"]
                top, margin = baseline[row["id"]]
                result = {"id": row["id"], "domain": row["domain"], "server_answer_correct": row["server_answer_correct"],
                          "original_top_id": top, "modified_top_id": int(logits.argmax()),
                          "original_top_correct": top == good, "modified_top_correct": int(logits.argmax()) == good,
                          "original_margin": margin, "modified_margin": float(logits[good]-logits[bad]),
                          "margin_change": float(logits[good]-logits[bad])-margin,
                          "modified_top_piece": probe.piece(int(logits.argmax())),
                          "actual_intervened_activation_values": probe.lib.astra_changes(probe.ptr)}
                changes = result["actual_intervened_activation_values"]
                # The engine may prune non-output positions in the final layer.
                # The unchanged C++ callback loops over every materialized
                # position and all selected channels; it records one change
                # per position/channel. Do not mistake pruned tokens for a
                # missing intervention. See preregistration amendment 1.
                if changes < CHANNEL_COUNT or changes > len(row["tokens"])*CHANNEL_COUNT or changes % CHANNEL_COUNT:
                    raise ValueError("Invalid materialized-position/channel intervention count")
                result["materialized_positions_intervened"] = changes//CHANNEL_COUNT
                result["input_token_count"] = len(row["tokens"])
                results.append(result)
                print(json.dumps({"layer": group["layer"], "control": control, **result}), flush=True)
            summary = summarize_causal(results)
            report = {"layer":group["layer"], "channels":channels, "factor":0.0, "control":control,
                      "results":results, "summary":summary, "passes_discrete_gate":causal_gate(summary)}
            reports.append(report); checkpoint.write_text(json.dumps(reports, indent=2)+"\n")
            return report

        for group in observations["groups"]: evaluate(group)
        eligible = [r for r in reports if r["passes_discrete_gate"]]
        eligible.sort(key=lambda r: (-r["summary"]["net_discrete_fixes"], -r["summary"]["mean_margin_change"], r["layer"]))
        chosen = eligible[0] if eligible else None
        # If no group has any positive causal leverage, still evaluate the best
        # margin group as a diagnostic control but never create a weight candidate.
        nominated = chosen or sorted(reports, key=lambda r: (-r["summary"]["net_discrete_fixes"], -r["summary"]["mean_margin_change"], r["layer"]))[0]
        group = next(g for g in observations["groups"] if g["layer"] == nominated["layer"])
        control = evaluate(group, control=True)
        passes = bool(chosen and chosen["summary"]["net_discrete_fixes"] > control["summary"]["net_discrete_fixes"])
    finally: probe.close()
    output = {"model_sha256": SOURCE_SHA_E4B, "observations_sha256":file_sha256(args.observations),
              "scope": "forward activation intervention only; not physical weights or generated-answer accuracy",
              "reports": reports, "nominated_layer": nominated["layer"],
              "physical_candidate_authorized": passes,
              "selected": {k:v for k,v in chosen.items() if k in ("layer","channels","factor")} if passes else None,
              "decision": "physical candidate may be constructed and independently evaluated" if passes else "STOP: no group passes discrete cross-domain and matched-control gates",
              "elapsed_s": round(time.monotonic()-started,3)}
    args.out.write_text(json.dumps(output, indent=2)+"\n")
    print(json.dumps({k:v for k,v in output.items() if k != "reports"}, indent=2))


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model",type=pathlib.Path,required=True)
    p.add_argument("--backend",type=pathlib.Path,required=True)
    p.add_argument("--library",type=pathlib.Path,required=True)
    sub=p.add_subparsers(dest="command",required=True)
    o=sub.add_parser("observe"); o.add_argument("--baseline",type=pathlib.Path,required=True); o.add_argument("--out",type=pathlib.Path,required=True); o.set_defaults(fn=observe)
    c=sub.add_parser("causal"); c.add_argument("--observations",type=pathlib.Path,required=True); c.add_argument("--out",type=pathlib.Path,required=True); c.set_defaults(fn=causal)
    args=p.parse_args(); args.fn(args)


if __name__ == "__main__": main()
