# Bounded cross-domain WSP falsification pilot

This second iteration follows a failed four-row, 0.75-scale layer-41 edit whose
32 full answers were unchanged. It does not assume that direct weight editing
can add reasoning skills. It tests whether larger, cross-domain late-MLP
interventions expose a reproducible obstruction worth encoding in weights.

## Preregistered sequence (before new model inference)

1. Freeze 32 development and 32 held-out instances, eight each in logic,
   quantitative reasoning, Python tracing, and explicit causal/common-sense
   reasoning. Golds use exact arithmetic, enumerated constraints, authored-code
   execution, or explicit causal assumptions. The suites share task families;
   holdout is **in-family**, not an independent standardized benchmark. Do not
   query held-out model outputs until a physical candidate is fixed.
2. Run authentic original `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`
   with pinned b12211 CPU inference: context 2048, 2 threads, batch 128,
   microbatch 64, temperature 0, seed 42, 128 output tokens, thinking disabled.
   Exact prompts and complete responses are recorded. These direct-answer
   conditions measure that operating point, not maximum reasoning capacity.
3. Capture actual GEGLU activations at the first differing gold/observed token
   of each failed dev answer. For successful answers, use the first gold token
   and strongest competing token. Include every dev case in screening so
   correct cases contribute a preservation signal. There is no gradient,
   optimizer, backpropagation, LoRA, fine-tuning, or external training set.
4. In each of layers **35, 38, 41**, nominate exactly **16** channels with the
   most negative mean, per-case-L2-normalized activation times down-projection
   output-embedding contrast. Domains are equally weighted. This is a
   heuristic that ignores later nonlinearities; it is not causal proof.
5. Test exactly those three groups at **factor 0** by actual graph callback,
   applied to every prompt token. Re-evaluate all original probe choices once
   after reload and abort if top-token decisions disagree or contrast margins
   differ by more than 0.001. No layer/factor grid and no adaptive channel
   revision are allowed. Norm-matched controls are selected deterministically
   from unselected same-layer channels by nearest FFN-up row L2 norm.
6. A group passes the causal gate only if it fixes at least **two** originally
   failed discrete first-error token choices across at least **two domains**,
   loses **zero** originally correct probe choices, and has at least two net
   fixes. Select among eligible groups by net discrete fixes, then mean margin
   gain, then ascending layer. Run the selected group's norm-matched control;
   selected net fixes must strictly exceed control net fixes. If no hypothesis
   passes, run the highest-ranked group's control for diagnostic comparison,
   **stop without writing a physical candidate**, and leave holdout unqueried.
7. Only a passing group authorizes one independent physical GGUF: set Q4_0
   FP16 scales to zero in selected FFN-up rows, preserving all four-bit codes,
   metadata, and other bytes. The original is never edited or replaced. Hash
   source and candidate, independently compare whole files to the signed patch,
   and test generated full answers with identical prompts/sampling. Probe
   decisions alone never establish improved task performance.
8. If constructed, the candidate must improve full-answer dev by at least
   **three net cases across two domains with no domain net regression** before
   a promotion claim is considered. Regardless of dev failure, its frozen
   candidate can receive one diagnostic paired holdout run, with no further
   edits. Include the existing four-case Korean-output smoke suite with explicit
   Korean-output requests as a secondary non-target language regression check.
9. Held-out promotion gate: at least **six net additional correct cases**,
   one-sided exact paired sign-test p <= 0.05, improvements in at least **three
   of four domains**, no domain net regression, no newly failed Korean smoke
   case, and zero request errors/truncations. Also require the preceding dev,
   causal, and byte-integrity gates. Any failure rejects the candidate.

Even passing these gates supports only a pilot finding, not general reasoning
or multilingual gains. Small, nonrandom task collections and in-family splits
make nominal sign-test thresholds an inadequate population-level guarantee.
The control can detect some arbitrary-perturbation effects but does not prove
unique semantic localization or eliminate development-set selection bias.

## Compute budget and stop conditions

At most 32 original dev generations; 32 observation forwards; 32 reload-check
forwards; three groups x 32 intervention forwards; and one control x 32 forwards.
Only if admitted: one physical candidate, 32 candidate dev generations, paired
32-case holdout runs, and paired four-case Korean smoke. One large model process
at a time. A new model is not written merely to obtain a different checksum.
Missing expected activations, incompatible token prefixes, inference errors,
unexplained baseline disagreement, or causal-gate failure stop the experiment.

The selected channels are not called "reasoning neurons." A short-reasoning
attention edit such as ThinkEdit is not blindly transplanted: the prerequisite
of a pervasive premature-short-thought failure has not been established in
this Gemma checkpoint, and the current experiment does not measure that
mechanism. No original Qwen repetition circuit is claimed.

## Files and reproduction

Run from `gemma_wsp_lab/` beside `gemma-models/` and `llama-cpu/`:

```bash
OPENBLAS_NUM_THREADS=1 python astra_general_tests.py -v
python astra_general_suite.py --outdir astra_general_suites
python astra_general_benchmark.py \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --server ../llama-cpu/llama-b12211/llama-server \
  --suite astra_general_suites/dev.jsonl --outdir astra_general_original_dev \
  --label official-general-dev \
  --expected-sha256 676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee
OPENBLAS_NUM_THREADS=1 python astra_general_activation.py \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --backend ../llama-cpu/llama-b12211 --library ../astra_wsp_probe.so \
  observe --baseline astra_general_original_dev/results.json \
  --out astra_general_observations.json
OPENBLAS_NUM_THREADS=1 python astra_general_activation.py \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --backend ../llama-cpu/llama-b12211 --library ../astra_wsp_probe.so \
  causal --observations astra_general_observations.json \
  --out astra_general_causal.json
```

The probe is the existing, unchanged `astra_wsp_probe.cpp`, compiled against
the pinned b12211 headers with `astra_wsp_build_probe.py`. Its source/library
hashes are recorded. All output commands refuse to overwrite prior experiment
records; reproduce in a fresh output location. The suite generator and grader
are versioned and their hashes are frozen in `astra_general_preregistration.json`.
