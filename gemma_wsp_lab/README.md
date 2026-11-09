# Gemma Daily Lab — 8GB VRAM 일상 비서와 한국 트렌드 동향 갱신 실험 키트 (v3)

**목표:** 한글 일상 대화에서 짧은 응답을 빠르게 시작하고, 최신 정보에만 검색을 붙이며,
복잡한 질문에서만 추가 추론을 쓰는 개인용 로컬 비서. CTF·코드 문제 해결은 최적화 목표가 아닙니다.

> **2026-11-09 검증 상태**
>
> - Astra Max / Sol 6.1 Max / Terra 6.1 Ultra의 독립 설계·비판 검토를 반영했습니다.
> - Python 구성품의 단위·모의 HTTP 통합 테스트는 통과했습니다.
> - **공식 Gemma 4 E4B QAT Q4_0 모델(5,154,941,280바이트)을 GitHub Actions CPU 러너와 이 작업 공간에 실제 다운로드·해시 검증하고 추론했습니다.**
>   개발용 8문항에서 실행 성공 8/8, 자동채점 가능한 정확 응답 6/6이었습니다.
>   [실행 기록](https://github.com/doo513/gemma-wsp-lab/actions/runs/42553779459) · [상세 보고서](CPU_BASELINE_REPORT.md).
>   **이 수치는 CPU 기능 확인으로, 8GB GPU 측정이나 일반 능력 비교가 아닙니다.**
> - 기존에 제공된 `mmproj-gemma-4-12B-it-QAT-BF16.gguf`는 이미지 관련 **projection 모델**이며,
>   일상 대화용 12B 모델 본체가 아닙니다.
> - **프론티어 모델 수준의 품질이나 응답 속도는 아직 달성·검증되지 않았습니다.**
> - 2026-11-09 실제 한국 RSS와 E4B 모델 연동: fast 답변 완성, deep 모드 장애 재현·수정 후
>   **완결 답변까지 확인**. [원본 시험·실패 내역과 한계](KOREAN_TRENDS_ACTUAL_MODEL_REPORT.md).

## 1. 선택한 방향

| 우선순위 | 후보 | 공식 GGUF 본체 약 크기 | 가설과 역할 |
|---|---|---:|---|
| **첫 설치** | Gemma 4 E4B-it QAT Q4_0 | **5.15GB** | 8GB VRAM에서 대화 속도와 품질의 균형 후보 |
| 빠른 응답 후보 | Gemma 4 E2B-it QAT Q4_0 | **3.35GB** | 지연시간·여유 VRAM 최우선 비교군 |
| 품질 후보 | Gemma 4 12B-it QAT Q4_0 | **6.98GB** | 8GB에서 KV cache 및 그래픽 메모리를 포함해 맞는지 시험해야 하는 비교군 |

세 모델은 **동시에 띄우지 않습니다.** 표의 값은 *다운로드하는 GGUF 본체 파일 크기*로,
실행 중 KV cache·CUDA 메모리·운영체제 사용량은 포함하지 않습니다.
12B가 실제 GPU에 다 올라가지 못해 CPU 오프로딩이 생기면 대화 속도가 크게 느려질 수 있습니다.

개발상 우선 선택은 **E4B + 선택적 검색**입니다. **실험에서 이긴 모델이라는 뜻은 아닙니다.**
실제 우승 후보는 아래의 같은 질문·같은 설정·같은 노트북 온도 조건에서 결정합니다.

공식 본체: [E2B](https://huggingface.co/google/gemma-4-E2B-it-qat-q4_0-gguf) ·
[E4B](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf) ·
[12B](https://huggingface.co/google/gemma-4-12B-it-qat-q4_0-gguf)

## 2. 사용자 PC에서 모델 내려받고 서버 켜기

먼저 Windows PowerShell/WSL2에서 Python 3.10+, 최근 CUDA 지원 `llama.cpp` 서버를 준비합니다.
Windows에서는 `winget install llama.cpp`로 설치할 수 있습니다.
버전에 따라 실행 프로그램 이름·사용 가능한 플래그가 달라지므로 **`llama-server --help`로 확인하세요.**

### 방법 A — 실행 시 자동 내려받기 (권장)

```powershell
# 모델 본체만 자동 내려받아 서버 실행; 처음 실행은 수 GB 다운로드로 시간이 걸림
llama-server -hf google/gemma-4-E4B-it-qat-q4_0-gguf:Q4_0 `
  -hff gemma-4-E4B_q4_0-it.gguf --no-mmproj `
  -ngl 99 -c 4096 -np 1 -fa on -ctk q8_0 -ctv q8_0 `
  -b 512 -ub 128 --jinja --reasoning auto `
  --host 127.0.0.1 --port 8080 --metrics
```

위의 줄 끝 역따옴표는 **PowerShell** 전용입니다. Linux/WSL에서는 역따옴표 대신 `\\`로 이어 쓰거나
명령어를 한 줄로 합치세요. `-ngl 99`는 가능한 한 GPU에 올린다는 설정이지, 8GB 적합을 보장하지 않습니다.
`--reasoning auto`는 필요할 때 `/think` 기능을 시험하려는 설정입니다.
일상 대화만 쓰고 싶다면 `--reasoning off`를 시험할 수 있지만 `/think`가 비활성화될 수 있습니다.

만약 서버 시작 시 KV cache 형식·flash attention 오류가 나면 해당 `-ctk/-ctv/-fa` 옵션을 빼고
우선 기본값으로 실행하세요. GPU 메모리 부족 시 `-c 2048`, `-b 256`, `-ub 64`로 낮추세요.
속도 측정 전에 `nvidia-smi`에서 GPU 메모리 사용량과 오프로딩 여부를 확인합니다.

### 방법 B — 파일로 직접 내려받기 (해시 확인 가능)

```powershell
python -m pip install -U huggingface_hub
python download_model.py --size e4b --local-dir models/e4b --sha256
# 비교 모델은 나중에 필요할 때 한 개씩 내려받으세요.
python download_model.py --size e2b --local-dir models/e2b
python download_model.py --size 12b --local-dir models/12b --sha256
```

다운로더는 Hugging Face 공식 저장소의 **GGUF 텍스트 본체 한 파일만** 요청하며,
리비전·크기·SHA256(옵션) 정보를 `download_receipt.json`으로 남깁니다.
E4B/12B는 공개된 공식 해시와 비교합니다. 중간 파일만 받은 경우에는 완료로 표시하지 않습니다.
모델 소유자의 사용 조건에 동의해야 다운로드 가능한 저장소라면 공식 페이지에서 해당 절차를 거쳐야 합니다.

## 3. 일상 대화 사용법

새 PowerShell/터미널에서 `gemma_wsp_lab` 디렉터리로 들어간 뒤:

```powershell
# 서버는 앞 단계에서 계속 실행 중이어야 합니다.
python daily_assistant.py --search auto --stats
```

```text
나 > 오늘 피곤한데 저녁 뭐 먹을까?    # 자연스러운 대화; 검색 안 함
나 > 최신 Gemma 업데이트 알려줘      # 최신성 신호 -> 검색 시도
나 > /search 지금 환율 관련 뉴스 찾아줘  # 검색 강제
나 > /local 대화하듯이 조언해줘      # 검색 금지
나 > 요즘 한국에서 화제인 주제 3개 알려줘  # 24시간 이내 한국 RSS 인덱스에서 검색
나 > /think 이직과 대학원 장단점을 조건별로 비교해줘  # 가벼운 추론 모드
나 > /deep 이직·대학원 선택의 불확실성과 반례도 검토해줘 # 깊은 추론 요청
나 > /quit
```

- 빠른 대화: 작은 최대 응답 길이(기본 384토큰), 최근 대화 8개 메시지만 유지,
  **LLM 호출 1회/질문**, SSE 스트리밍으로 첫 글자를 빠르게 출력합니다.
- 검색: 최신성 관련 간단한 정규식으로만 자동 분기합니다. **잘못 분류할 수 있으니**
  `/search`와 `/local`로 직접 수정할 수 있습니다.
- 검색 실패: 실패 사유를 모델에 전달하고 **최신 사실을 확인했다고 주장하지 않게** 구성했습니다.
  특히 위키백과만 설정된 경우 날씨·환율·최신 뉴스 요청은 **검증 불가**로 처리합니다.
- 결과 하단의 검색 번호와 URL은 반환된 발췌자료의 출처입니다. 원문과 일치하는지는 **별도 확인이 필요**합니다.
- `/think`는 가벼운 사고 요청, `/deep`는 깊은 사고 요청(기본 최대 1,024토큰)입니다.
  Gemma 4의 사고 예산은 서버 요청의 `thinking_budget_tokens`로 각각 `fast=0`, `reason=96`, `deep=256`으로 설정합니다.
  `reasoning_effort=high`와 같은 프론티어 API 스타일 문자열은 이 로컬 서버에서 동일하게 작동한다고 가정하면 안 됩니다.
  사고 토큰도 출력 토큰 제한을 사용하므로 깊은 모드에서는 기본 응답 한도를 더 높이고,
  실제 Gemma 4의 사고 토큰 출력을 지원하는 서버가 필요하며, 더 느려질 수 있습니다.
  **프론티어 모델 수준의 추론 능력을 새로 만드는 기능은 아닙니다.**

### 검색 제공자 — 정확한 기능 차이

| 설정 | 가능한 범위 | 추가 준비 |
|---|---|---|
| `--provider auto` | SearXNG 설정 시 우선 사용 → Brave 키 → 한국 최신 트렌드 질문은 갱신된 RSS 인덱스 → 그 외 한국어 위키백과 | 트렌드 질문에는 유효한 인덱스 필요 |
| `--provider trends` | 한국 관련 검색 관심도와 뉴스 제목의 유한한 RSS 스냅샷; **전체 웹·사실검증 아님** | `python korean_trends.py refresh --out data/korean-trends.json` |
| `--provider wikipedia` | 한국어 위키백과 항목·요약; 실시간 뉴스/환율/가격 **불가** | 없음 |
| `--provider searxng` | 설정한 SearXNG 인스턴스에 따라 일반 웹 검색 | 신뢰 가능한 서버, JSON 출력 활성화, `SEARXNG_URL` |
| `--provider brave` | Brave Web Search API의 일반 웹 검색 | 개인 API 키 `BRAVE_SEARCH_API_KEY`, 제공 조건에 따른 비용 가능 |
| `--provider none` | 검색 비활성화 | 없음 |

Windows PowerShell SearXNG 예시 (서버를 **미리 설치·실행**해야 함):

```powershell
$env:SEARXNG_URL = "http://127.0.0.1:8081"
python daily_assistant.py --provider searxng --search auto --stats
```

**주의:** 검색 사이트의 내용은 신뢰되지 않는 데이터입니다. 도구가 제공한 요약만으로는
사실 여부·날짜·출처의 품질을 보증할 수 없습니다. 제공자 API가 자동 생성한 발췌문에
프롬프트 인젝션 지시가 섞일 수 있다는 점도 고려해야 합니다.

### 한국 최신 트렌드 갱신

```powershell
# Google 트렌드 대한민국 + 연합뉴스 RSS 등, 고정 출처의 날짜 표시 정보만 보관
python korean_trends.py sources
python korean_trends.py refresh --out data/korean-trends.json
python korean_trends.py query --index data/korean-trends.json --query "요즘 한국에서 뭐가 유행하나요?"

# Gemma 서버가 실행 중이면 실제 검색 자료를 모델의 근거로 전달
python daily_assistant.py --provider trends --stats
```

- GitHub Actions의 **주기적 RSS 수집**이 성공하면 저장소의 `gemma_wsp_lab/data/korean-trends.json`이 갱신되도록 구성합니다.
  로컬에서는 `git pull`로 최신 파일을 가져오거나 `refresh`를 직접 실행해야 합니다.
- 기본 24시간보다 오래된 자료는 최신 근거로 사용하지 않습니다. 피드 장애·갱신 실패·검색어 불일치 시 명시적으로 자료 부족을 알립니다.
- Google의 급상승 관심도는 전체 국민의 관심사를 대표하는 여론조사가 아니며,
  RSS 기사 제목·요약만으로 내용의 참/거짓을 확정할 수 없습니다.
- 수집은 **가중치 학습이 아니며**, 모델이 스스로 인터넷에 상시 접속해 생각하는 것도 아닙니다.
  일상 대화는 추가 검색 없이 빠르게 답하고 최신성이 필요한 요청만 외부 근거를 참조합니다.

## 4. 속도·품질 A/B/C 실험

`benchmark/daily_dev.jsonl`의 **24개 개발용 질문**은 대화 8개/추론 8개/검색 8개입니다.
검색 질문은 가상 문서의 **고정 스냅샷**으로, 재현성 및 검색 근거 처리 로직 확인을 위한 것입니다.
**이 24개만으로 모델 품질의 우열이나 실제 최신 웹 정보 습득력을 판정할 수 없습니다.**

```powershell
# A: E4B, 검색 결과 없이; E4B 서버가 떠 있을 때
python daily_bench.py run --profile A-e4b-local --model-identity E4B-Q4_0 `
  --search off --cases benchmark/daily_dev.jsonl --out A-e4b-local.json

# B: 동일한 E4B, 검색 스냅샷 첨부
python daily_bench.py run --profile B-e4b-search --model-identity E4B-Q4_0 `
  --search on --cases benchmark/daily_dev.jsonl --out B-e4b-search.json

# E4B 서버를 완전히 종료하고 12B 또는 E2B 서버로 교체한 다음 실행
python daily_bench.py run --profile C-12b-search --model-identity 12B-Q4_0 `
  --search on --cases benchmark/daily_dev.jsonl --out C-12b-search.json

python daily_bench.py compare A-e4b-local.json B-e4b-search.json C-12b-search.json
```

비교 스크립트는 질문·프롬프트·모드·온도·날짜가 일치하는지 확인하고,
**사용자에게 보이는 첫 토큰까지의 시간(TTFT)** 및 완료 시간 p50/p95,
단순 자동채점 값을 보여줍니다. 실제 모델 출력의 자연스러움·유용성·사실 정확도는
**익명 상태의 수동 비교**가 필요하므로 자동으로 '최종 승자'를 선언하지 않습니다.

실사용 승자 선정 시 추가로 측정할 내용:

1. 대화의 자연스러움/맥락 유지/한국어 표현; 확인할 수 없는 내용의 허위 확신 비율.
2. 최신 질문 40개 이상: 실제 웹 검색 결과와의 일치, 원문 링크, 충돌하는 출처 처리.
3. 일상 추론 질문 40개 이상: 필요한 조건 확인, 선택지 비교, 반례, 과도한 장문 답변 회피.
4. 질문당 **검색 지연 + 모델 TTFT + 전체 응답시간**, VRAM peak, CPU 오프로딩,
   장시간 사용 시 온도와 p95 지연. 긴 대화 후 답변 퇴보 여부.

## 5. 실제 WSP와 이번 개선의 구분

이번 v2의 주력은 **모델 선택 + 추론 설정 + 선택적 검색 + 스트리밍 + 테스트**입니다.
이는 응용 계층의 엔지니어링이지, 가중치 프로그래밍 성공 사례가 아닙니다.

기존 `wsp_lab.py`, `patch_plan.template.json`, `RESEARCH_WSP_README.md`는
**별도의 선택적 연구용 코드**로만 남겼습니다. 원본 가중치 수정을 일상 대화에 바로 적용하지 않습니다.
특정 문제가 재현되고, 레이어/가중치 수정 방향의 인과 증거를 얻고,
실제 Gemma GPU 실험에서 개선과 부작용이 검증된 경우에만 WSP를 채택합니다.
WSP가 일반 지능이나 GPU 토큰 생성 속도를 자동으로 끌어올린다는 증거는 없습니다.

## 6. 이 환경에서 완료한 테스트

```powershell
python -m unittest discover -s tests -v
python -m py_compile daily_assistant.py daily_bench.py download_model.py wsp_lab.py
```

- 단위 시험: 검색 분기·검색 발췌 정리·SSE 스트리밍 파서·스냅샷 해시·GGUF 인코더/편집 경계.
- 모의 HTTP 서버 통합 시험: 한 번의 로컬 LLM 요청, 수신 스트리밍, 벤치마크 실행/비교.
- **실제 모델 시험:** 공식 E4B GGUF를 해시 검증 후 CPU에서 실행하고, 한국 트렌드 실시간 RSS에서 수집한
  증거를 모델에 첨부하여 빠른/깊은 추론 모드를 실행했습니다. 자동 스모크 결과는 별도 보고서에 기록합니다.
- **하지 못한 시험:** 사용자 노트북의 CUDA/GPU VRAM 실측, 충분한 한국어 대화 선호도 블라인드 평가,
  프론티어 모델 대비 동등 품질/속도 평가, GitHub 예약 작업의 장기 안정성 검증.

### 출처 (1차 자료)

- [Google Gemma 4 공식 자료](https://ai.google.dev/gemma/docs/core)
- [공식 E4B 모델 카드](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf)
- [공식 llama.cpp 서버](https://github.com/ggml-org/llama.cpp/tree/master/tools/server)
- [llama.cpp CLI](https://github.com/ggml-org/llama.cpp/tree/master/tools/cli)
- [Weight-Space Programming 원 연구](https://rikiyat.github.io/blog/weight-space-programming/)
