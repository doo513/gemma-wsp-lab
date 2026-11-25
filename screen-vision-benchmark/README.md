# Screen vision benchmark

This standalone Windows diagnostic compares three local Gemma GGUF configurations through llama.cpp.
It also checks a separate EmbeddingGemma 2 GGUF conversion for image retrieval and finite-label scoring.
It does not use Google Decision Maker, Jev, or a hosted inference API.

## Inputs and runtime

- Existing Google E4B QAT Q4_0, Unsloth E4B Q4_K_M, and Unsloth E2B Q4_K_M snapshots retain their matching projectors.
- The CUDA 12.4 runtime is pinned to llama.cpp b12375. GitHub asset digests are checked before extraction.
- The embedding conversion is pinned to `yan2026/embeddinggemma-2-GGUF` revision `d79dfe1ab5a4cfc3dea352ac1cf12eed5308ba80`.
- Its projector contains vision and audio tensors. This is not a test of a 440M vision-only package.
- All inference endpoints bind to loopback. Downloaded models do not receive any uploaded screenshots.
- Fixtures are generated locally with Windows System.Drawing. No personal screen capture or third-party image dataset is used.

## Procedure

1. Run `powershell -NoProfile -File make-fixtures.ps1`.
2. Run `python prepare-runtime.py` and `python download-model.py`.
3. Run `python test-benchmark.py`.
4. Release GPU resources before a controlled comparison. Do not stop a service without its owner's authorization.
5. Run `python benchmark.py --run comparison` for the model comparison alone.
6. Run `python benchmark.py --run comparison --summary` for aggregate results.
7. Run `python embedding-benchmark.py` for the embedding capability and retrieval checks.
8. Run `python endurance.py --seconds 1800` after the comparison completes.
9. Run `python check-korean-retrieval.py` for Korean text queries against the saved GPU image vectors.
10. Run `python make-report.py` to regenerate `artifacts/REPORT.ko.md`.

`run-suite.py` rotates the three models over five rounds, then runs the embedding checks and the 30-minute experiment.
It is a session supervisor: it requires `artifacts/original-server.json` and restores that session's authorized original server on exit.
It does not terminate the original service. This session recorded and stopped that service separately with explicit authorization.

## Measurement contract

The main comparison has 20 cases, three image counts, five rounds, and three models: 900 requests.
Each case has six chronological frames. The one-frame condition uses the last frame, three uses frames 0/2/5, and six uses all frames.
Single-frame motion questions must answer `판단불가`; they cannot establish movement direction.
The answer format is `답: value` followed by a short explanation. Scores initially require the exact normalized value.
Format failures and truncated answers need separate inspection before a visual quality conclusion.

Conditions: context 4096, one slot, temperature 0, seed 42, output limit 128, thinking disabled, GPU layer offload,
Flash Attention, Q8 KV cache, and an image-token setting of 280. Server logs preserve actual allocation and token counts.
The no-reuse requests set `cache_prompt=false`. Exact-prefix reuse has a separate six-request measurement.
Model loading, the first image request, and warmed requests are separate results.

SSE timestamps distinguish the first generated token, first visible content, first complete answer line, and request completion.
The complete answer line is a reproducible proxy for meaningful response onset; it is not a semantic judge.
Client timings begin after payload preparation. Provider prompt timings are not a separate measurement of the vision encoder.
Resource logs record the owned server's private bytes and working set plus whole-board GPU usage, utilization, power, and temperature.
Private bytes are committed memory, not resident RAM. Whole-board VRAM includes other applications.
Polling at one second can miss short-lived peaks.

The endurance test alternates five-minute embedding-observer-off and embedding-observer-on blocks while submitting questions every 15 seconds.
Playback proceeds by wall clock, never revealing future frames. It uses a 60-frame bounded compressed-image buffer at 2 Hz.
The embedding observer targets one image per second and records time, category, image reference, and embedding vector.
Its provisional abstention rule requires a nonnegative top cosine and a top-two margin of at least 0.02.
This fixed heuristic is not a calibrated probability or a validated production threshold. Standalone classification reports forced-choice accuracy separately.
E4B answers submitted questions only. It does not act as the continuous observer in this test.
CPU is preferred only if its standalone image median meets one second; otherwise the fastest path that passes coexistence is selected.
The embedder remains loaded during observer-off blocks, so these blocks isolate inference contention rather than model allocation.
If the embedding capability gate fails, the workload records a blocked result instead of substituting E4B as observer.
This is a controlled workload, not the complete product scheduler or an assessment of film narrative understanding.

## Artifacts

`artifacts/` contains generated images, checksums, pinned runtime files, exact configuration, raw model responses,
server logs, request timing JSONL, resource JSONL, summaries, and the final report.
Artifacts can contain local paths and are excluded from Git. No model, cache, or existing AIRI source is deleted.
