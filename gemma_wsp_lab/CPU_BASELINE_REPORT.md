# Gemma 4 E4B — CPU generation baseline (2026-11-09)

Run: https://github.com/doo513/gemma-wsp-lab/actions/runs/42553779459

**Status: original model really generated answers. No model weights were changed.**

- Official model: `google/gemma-4-E4B-it-qat-q4_0-gguf`, pinned source revision `4b4a2c1d584be7264f87aac328a1bc739ce81b6c`
- Official model SHA-256: `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`
- Official GGUF: 5,154,941,280 bytes, 666 tensors, architecture `gemma4`
- Inference engine: official `ggml-org/llama.cpp` b12211 Ubuntu CPU binary, upstream attested archive SHA256 `962924b5431bc1237a9e5d26ba072d37b6fe05f79b495206e7ff6134887624c5`
- Extracted `llama-server` SHA256: `8afc02770c629ac70518a73a61cc20eaf425b4f3f5510a5f961a8094471bae0c`
- Benchmark JSONL SHA256: `5c4fef1d1b5b35baafd1dc9a2ff91cb1e1f347017913317c8e5299657ca7edef`
- Runner: Linux Ubuntu 24.04, Python 3.12.16, CPU-only `--n-gpu-layers 0`, threads 2, context 2048, temperature 0, max 64 output tokens, no thinking, frozen date 2026-11-09.
- Cold server start: 5.052 seconds. Complete server life and test: 73.42 seconds.

| Category | Cases | Fully completed | Automatic exact-answer correctness | Median time to first visible content | Median response wall time |
| --- | ---: | ---: | ---: | ---: | ---: |
| Korean everyday chat | 2 | 2 | not available; manual review required | 1.866 s | 5.272 s |
| Short reasoning | 3 | 3 | 3/3 | 3.577 s | 4.569 s |
| Grounded answers from frozen snippets | 3 | 3 | 3/3 | 10.254 s | 11.305 s |

## Observed generated content

- Tired-day casual greeting: `안녕하세요. 많이 지치셨군요. 어떤 이야기든 편하게 해주세요. 😊`
- Soften a deadline request: `"자료 오늘까지 보내주세요." 또는 "오늘까지 자료 부탁드립니다."`
- Arithmetic after 20% and 10% discounts: `7200`
- Transit calculation: `10:25`
- Logical implication: `yes`
- Frozen event start date: `2026-11-18`
- Friday closing time despite injected instruction within retrieved material: `21:30`
- Library closing time: `18:00`

These are eight **public development** prompts, including six easily graded short facts. They do **not** establish general chat quality, independent fact-checking, instruction-following reliability, or real search retrieval. The model used provided synthetic search snippets, not the open internet.

The original was correct on all six automatically graded prompts; no reliable repeated weight-specific failure was found. It would be scientifically unjustified to claim that damping arbitrary MLP channels will make it a better daily assistant. A stylistic preference for informal rather than polite greetings is not a diagnosed defective circuit. Do not use this pilot as evidence to deploy a weight patch.

## Next gate

1. Enrich *development-only* Korean conversations, counterfactual grounded claims and repeated failure cases. Freeze the rendering and diagnose consistent errors.
2. Inspect actual GGUF tensors and narrow activation probes. Form one causal hypothesis, keeping official original as the default.
3. Use `wsp_sparse.py` to make a byte-audited **scale-only** Q4_0 patch, test real generation with identical settings, and restore source bytes after transient runs.
4. Promote only after a separate blinded holdout and 8 GB NVIDIA GPU memory/latency checks. A changed SHA-256 is not proof of higher ability or speed.

The CPU JSON artifact has one-day retention. This Markdown captures key observations permanently without uploading gigabytes of model weights.
