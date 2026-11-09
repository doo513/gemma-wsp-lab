# (구 버전 / 실험 참고) Gemma 4 WSP Lab — 8GB VRAM 재현 실험 키트

> **상태: 실험 도구 검증됨 / Gemma 강화 미검증.** 2026-11-09 기준.
>
> 이 프로젝트는 모델을 다운로드한 뒤 *가중치 직접 수정(gradient-free WSP)*, 원본 대비 평가,
> 실패 시 원복을 하기 위한 최소 하네스입니다. 사전학습이나 LoRA 학습을 수행하지 않습니다.

## 0. 현재 실제로 확인한 것

- 사용자 장비: RTX 4060 Laptop **8GB VRAM**, RAM **16GB**, Ryzen 7 8845HS, Windows/WSL2.
- 제공받은 `mmproj-gemma-4-12B-it-QAT-BF16.gguf`는 **175,115,328 bytes**, GGUF v3,
  `general.architecture=clip`, **11개 텐서**. **12B 언어모델 본체가 아닙니다.**
- 실험 실행 환경에는 GPU, Ollama, `llama.cpp`가 없고 `huggingface.co` 연결이 타임아웃되어
  **실제 언어모델 다운로드와 구동은 수행하지 못했습니다.**
- 순수 Python GGUF 파서, 4비트 Q4_0 가중치 변경기, A/B 평가기와 합성 fixture 테스트 5개는 통과했습니다.
- 이 파일은 **모델 성능이 개선되었다는 주장이나 모델 가중치 산출물이 아닙니다.**

## 1. 모델 선택

| 모델 | 공식 Q4_0 정적 메모리 추정 | 실제 공식 GGUF 본체 크기 | 적용 |
|---|---:|---:|---|
| Gemma 4 E4B QAT | 4.5GB | 약 5.15GB | **8GB 우선 실험 대상** |
| Gemma 4 12B QAT | 6.7GB | 약 6.98GB | 품질 비교군. KV cache·그래픽 메모리 부족 주의 |

Google의 정적 메모리 추정에는 컨텍스트(KV cache)·동시 로드 등 추가 요금이 포함되지 않습니다.
8GB VRAM의 실제 여유 메모리는 OS/GUI/브라우저에 의해 변합니다. 따라서 **4K 컨텍스트부터** 시작하세요.
또한 12B 파일의 mmproj(175MB)는 이미지/음성 입력 때만 필요하므로 **텍스트 실험에선 비활성화**합니다.

공식 다운로드:

- [E4B QAT GGUF](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf/tree/main)
- [12B QAT GGUF](https://huggingface.co/google/gemma-4-12B-it-qat-q4_0-gguf/tree/main)
- [Gemma 4 추정 메모리](https://ai.google.dev/gemma/docs/core)

## 2. 사용자 PC에서 최초 실행

### 간단한 실행 검증 (Windows PowerShell)

Windows용 최신 llama.cpp가 없다면 먼저 설치합니다.

```powershell
winget install llama.cpp
```

공식 리포지토리에서 모델 본체를 받아 텍스트만 실행하는 첫 테스트입니다.

```powershell
# 8GB VRAM: 먼저 여유 있는 E4B를 실행
llama serve -hf google/gemma-4-E4B-it-qat-q4_0-gguf:Q4_0 --no-mmproj --ctx-size 4096 --parallel 1 --cache-type-k q8_0 --cache-type-v q8_0

# 12B는 나중에 비교. E4B와 동시 실행하지 마세요.
llama serve -hf google/gemma-4-12B-it-qat-q4_0-gguf:Q4_0 --no-mmproj --ctx-size 4096 --parallel 1 --cache-type-k q8_0 --cache-type-v q8_0
```

`-hf` 옵션은 llama.cpp의 다운로드/캐시 기능을 사용합니다. GPU OOM 시 다른 GPU 앱을 종료하거나
`--n-gpu-layers`를 줄여 CPU 오프로딩을 하세요(속도는 감소할 수 있습니다).
모델이 실제로 **GPU에 얼마나 올라가는지는 llama.cpp 시작 로그와 `nvidia-smi`로 확인**해야 합니다.
KV cache 8비트가 지원되지 않는 빌드에서 실패하면 우선 기본 KV 타입으로 다시 검증하세요.

### 수정 가능한 GGUF를 파일로 확보

Python 3.10 이상에서 다음을 실행합니다.

```powershell
python -m pip install -U huggingface_hub
python download_model.py --size e4b --local-dir models/e4b
python download_model.py --size 12b --local-dir models/12b
```

다운로드 스크립트는 공식 파일명 하나만 받고 모델 revision과 크기를 기록합니다.
E4B 파일명은 `gemma-4-E4B_q4_0-it.gguf`, 12B 파일명은
`gemma-4-12b-it-qat-q4_0.gguf`입니다. 모델 파일을 직접 메신저/공개 저장소에 재배포할 필요는 없습니다.
원본과 편집본을 함께 저장하기 때문에 **E4B 최소 12GB, 12B 최소 16GB 정도의 추가 여유 공간**을 권장합니다.

```powershell
python wsp_lab.py inspect --model models/12b/gemma-4-12b-it-qat-q4_0.gguf --filter "ffn_down" --limit 8
```

## 3. A/B 베이스라인 측정

위 명령으로 원본 서버를 띄운 상태에서 새 터미널에서:

```powershell
python wsp_lab.py eval --cases benchmark/dev_cases.jsonl --label original --out original_dev.json
```

그 후 수정 모델을 서버에 띄워 **같은 seed, temperature, 최대 출력 토큰, 컨텍스트**로 실행:

```powershell
python wsp_lab.py eval --cases benchmark/dev_cases.jsonl --label candidate --out candidate_dev.json
python wsp_lab.py compare --baseline original_dev.json --candidate candidate_dev.json
```

테스트 20개는 *도구 동작 확인용 공개 개발 세트*입니다. 통계적 주장을 할 수 있는 충분한
품질/규모의 검증셋이 아닙니다. 성능 주장 전에는 사용자에게 공개하지 않은 별도의 실제 작업 기반
테스트 최소 100개 이상, 다양한 시드·길이·작업 유형이 필요합니다.

성능 표에는 최소 아래 항목을 별도로 기록합니다.

1. 전문 과제 정답률, 일반 과제 정답률, paired 개선/퇴보 개수
2. 동일 장비에서 VRAM peak, first-token latency, 생성 tok/s
3. 4K/8K 실제 로드 가능 여부, 반복/무한 출력, 잘린 응답 비율
4. 원본 공식 권장 sampling 설정과 실사용 최적 설정 모두(가중치 수정 전 설정 조정 효과 분리)

## 4. 실제 Weight-Space Programming 설계

2026년 MIT CSAIL의 실험은 범용 프론티어 모델이 입력 가중치/행동 실패를 조사하고
**최적화 함수·역전파 없이** 대상 네트워크의 일부 가중치를 직접 변경하는 연구입니다.
단, Gemma 3 270M 비반복 모델에선 정량적으로 의미 있는 개선을 발견하지 못했습니다.

정규화된 잔차 공간 방향 `u`와 실패에 기여한다고 검증한 FFN 입력 열 집합 `S`가 있으면,
이 도구의 `project_out`은 다음 직접 수정을 실행합니다.

```text
W.shape = [output, input]
for j in S:
    W_new[:, j] = W_old[:, j] - strength * u * dot(u, W_old[:, j])
```

- 원 논문과 **동일한 개입 형태**이지, 원 논문의 **같은 방향/레이어/강도**가 아닙니다.
- `u`는 **실제 증상 관련 활성화/회로 분석**에서 얻어야 합니다. 임의 벡터를 만들어 주입하면
  개선이 아니라 성능 저하가 발생할 수 있습니다.
- 현재 개발 키트는 **방향벡터를 추출하는 activation probe를 구현하지 않았습니다.**
  단순 llama.cpp OpenAI 호환 API로는 중간 레이어의 hidden state가 제공되지 않으므로
  계측 가능한 별도 분석 실행기가 필요합니다.
- **Q4_0 즉시 편집의 손실:** 32개 숫자가 하나의 18B 블록으로 양자화되므로,
  특정 column의 값을 바꿀 때 **같은 블록의 다른 31개 값도 재양자화로 바뀔 수 있습니다.**
  `requantization_l2_error`를 검토해야 합니다. 후보별 원본에서 다시 시작하십시오.
- 실험 예시인 `scale_rows`는 GGUF 편집 무결성 테스트용입니다.
  **한국어/보안 성능을 올리는 검증된 방법이 아닙니다.**

### 근거를 확보한 뒤에만 편집

`patch_plan.template.json`에 실패 증거, 레이어, 열, `u`의 실제 경로를 채웁니다.
`direction_file`은 모델 output dimension만큼의 JSON 배열이어야 하며,
이 스크립트가 단위 벡터로 정규화합니다.

```powershell
# 이 단계는 실제 증상-레이어 연결 증거와 u 방향 벡터가 있을 때에만 진행
python wsp_lab.py patch --model models/12b/gemma-4-12b-it-qat-q4_0.gguf --plan patch_plan.json
python wsp_lab.py patch --model models/12b/gemma-4-12b-it-qat-q4_0.gguf --plan patch_plan.json --out models/12b/candidate-01.gguf --write
```

기본은 **dry run**이고 `--write`와 새로운 출력 경로를 둘 다 줘야 변경합니다.
원본 모델을 덮어쓰지 않습니다. 편집본은 `.audit.json` 기록을 남깁니다.
모델을 실제로 로드할 수 있는지, 답변이 나오고 개선되는지는 서버에서 추가 검증해야 합니다.

### 실제 향상의 판정 기준 (제안)

- held-out 보안/코드 문제에서 기존 모델보다 **통계적으로 구별 가능한** 개선,
- 일반 문제에서 허용할 수 없는 퇴보 없음,
- 모델 로드 성공, 8GB 메모리 제약 준수, 응답 지연 악화 없음,
- 같은 조건에서 반복 재현 가능.

관측된 문제가 '새 지식·새 추론 능력 부족'이라면 WSP가 특히 불확실합니다.
그 경우 툴/검색 결합이나 별도 QLoRA 실험을 검토할 수 있으나,
**이들은 직접 가중치를 프로그램하는 WSP 성과로 명명하지 않습니다.**

## 5. 코드 검증

```powershell
python -m unittest discover -s tests -v
```

합성 GGUF를 만들고 헤더 파싱, Q4_0 인코딩, signed scale, 목표 블록 편집,
원본 불변성, projector 거부, 채점기를 검증합니다. 테스트 통과는 **실제 Gemma 향상 증거가 아닙니다.**

## 6. 논문과 원본 구현 (공식/1차 출처)

- [Sparks of Weight-Space Programming — MIT CSAIL, 2026-11-02](https://rikiyat.github.io/blog/weight-space-programming/)
- [공개된 실험 로그와 수학 실험 #8](https://github.com/RikiyaT/lm_understand-logs/tree/main/exp8_math)
- [독립적 비판적 분석, arXiv 2611.08070](https://arxiv.org/abs/2611.08070)
- [Gemma 4 공식 QAT 설명](https://gemma.ai/get-started/qat/)
- [llama.cpp 실행 옵션](https://github.com/ggml-org/llama.cpp/blob/master/tools/cli/README.md)

**중요:** 논문에서 Qwen3.5-0.8B의 반복 문제를 개선한 가중치 패치는,
아무 문제 없는 Gemma 4에 그대로 적용해 능력을 새로 만들어 주는 범용 레시피가 아닙니다.
