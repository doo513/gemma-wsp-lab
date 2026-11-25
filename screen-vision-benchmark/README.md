# Screen vision benchmark

## Chrome observation coverage

This replay measures how much of a selected Chrome window reaches the observer while Companion is answering a question. It uses the local model configured for the test, a separate Companion acceptance profile and a temporary Chrome profile. Use the same prepared WebM and annotation file for each comparison.

From the workspace root, build the acceptance app with `pwsh -NoProfile -File airi-companion/scripts/build-windows.ps1 -Acceptance`. The replay needs Windows Chrome, FFmpeg on PATH, Python 3.11+, Pillow and Playwright. Start the desired local model server before running the benchmark.

```powershell
cd screen-vision-benchmark
$exe = Join-Path $env:LOCALAPPDATA 'AiriCompanionBuild/x86_64-pc-windows-msvc/release/airi-companion-acceptance.exe'
python chrome_coverage.py prepare --video artifacts/cues-v1.webm
python chrome_coverage.py run --video artifacts/cues-v1.webm --exe $exe --endpoint http://127.0.0.1:9931 --label E4B --out artifacts/e4b-01
python coverage_metrics.py score artifacts/e4b-01/run.json
```

Reuse that video with another server or model and a fresh output directory. Use `--model` for endpoints exposing several IDs. Compare the resulting reports with `python coverage_metrics.py compare artifacts/e4b-01/score.json artifacts/other-01/score.json`.

- Playback starts after the app displays the first streamed answer text. Chrome's video frame callbacks timestamp presented cues on the same PC clock as the app. The fixed question contains none of the marker codes.
- **During-reply recall** counts distinct markers fully presented while the answer was streaming and correctly recorded by its end. **After-grace recall** gives the same markers another 15 seconds after the answer ends by default. A match needs the actual visual code, the correct source/crop and a corresponding image time or overlapping video span. A hidden or unpresented cue, and a cue crossing the answer boundary, is reported separately. A zero denominator yields no rate.
- **Freshness** is the age of the newest captured visual description already committed at that time. It is measured at the initial question, at 1 Hz during playback and at a second screen question after the recovery deadline. A missing record has no age. Rechecking identical pixels does not change the original semantic timestamp. A model request can include a record about an earlier frame that finished becoming available during question preparation.
- Comparison requires identical replay bytes, annotations, viewport, question and timing budgets. Recall is also reported over the intersection of eligible cues because models finish answers at different times. The literal code check measures brief visible labels; narrative understanding requires separate annotated cases.
- `run.json` contains timestamps, session observations, presented frames' media times and coverage flags. `score.json` contains counts and matched evidence IDs. An interruption after the scored interval checks how the app records unavailable capture and that its coverage can be reopened. The fixture video and run outputs stay under the ignored `artifacts` directory.

**Local E4B reference, November 25, 2026.** The three trials used Gemma 4 E4B Q4_K_M, two llama.cpp slots, one 10-second video and three fully presented events per streamed answer. The follow-up question ran after the player had stopped and the 15-second recovery allowance had passed.

| Trial | Recorded by answer end | Recovered by deadline | Median age during playback | Age at follow-up question |
| --- | ---: | ---: | ---: | ---: |
| [1](baselines/brief-screen-events-v1/e4b-run-1.json) | 2/3 | 2/3 | 6.35 s | 22.98 s |
| [2](baselines/brief-screen-events-v1/e4b-run-2.json) | 2/3 | 2/3 | 5.64 s | 21.18 s |
| [3](baselines/brief-screen-events-v1/e4b-run-3.json) | 1/3 | 2/3 | 5.92 s | 22.25 s |

At the initial question all three trials had captured pixels and no completed visual description yet. The 0.5-second marker was read during one of the three answers. Each missed marker had captured samples. These are literal-label results on this fixture. The committed score files can be supplied directly to the comparison command.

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
