# Cross-domain WSP iteration: rejected at the causal gate

**No improved general-reasoning checkpoint was established.** Three stronger,
activation-guided direct-edit hypotheses were actually tested on the authentic
local Gemma 4 E4B Q4_0 model. Each failed the frozen cross-domain causal gate.
Consequently this iteration creates **no new GGUF**, does not change or replace
the original, and does not query the frozen held-out set. Keep using the
official original. The previous physically edited, rejected candidate is also
left unchanged.

This is a measured negative result, not a claim that WSP is impossible. It
rejects these three bounded, single-layer channel-ablation hypotheses. It does
not establish that every possible direct edit would fail, or that the model
has no reasoning capacity under different inference conditions.

## Original full-answer baseline

Thirty-two development cases cover four domains, with eight cases each. Exact
arithmetic and enumerated constraints supply numeric/logical golds; only the
authored reference programs are executed for Python golds. Model answers are
parsed as data, never executed. Causal questions specify assumptions rather
than treating unsupported observational associations as causal facts.

| Domain | Frozen strict score | Capitalization-insensitive sensitivity |
| --- | ---: | ---: |
| Deductive and constraint logic | 3/8 | 4/8 |
| Quantitative reasoning | 3/8 | 3/8 |
| Python program tracing | 0/8 | 0/8 |
| Causal/common-sense reasoning | 7/8 | 8/8 |
| Total | **13/32** | **15/32** |

Two strict failures are formatting-only: `Red` versus `red` and `Drawer` versus
`drawer`. They are not reasoning errors. The sensitivity count is transparently
post-hoc and does not replace the frozen primary score. A conservative
post-registration veto also prevents these formatting fixes from qualifying
as substantive cross-domain causal improvement. No tested hypothesis fixed
either formatting case, so this veto did not determine the eventual rejection.

All 32 original requests completed without errors or truncation. These scores
describe a **direct-answer, thinking-disabled CPU operating point**, not the
checkpoint's maximum possible reasoning ability. The selected problem mix has
a code floor and a causal ceiling, so it is not a balanced difficulty estimate.

## Actual causal interventions

Actual GEGLU activations, not embedding similarities substituted for
activations, were observed at the first wrong answer token on failed dev cases.
Already successful cases contributed a preservation signal at their first
answer token. A direct logit-lens heuristic nominated sixteen channels in each
of layers 35, 38, and 41. The complete channel identities, per-case scores,
captured activation archive hash, and disjoint norm-matched control groups are
recorded in `astra_general_observations.json`.

Exactly three predefined groups were zeroed in the actual inference graph.
No gradients, optimizer, training, fine-tuning, LoRA, adapter, factor grid, or
post-result channel revision was used. An FFN-up row zeroing would implement
the same channel ablation in a separate GGUF if a group qualified.

| Group | Correct first-error choices gained | Correct choices lost | Mean contrast-logit change | Causal gate |
| --- | ---: | ---: | ---: | --- |
| Layer 35, 16 selected channels | 1, quantitative only | 0 | +0.178075 | Fail |
| Layer 38, 16 selected channels | 1, logic only | 0 | +0.235244 | Fail |
| Layer 41, 16 selected channels | 0 | 0 | +0.345386 | Fail |
| Layer 38, 16 norm-matched control channels | 0 | 0 | -0.011627 | Diagnostic only |

The frozen gate requires at least two failed discrete choices corrected across
at least two domains, no originally correct choice lost, and performance
strictly exceeding a matched control. **None of the three hypotheses satisfies
the cross-domain requirement.** The layer-38 group, highest-ranked among the
failed hypotheses under the frozen ordering, receives the single diagnostic
control comparison; it is not promoted because it has the largest isolated
token improvement.

Two genuine prefix-level causal changes occurred:

- Layer 35 changes the first wrong digit of `quant-dev-02` from `6` to the gold
  `3`; its gold-versus-observed-wrong margin moves from -0.812807 to +1.771988.
- Layer 38 changes `logic-dev-01` from `1` to the gold `2`; that margin moves
  from -0.091402 to +0.166059.

These are **not two demonstrated full-task fixes in one model**. They occur in
different, separately tested interventions; a first-error correction does not
guarantee a correct continuation. No combined intervention was tested or
constructed. Layer 35 also changes one wrong logic choice to another wrong
choice; layer 41 changes one wrong code choice to another wrong choice. Those
changes receive no correctness credit.

The larger mean margin shift in layer 41 despite zero correct choices gained
is a concrete warning against treating logit movement as improved reasoning.
The matched control changes no top-token decisions. Its up-row norm ratios
range from 0.999621 to 1.000973 (maximum relative discrepancy below 0.10%).
The selected layer-38 group has a real local effect beyond this control, but
one isolated logic-token fix still does not meet the cross-domain gate.

## Provenance and safeguards

The original model is the 5,154,941,280-byte GGUF with SHA256
`676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`.
The b12211 server hash, prompt template, exact requests, sampler, scorer, suite
hashes, and probe source/library hashes are recorded. The original and probe
are evaluated sequentially; no two large model processes run concurrently.

The local preregistration was frozen before this iteration's first inference.
It preserves exact source and suite hashes. Two transparent amendments follow:

1. Before new activation/causal results, inspection of the previous pilot's
   counts exposed late-layer position pruning. A count assertion was corrected
   and the old/new code hashes and exact patch preserved. All selection and
   quality gates remained unchanged. Actual runs materialize one output
   position in **each of the three probed late layers** for these prefixes;
   every selected channel in that materialized position is changed. All
   records contain both the materialized-position and input-token counts.
2. After baseline generation, the two capitalization-only errors prompted the
   additional conservative substantive-improvement veto described above. The
   frozen scorer and selection formula were not changed.

All 32 probe reload checks reproduced their original top token and margin
within the preregistered 0.001 tolerance. One original C-API/server prediction
differs at a forced common prefix: for `quant-dev-07`, the server answer is
`28` while the probe's next token after `2` is `6`. Both are wrong against
gold `25`. This discrepancy is preserved, not credited as a fix; probe results
cannot substitute for an independently paired full-answer model evaluation.

The in-memory interventions do not write the GGUF. The candidate-construction
script is fail-closed on failed causal gates. No model file is manufactured
merely to produce a changed checksum.

The final replay verified the original's full SHA256 unchanged, reproduced
every stored score and causal-gate decision, checked the frozen source/suite
hashes with the versioned count amendment, and verified the activation archive.
A guarded-constructor negative test rejected this run's failed causal result
before creating either a patch or a candidate file. The exact amendment patch
also reverse-applies cleanly and reconstructs the originally registered source
SHA256.

The iteration performed **32 full-answer generations and 192 prefix forward
evaluations** (32 observation, 32 reload check, 96 selected-group, and 32 control
forwards). Recorded phase times sum to 776.662 seconds, approximately 12.9
minutes; that excludes preparation and some hash/model-loading overhead. All
seven new Python files compile. The six focused tests, paired-comparator
identity test, and constructor-refusal test passed. These are experiment
machinery checks, not evidence of better model quality.

## Held-out and deployment decision

The 32 held-out cases were generated and hashed before inference, but **no
held-out model outputs were queried**. They remain available for a future
genuinely new, separately registered hypothesis. No candidate full-answer
development or held-out comparison exists in this iteration because the
preconstruction gate failed. No held-out accuracy or p-value is inferred.

The further registered promotion conditions (three net dev wins and six net
held-out wins, coverage across domains, exact paired sign-test threshold,
byte-level integrity, and Korean-output regression checks) were therefore
never reached. The Korean smoke tests were intentionally not run without an
admitted physical candidate; **no multilingual or Korean reasoning gain is
claimed**.

These are small procedural/hand-authored diagnostics with in-family held-out
variants, not MATH-500, GSM8K, HumanEval, BBH, or a representative general
reasoning battery. Even a nominal paired p-value on this collection would not
establish a general-intelligence improvement. There is no multi-seed study,
independent task-author evaluation, long-reasoning comparison, broad safety
study, or target-GPU test. Matching up-row norms alone does not match all
activation/contribution statistics or establish semantic neuron identity.

## Reproduction and evidence

- `astra_general_protocol.md`: frozen experimental sequence and commands.
- `astra_general_preregistration.json`: original source, engine, and suite hashes.
- `astra_general_amendment_01.md`, `.json`, `.patch`: transparent count fix.
- `astra_general_amendment_02.md`: capitalization safeguard and sensitivity.
- `astra_general_suites/dev.jsonl`, `holdout.jsonl`: frozen 32+32 instances.
- `astra_general_original_dev/results.json`: complete original requests,
  server-rendered prompts, raw responses, scores, and timing.
- `astra_general_observations.json` and `.npz`: actual activation evidence and
  fixed nominated/control channel sets. The archive is reproducible locally.
- `astra_general_causal.json`: all original/intervened paired prefix results,
  matched control, callback counts, and the final stop decision.
- `astra_general_verify.py`: provenance and result replay, including a fresh
  full-file original-model checksum.
- `astra_general_integrity.json`: final replay and integrity result.

Recheck completed artifacts without loading another inference context:

```bash
OPENBLAS_NUM_THREADS=1 python astra_general_tests.py -v
OPENBLAS_NUM_THREADS=1 python astra_general_verify.py \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --out astra_general_integrity_recheck.json
```

The unchanged low-level probe is built by the existing
`astra_wsp_build_probe.py` against pinned b12211 headers; see the frozen
protocol for invocation. `astra_general_make_candidate.py` and
`astra_general_compare.py` provide guarded construction/comparison only if a
future reproduction genuinely passes the fixed gates; they do not override
this run's rejection. `astra_general_tests.py` contains six passing oracle,
scorer, control-disjointness, and gate tests. The paired comparator also passed
an identity/no-improvement check on the actual baseline.
