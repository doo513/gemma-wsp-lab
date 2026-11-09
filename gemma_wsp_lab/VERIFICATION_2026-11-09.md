# 한국어 출력·영어 사고 선호·Astra Max WSP 실검증 (2026-11-09)

## 결론

공식 Gemma 4 E4B Q4_0에서 **표면 출력은 기본 한국어, 복잡한 문제에서는 영어 비공개 사고를 선호**하도록 구성했다. 사용자가 출력 언어를 명시하면 그 요청을 우선한다. 일반 웹 검색의 국가나 언어를 한국으로 고정하지 않는다.

- **한국어 출력:** 아래 네 가지 수동 사례에서 언어 선택은 기대대로였다. 이는 작은 스모크 시험이지 일반적인 한국어 정확도 보증이 아니다.
- **영어 내부 사고:** `reason`/`deep`은 영어 비공개 사고를 *유도*한다. 실제 내부 사고의 언어를 잠그거나 영어로 재학습했다는 근거는 없다. 스트리밍에서는 `reasoning_content`를 사용자에게 출력하지 않는다.
- **가중치 직접 편집:** Astra Max가 실제 5.15 GB GGUF에 gradient-free WSP 방식의 변경을 만들었지만 수학·프로그래밍 개발·미사용 32개 질문의 답변이 전부 같았다. **후보는 기각, 공식 원본을 유지**했다. [가중치 실험 상세](astra_wsp_actual_report.md).

## 실모델 한국어 출력 스모크

원본 SHA256 `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`; 공식 llama.cpp b12211 CPU 2스레드, 최대 112토큰, temperature 0, seed 42, 문항 4개.

| 입력 | 확인한 출력 | 언어 결과 |
| --- | --- | --- |
| 영어로 라우터/스위치 차이 질문 | 한국어 설명 | 기대 충족. 112토큰 한도 때문에 문장 중간에서 종료 |
| 영어·한국어 혼합 데이터베이스 질문 | 한국어 인덱스 설명 | 기대 충족 |
| 한국어로 ‘왠지’의 의미 질문 | 한국어 설명 | 언어 기대 충족. 최초에는 **어원 오답** |
| 스페인어로 답하라고 명시 | 스페인어 설명 | 기대 충족 |

처음 4개 요청의 완료시간 중앙값은 **23.5초**(CPU 2스레드). 자료를 개선한 뒤에는 중앙값 **29.8초**, p95 **42.8초**였다. 소표본에 따라 응답 길이도 달라졌으므로 이 수치 차이를 국립국어원 참조 추가에 따른 속도 저하로 단정할 수 없다. **빠른 대화 목표 달성을 증명하는 수치가 아니다.** 별도 GPU 실제 측정이 필요하다.

### 국립국어원 근거 보강 전후

최초 모델은 ‘왠지’를 ‘왠지 모르게’의 줄임말이라고 잘못 답했다. 국립국어원 상담 사례에 따르면 ‘왠지’는 **‘왜인지’의 준말**이다([공식 출처](https://www.korean.go.kr/front/mcfaq/mcfaqView.do?mcfaq_seq=6103)).

`daily_assistant.py`에 **특정 한국어 표기·어원 질문에만 반응하는, 공식 자료의 로컬 검증 사본**을 연결한 뒤, 동일 문항·같은 모델/온도/토큰 한도에서 정답인 ‘왜인지’의 준말이라고 응답했다. 이 기능은 검색 범위의 한국 고정도, 파인튜닝도, WSP 편집도 아니다. 등록된 소수의 공식 참조를 넘는 광범위한 국어 지식 보완은 하지 않았다.

증거: [`results/korean_output_before_nikl_grounding.json`](results/korean_output_before_nikl_grounding.json), [`results/korean_output_after_nikl_grounding.json`](results/korean_output_after_nikl_grounding.json), 대응 환경 기록 `results/korean_output_{before,after}_environment.json`, 고정 문항 `benchmark/korean_output_language_smoke.jsonl`.

### 실제 사고 모드 출력

원본, `--mode reason`, `--reasoning-language english`, 최대 192토큰, 비공개 사고 예산 96토큰으로 `17 × 19` 한 문항을 실행했다. 화면에 보이는 답변은 한국어로 **323**과 계산 근거를 제시했고, 요청 오류나 빈 답변은 없었다. 최초 화면 글자까지 약 **57.9초**, 완료까지 약 **79.5초**(CPU 2스레드)였다. **내부 추론 언어가 실제로 영어였는지 이 출력 시험만으로 확인하지 못한다.**

증거: [`results/english_thinking_korean_output.json`](results/english_thinking_korean_output.json), [`benchmark/english_thinking_korean_output_smoke.jsonl`](benchmark/english_thinking_korean_output_smoke.jsonl).

## 개발 시험 및 남은 한계

- 기존 단위·통합 시험 **55개 통과**; Astra Max의 평가·정답 검사 전용 시험 **5개 통과**.
- 모델 재학습(영어 데이터 학습, LoRA, SFT), 파라미터를 최적화하는 파인튜닝은 **하지 않았다**. 원본 GGUF와 실험 GGUF는 각각 체크섬으로 감사했다.
- WSP 탐색은 수학·코드 성능 개선에 성공하지 못했다. 새 모델을 `daily_assistant.py`의 기본값으로 대체하지 않았다.
- 이번 실험은 로컬 CPU 추론이며 사용자 장비 GPU 속도, VRAM 적합성, 장기 대화 품질, 한국어 종합 정답률, 숨은 사고 언어의 강제 가능성을 입증하지 않는다.

실행 재현:

```bash
python -m unittest discover -s tests -q
python astra_wsp_tests.py -v

python cpu_probe.py --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --server ../llama-cpu/llama-b12211/llama-server \
  --suite benchmark/korean_output_language_smoke.jsonl \
  --outdir ../korean-output-recheck \
  --expected-sha256 676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee \
  --mode fast --max-tokens 112 --threads 2
```

WSP 후보를 독립적으로 재현하려면 [Astra WSP 프로토콜](astra_wsp_protocol.md)을 참조한다. 5 GB 모델 본체는 GitHub 저장소에 업로드하지 않았다.
