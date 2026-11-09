# Gemma 4 한국형 일상 비서 — 빠른 대화·최신 트렌드·선택적 깊은 추론

**Gemma 4 E4B QAT Q4_0 (약 5.15GB)** 본체를 사용한 8GB VRAM 대상 실험 프로젝트입니다.
최신 한국 트렌드를 가중치에 저장하는 대신 RSS를 주기적으로 갱신하고, 해당 질문에서만
근거를 불러옵니다. 일반 대화는 검색 없이 스트리밍하고 `/deep` 요청에서만 깊은 사고 모드를 켭니다.

## 실행 상태 (2026-11-09)

- 공식 E4B GGUF를 직접 내려받아 전체 SHA-256 검증에 성공했습니다.
- [실제 Gemma CPU 기준선 실행](https://github.com/doo513/gemma-wsp-lab/actions/runs/42553779459): 8/8 응답, 객관식·정확 매칭 항목 6/6 정답. **아주 작은 개발용 시험이며 프론티어 수준의 증거는 아닙니다.**
- Astra Max 구현 한국어 최신 트렌드 수집기: **실제 HTTP 요청 성공**, Google 트렌드 대한민국 9건 + 연합뉴스 120건 = 129건, 2026-11-09 12:24 KST 저장.
- 파이썬 **50개 단위·모의 통합 테스트 통과**.
- `.github/workflows/korean-trends-daily.yml`: **6시간마다 RSS 수집 후 검증된 비어 있지 않은 JSON을 커밋**하도록 설정. 자동 실행과 쓰기 권한의 실전 검증은 실행 기록으로 따로 확인해야 합니다.
- `gemma_wsp_lab/wsp_sparse.py`: 진짜 Q4_0 FP16 scale 가중치를 안전하게 편집·복원하는 **연구용 코드**. 검증된 강화 체크포인트는 **아직 없습니다**.

## 사용

```bash
cd gemma_wsp_lab
python korean_trends.py refresh --out data/korean-trends.json
python korean_trends.py query --query '요즘 한국에서 뭐가 유행해?' --json
python daily_assistant.py --provider auto --stats
```

마지막 명령은 별도로 실행 중인 **llama.cpp의 `llama-server`**가 필요합니다.
명령 예시, 8GB GPU 설정, 설치와 검색 제공자 연결은 [자세한 사용법](gemma_wsp_lab/README.md)을 참조하세요.

- `/local`: 외부 검색 없이 응답
- `/search`: 검색 강제 (한국 트렌드는 `--provider trends`; 모든 웹 검색은 별도의 SearXNG/Brave 설정 필요)
- `/think`: 가벼운 사고 요청
- `/deep`: 깊은 사고 요청 (더 많은 토큰·시간 사용)

## 구조

- [한국 트렌드 수집 설계와 한계](gemma_wsp_lab/KOREAN_TRENDS.md)
- [실제 CPU 기준선](gemma_wsp_lab/CPU_BASELINE_REPORT.md)
- [Gemma 4 E4B 실제 CPU 트렌드 추론 검증 스크립트](gemma_wsp_lab/trend_inference_smoke.py)
- [가중치 편집 실험 도구](gemma_wsp_lab/wsp_sparse.py)
- [Astra Max 기술 검토](gemma_wsp_lab/ASTRA_WEIGHT_DESIGN.md) · [Sol Max 검토](gemma_wsp_lab/SOL_WEIGHT_DESIGN.md) · [Terra Ultra 평가 프로토콜](gemma_wsp_lab/TERRA_EVAL_DESIGN.md)

**제한:** 헤드라인과 검색 급상승 신호는 사실 검증이 아닙니다. RSS 조회 성공은
모델의 품질 향상을 증명하지 않습니다. GitHub CPU 러너에는 목표 RTX 4060 Laptop 8GB GPU가
없으므로 VRAM peak, 실제 GPU tokens/s, 프론티어급 추론 능력 여부는 검증되지 않았습니다.
5GB 가중치는 Git 저장소에 포함하지 않으며, 공식 모델에서 다운로드합니다.
