# Direct Q4_0 code-edit attention experiment

This new experiment tests deletion of a late attention head's learned output
contribution, not the previous FFN row-scale damping hypothesis. It uses
development golds only to select a bounded forward-only intervention. No
gradient, optimizer, training, LoRA, prompt modification, or output-head edit
is permitted. Its purpose is an actual physical quantized-code candidate and
paired complete-answer evaluation, even if the candidate fails.

## Frozen before new inference

- Original GGUF: 5,154,941,280 bytes; SHA256
  `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`.
- Reuse the unchanged 32-case general development baseline and 32-case
  previously unqueried general holdout. The two capitalization-only errors
  cannot qualify as substantive development wins.
- Observe `kqv_out-L` immediately before the learned attention output matrix
  in layers 35, 38, and 41. The pinned b12211 `src/llama-graph.cpp` confirms
  this tensor's role. Infer head widths from each layer's Q-normalization
  tensor and validate against the attention-output width.
- Rank attention heads by equal-domain mean normalized direct contribution
  to gold-versus-observed-wrong token contrasts, using actual activations.
  This is a screening heuristic, not a causal claim. All 32 development
  cases, including correct ones, contribute to selection.
- Nominate exactly the two most negative heads from each of the three layers
  (six single-head interventions). Test each on all 32 recorded development
  prefix probes. Apply zeroing to all materialized positions; validate counts.
- Choose exactly one head by most net substantive wrong-to-correct prefix
  fixes, then fewest correct-to-wrong losses, then mean contrast-margin gain,
  then layer/head index. Also measure the least-negative head in that same
  layer as a diagnostic control; do not revise selection afterward. If all
  candidates are unhelpful, still create the best bounded diagnostic candidate
  as explicitly experimental, never call it an improvement from margins alone.
- Physically set the selected head's Q4_0 output-projection input-column
  codes to 8 (`qs=0x88` for whole 32-weight blocks). This is **exact zero in
  the Q4_0 lattice**, independent of each signed FP16 scale. Preserve every
  scale and all bytes outside those `qs` fields. No blind offset edits: parse
  GGUF and derive column/head/block addresses. Never overwrite the original.
- Audit source/candidate full SHA256, independent whole-file byte diffs,
  matrix coordinates, changed code count, and decoded L2/max deltas. Verify
  the physical model reproduces the chosen causal intervention on prefixes
  within floating-point/quantized-activation differences; report discrepancies.
- Run the existing unmodified benchmark for candidate dev, original holdout,
  and candidate holdout with exact request equality. Freeze candidate before
  either holdout is run; no holdout-driven revision. Record complete outputs,
  accuracy, wins/losses, latency and format sensitivity. Run paired existing
  Korean-output regression cases if feasible.
- Any demonstrated full-answer dev gain is development-selected and cannot
  establish generalization. Heldout is small and in-family. Broad reasoning,
  Korean ability, or speedup requires separate evidence. Default remains the
  original unless improvement is convincingly validated without regressions.

## Primary implementation references inspected

- llama.cpp b12211 `src/models/gemma4.cpp`, Git blob
  `9c061310ded85cb46d20ec767ac46be0da63f402`.
- llama.cpp b12211 `src/llama-graph.cpp`, Git blob
  `b38daca76660cd02f856591995b3f05aa31e54ac`.
- Existing local Q4_0 parser/dequantizer: d plus 16 packed bytes for 32
  values, lower/upper nibbles decoded as d times (q minus 8).

One model context at a time. Save scripts/results, not the 5.15 GB GGUF, to
the repository. This protocol supersedes neither previous failed protocols
nor their results; it starts a separately identified exploratory experiment.
