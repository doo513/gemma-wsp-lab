# Actual Gemma 4 E4B math/code WSP result — 2026-11-09

**Outcome: a real standalone GGUF weight edit was created and tested, but it
did not improve the measured math or programming results. The candidate is
rejected; keep the official original.** No fine-tuning, gradients, optimizer,
LoRA, adapter, or production-time steering was used.

## Measured results

| Model / setting | Development math | Development code | Held-out math | Held-out code |
| --- | ---: | ---: | ---: | ---: |
| Official original, thinking off | 0/8 | 5/8 | 0/8 | 4/8 |
| Directly edited WSP candidate, same settings | 0/8 | 5/8 | 0/8 | 4/8 |
| Original, thinking enabled with a 128-token budget | 0/8 | 5/8 | Not run | Not run |

The original and WSP candidate produced **exactly identical answer strings
on all 32 development and held-out cases**: zero improvements, zero observed
regressions, and zero output changes. There were no request errors or final
generation truncations. This is an actual negative result, not an inference
from unchanged aggregate scores.

The thinking control used the same 16 development tasks and messages, but
enabled native thinking and raised the total generation cap from 160 to 320
tokens. It produced a thought channel on some cases and changed several
answers, but did not improve correctness. This control is **not WSP**, is not
an equal-compute comparison, and does not establish the model's maximum
capability with longer or unrestricted reasoning.

These are small, author-created, frozen tests: eight math tasks, six executable
Python-lambda tasks and two Python trace tasks per split. They are **not
MATH-500, GSM8K, HumanEval, or a representative broad capability evaluation**.
The held-out model outputs were not inspected until the candidate was fixed
and its development comparison completed. No edit was made afterward.

## What was done to the actual weights

1. Loaded the authentic official 5.15 GB Q4_0 GGUF with the official b12211 CPU
   inference engine and froze the task set, prompts, sampler and grader.
2. Used the public llama.cpp evaluation callback to capture actual GEGLU
   activations in layers 39–41. Screened channels using their down-projection
   contributions to correct-versus-wrong digit logits on development failures.
   This screening was explicitly a heuristic, not a semantic neuron label.
3. Performed two forward-only causal tests: one channel, then four channels,
   damped to 0.75. The four-channel intervention moved all eight math logit
   margins in the intended direction (mean +0.1088698), but fixed **zero**
   first-error token decisions. A margin shift is not a task-quality gain.
4. Created a separate, directly modified GGUF: `blk.41.ffn_up.weight` rows
   **3460, 7140, 9930 and 10033**, scaled to **0.75** by editing only existing
   Q4_0 FP16 scale fields. The candidate was a diagnostic/falsification
   experiment, not a release recommendation.
5. Ran full generated-answer development and held-out comparisons with exact
   request/prompt equality checks. The physical edit changed no measured
   answers. The original remained intact and was never replaced.

This is WSP-style direct channel damping guided by actual activations and
causal testing. It is **not a reproduction of the original Qwen repetition
circuit edit**, and no such looping defect was established here. The original
WSP researchers also distinguished removing an obstruction from adding new
mathematical capability in their non-looping Gemma experiment.

## Byte-level integrity

| Item | Verified value |
| --- | --- |
| Original SHA256 | `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee` |
| Candidate SHA256 | `891b0221251e0b44946423cb03c3d63fc5ef2dd5839dcc21f077463a5eacf856` |
| Candidate filename | `gemma-4-E4B_astra-math-code-exploratory-v1.gguf` |
| Original and candidate file size | 5,154,941,280 bytes each |
| Changed Q4_0 scale fields | 320 |
| Actual changed bytes | 638 |
| Reconstructed weights affected | 10,240 |
| Differences outside signed patch | 0 |
| Original four-bit codes | All preserved |

The checksum change proves a physical edit, **not improved performance**.
Weights are not uploaded to the repository; the small signed patch and its
original-preserving application code are sufficient to reproduce the rejected
candidate from the official model.

## Evidence and reproduction

- [Methods and complete reproduction commands](astra_wsp_protocol.md).
- [Frozen preregistration](astra_wsp_preregistration.json).
- [Actual activation observations](astra_wsp_activation_observations.json).
- [Single-channel causal result](astra_wsp_causal_single.json) and
  [four-channel causal result](astra_wsp_causal_group.json).
- [Signed weight patch](astra_wsp_patch_plan.json) and
  [independent whole-file audit](astra_wsp_whole_file_audit.json).
- [Strict development comparison](astra_wsp_dev_comparison.json) and
  [strict held-out comparison](astra_wsp_holdout_comparison.json).
- Canonical raw run records: `results/astra_wsp_original_dev.json`,
  `results/astra_wsp_candidate_dev.json`, `results/astra_wsp_thinking_dev.json`,
  `results/astra_wsp_original_holdout.json`, and
  `results/astra_wsp_candidate_holdout.json`.
- [Original WSP research](https://rikiyat.github.io/blog/weight-space-programming/).

The experiment produced 80 task-answer generations and 50 single-prefix
forward evaluations. Five scorer/gold-answer unit tests passed; all 12
reference lambda programs also passed the frozen executable tests. All new
Python scripts compiled, and the C++ probe built and ran against the pinned
official libraries. These checks validate the experiment machinery, not model
improvement.

## Limits and decision

This was one bounded late-MLP edit family, two causal diagnostic choices, one
physical candidate, a small direct-answer benchmark, and one bounded thinking
control. There was no broad regression/safety study, norm-matched unrelated
channel control, multiple-seed study, or target-GPU evaluation. The C API and
server also disagreed on one near-tied code first token before intervention;
the full paired server answers, not that probe discrepancy, determined scores.

No 8 GB VRAM fit, speedup, broad math improvement, or broad programming
improvement is established. The result does not prove WSP impossible; it
rejects **this particular measured candidate**. Do not deploy it as an improved
model or describe the separate Korean-output/English-reasoning prompt settings
as a WSP weight gain.
