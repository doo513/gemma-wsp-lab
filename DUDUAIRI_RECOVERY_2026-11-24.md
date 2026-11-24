# DuduAIRI Recovery — 2026-11-24

> Status: repository inspected; live Google Drive checkpoint verification is blocked until the Google Drive connection is enabled. This document records the next safe execution path. It does not claim a model improvement.

## 1. Scope

Continue the existing Gemma 4 E4B work. Keep the original student model as the deployment baseline. Do not start a new training run, create a new Colab notebook, overwrite an original checkpoint, or promote an experimental candidate before independent evaluation.

There are two distinct research paths and their results must not be conflated:

1. **Direct WSP edits to the quantized GGUF** — gradient-free, physical changes to selected Q4_0 fields.
2. **Trainable adapter / weight-delta experiments** — QLoRA or a low-rank approximation of a same-family model's weight difference.

## 2. GitHub state inspected

Repository: `doo513/gemma-wsp-lab`  
Branch inspected: `main`  
Head at inspection: `d5bbeb32c3f5c1473fb8fbdd6e221092ce8ff3b2`  
Last repository push reported by GitHub: 2026-11-09.

The existing WSP reports already contain real negative results:

- `astra_wsp_actual_report.md`: a physical Gemma E4B Q4_0 edit was written and loaded, but the full-answer outputs were identical to the original on the 32 development/held-out cases. Reject that candidate.
- `astra_general_report.md`: three activation-guided channel-ablation hypotheses failed the preregistered causal gate. No physical candidate was created and the held-out model outputs were not queried.
- `astra_quant_final_summary.json`: the physical attention-head candidate changed 1,164,361 Q4 codes. It had only one strict holdout net fix (15/32 vs 14/32; paired one-sided p=0.5), with no substantive reasoning fix. Its measured CPU latency was slower. Do not promote it.
- `NIKL_WSP_ACTUAL_EXPERIMENT.md`: two Korean-norm weight-edit candidates were tested; no language improvement was established.

**Conclusion:** the existing repository already demonstrates that a byte-level weight change is not evidence of a capability gain. Do not repeat these same edit families or describe them as successful WSP.

## 3. Google Drive handoff state (historical record; not rechecked live)

The prior handoff records:

- Student: `google/gemma-4-E4B-it`.
- A second QLoRA continuation reached 30 optimizer steps.
- Checkpoint folder: `e4b_curriculum_02_20261113_074650_intermediate_checkpoints/step_0030/`.
- `training_proof.json`: `status=real_adapter_update_saved`, `global_step=30`, base revision `4ecc2ba63bcac23ba4a767fc87025b1450f84c9c`.
- Recorded adapter SHA-256: `1a616fc90e5e2047e30f6cdff31833a5be331f5f02a176853337d1b54e8c2350`.
- The handoff reports `adapter/`, `manual_train_steps.jsonl`, `SHA256SUMS.json`, `snapshot.json`, and `COMPLETE.json` in that folder.
- The 30-step checkpoint's behavioral improvement, safety, and target-device performance were **not independently re-evaluated**. It is not approved for deployment.

The prior Drive handoff also records these files:

- `DuduAIRI_Weight_Adapter_Audit_20261115.ipynb` — recovery/evaluation notebook.
- `duduairi_checkpoint_access_preflight_v1.py` — Drive artifact, provenance, and checksum preflight.
- `duduairi_agent_eval_v5.py` — paired behavioral/safety evaluation.
- `duduairi_weight_intervention_v1.py` — same-family weight-difference SVD / LoRA-factor experiment.
- `DuduAIRI_05_Colab_Gemma4_vs_Nemotron_Bolt_Direct_Weights.ipynb` — source-model and weight-delta inspection.
- `DuduAIRI_06_MultiTeacher_Gemma4E4B_Train.ipynb` — reviewed teacher-output distillation workflow.

The handoff explicitly says that the direct weight-difference code was validated with synthetic tensors, but **no actual Gemma checkpoint bytes had been modified**. The reported 136/136 unit tests validate code paths, not model improvement.

## 4. Required next execution after Drive access

Do not rerun training. Reuse the existing recovery notebook and the recorded step-0030 checkpoint.

1. Mount the existing Drive folder in the authenticated Colab session.
2. Run the checkpoint preflight. Recompute SHA-256 from the actual files; do not rely on the historical abbreviated hash alone.
3. Verify the full base-model revision, tokenizer/config, adapter config, every adapter tensor, checkpoint manifest, training proof, and optimizer-step log lineage.
4. Load the untouched baseline and the step-0030 adapter as separate candidates.
5. Run the same frozen evaluation inputs, prompt template, sampler, tool policy, and hardware/runtime settings against both. Keep the sealed test set untouched until the validation comparison and candidate freeze are complete.
6. Evaluate task success, tool/argument correctness, approval violations, false completion claims, recovery behavior, Korean response quality, latency, and peak VRAM.
7. Keep the original if the adapter fails any hard safety gate or does not show a reproducible useful gain. Record inconclusive outcomes as inconclusive.

## 5. Direct weight-delta experiment: separate gate

The recorded `duduairi_weight_intervention_v1.py` approach computes a low-rank approximation of:

`Delta W = W_Bolt - W_Gemma`

and represents a scaled approximation as a LoRA update. This is not the same as the repository's Q4_0 WSP channel edits, and it is not equivalent to averaging arbitrary models.

Before any real write:

- Pin immutable model revisions and verify exact architecture/config, tokenizer, tensor names/shapes, all BF16 shards, and full SHA-256.
- Confirm that the two checkpoints are genuinely compatible at the tensor level.
- Run inspection-only mode first; compare ranks and beta values only on a development split.
- Write candidates to new paths only. Never overwrite either source checkpoint.
- Load each candidate through the actual PEFT/model stack and verify multimodal module compatibility before evaluation.
- Keep the Bolt data-origin and OpenMDW 1.1 licensing caveats visible; do not assume the model's developer identity establishes the origin of all training data.
- Do not merge or deploy before a blind holdout and safety evaluation.

Cross-family teacher outputs may be distilled as reviewed examples, but cross-family weight tensors must not be directly subtracted or averaged.

## 6. Connection and execution blocker

The current chat has access to the GitHub repository, but the live Google Drive connector is not connected. Library handoff notes are historical snapshots; they are not proof that current Drive files are accessible or unchanged.

Once Drive is connected, continue from Section 4. Until then, do not claim checkpoint hashes have been reverified, do not claim the 30-step adapter improved Gemma, and do not launch duplicate training.
