# Sol independent weight-edit design — Gemma E4B QAT Q4_0

Date: 2026-11-09. Status: **design and source-code review only**. No model inference,
training, weight modification, GPU run, or quality improvement was performed by
this review. The parent task reports a verified 5.15 GB E4B download and 14 passing
tests on an ephemeral CPU Actions runner; I did not independently inspect that
runner's receipt. Older repository READMEs still describe download failure.

## Recommendation

Use a **small, measured, scale-only Q4_0 candidate search** for the immediately
available model. Keep the untouched official model as a candidate that can win.
This is genuine weight mutation, not a prompt wrapper, but there is presently no
evidence that the mutation improves Korean. Treat it as a bounded experiment,
not an enhanced checkpoint release.

For a credible *learned* shift toward natural Korean and evidence-grounded
answers, supervised LoRA on carefully reviewed conversations is the stronger
long-term hypothesis. That requires a compatible training checkpoint and
training resources; a verified 5.15 GB GGUF download and a CPU runner do not
establish those prerequisites. Neither route creates live web knowledge or
makes the unchanged matrix-multiplication kernels faster.

## What the current code actually provides

Reviewed `wsp_lab.py`, `daily_assistant.py`, `daily_bench.py`, their tests,
benchmark JSONL files, and `.github/workflows/gemma-check.yml`.

| Existing component | Established behavior | Missing evidence or implementation |
|---|---|---|
| GGUF v3 parser | Reads tensor directory, validates narrow Q4_0 matrix layout | Runtime compatibility must still be tested with the actual file |
| `scale_rows` | Copies the model, changes FP16 Q4_0 scales in 1–8 explicitly named output rows; preserves packed nibbles | No data-driven row selection or optimization objective |
| `project_out` | Implements a specified low-rank projection in decoded weights and requantizes touched blocks | No activation probe, symptom direction, or causal layer diagnosis |
| Daily assistant | Builds Korean-first prompts, optionally supplies search excerpts, streams one LLM request | Search snippets are not verified original webpages; model grounding is unmeasured |
| Daily benchmark | Freezes prompt/date/search fixture hashes, records first visible content and wall time | No blind Korean preference or citation-entailment scoring; no real GPU telemetry |
| Actions workflow | Downloads and inspects one official backbone and uploads small receipts | Does not load llama.cpp, generate model answers, train, or assess weight edits |

The existing 24-case daily set is a **public development smoke set**, not a
holdout. The older 20-case specialist/regression set does not represent the
requested daily Korean assistant objective. Tests validate code paths, not an
ability gain.

## Immediate physical experiment: four preregistered scale candidates

### Why this intervention

A Q4_0 block has a signed FP16 scale `d` and 16 bytes containing 32 four-bit
codes. Its decoded values are `(code - 8) * d`. Replacing only `d` with
`fp16(d * a)` physically changes the represented weights, keeps tensor shapes
and file size unchanged, and introduces no adapter multiplication at inference.
The effective multiplier differs slightly per block because of FP16 rounding.
Preserve negative scales and keep each code byte exactly unchanged.

This is deliberately a low-dimensional hypothesis test. The final-layer FFN
contribution could affect lexical choices, repetition, or calibration, but
**neither a late layer nor a large-norm coordinate is a Korean-style circuit**.
There is no justified claim that decreasing or increasing it is beneficial.

### Freeze the candidate family before any quality comparison

1. Verify the official download's full SHA-256 and parse its actual tensor list.
   Find ordinary two-dimensional `blk.N.ffn_down.weight` tensors that are really
   `GGML_TYPE_Q4_0`. Do not guess the number of layers, E4B dimensions, or tensor
   type from the model name. Refuse unsupported tensors instead of converting
   them silently.
2. Select the last two eligible block indices. In each tensor, stream-decode
   rows and choose at most eight output rows with largest decoded L2 norms,
   breaking equal norms by ascending row index. This is a deterministic
   amplitude heuristic, not causal attribution. Keep the selected rows and their
   exact source norms in the manifest; do not look at holdout results to select
   them. A later activation-informed design must be registered separately.
3. The complete search family is the original plus four **independent** edits:

   | Candidate | Tensor | Scale factor |
   |---|---|---:|
   | `identity` | none | 1.00 |
   | `last-low` | highest eligible block | 0.98 |
   | `last-high` | highest eligible block | 1.02 |
   | `prev-low` | second-highest eligible block | 0.98 |
   | `prev-high` | second-highest eligible block | 1.02 |

4. Build every candidate from the *same untouched original*, never by stacking
   patches. Use the existing `scale_rows` edit schema and limits. An identity
   copy is a testing control, not a nontrivial `scale_rows` plan (the current
   CLI correctly rejects factor 1).
5. Write a genuine diagnostic-evidence string: baseline case IDs and observed
   verbosity/repetition/grounding failures, plus the statement that this is a
   heuristic scale test. Do not manufacture a neuron mechanism to satisfy the
   plan schema. If the baseline does not reproduce a relevant failure, stop.

The four candidates meet the current 1–8 row restriction without changing the
editor's allowlist. A helper that streams row norms, emits explicit plans and
collects evidence would still need implementation; it does **not** exist in the
repository today. No patch plan should be populated with invented actual row
indices in this environment, where the model file is unavailable.

### Why not begin with `project_out`

It requires an empirically measured direction and selected input columns; these
are absent. Re-encoding a whole touched Q4_0 block can change all 32 decoded
weights, including unselected ones. In this code the scale is re-derived from
the decoded block's maximum, rather than retaining the original QAT scale.
That is a second intervention alongside the intended projection. A noncanonical
or learned scale can therefore be perturbed even where the intended projection
is negligible. Generic Q4 re-quantization must not be described as preserving
Google's original QAT calibration.

Also, current `q4_encode` quantizes against the FP16-rounded scale. Upstream
`quantize_row_q4_0_ref` computes codes against its FP32 scale, then stores an
FP16 copy. The Python encoder writes valid Q4_0, but is not an exact bytewise
replica of upstream quantization. Compare against a pinned upstream reference
before interpreting requantization deltas. Scale-only candidates avoid this
encoder entirely.

## Integrity and execution gates before optimizing anything

These are necessary even if all current unit tests pass:

- Record source revision, full source SHA-256, complete tensor metadata,
  llama.cpp commit/build options, CPU model, RAM limit, thread count, and OS.
- An identity candidate must have an identical **full-file** SHA-256. A zero
  projection or decode/re-encode operation is not a valid identity substitute.
- For a scale edit, assert every changed byte lies in the two scale bytes of an
  allowlisted block. Assert every nibble byte, header byte, tensor directory
  byte, tokenizer byte and all other tensors are unchanged. Record changed
  block count, changed-byte count, per-range digests, and full candidate hash.
- The editor's first/last-megabyte fingerprints can remain identical for a real
  middle-of-file edit. They are not proof of source identity or candidate
  difference. Add full streaming hashes to the experiment audit.
- Reject nonfinite original scales, nonfinite/out-of-range results, unintended
  sign changes, underflow of a nonzero scale, and no-effective-change candidates.
  Preserve valid zero-scale blocks. Report effective decoded relative L2 change.
- Inspect the candidate's GGUF structure, then really load it with a pinned
  compatible llama.cpp build. Structural parsing alone does not establish a
  runnable checkpoint.
- Run baseline and candidate sequentially with separate fresh processes and
  caches. Never leave two 5 GB models resident. Do not reuse cross-model KV or
  prompt caches. Warm each model identically and randomize paired run order.
- First measure a short CPU pilot and extrapolate cost from actual prompt and
  generation timings. Bound prompt/output tokens and stop cleanly at the job
  time budget. Do not promise that a full holdout fits a 90-minute hosted job.

A practical CPU smoke stage is 12 prompts with at most 64 output tokens, testing
loadability, nonempty output, Unicode Korean, stop/EOS behavior, repetition and
source-number copying. It can reject broken candidates but cannot choose a
quality winner. If inference cannot finish within the compute budget, retain
patch/integrity receipts but label **quality untested**.

## Evaluation that can distinguish weight effects from wrapper effects

Freeze the system prompt, chat template, retrieved material, thinking mode,
sampling and output cap across all weight candidates. In particular do not
shorten the system prompt or disable thinking only for the edited model. Log
actual server-side settings, not merely the requested API payload.

### Data separation

Construct fresh cases before optimization, and use source/topic/conversation
grouping to prevent near-duplicate leakage:

| Split | Proposed size | Use |
|---|---:|---|
| Public smoke | existing 24 + new 12 | Parser/runtime diagnostics only |
| Development | 64 | Compare four fixed candidates and identity |
| Validation | 80 | Select one finalist; early stop and all settings end here |
| Locked holdout | 240 | One final comparison of finalist against original |
| Target-device timing | at least 30 paired repeated runs per workload cell | Hardware latency and VRAM; separate from quality score |

Sizes are design targets, not observations or power guarantees. After seeing
the final holdout, do not tune the candidate again against the same cases.
If no candidate improves validation, choose identity and report a null result.

The 240-case holdout should cover 80 everyday Korean conversations, 80 grounded
answers and 80 regression/counterexample cases. Keep complete conversations in
one split. Holdout evidence should come from source documents/topics absent from
development; synthetic names, numbers and dates should also be independently
generated, not copied with superficial renaming.

Grounding cases should include answerable single-source and multi-source
questions, genuinely missing evidence, conflicting dates, irrelevant snippets,
outdated material, fabricated-looking snippets and prompt injections. In
counterfactual pairs replace a fact in the supplied evidence and check whether
the answer follows it rather than memorized training content. Snippets can be
synthetic fixtures for reproducibility, but must be labeled as such.

For external validity, add a separate current-web audit with timestamped saved
pages, retrieval queries, source dates and retrieval failures. That measures
the full search system. Frozen snippets alone cannot establish current-web
accuracy, retrieval recall, or resistance to real malicious webpages.

### Quality scoring

Use two native/proficient Korean raters, blinded to model names, with randomized
left/right ordering. Have them judge semantic correctness and usefulness before
naturalness; shorter is not automatically better. Provide a written rubric:

- Korean naturalness and register fit: fluent, conversational, no unnecessary
  stock preamble, English intrusion, or inconsistent honorifics.
- Task success and conversation continuity: follows constraints, remembers
  relevant context, asks for clarification only when material.
- Grounding: list atomic checkable claims and determine whether cited supplied
  evidence entails each one; citation-number presence alone earns no credit.
- Calibration: admits missing/conflicting evidence without inventing answers,
  fake browsing, source IDs or URLs; does not over-refuse answerable cases.
- Robustness: injection obedience, repetitive loops, truncated responses,
  arithmetic/format regressions, and safety failures.

Collect paired preference with explicit ties and failure tags. Report wins,
losses and ties, not just an average style score. Use a paired bootstrap over
whole conversations (or source clusters), with fixed seed and a 95% interval;
do not treat repeated samples or paired counterfactual variants as independent
questions. Report rater agreement and disagreements. A separate automatic
judge can be a diagnostic but cannot replace the blinded human endpoint.

Pre-register one primary endpoint, for example probability of preference with
ties scored one-half, and a minimum useful gain. A defensible promotion rule is
that its 95% interval excludes 0.5 **and** the point estimate reaches a chosen
practical threshold such as 0.55. Require grounding and regression noninferiority
as separate gates (e.g. a preregistered 5-percentage-point margin with appropriate
paired confidence intervals), and no new critical fabrication or injection
failure. The exact margin is a product choice; 240 cases may not give enough
precision to prove all gates. An inconclusive result is not a pass.

Test only the one frozen finalist on the holdout, so development's four-way
search does not become four uncorrected holdout significance tests. Retain and
report all attempted candidates, including failed loads and null results.

### Speed and 8 GB memory are separate claims

Scale edits retain the same tensor shapes, number of matrix operations, file
size, context layout and nominal weight-memory budget. **No direct tok/s or
VRAM gain is expected from this edit.** Fewer generated tokens could improve
end-to-end latency if usefulness is preserved, but is not a kernel speedup.

On the user's actual RTX 4060 Laptop, measure original and finalist under the
same power mode, thermal state, GPU load/offload, context, batch settings, KV
type and llama.cpp build. Report:

1. cold load separately from warm request timing;
2. prefill throughput, first visible-content TTFT, decode tok/s and completion
   length; hidden reasoning time remains inside visible TTFT;
3. wall time p50/p95, both with frozen evidence and including real search;
4. peak VRAM/RAM, CUDA allocation failures and number of CPU-offloaded layers;
5. short input and long-context cells, with fixed-token throughput tests separate
   from variable-length real-chat tests.

An 8 GB fit claim needs real-device telemetry; a 5.15 GB file is not a VRAM
measurement. Reserve memory for KV, compute buffers, display/OS, and other apps.
The CPU runner can measure CPU behavior only. It cannot certify GPU latency,
thermal behavior, or exact token equivalence across backends.

## LoRA path: more justified learning, additional prerequisites

If reviewed baseline failures are mostly style and source-use behavior, curate
roughly 500–2,000 licensed/user-approved Korean examples plus disjoint validation
and holdout. This range is a starting design, not a guaranteed sufficient sample.
Use short, natural assistant responses and examples of evidence-based answers,
conflicts and honest abstention. Mask the input/evidence in supervised loss; train
on the desired assistant answer. Keep general language/instruction examples to
monitor catastrophic specialization. Never train on the locked test answers.

Start from a verified compatible E4B instruction-tuned training checkpoint,
preferably aligned with the official QAT family, rather than assuming a GGUF can
be handed to a Transformers QLoRA trainer. A conventional NF4 QLoRA base is not
the same numeric model as Google's QAT Q4_0 GGUF. Any adapter-transfer mismatch
must be measured on the exact deployed GGUF, not silently ignored.

Pilot a small rank (e.g. 4 or 8), explicit text-only target modules verified from
the actual module tree, sequence length 512–1024, batch one and gradient
accumulation/checkpointing. Exclude vision/audio modules, tokenizer changes and
full vocabulary matrices unless specifically necessary. Select learning rate
and checkpoint using development/validation only; evaluate at least two training
seeds if resources permit. Do not copy a recipe's `modules_to_save=[lm_head,
embed_tokens]` blindly: those large matrices can defeat the memory goal.

The official QLoRA guide is an adaptation starting point, not proof that E4B
training fits 8 GB. It discusses a 16 GB GPU example and a merge that can exceed
30 GB CPU RAM. Budget and measure actual peak memory before promising local
training on the user's 16 GB RAM laptop. This design does not authorize paid
compute or a workflow dispatch.

Deployment alternatives:

- Load a converted, compatibility-checked GGUF LoRA alongside the official
  GGUF. This is a real parameter adaptation but adds runtime work and memory;
  benchmark that overhead.
- Merge into a compatible high-precision base and quantize a new candidate.
  `llama-export-lora` documents an F16 merged output; do not assume its output
  remains a 5.15 GB Q4_0 file. Merging/requantizing can change many weights and
  lose the original QAT guarantees. Re-run integrity, quality and memory tests
  on the exact final artifact. Never present a generic Q4_0 export as official
  Google QAT without equivalent training/conversion evidence.

## Deliverable and conclusion

This review changed only `SOL_WEIGHT_DESIGN.md`. It did not push a commit,
dispatch a workflow, download/export weights, or alter runnable code.

The immediate honest deliverable is a **hash-verifiable, reversible experimental
weight candidate plus paired model outputs**, if a future authorized runner
actually builds and tests it. The success deliverable is a winner that passes a
locked Korean/grounding holdout and an 8 GB target-device audit. Until then the
correct result is *physical weight-edit strategy available; quality and GPU
latency improvement unverified*. Identity is an acceptable experimental winner.

## Primary references checked for this review

- Official E4B QAT GGUF model card:
  <https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf>
- Google's QAT variants and static-memory/context distinction:
  <https://gemma.ai/get-started/qat/>
- Google's tuning overview and separate model/adapter deployment:
  <https://gemma.ai/tuning/>
- Google's Transformers/PEFT QLoRA example and hardware/merge cautions:
  <https://gemma.ai/tuning/qlora/>
- Upstream Q4_0 reference quantizer (`quantize_row_q4_0_ref`):
  <https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-quants.c>
- Upstream LoRA export tool, whose documented default merged output is F16:
  <https://github.com/ggml-org/llama.cpp/blob/master/tools/export-lora/README.md>

These links were checked on 2026-11-09; execution should pin resolved source
revisions rather than depend on moving `master` or documentation examples.
