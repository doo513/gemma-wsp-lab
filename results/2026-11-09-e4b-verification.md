# Gemma 4 E4B GGUF — 실측 다운로드·파일 무결성 결과

검증일: **2026-11-09** (UTC), GitHub Actions Ubuntu runner

- 작업: [doo513/gemma-wsp-lab Actions #2](https://github.com/doo513/gemma-wsp-lab/actions/runs/42550669941)
- 결과: **success**, 다운로드·SHA-256 대조·GGUF 헤더/텐서 디렉터리 검사 통과
- 공식 출처: `google/gemma-4-E4B-it-qat-q4_0-gguf`
- 리비전: `4b4a2c1d584be7264f87aac328a1bc739ce81b6c`
- 파일: `gemma-4-E4B_q4_0-it.gguf`
- 실제 받은 바이트: **5,154,941,280**
- SHA-256: `676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee`
- 공개된 공식 SHA-256과 일치: **true**
- GGUF 버전: **3**
- `general.architecture`: **`gemma4`** (`clip` 프로젝터가 아님)
- 텐서: **666개**
- 수행한 소스코드 단위/모의 HTTP 테스트: **14개 통과**
- 검증 결과 artifact: `gemma-e4b-inspection` (1일 보관, 본체 제외)

## 경계

이 검증은 **GitHub-hosted CPU 실행기에서 공식 GGUF 본체를 실제 다운로드하고**
파일 무결성·구조를 검사한 결과입니다. 실행기는 임시라 모델 파일은 보존되지 않습니다.

아직 측정하지 않은 것:

- Gemma 4 E4B의 **실제 응답 생성 및 내용 품질**
- 사용자 노트북 **8GB VRAM GPU** 적재, 오프로딩 유무, 첫 응답 시간, 생성 tok/s
- 가중치 개입(WSP) 후 품질 개선, 부작용, 재현성

따라서 이 결과만으로 '프론티어급 속도/품질' 또는 'WSP 강화 성공'을 주장할 수 없습니다.
