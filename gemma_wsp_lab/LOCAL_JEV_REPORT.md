# 로컬 Jev형 판단 모델: 설치 및 실측 결과

검증일: 2026-11-09 (KST). 이 문서는 **실제 TypeSafe Jev 모델**의 로컬 실행이 아니라 별도 공개 프로젝트 `feder-cr/jev`의 `jevos-v5`를 테스트한 기록이다. 공식 Jev는 가중치가 공개되지 않았으며, 자유 형식 대화형 모델이 아니라 타입이 정해진 결정을 출력한다.

## 모델 및 용도

- 제작자 저장소: https://github.com/feder-cr/jev (MIT)
- 모델 카드: https://huggingface.co/feder-cr/jev (확인 시 HF는 `jevos-v4` 파일)
- 실제 사용 버전: https://github.com/feder-cr/jev/releases/tag/jevos-v5 (더 최신 GitHub 릴리스)
- CPU 전용 OpenVINO INT8 `jevos-v5` 모델. 실행 플랫폼: x86-64 Linux/Windows 및 별도 macOS 배포본.
- API: `POST /v1/systemone`, 응답: `noul` (예/아니요 확률), `choice` (선택지), `score` (등급).
- 용도: 문서/문의 분류, 간단한 후보 선택, 작업 라우팅. **채팅 생성, 자유로운 수학 풀이 및 깊은 추론의 대체재가 아님.**
- 공개 모델 설명에 따르면 영어 중심이며 수치 계산에도 한계가 있다. 한국어·확률 보정·업무별 정확도는 별도로 측정해야 한다.

## 다운로드 및 무결성

원격 릴리스에서 다운로드해 전체 SHA-256을 대조했다.

| 파일 | 크기 | SHA-256 | 대조 |
| --- | ---: | --- | --- |
| `jev-linux-x64.tar.gz` | 27,185,191 bytes | `1ce77566405514ed2f20d64f8222cf9eba9b714d332f05f6296e0cad84dd7b04` | 일치 |
| `jevos-v5-openvino-int8.zip` | 629,772,951 bytes | `0a1159c31b9c2abc484af9c866cdcfe5279fdf592b368636625c5a795f970acc` | 일치 |
| Windows용 `jev-windows-x64.zip` | 19,864,863 bytes (미설치) | `6bbe5344aeb3beabf7b3fb50a459f6ba848e852d5ea192d945b97eed7db7f9eb` | 다운로드 후 해시 및 압축 내부 `jev/jev.exe` 구조 확인; Windows 실행 미검증 |

실제 Linux 설치 위치는 작업 환경의 `jev-local/runtime/jev/`. 모델 폴더의 압축 해제 크기는 약 699 MB, 서버 실행 파일과 OpenVINO 의존성도 추가된다. 사용자 Windows PC에 설치된 것은 아니다.

## 실제 서버 및 판단 검사

서버 기동: `./jev serve --host 127.0.0.1 --port 18017 --threads 2`

- `GET /health`: `ready`, `jevos-v5`, OpenVINO CPU 2026.4.0, 양자화 모델 파일 SHA 반환.
- 네이티브 서버 메모리 RSS: **1,127,724 KiB** (약 1.08 GiB); 2 CPU threads.
- API 판단 실험: 영어 4/4, 한국어 2/2 예상 결과와 일치. 각 사례 4회 반복 응답이 동일했다.
- 영어 예/아니요 3건의 중앙값 응답시간: **86.889, 95.925, 102.392 ms**. 영어 3지선다 사례 **258.849 ms**.
- 한국어 예/아니요 2건의 중앙값 응답시간: **83.026, 101.871 ms**.
- 시험 데이터는 간단한 자체 작성 6건이므로 정확도/보정/일반화에 대한 통계적 근거가 없다. 실측 속도는 사용자 노트북에서 달라질 수 있다.

예시 응답: 영어 중복 결제 문장에 대해 예/아니요 확률 `0.82123677`; 영어 배송 문의의 3지선다에서 `shipping` 확률 `0.99603438`; 한국어 중복 청구 문장에 대해 예/아니요 확률 `0.94534336`. 이 값은 **해당 입력에서의 모델 출력**이지 독립 검증된 신뢰도 보장이 아니다.

재현 코드: [`local_jev_benchmark.py`](local_jev_benchmark.py), 기록: [`local_jev_smoke.json`](local_jev_smoke.json).

```bash
python local_jev_benchmark.py \
  --install-dir ../jev-local/runtime/jev \
  --threads 2 \
  --out local_jev_smoke_retest.json
```

## 사용자 Windows 16GB RAM PC에 적용

현재 추정 메모리 1.08 GiB라 RAM 16GB에서는 Gemma 4 E4B보다 부담이 작다. **NPU 가속을 사용한 검사는 아니다**. 먼저 CPU로 구동하고, 네트워크는 로컬 `127.0.0.1`에만 묶는 구성을 권장한다.

공식 릴리스의 두 파일을 내려받는다.

1. https://github.com/feder-cr/jev/releases/download/jevos-v5/jev-windows-x64.zip
2. https://github.com/feder-cr/jev/releases/download/jevos-v5/jevos-v5-openvino-int8.zip

PowerShell에서 `Get-FileHash` 결과를 위 릴리스의 SHA-256과 대조한 뒤, Windows ZIP의 `jev/` 폴더에 모델 ZIP의 `model/` 폴더를 넣는다. [`install_local_jev_windows.ps1`](install_local_jev_windows.ps1)은 이 다운로드·해시 검사·압축 해제를 자동화하고 기존 설치 디렉터리가 있으면 덮어쓰지 않는다.

```powershell
cd path\to\jev
.\jev.exe serve --host 127.0.0.1 --port 8017 --threads 4
```

다른 PowerShell 창에서 다음 요청으로 확인한다.

```powershell
$payload = @{model='jev-latest'; state='I was charged twice for one order.'; questions=@{billing=@{type='noul'; instructions='Is this a billing issue?'}}} | ConvertTo-Json -Depth 8
Invoke-RestMethod -Uri 'http://127.0.0.1:8017/v1/systemone' -Method Post -ContentType 'application/json' -Body $payload
```

위 Windows 경로는 배포자 문서의 절차를 정리한 것으로 **이 Linux 작업 세션에서 Windows 직접 실행을 검증하지는 않았다**.

## 결론

사용자 목적 중 **빠른 로컬 분류/선택/에이전트 라우팅** 용도로는 시험할 가치가 있다. 그러나 채팅, 심층 추론, 수학/프로그래밍 자체를 개선하는 모델은 아니므로 기존 Gemma를 전면 대체하는 용도로 추천하지 않는다. 한국어 업무 데이터 30~100건으로 정확도와 임계값을 따로 보정한 뒤 자동화 경로에 붙이는 것이 적절하다.
