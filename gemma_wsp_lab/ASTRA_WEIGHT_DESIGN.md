# Quantization-preserving WSP for Gemma 4 E4B

**Status: research design only, 2026-11-09. No Gemma quality gain, edited checkpoint, GPU fit, or speedup is established by this document.**

## Decision

The most defensible genuine weight-space-programming experiment is to identify a **repeatable, localized failure** in the actual official Q4_0 checkpoint, derive a small causal correction, and write that correction directly into the GGUF. Do not try to manufacture broad Korean or reasoning ability by scaling arbitrary layers, removing a generic principal component, copying Qwen neuron indices, or changing the tokenizer.

Use two deliberately narrow edit families:

1. **Quantization-preserving MLP channel damping**: selected `ffn_up` output rows, changing only their existing Q4_0 block scales. This is the best first implementation for a channel-level causal hypothesis.
2. **Fixed-scale sparse projection**: selected `ffn_down` input columns, changing only their own integer codes while retaining all block scales and unrelated codes. Use this only when a harmful output direction has actually been measured.

Both produce a changed, standalone model weight file. Neither is a prompt trick, inference-time steering adapter, LoRA, fine-tuning, or a promise of improvement. Data-derived statistics and a small preregistered intervention comparison are permitted, but an unrestricted automatic black-box search should be described as optimization rather than credited as a hand-reasoned WSP result.

## Evidence and limits

The original WSP experiment repaired a pronounced looping defect in Qwen3.5-0.8B. Its additional experiment did not establish a math improvement in non-looping Gemma 3 270M. Therefore the research supports trying a targeted defect repair, not extrapolating the reported Qwen score increase to Gemma 4 or Korean conversation. [Original researchers' report](https://rikiyat.github.io/blog/weight-space-programming/)

The current official E4B configuration is a dense text backbone with hidden width 2560, intermediate width 10240, GELU-gated MLPs, and per-layer inputs. Its MLP is `down(activation(gate(x)) * up(x))`; the decoder applies a post-FFN normalization. Some layers can have a different MLP width. These are architecture clues, **not a substitute for inspecting the downloaded GGUF and pinned inference source**. [Google configuration](https://huggingface.co/google/gemma-4-E4B-it/raw/main/config.json), [Transformers implementation](https://github.com/huggingface/transformers/blob/main/src/transformers/models/gemma4/modeling_gemma4.py), [llama.cpp implementation](https://github.com/ggml-org/llama.cpp/blob/master/src/models/gemma4.cpp)

Q4_0 reconstructs a block's weights as `d * (q - 8)` with an FP16 scale and 4-bit codes. A format-preserving correction can retain either those codes or that scale. [Reference quantization implementation](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-quants.c)

The official model repository has checkpoint/tokenizer corrections in its history. Before any experiment, record the exact repository revision and full SHA256 of the file already downloaded. Never compare one revision's baseline with another revision's candidate. [Official files and history](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf/tree/main)

## Algorithm A: causal channel damping, scale-only encoding

For one dense MLP, let `U` be its up matrix, `G` its gate matrix, `D` its down matrix, and `a(x) = GELU(Gx) * Ux`. For selected intermediate channel `j`, write:

```text
U'[j, :] = alpha * U[j, :]
```

Before numerical rounding, this changes that channel's contribution from `D[:, j] * a_j` to `alpha * D[:, j] * a_j`. It is algebraically equivalent to scaling a down-projection column, but the up-projection **row** is contiguous in the GGUF Q4_0 storage layout. The same subsequent post-FFN norm receives the same pre-norm vector in either algebraic construction. This is not equivalent to simply scaling the already normalized residual contribution; evaluate the whole model.

Implementation for an inspected Q4_0 tensor of GGUF dimensions `[input_width, output_rows]`:

```text
assert tensor is the exact pinned dense blk.L.ffn_up.weight
assert input_width % 32 == 0
for selected row j:
    for each contiguous 32-value block in row j:
        read signed FP16 d and 16 packed code bytes
        write FP16(alpha * d) at the scale offset only
        keep every packed code byte unchanged
```

Begin with `alpha = 0.875`; test `0.75` only for a hypothesis that survived screening. No negative scaling, amplification, zeroing, layer removal, attention surgery, embedding edits, or output-head edits in the first experiment. Bounds are precautionary, not scientifically proven safe. Start with one channel; at most four independently implicated channels and two layers in a first release candidate.

Reject nonfinite scales, sign changes, nonzero-to-zero underflow, wrong tensor types, overlapping offsets, or an all-no-op edit. Report the actual per-block scale ratio because FP16 rounding means it is not uniformly exactly `alpha`. At width 2560, one row changes 80 scale fields (at most 160 bytes) affecting up to 2560 reconstructed weights. Report both changed bytes and reconstructed weights; do not call this a 160-parameter edit.

Existing `wsp_lab.py` only permits `ffn_down` tensors. Add a separately named and tested operation such as `damp_mlp_channels`, with its own narrow `ffn_up` allowlist and architecture checks. Do not bypass the allowlist with `--allow-non-gemma`. Existing `scale_rows` on `ffn_down` has a different meaning: it scales residual output coordinates, not MLP channels.

## Algorithm B: fixed-scale sparse direction removal

After establishing a measured pre-postnorm MLP-output direction `u`, selected channels `S`, and causal benefit, propose:

```text
u = u / norm(u)
for j in S:
    target[:, j] = D[:, j] - lambda * u * dot(u, D[:, j])
```

For each targeted reconstructed weight `target[r, j]` in a Q4_0 block, preserve its original signed scale `d`, then choose the code in `0..15` minimizing `abs(d * (q - 8) - target[r, j])`. Preserve all untargeted codes exactly, including the other nibble of a shared byte. A zero-scale block cannot realize a nonzero target without changing unrelated weights: leave it unchanged and count the unrealized change, or reject the candidate. Do not silently replace its scale.

This eliminates the existing `q4_encode(values)` path's collateral edits to unrelated weights within touched blocks. Its cost is that small target changes can round away and clipping can distort the intervention. Audit:

- Intended and realized delta norms, cosine alignment, relative realization error, clipped targets, unchanged targeted codes, and exact collateral change count (must be zero).
- Relative tensor norm change and per-column change, not only an aggregate over touched blocks.
- Recomputed actual projection onto `u` after quantization, including columns where the desired reduction was not achieved.

Do not automatically increase `lambda` until a desired score appears. Predeclare a tiny dose set, inspect realized effects, and discard a direction if the quantized intervention is ineffective or substantially misaligned. All candidates start from the original GGUF, never from the previously quantized candidate.

## How to choose an edit without guessing neurons

1. **Freeze the base and serving path.** Hash the model, tokenizer/chat template, benchmark data, engine commit, build options, sampling settings, and prompt renderer. First verify Korean output, stop tokens, role formatting, source insertion, and short arithmetic. A broken chat template is not a neural defect.
2. **Collect failures before editing.** Use separate development cases for Korean everyday conversation, source-grounded answers, and short reasoning. Label observable defects: repetitive continuation, unnecessary language switching, following a document's injected command, ignoring explicitly provided evidence, or invalid arithmetic. Do not assume all these share one circuit.
3. **Require a localized hypothesis.** A dozen unrelated reasoning mistakes are evidence against one sparse correction. An edit is not mandatory if no repeated defect is found.
4. **Probe the actual quantized execution.** Add an optional instrumented llama.cpp executable using its documented graph/evaluation hooks, or a small pinned graph instrumentation patch. First enumerate and verify tensor names/shapes; do not assume callback names are stable. Capture MLP channel activations before the down projection plus pre/post-FFN output summaries on selected token positions. The ordinary OpenAI-compatible server does not expose these internal activations.
5. **Avoid a giant activation dump.** Stream per-channel mean, variance, and selected top examples, and keep only a few relevant residual vectors. Align positions and match successful controls for task, language, input length, and generation stage. A high failure-vs-success activation contrast or a large output norm is a ranking heuristic, not causal proof.
6. **Inspect and explain a few hypotheses.** Read the selected up/gate rows, down columns, activation examples, and effects on failure/control tokens. State why damping a channel or removing a direction should address the specific failure. Do not attach labels such as “Korean neuron” from a top-token list alone.
7. **Run paired causal interventions.** Compare original, a byte-identical placebo, a preregistered norm-matched unrelated-channel control, and the proposed edit on identical development prompts. Test one channel or one direction first. The control is diagnostic only and is never eligible for deployment.
8. **Choose once, then hold out.** Select one candidate using development data, freeze its hash and edit recipe, then run an untouched holdout exactly once for the stated claim. If the result is inconclusive or harmful, the official original remains the deliverable.

For low-cost CPU screening, score short teacher-forced correct/incorrect continuations or short exact-answer tasks. This only filters obvious failures. It cannot establish natural Korean conversation quality, long-context evidence handling, or lower end-to-end latency; generated responses are still required.

## Feasible CPU-first execution budget

Do not expand the 5.15 GB GGUF into a whole FP16/FP32 copy or load an additional unquantized checkpoint. Use the actual quantized inference engine, memory-mapped source data, and streaming inspection of selected tensors. Check real runner RAM and disk; “standard runner” does not establish either capacity.

First run a pilot: three prompts, a short prompt-evaluation batch, peak RSS, free disk, prompt tokens/s, and generation tokens/s. Set a wall-time/token budget from those measurements. A practical first search is at most four causal hypotheses, two fixed doses each, with 16 short screening examples before longer development generation. Do not launch thousands of full answers on an unknown CPU budget.

Keep only the immutable original and one candidate file locally at a time. Preserve every recipe, exact sparse byte patch, and evaluation record; reconstruct discarded candidates from the original if needed. A compact patch must verify the full base hash and all expected old bytes before use, and write only a new output path. Do not rely on an ephemeral runner to retain the only useful result.

CPU results may establish a reproducible behavioral change in that CPU backend. They cannot establish RTX 4060 Laptop VRAM fit, CUDA numerical equivalence, or user-visible speed. Repeat the final paired test on the user's target GPU before promotion.

## Quality evaluation and honest acceptance criteria

Use disjoint development and sealed holdout collections. The existing 24 development cases are harness smoke tests, not evidence of broad quality improvement. A useful starting holdout is roughly 300 varied cases: 100 everyday Korean, 100 grounded information, and 100 modest reasoning, plus explicit multilingual, formatting, and safety regressions. The required sample size depends on the observed effect and acceptable regression margin; 300 does not automatically prove small gains.

For grounded questions, both models receive **the exact same retrieved document snapshot, timestamps, and prompt**. Include sufficient evidence, insufficient evidence, conflicting sources, dates, irrelevant retrieval, and instructions embedded inside documents. Score claim support, source attribution, uncertainty, and whether the answer was useful. Citation-shaped text alone is not correctness. Run live retrieval separately after this fixed-evidence test; it measures the application, not just the weights.

For conversation, use blinded randomized A/B judgments by a competent Korean reader, with independent adjudication of disagreements. Rate naturalness, relevance, register, multi-turn consistency, unsupported claims, and verbosity. For reasoning, score the final answer and required conditions, not merely the presence of an answer string. Keep responses and errors, including truncated outputs, in the report.

Predeclare one primary target metric and report paired wins/losses/ties, effect sizes, and uncertainty. Cluster resampling by conversation or source family, not by individual correlated turns. Binary tasks can use an exact paired test; repeated seeds are not independent new questions. Multiple development trials are not independent confirmations. Freeze the chosen candidate before holdout and do not repeatedly tune against it.

Promotion requires a real held-out primary improvement with a confidence interval excluding zero, no demonstrated material regression on prespecified dimensions, no new severe failures, and target-device memory/latency gates. “No statistically significant regression” is not proof of equivalence: show the noninferiority bound against a stated tolerance, or mark the outcome inconclusive. A smaller pilot may justify further testing, not a claim of a better general assistant.

## 8 GB deployment and latency

Preserving GGUF tensor shapes/types and adding no operators means these edits should not materially alter allocated weight memory or dense-kernel work. This is a structural expectation, not a measured speedup. Zeroing or damping a few channels does not make an ordinary dense CUDA kernel skip them. A behavior repair can reduce total answer time by shortening repeated output; separate that effect from tokens/s.

Start text-only with the projector disabled, one request slot, and a 4096-token context. Use the same cache type, flash-attention setting, thread count, GPU placement, batch sizes, and output limit for original and candidate. Choose only options supported by the pinned build and verify actual offloading in logs. Q8 KV cache may be an optional memory tradeoff after backend support and quality are tested; it must not be changed in only one arm.

On the RTX 4060 Laptop, measure after warm-up: VRAM peak, model/KV/compute allocation, CPU offload, prompt-processing tokens/s, generated tokens/s at fixed token counts, first visible answer-token latency, p50/p95 completion time, output length, and context-saturation behavior. Alternate original/candidate blocks to reduce thermal and clock bias, and repeat at 4K before testing 8K. Include ordinary desktop GPU usage and leave measured headroom rather than filling all nominal 8 GB.

Suggested engineering gates, to be confirmed by the user: no added CPU offload, no more than 5% median fixed-token throughput regression, no more than 10% p95 latency regression, and at least 0.5–1 GiB observed device headroom during representative use. These are proposed acceptance tolerances, not facts about this model's measured performance.

## Required implementation tests

- Golden Q4_0 decode vectors checked against pinned llama.cpp, including signed scales and both nibble positions.
- Scale-only edit: factor 1 is byte-identical; all code bytes and unselected rows remain exact; decoded changes match per-block realized scale ratios.
- Sparse projection: all original scale bytes and all unselected nibbles remain exact; zero scale, clipping, no-op and sign cases are explicit.
- End-to-end synthetic gated-MLP equivalence for up-row versus down-column scaling, including a subsequent RMS normalization; separately measure FP16 scale rounding differences.
- Full original SHA256 before/after; full candidate SHA256; manifest of every allowed changed byte; reject any change outside the manifest, metadata, tensor size, or layout.
- Safe failures for wrong architecture/type/rank, invalid index, duplicate selection, corrupt offsets, nonfinite factors, underflow, existing output path, and wrong base hash.
- Actual official-model load, finite logits, short Korean generation, original/placebo reproducibility, and rollback/reconstruction checks.
- Forward-hook capture disabled for all final latency tests; instrumented and uninstrumented baseline output equivalence checked before trusting probes.

The deliverable for a successful experiment is the reproducible sparse patch and exact compatible base hash, a loadable candidate GGUF where practical, and a complete paired evaluation report. An edited file without the report is an **unverified candidate**, not an enhanced Gemma model.
