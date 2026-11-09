# Gemma 4 — 8GB VRAM 일상 비서 및 WSP 연구

이 저장소는 **Gemma 4를 한국어 일상 대화, 외부 검색을 이용한 정보 습득, 일상 추론**에 활용하기 위한
실험용 소스 코드입니다. 보안 문제 풀이·CTF 특화가 목표는 아닙니다.

## 현재 상태

- `gemma_wsp_lab/daily_assistant.py`: llama.cpp OpenAI 호환 서버용 스트리밍 한국어 비서.
- `gemma_wsp_lab/daily_bench.py`: 대화/추론/검색의 고정 입력 평가 및 지연시간 측정.
- `gemma_wsp_lab/download_model.py`: 공식 Hugging Face에서 E2B/E4B/12B 텍스트 GGUF 다운로드 및 SHA-256.
- `gemma_wsp_lab/wsp_lab.py`: 가중치 편집 **선택적 연구 도구**. 현재 검증된 Gemma 강화 가중치는 없음.
- `.github/workflows/gemma-check.yml`: GitHub Actions에서 공식 모델을 **임시 다운로드**하고
  체크섬·GGUF 구조를 확인하며 **작은 영수증만** 남기는 수동 실행 작업.

**GitHub Actions에서 E4B GGUF 다운로드·체크섬 검증에 성공했습니다.**
검증 기록은 [`results/2026-11-09-e4b-verification.md`](results/2026-11-09-e4b-verification.md)에서 확인할 수 있습니다.
모델 본체는 임시 러너에서 내려받았으며 **저장소에 보관하지 않았습니다.**
아직 실제 8GB GPU 테스트를 수행하지 않았고, GPT급 능력/속도 달성을 주장하지 않습니다.

## GitHub Actions에서 다운로드 시도

1. 저장소의 **Actions → Gemma 4 GGUF download and validation**을 엽니다.
2. **Run workflow**에서 `e4b`를 선택하여 실행합니다.
3. 실행 후 **Summary**에서 모델 리비전·크기·SHA-256·구조 확인 결과를 읽습니다.
4. 성공한 실행에는 **1일 보관하는 작은 JSON 검사 결과**만 업로드합니다.

이 작업은 임시 GitHub-hosted Ubuntu 컴퓨터에서 매번 모델을 내려받습니다.
**모델 본체를 Git에 커밋하거나 Actions artifact/Release로 업로드하지 않습니다.**
따라서 다운로드가 성공하더라도 여기 채팅 실행 환경이나 사용자 PC로 모델이 자동 전송되지는 않습니다.

Google/Hugging Face에서 라이선스 수락이나 인증이 필요하면 먼저 공식 모델 페이지에서 수락한 뒤,
필요할 때만 저장소의 Actions secret `HF_TOKEN`을 직접 설정하세요.
토큰은 코드·로그·워크플로 입력에 직접 넣지 마세요.

## 사용자 노트북의 실제 추론 평가

사용자의 8GB GPU에서 **E4B와 E2B를 먼저 비교**합니다. 12B는 약 6.98GB GGUF 파일에
KV cache/그래픽 사용량을 더하면 오프로딩이 발생할 수 있어 선택적 비교군입니다.

상세 모델 실행 방법, 검색 엔진 준비, 실제 대화 테스트는
[`gemma_wsp_lab/README.md`](gemma_wsp_lab/README.md)를 참조하세요.

## 검증의 구분

1. **로컬 코드 테스트:** 14개 테스트는 GGUF 파서와 모의 서버/요청 구조를 확인했습니다.
2. **GitHub Actions 모델 다운로드:** E4B GGUF 공식 체크섬·구조 검증 성공 (#2, 2026-11-09).
3. **8GB 노트북 실행:** 실제 GPU 로드, TTFT, 토큰 생성 속도, VRAM peak, 일상 질문 응답 품질을 측정해야 합니다.
4. **Weight-Space Programming:** 결함 증거와 유효한 편집 방향을 입증한 이후에만 별도로 시도합니다.

가중치를 수정하지 않고 검색·샘플링·실행 설정을 개선한 것은 **모델 자체의 능력 강화가 아닙니다.**
