# Actual, gradient-free math/code WSP experiment

This is a reproducible small **falsification experiment**, not a claim that
Gemma 4 has been improved. All original model bytes remain unchanged. The
exploratory candidate is never made the default.

The experiment is complete: [final measured outcome](astra_wsp_actual_report.md).
All 32 paired development/held-out answer strings were unchanged by the edit.

## Frozen conditions

- Official Gemma 4 E4B Q4_0 file: 5,154,941,280 bytes;
  SHA256 `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`.
- Official llama.cpp b12211 CPU binaries; server SHA256
  `8afc02770c629ac70518a73a61cc20eaf425b4f3f5510a5f961a8094471bae0c`.
- Context 2048, two CPU threads, batch 128, microbatch 64, temperature 0,
  seed 42, 160 generated tokens, thinking disabled for every original/candidate
  weight comparison. No GPU-speed or 8 GB VRAM claim is possible here.
- 16 development + 16 held-out author-created cases, each split containing
  eight math tasks, six executable Python-lambda tasks and two Python trace
  tasks. These are **not MATH-500, GSM8K, HumanEval, or independently blind
  evaluation sets**. The held-out model outputs are not inspected until the
  physical candidate and its development comparison are frozen.
- Development JSONL SHA256:
  `baf891c6aee981af134a19b38fa9a11afa4af168a8724ad09478650bc407348c`.
- Held-out JSONL SHA256:
  `0015a9060950a478644868e6b5e213885e8616b65ba473125424340fd9b5489d`.

The runner imports only server lifecycle/hash helpers from `cpu_probe.py`.
It never imports the changing `daily_assistant.py` prompt configuration.
It stores the exact request and server-rendered prompt for each case; the
comparison refuses any prompt, grading, engine, or sampling mismatch.

## What was actually inspected

`astra_wsp_probe.cpp` links the official `libllama` and installs the documented
GGML evaluation callback from the **pinned b12211 headers**. It captures the
actual quantized model's late-layer GEGLU activation tensors, not embedding
similarities used as a substitute for activations. No gradients, optimizer,
training data fitting, LoRA, adapter, or inference-time production steering is
used. The callback is a diagnostic instrument only.

For each incorrect exact-answer development case, the model is evaluated at
the common correct/incorrect answer prefix, immediately before the first
wrong token. For each channel in layers 39–41, the screening heuristic is:

`activation[j] * dot(down_weight[:, j], embedding[correct] - embedding[wrong])`.

This deliberately simple logit-lens score **does not account for all later
normalizations, per-layer embeddings, or nonlinear effects**. It is neither a
gradient nor causal proof. The actual graph intervention is therefore checked
before any model file is written.

Two fixed forward interventions were run: layer 41 channel 3460 at scale 0.75,
then layer 41 channels 3460, 7140, 9930 and 10033 at the same scale. The latter
four-channel choice combines the strongly negative contributions visible in
the recorded development-only observations. There is no automatic search over
hundreds of edits or iterative fitting.

The four-channel intervention raised correct-versus-observed-wrong logit
margins on all eight math failures: mean +0.1088698, range +0.0075550 to
+0.1999035. **It corrected zero first-error token decisions.** These are logit
changes, not task accuracy gains.

The C API probe and server differed on one extremely near-tied code-trace
first token even before intervention (the probe preferred `2`, the server's
full answer began `9`). Hence the probe cannot substitute for the final
server-based paired accuracy test. All eight math decisions agreed. No code
improvement is credited from that numerical discrepancy.

## The physical weight edit

The user-requested standalone diagnostic candidate is
`gemma-4-E4B_astra-math-code-exploratory-v1.gguf`.

- SHA256: `891b0221251e0b44946423cb03c3d63fc5ef2dd5839dcc21f077463a5eacf856`.
- Tensor: `blk.41.ffn_up.weight`.
- Rows: 3460, 7140, 9930, 10033; decoded row scaling 0.75.
- 320 FP16 Q4_0 scale fields, affecting 10,240 reconstructed weights.
- 638 actual changed bytes; every four-bit code preserved.
- Independent full-file comparison: zero differences outside the signed
  patch; original full-file SHA256 unchanged.

For a GELU-gated MLP `D * (GELU(Gx) * Ux)`, scaling a row of `U` scales that
channel's contribution before the down projection. This makes the row edit
algebraically equivalent to the tested activation damping, apart from finite
precision. It does **not** reproduce the original Qwen repetition circuit or
its rank-one direction-removal edit.

The full development run produced **exactly the same 16 answer strings** as
the official original: math 0/8 and programming 5/8. Thus this candidate
already fails the preregistered development promotion gate. A diagnostic
held-out comparison is still permitted, but no editing is done after seeing
those outputs and no release is inferred from a chance held-out fluctuation.

## Reproduction

From the workspace containing `gemma_wsp_lab/`, `gemma-models/`, and
`llama-cpu/llama-b12211/`:

Requirements: Linux/WSL2, Python 3.10 or newer, NumPy, a C++17-capable `g++`,
the pinned official llama.cpp CPU release, and network access to fetch the
pinned public headers. Keep enough disk for both independent 5.15 GB model
files. Rebuild the small probe locally; the workspace-specific `.so` is not a
portable distribution artifact.

```bash
python gemma_wsp_lab/astra_wsp_tests.py -v
python gemma_wsp_lab/astra_wsp_build_probe.py \
  --backend llama-cpu/llama-b12211 --build-dir astra_wsp_build

python gemma_wsp_lab/astra_wsp_benchmark.py \
  --model gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --server llama-cpu/llama-b12211/llama-server \
  --suite gemma_wsp_lab/benchmark/math_code_dev.jsonl \
  --outdir original_dev_reproduction --label official-dev \
  --expected-sha256 676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee

OPENBLAS_NUM_THREADS=1 python gemma_wsp_lab/astra_wsp_activation.py \
  --model gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --backend llama-cpu/llama-b12211 --library astra_wsp_build/astra_wsp_probe.so \
  observe --baseline original_dev_reproduction/results.json \
  --layers 39 40 41 --out observations_reproduction.json

OPENBLAS_NUM_THREADS=1 python gemma_wsp_lab/astra_wsp_activation.py \
  --model gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --backend llama-cpu/llama-b12211 --library astra_wsp_build/astra_wsp_probe.so \
  causal --observations observations_reproduction.json --layer 41 \
  --channels 3460 10033 9930 7140 --factor 0.75 --out causal_reproduction.json

python gemma_wsp_lab/astra_wsp_make_candidate.py \
  --model gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --observations observations_reproduction.json --causal causal_reproduction.json \
  --plan patch_reproduction.json \
  --out gemma-models/gemma-4-E4B_astra-reproduction.gguf
```

Then run the same frozen benchmark on the candidate using its returned hash,
and use `astra_wsp_compare.py` to enforce paired conditions. Do not run two
5 GB model processes concurrently on a low-memory host. The code grader is
AST-restricted and resource-limited; it is a narrow pilot evaluator, **not a
general-purpose hostile-code sandbox**.

## Research sources and limits

- [Original WSP report](https://rikiyat.github.io/blog/weight-space-programming/):
  the successful Qwen edit repaired a specific repetition problem; the
  reported non-looping Gemma 3 experiment did not establish improved math.
- [Pinned Gemma 4 implementation](https://github.com/ggml-org/llama.cpp/blob/b12211/src/models/gemma4.cpp).
- [Pinned graph/GEGLU implementation](https://github.com/ggml-org/llama.cpp/blob/b12211/src/llama-graph.cpp).
- [Pinned public API](https://github.com/ggml-org/llama.cpp/blob/b12211/include/llama.h).

This negative result tests one small, hand-chosen late-MLP edit family on a
small direct-answer pilot. It does **not** prove that all WSP is impossible,
that this checkpoint cannot solve these tasks with more inference compute,
or that a larger independent evaluation would show identical behavior.
There is no norm-matched unrelated-channel control, broad safety/regression
suite, multiple-seed study, or target-GPU test. The observed logit-margin
changes cannot establish that the selected channels are uniquely causal or
better than arbitrary channels; the fully generated answer comparison is
what rejects this particular candidate.
