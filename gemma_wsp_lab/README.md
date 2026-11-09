# Gemma Daily Lab — 8GB VRAM 한국어 언어 처리·범용 검색·WSP 실험 키트 (v4)

**목표:** 한국어와 한국어·영어 혼합 질문을 자연스럽게 이해하고, 국립국어원의 어문 규범을
표준어·띄어쓰기 판단의 기준으로 삼는 개인용 로컬 비서. **인터넷 검색은 한국에 한정하지 않으며**
최신 정보가 필요할 때만 범용 검색을 사용합니다. 복잡한 질문에만 추가 추론을 쓰고,
CTF·코드 문제 해결은 최적화 목표가 아닙니다.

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
> - **국립국어원 기준 WSP 실제 실행:** 공식 Gemma E4B GGUF에서 2개 가중치 수정 후보를 실제 생성·CPU 추론했습니다.
>   개발용 14문항과 독립 확인용 12문항에서 **원본과 수정본의 모든 답변이 동일하여 성능 향상은 입증되지 않았습니다.**
>   별도 문항의 엄격 형식 점수 6/12, 의미상 정답 선택 10/12입니다. **원본 모델을 그대로 기본값으로 유지**합니다.
>   [실제 실험 보고서](NIKL_WSP_ACTUAL_EXPERIMENT.md).
> - 한국어·영어 혼합 질문, 한국어 단독, 영어 단독, 일본어 단독을 포함한 **실제 모델 5문항 수동 확인**에서
>   의도한 언어로 답변이 생성됐습니다. 다만 **표본이 5건뿐이고 언어 품질 벤치마크는 아닙니다.**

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

위의 줄 끝 역따옴표는 **PowerShell** 전용입니다. Linux/WSL에서는 역따옴표 대신 `\`로 이어 쓰거나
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
python daily_assistant.py --search auto --reasoning-language english --stats
```

```text
나 > 오늘 피곤한데 저녁 뭐 먹을까?    # 자연스러운 대화; 검색 안 함
나 > 최신 Gemma 업데이트 알려줘      # 최신성 신호 -> 검색 시도
나 > /search 지금 환율 관련 뉴스 찾아줘  # 검색 강제
나 > /local 대화하듯이 조언해줘      # 검색 금지
나 > 요즘 한국에서 화제인 주제 3개 알려줘  # 범용 웹 검색 설정 시 전세계 자료 검색
나 > /search Latest AI breakthroughs worldwide  # 특정 국가 제한 없이 검색
나 > /local '왠지'와 '웬지' 중 올바른 표기는? # 한국어 표기 판단
나 > /think 이직과 대학원 장단점을 조건별로 비교해줘  # 가벼운 추론 모드
나 > /deep 이직·대학원 선택의 불확실성과 반례도 검토해줘 # 깊은 추론 요청
나 > /quit
```

- 빠른 대화: 작은 최대 응답 길이(기본 384토큰), 최근 대화 8개 메시지만 유지,
  **LLM 호출 1회/질문**, SSE 스트리밍으로 첫 글자를 빠르게 출력합니다.
- 검색: 최신성 관련 간단한 정규식으로만 자동 분기합니다. **잘못 분류할 수 있으니**
  `/search`와 `/local`로 직접 수정할 수 있습니다.
- **국가·언어 분리:** 한국어로 질문했다고 한국 뉴스만 검색하지 않습니다. SearXNG/Brave에는
  한국어·한국 지역 제한을 걸지 않습니다. **최종 응답의 기본 언어는 항상 한국어**입니다.
  한국어와 영어가 섞인 질문은 물론 영어·일본어로만 된 질문에도 한국어로 답하되,
  사용자가 명시적으로 다른 출력 언어를 요구하면 그 언어를 사용합니다.
- **추론 언어 분리:** `/think`, `/deep`에서는 기본적으로 **비공개 중간 추론에 영어를 우선 활용하도록 유도**합니다.
  `--reasoning-language korean` 또는 `--reasoning-language auto`로 비교할 수 있습니다.
  `/search`, `/local`, 기본 `fast`는 영어 추론을 강제로 추가하지 않아 빠른 응답을 유지합니다.
  **시스템 지시문은 실제 내부 추론 언어를 완벽하게 제어하거나 언어를 새로 학습시키지 않습니다.**
- **국립국어원 기준:** 규범 표기·의존 명사 띄어쓰기 등은 국립국어원의 어문 규범·공식 답변을 기준으로
  평가합니다. 사투리·구어체를 무조건 오류로 교정하지 않습니다.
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
| `--provider auto` | SearXNG 설정 시 우선 사용 → Brave 키 → 다국어 위키백과(문자의 언어 기반); **지역 제한 없음** | 최신 범용 검색에는 SearXNG 또는 Brave 필요 |
| `--provider trends` | **사용자가 직접 선택하는 경우에만** 한국 관련 RSS 스냅샷; 전체 웹·사실검증 아님 | `python korean_trends.py refresh --out data/korean-trends.json` |
| `--provider wikipedia` | 한국어·영어·일본어·중국어 쿼리에 맞춘 백과사전 항목·요약; 실시간 뉴스/환율/가격 **불가** | 없음 |
| `--provider searxng` | 언어·국가 제한을 걸지 않는 일반 웹 검색 | 신뢰 가능한 서버, JSON 출력 활성화, `SEARXNG_URL` |
| `--provider brave` | 언어·국가 제한을 걸지 않는 일반 웹 검색 | 개인 API 키 `BRAVE_SEARCH_API_KEY`, 제공 조건에 따른 비용 가능 |
| `--provider none` | 검색 비활성화 | 없음 |

Windows PowerShell SearXNG 예시 (서버를 **미리 설치·실행**해야 함):

```powershell
$env:SEARXNG_URL = "http://127.0.0.1:8081"
python daily_assistant.py --provider searxng --search auto --stats
```

**주의:** 검색 사이트의 내용은 신뢰되지 않는 데이터입니다. 도구가 제공한 요약만으로는
사실 여부·날짜·출처의 품질을 보증할 수 없습니다. 제공자 API가 자동 생성한 발췌문에
프롬프트 인젝션 지시가 섞일 수 있다는 점도 고려해야 합니다.

### 선택 사항: 한국 최신 트렌드 RSS 갱신

```powershell
# Google 트렌드 대한민국 + 연합뉴스 RSS 등, 고정 출처의 날짜 표시 정보만 보관
python korean_trends.py sources
python korean_trends.py refresh --out data/korean-trends.json
python korean_trends.py query --index data/korean-trends.json --query "요즘 한국에서 뭐가 유행하나요?"

# Gemma 서버가 실행 중이면 실제 검색 자료를 모델의 근거로 전달
python daily_assistant.py --provider trends --stats
```

- **이 수집은 한국어 학습이나 기본 검색 제공자가 아닙니다.** 예전에 만든 지역 전용 자료 저장기로,
  필요할 때 명시적으로 `--provider trends`를 지정한 경우에만 사용합니다.
- 한국 전용 RSS의 **예약 수집은 중지**하고, 해당 GitHub Actions를 **수동 실행하는 경우에만** `gemma_wsp_lab/data/korean-trends.json`을 갱신하도록 변경했습니다.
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

기존 v2의 주력은 **모델 선택 + 추론 설정 + 선택적 검색 + 스트리밍 + 테스트**였습니다.
이는 응용 계층의 엔지니어링이지, 가중치 프로그래밍 성공 사례가 아닙니다.

기존 `wsp_lab.py`, `patch_plan.template.json`, `RESEARCH_WSP_README.md`는
**별도의 선택적 연구용 코드**로만 남겼습니다. 원본 가중치 수정을 일상 대화에 바로 적용하지 않습니다.
특정 문제가 재현되고, 레이어/가중치 수정 방향의 인과 증거를 얻고,
실제 Gemma GPU 실험에서 개선과 부작용이 검증된 경우에만 WSP를 채택합니다.
WSP가 일반 지능이나 GPU 토큰 생성 속도를 자동으로 끌어올린다는 증거는 없습니다.
이후 한국어 특화 실험에서는 국립국어원 정답 문항으로 원본 모델의 *실제 실패*를 찾은 다음,
토큰 임베딩 차이로 가중치 행을 탐색해 FP16 스케일을 소량 수정하는 **WSP 후보**를 작성합니다.
이것은 파인튜닝이 아니며, 새로운 문법 규칙을 가중치에 학습시킨 것으로 간주하지 않습니다.
실제로 이 절차로 두 후보를 생성하고 원본·수정본·미사용 문항을 비교한 결과 **동일 답변**이었습니다.
기술적으로 가중치 변경과 원본 해시 보호는 성공했지만 성능 개선은 실패하였으므로 **채택하지 않았습니다.**
실험 코드 `korean_wsp_probe.py`, 실제 바이트 패치 `experiments/`, 실행 기록 `results/`,
엄격/의미 채점기 `nikl_score.py` 및 [상세 보고서](NIKL_WSP_ACTUAL_EXPERIMENT.md)를 참고하세요.

## 6. 이 환경에서 완료한 테스트

```powershell
python -m unittest discover -s tests -v
python -m py_compile daily_assistant.py daily_bench.py download_model.py wsp_lab.py korean_wsp_probe.py nikl_score.py
```

- 단위 시험: 검색 분기·검색 발췌 정리·SSE 스트리밍 파서·스냅샷 해시·GGUF 인코더/편집 경계.
- 모의 HTTP 서버 통합 시험: 한 번의 로컬 LLM 요청, 수신 스트리밍, 벤치마크 실행/비교.
- **실제 모델 시험:** 공식 E4B GGUF를 해시 검증 후 CPU에서 실행하고, 한국 트렌드 실시간 RSS에서 수집한
  증거를 모델에 첨부하여 빠른/깊은 추론 모드를 실행했습니다. 자동 스모크 결과는 별도 보고서에 기록합니다.
- **하지 못한 시험:** 사용자 노트북의 CUDA/GPU VRAM 실측, 충분한 한국어 대화 선호도 블라인드 평가,
  프론티어 모델 대비 동등 품질/속도 평가, GitHub 예약 작업의 장기 안정성 검증.

### 출처 (1차 자료)

2026-11-09 추가 검증: [한국어 출력·영어 사고 선호·Astra Max WSP 실제 시험 보고서](VERIFICATION_2026-11-09.md),
[Astra Max 가중치 직접 변경 결과](astra_wsp_actual_report.md)를 참고하세요.
실제 가중치 패치 후보는 **개발·미사용 32문항의 출력이 원본과 동일**해 채택하지 않았습니다.
영어 사고는 지시로 유도할 뿐 실제 영어 재학습이나 사고 언어 고정이 아닙니다.
국립국어원 근거 사본을 특정 어휘 질문에 연결해 발견된 오류 하나를 수정했고,
일상 검색의 지역 제한은 없습니다. **CPU 추론 속도는 아직 실사용 목표에 미달**했습니다.

추가로 [일반 추론 4영역 WSP 인과 실험](astra_general_report.md)을 진행했습니다.
32문항 원본 정답률은 13/32(대소문자만 다른 답까지 인정하면 15/32)였습니다.
레이어 35·38·41에서 16개 채널씩 일시 제거한 결과, **첫 정답 토큰 교정은 각각 1·1·0건**이었고
어느 후보도 여러 영역에 걸친 사전 지정 기준을 통과하지 못했습니다.
이번 실험은 실제 가중치 개입의 국소 효과를 검증했지만 **전반적인 추론 성능 개선에는 실패**했습니다.
따라서 새 GGUF를 생성하지 않았고, 원본을 보존했으며, 미사용 32문항도 열람하지 않았습니다.

- [Google Gemma 4 공식 자료](https://ai.google.dev/gemma/docs/core)
- [공식 E4B 모델 카드](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf)
- [공식 llama.cpp 서버](https://github.com/ggml-org/llama.cpp/tree/master/tools/server)
- [llama.cpp CLI](https://github.com/ggml-org/llama.cpp/tree/master/tools/cli)
- [Weight-Space Programming 원 연구](https://rikiyat.github.io/blog/weight-space-programming/)
- [국립국어원 한국어 어문 규범](https://www.korean.go.kr/kornorms/main/main.do)
- [국립국어원 한국어기초사전 개발 지원](https://krdict.korean.go.kr/kor/openApi/openApiInfo)
