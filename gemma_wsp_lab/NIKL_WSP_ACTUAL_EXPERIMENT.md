# 국립국어원 기준 한국어 WSP: 실제 GGUF 수정 및 비교 결과

**실행일:** 2026-11-09. **상태:** 두 실제 가중치 수정 후보를 실행했지만 한국어 성능 향상은 입증되지 않음. **기본 모델: 원본 유지.**

## 요청과 구현의 구분

- **검색 범위:** 한국에 특화하지 않음. `daily_assistant.py`의 자동 검색은 설정된 SearXNG → Brave → 위키백과 순서로 선택하고, SearXNG/Brave에 `ko-KR`/한국 지역 제한을 강제하지 않음. 위키백과는 실시간 웹 검색이 아닌 언어별 최후 대안이며, 한국어 질문에는 한국어 문서를 우선함. 과거 한국 트렌드 RSS는 `--provider trends` 지정 시에만 사용함.
- **언어 인식:** 한국어·한국어/영어 혼합 질문에는 한국어로 답하고, 다른 언어는 원래 언어로 답하도록 지시함. **표기 규범 판단의 기준은 국립국어원.** 구어·방언을 무조건 오답으로 간주하지 않음.
- **WSP:** 공식 5.15GB Gemma 4 E4B QAT Q4_0 GGUF의 **실제 양자화 가중치 필드**를 그래디언트나 파인튜닝 없이 변경하여 대조 평가함. 한글을 새로 학습했다는 뜻은 아님.

## 국립국어원 공식 기준

- [한국어 어문 규범](https://www.korean.go.kr/kornorms/main/main.do): 표기와 띄어쓰기의 일반 기준.
- [왠지/웬지, 웬일/왠일](https://www.korean.go.kr/front/onlineQna/onlineQnaView.do?mn_id=216&qna_seq=304572): 이유를 모르겠다는 뜻은 **왠지**, 뜻밖의 일은 **웬일**.
- [며칠/몇일](https://www.korean.go.kr/front/onlineQna/onlineQnaView.do?mn_id=27&pageIndex=1&qna_seq=328160): **며칠**.
- [국립국어원 온라인가나다](https://www.korean.go.kr/front/onlineQna/onlineQnaList.do?mn_id=216): 어휘·맞춤법의 공식 문답.
- 기준과 정답은 `benchmark/nikl_korean_norm_dev.jsonl` 및 `benchmark/nikl_korean_norm_holdout.jsonl`에 문항별 URL과 함께 고정함. 일부 URL은 공식 규범 문서가 아닌 온라인가나다 개별 질의에 해당함.

## 검증 설계

1. 공식 원본을 그대로 실행. SHA256 `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee` (5,154,941,280바이트).
2. 개발용 규범 12문항·대조 2문항의 실제 답변을 확인하여 오류 **`nikl-06`의 `웬지` 선택** 발견. 한국어 품질의 전반적 결함이라고 단정하지 않음.
3. `korean_wsp_probe.py`로 실제 `llama-tokenize` 토큰 ID·GGML 디양자화 함수 사용. `왠지`와 `웬지`의 Q6_K 임베딩 평균 차이를 만들고, `blk.0.ffn_up.weight`의 Q4_0 행과 방향 정렬 코사인 유사도로 후보 선택. 이것은 **인과적 언어 기능 위치 추정이 아닌 단순 휴리스틱**.
4. `wsp_sparse.py`로 선별된 Q4_0 행들의 FP16 스케일만 변경하고 독립된 GGUF 파일로 복사. 4비트 nibble은 보존. 원본을 덮어쓰지 않음. 가중치 업데이트·역전파·학습 데이터 손실 최적화 없음.
5. 같은 CPU llama.cpp 서버, 온도 0, 시드 42, 2 threads, context 1536, `max_tokens=24`로 모든 문항 실행. 수정본을 설계하는 동안 사용하지 않은 **별도 12문항**을 비교 확인.

## 실제 결과

| 모델 | 실제 변경 | 개발용 (엄격 형식/실질 선택) | 별도 12문항 (엄격 형식/실질 선택) | 원본 대비 변경된 답변 |
|---|---|---|---|---|
| 공식 원본 | 없음 | **13/14 · 13/14** | **6/12 · 10/12** | 기준 |
| WSP 후보 1: 올바른 토큰 방향 확대 | FFN 행 2개 `×1.20`, 160블록, 실제 변경 316바이트 | **13/14 · 13/14** | 미시험 | 개발용 **0/14** |
| WSP 후보 2: 잘못된 토큰 방향 축소 | FFN 행 4개 `×0.75`, 320블록, 실제 변경 638바이트 | **13/14 · 13/14** | **6/12 · 10/12** | 개발용 **0/14**, 별도 **0/12** |

**평가 해석:** 별도 문항에서 `B: 내일 연락할게.`처럼 정답 선택지 뒤에 짧은 설명을 붙인 경우가 네 건 있었음. 원래의 `exact` 규칙은 이를 오류로 채점하지만, 정답 선택지만 따지면 10/12임. `nikl_score.py`는 **선두의 명확한 A/B 선택**만 추가 인정하고, 원래의 엄격 점수를 함께 남김. 정답이 완전히 다른 두 문항(둘 다 `왠지/웬지`)은 여전히 실패. 수정본과 원본의 **실제 출력 문자열이 모든 비교 문항에서 동일**했음.

수정 모델의 SHA256:

- 후보 1: `fb520701d4c41fd3b4658308b531500fb3ee179ea27dcc858988e3777df36401`
- 후보 2: `c8f23b17626e4da8085db078c0eba87245ba5865a191b077ef1cc307a622fcd5`

**결론:** 수정된 체크섬과 실제 텐서 바이트 변경은 확인됨. 그러나 테스트한 답변은 바뀌지 않아 **국립국어원 지식을 WSP로 학습했다거나 한국어 이해력을 개선했다고 볼 수 없음.** 사용 모델은 공식 원본으로 유지. 더 깊은 인과적 기능 위치화 및 많은 표본의 평가 없이 추가 가중치 수정을 배포하지 않음.

## 실제 언어 인식 연기 시험 (원본 + 새 시스템 지시문)

`benchmark/korean_language_style_smoke.jsonl`의 개방형 5문항도 공식 원본 GGUF로 실제 CPU 실행함(2026-11-09, 2 threads, 최대 128토큰). **한국어 혼합 질문 1건→한국어, 한국어 기술 질문 1건→한국어, 한국어 표기 질문 1건→한국어, 영어 단독 1건→영어, 일본어 단독 1건→일본어**로 모두 의도한 언어로 생성됨. 한국어 표기 질문에는 정확히 **“‘왠지’가 표준 표기”**라고 답변함.

이것은 **5개 표본의 관찰 결과**로, 언어 인식 정확도에 대한 일반화 가능한 통계치가 아님. ‘bias’ 정의처럼 용어 의미의 세부 정확도·깊이까지 보증하지도 않음. 파일 `results/nikl-language-smoke.json`에 원문 전체를 보관함. 일부 문항에서 올바른 규범 지식을 보여 준 것은 **기존 원본 모델 + 지시문**의 효과일 수 있으며, WSP 가중치 학습의 성과가 아님.

## 재현 파일과 명령

이 저장소에는 저작권·용량 문제로 5.15GB GGUF를 재배포하지 않음. 공식 Gemma 4 E4B QAT Q4_0 모델과 llama.cpp CPU 바이너리를 설치하여 아래 절차로 재현할 수 있음.

```bash
# gemma_wsp_lab 디렉터리에서 실행: 원본 모델 파일이 원래 SHA256과 동일해야 함
python wsp_sparse.py apply \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --plan experiments/nikl-wsp-promote-plan.json \
  --out ../gemma-models/gemma-4-E4B_nikl-wsp-v1.gguf

python wsp_sparse.py apply \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --plan experiments/nikl-wsp-suppress-plan.json \
  --out ../gemma-models/gemma-4-E4B_nikl-wsp-v2.gguf

# CPU 모델 서버/벤치마크 실행: 원본과 후보별 경로 및 SHA256 변경
python cpu_probe.py \
  --model ../gemma-models/gemma-4-E4B_q4_0-it.gguf \
  --server ../llama-cpu/llama-b12211/llama-server \
  --suite benchmark/nikl_korean_norm_holdout.jsonl \
  --outdir ../nikl-original-holdout-run \
  --expected-sha256 676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee \
  --max-tokens 24 --ctx-size 1536 --threads 2

python nikl_score.py \
  --suite benchmark/nikl_korean_norm_holdout.jsonl \
  --run ../nikl-original-holdout-run/cpu_baseline.json \
  --run ../nikl-wsp-candidate-v2-holdout-run/cpu_baseline.json
```

- `experiments/`: 실제 수정된 모든 오프셋, 원래 바이트, 수정 바이트, 적용 계수, 임베딩 방향 정렬 수치를 기록한 재현 계획.
- `results/`: 실제 CPU 생성 로그(JSON). `.json`의 출력값을 그대로 비교했으며, 모델 파일에 WSP를 적용한 후 실행했음.
- `benchmark/korean_language_style_smoke.jsonl`: 혼합 한국어/영어, 영어 전용, 일본어 전용 질문을 확인하는 개방형 소규모 연기 시험. 결과를 한국어 능력의 객관적 벤치마크로 해석하지 말 것.

**한계:** 이 환경은 CPU 전용. 사용자 노트북의 GPU(8GB VRAM), TTFT와 토큰/초, 장기 한국어 대화 품질, 한국어 벤치마크 대규모 평가, 지속적 최신 웹 검색 품질은 검증하지 못했음. 높은 정확도라고 제시한 소수 문항에는 과대표집/우연 가능성이 있으며, 안전한 가중치 수정의 효과를 대표하지 않음.
