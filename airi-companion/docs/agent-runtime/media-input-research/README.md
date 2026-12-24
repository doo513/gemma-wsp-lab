# AIRI 0.5.0 · 브라우저 영상 입력 적용 및 검증

2026-12-24 · Companion Bridge 0.3.0 · 적용 전 AIRI 0.4.2와 Bridge 0.2.1 작업 트리 · 직전 커밋 `52a8cc1` 이후의 미커밋 작업 포함

**실제로 확인한 이점은 일반 웹 영상 연결, 시점이 바뀐 과거 응답의 폐기, 압축된 이미지의 전송량 감소다.** 브라우저에 따라 처리 시간은 비슷하거나 더 길었다. 모델의 이해도와 장시간 안정성은 이번 측정 범위 밖이다.

## 1. 조사 가설을 코드로 옮긴 범위

| 조사 결정 | 기존 병목 또는 제한 | 이번 반영과 근거 |
|---|---|---|
| D-01, D-02 | 확장 팝업과 선택기가 유튜브 전용이고 일반 URL에서 앱과 확장이 서로 다른 식별자를 만들었다. | [선택한 탭에 주입](../../../extension/background.js)하고 [표준 플레이어](../../../extension/media-source.js)와 자막 트랙을 찾는다. 일반 영상은 임시 ID를 공통으로 쓰고 앱에 원본 주소나 URL 쿼리를 보내지 않는다. E4 |
| D-03 | 다른 출처의 영상은 요소를 찾아도 픽셀 읽기가 제한된다. | 출처 제한을 준수한다. 사용자가 따로 허용한 비보호 영상의 탭 영역 캡처만 별도 경로로 두었다. 영상 요소가 없는 Canvas 앱은 자동 관찰하지 않는다. E4로 확인한 것은 직접 접근 차단까지다. |
| D-04 | 타이머를 사용해 현재 플레이어 위치와 실제 표시 프레임이 다를 수 있었다. | [공통 프레임 모듈](../../../extension/frame-provider.js)에서 표시 콜백과 VideoFrame을 사용한다. 캡처 대상의 디코딩 결과를 브라우저 안에서 재사용한다. 축소와 JPEG 인코딩에는 Canvas를 쓴다. E4·E5 |
| D-05 | 미리 버퍼링된 일반 영상을 가져올 수 있다고 가정하기 어렵다. | 미래 픽셀 선행 분석은 보류했다. 현재 재생 시각보다 뒤의 자막을 관찰 모델에 넣지 않는다. [MSE의 SourceBuffer](https://www.w3.org/TR/media-source-2/#sourcebuffer)에서 기존 압축 데이터를 읽는 표준 경로에 의존하지 않는다. E1 |
| D-06~08 | 수신 속도와 관찰 완료 속도가 다르고 연결 교체 시 회차가 끊겼다. | [콘텐츠 스크립트](../../../extension/content.js)에서 라이브만 초당 최대 한 장을 시도한다. 정지·광고·미세 변화·인코딩 중의 중복 작업을 줄인다. 같은 공유와 영상의 짧은 단절은 최대 20초 동안 재결합한다. E4 및 상태 전이 시험 |
| D-09 | 기존 JPEG Base64 문자열을 앱이 다시 디코딩했다. | 확장 메시지의 바이너리 지원을 실행 중 검사한다. [오프스크린 문서](../../../extension/offscreen.js)와 [Rust 수신부](../../../src-tauri/src/ws_ingest/wire.rs)가 협상하면 바이트로 보내고 미지원 조합에서는 JSON 경로를 유지한다. E4·E5 |
| D-10 | 자막·챕터가 없으면 관찰자가 이미지가 필요하다고 판정해도 요청이 거절됐다. | [관찰자](../../../src-tauri/src/agent/observer.rs)가 현재 영상 정보로 시각적 대상 확인을 제안할 수 있다. 특정 표현으로 호출을 강제하지 않는다. 이번 시험에서 이미지 요청은 테스트 코드가 발행했다. 자율성의 실효성은 미측정이다. |

[이전 진단](../2026-12-24-optimization/README.md)의 라이브 18분 32초에서 관찰 처리 중앙값은 4.289초였다. 입력 개선 자체가 초 단위의 추론 비용을 없애지는 않는다. [관찰 실행](../../../web/companion-session.mjs)은 최신 화면과 바뀐 자막을 선택한다. 프레임마다 모델을 호출하지 않는다. 일반 영상의 무요청 구간에는 변화량 검사용 이미지도 만들지 않는다.

## 2. 표준 API 비교 실측

E4는 접근 가능성을 확인한 실행, E5는 반복 정량 측정이다. E6 장기 시험에는 해당하지 않는다. Windows 11, Ryzen 7 8845HS, Radeon 내장 그래픽과 RTX 4060 Laptop GPU가 있는 PC에서 실행했다. 헤드리스 프로세스별 실제 디코더와 GPU 선택은 측정하지 않았다.

- 외부 영상이나 로그인 없이 FFmpeg로 만든 무음 1280×720, AVC Baseline 30fps 동영상을 로컬에서 재생했다. 측정 파일 하나마다 세 번씩 예열한 뒤 두 방식의 순서를 교차했다. 압축 시간을 분리하기 위해 서로 다른 표시 구간에서 실행했다. 두 번째 실행은 브라우저 순서도 뒤집었다.
- 브라우저당 두 경로 × 45회 × 두 번, 총 540개 처리 표본이다. 양쪽 모두 긴 변 1024px, JPEG 품질 0.78과 비동기 인코딩을 사용했다. 아래 Canvas는 같은 인코더로 맞춘 비교군이다. 구버전 전체 앱과의 속도 비교는 아니다.
- `VideoFrame` 열은 객체 생성, 그리기, 인코딩, JPEG 버퍼 생성까지다. 각 값은 1회차 / 2회차 중앙값이며 단위는 ms다. 원시 픽셀 복사는 별도로 측정했다.

| 브라우저 | VideoFrame 경로 | Canvas에 영상 직접 그리기 | 원시 픽셀 복사 | 같은 JPEG의 메시지 크기 감소 |
|---|---:|---:|---:|---:|
| Chrome 159.0.8154.113 | 6.6 / 5.4 | 7.2 / 6.0 | 2.5 / 2.7 | 24.87% / 24.87% |
| Edge 159.0.4402.78 | 6.0 / 6.7 | 6.2 / 6.3 | 2.7 / 3.0 | 24.87% / 24.87% |
| Playwright Firefox 151.0 | 10.0 / 10.0 | 8.0 / 7.0 | 5.0 / 5.0 | 24.88% / 24.88% |

Chrome의 VideoFrame 경로 p95는 17.0 / 19.4ms로 비교군 14.5 / 15.3ms보다 높았다. Edge에서도 순위가 바뀐다. 짧은 시험 결과로 모든 브라우저에서 VideoFrame을 강제할 근거는 없다.

**시각 차이** · Firefox의 VideoFrame 원시 타임스탬프는 이번 직접 경로 90개에서 모두 0이었다. 표시 시각은 계속 진행됐다. Chrome과 Edge에서는 두 시각 차이의 중앙값과 p95가 0ms였다. 따라서 [표시 콜백의 mediaTime](https://developer.mozilla.org/en-US/docs/Web/API/HTMLVideoElement/requestVideoFrameCallback)을 우선하고 정지 화면과 콜백을 받을 수 없는 경우에는 플레이어 시각을 쓴다. 적용 후 270개 직접 경로 표본에서 선택한 시각과 콜백 값이 일치했다. 이는 시각 선택 검증이며 실제 이미지 내용의 정밀 동기화 오차는 별도 검증이 필요하다.

**전송 비용** · Chrome 1회차 중앙값 기준 JPEG 메시지는 38,432바이트에서 28,875바이트로 줄었다. 같은 JPEG와 동일한 메타데이터를 JSON과 바이너리로 각각 포장한 값이다. WebSocket 프레이밍, OS 및 모델 내부 비용은 제외했다. 원시 픽셀은 NV12 약 138만 바이트, BGRA 약 369만 바이트였다. 해상도도 다른 만큼 원시 픽셀 대비 압축 비율로 해석하지 않는다. 모델과 미리보기가 요구하는 데이터 URL 변환은 앱에 남아 있다.

[프레임별 CSV](evidence/frames.csv) · [1회차 집계](evidence/run-1.json) · [2회차 집계](evidence/run-2.json)

## 3. 실제 확장과 앱 수신부 연결

[격리 실행용 브라우저 코드](../../../scripts/media-input/bridge.py)와 [Rust 통합 시험](../../../src-tauri/src/ws_ingest/browser_test.rs)에서 Chrome for Testing 151.0.7922.34의 임시 프로필을 사용했다. 시험용 확장 사본의 호스트 권한을 로컬 페이지로 한정하고 접속 포트만 임시 포트로 바꿨다. 확장 메시지, 오프스크린 문서, 인증, WebSocket 수신, 프레임 저장은 실제 구현이다. 기존 사용자 프로필·토큰·시청 기록은 사용하지 않았다.

1. 보이지 않는 미리보기와 재생 중인 본문 영상이 있는 일반 페이지에서 표준 자막이 들어왔다. 2초간 이미지가 도착하지 않는 것을 확인하고 Rust에서 한 장을 요청했다. 수신부가 해당 요청의 바이너리 JPEG 한 장을 반환했다.
2. 같은 플레이어를 로컬에서 생성한 실시간 MediaStream으로 전환했다. 영상 ID가 바뀌고 자동 판정이 라이브로 전환됐다. 추가 요청 없이 2장을 확인한 시점에 종료했다.
3. 두 번의 성공한 실행에서 일반 영상의 요청 프레임은 획득 시작부터 앱 수신까지 46 / 48ms, 마지막 라이브 표본은 8 / 9ms였다. 표본 수가 적고 영상 해상도와 구성도 다르다. 모델 추론, Tauri UI, 브라우저 확장 권한 부여 과정, 실제 유튜브 방송까지 포함한 시험은 아니다.
4. 최초 시험은 시험 코드가 숨은 첫 요소를 바꾸는 바람에 시간 초과됐다. 실제 재생 중인 본문 요소를 전환하도록 수정했다. 별도 단위 시험으로 무요청·중복·탐색 이전 응답 거부 및 같은 회차의 단절 복구를 확인했다.

[첫 성공 실행](evidence/extension.txt) · [최종 실행](evidence/extension-final.txt)

## 4. 채택 범위와 남은 검증

| 검증 항목 | Chrome | Edge | Firefox |
|---|---|---|---|
| MP4, MSE, 정지 화면의 VideoFrame 접근 | 성공 | 성공 | 성공 |
| 별도 출처의 CORS 미승인 영상 | SecurityError | SecurityError | SecurityError |
| captureStream과 TrackProcessor로 한 프레임 | 성공 | 성공 | 해당 Window API 미노출 |
| MV3 확장 → Rust | Chrome for Testing에서 성공 | 미시험 | 확장 패키지 미지원 |

- H-01·02·06은 접근 가능한 표준 영상에서 부분 확인했다. 표준 API만으로 모든 페이지의 플레이어를 찾거나 보호된 픽셀을 읽을 수 있다고 가정하지 않는다. [WebCodecs의 출처 제한](https://www.w3.org/TR/webcodecs/#videoframe-interface)을 따른다.
- H-03·08에서 프레임 생성 비용과 JPEG 전송량을 분리했다. [Chrome 148부터 선택 가능한 구조화 복제](https://developer.chrome.com/blog/structured-clone-messaging)는 실제 지원을 탐지한 경우에만 사용한다. 데이터 복사가 전혀 없다는 뜻은 아니다.
- H-04의 웹 API와 브라우저별 확장 권한은 별도다. [탭 캡처](https://developer.chrome.com/docs/extensions/reference/api/tabCapture)는 사용자 동작이 필요하다. 타 출처 iframe 내부, 보호 영상, 영상 태그가 없는 Canvas 전용 앱은 지원 대상으로 표시하지 않는다. 일반 사이트 광고 식별과 실시간 방송 판정에는 오차가 남는다. 자동 판정이 모호하면 일반 영상 정책을 적용하고 사용자가 모드를 고를 수 있다.
- H-05의 원본 접근, 별도 재생기, 미래 버퍼 분석은 보류했다. 헤더·네트워크 응답을 수집하거나 영상 재생 위치를 강제로 움직이지 않는다.
- H-07은 실제 방송과 일반 강의의 장기 시험이 필요하다. 관찰 모델이 화면을 요청한 횟수·요청이 유효한 시점에 도착한 비율·요청 전후의 답변 정확도·질문 시점의 화면 나이를 함께 봐야 한다. [분석기](../../../scripts/analyze-watch-study.py)에 모델 요청 직전 프레임 나이, 바이너리 수신 수, 이미지 메시지 바이트, 자막·채팅·ASR 변화량을 추가했다. 전체 영상의 RTF와 실제 CPU·GPU 부담 변화, ASR 품질은 아직 판단할 수 없다.

## 5. 재현

[설치 및 연결](../../../extension/README.md) · [브라우저 비교 스크립트](../../../scripts/media-input/probe.py) · [실측 루프](../../../scripts/media-input/probe.js)

Windows 프로젝트의 `airi-companion`에서 실행한다. Python Playwright 1.61.0, FFmpeg, 브라우저 실행 파일과 기존 Windows 빌드 환경을 사용했다. Chrome for Testing 위치가 자동으로 발견되지 않으면 `AIRI_TEST_CHROMIUM`에 해당 실행 파일 경로를 지정한다. 각 API 시험에서는 임시 파일과 프로필만 사용한다.

```powershell
python scripts/media-input/probe.py --samples 45 --out src-tauri/target/media-run1
python scripts/media-input/probe.py --samples 45 --browsers firefox msedge chrome --out src-tauri/target/media-run2
python scripts/media-input/export.py src-tauri/target/media-summary src-tauri/target/media-run1 src-tauri/target/media-run2
pwsh -NoProfile -File scripts/build-windows.ps1 -BrowserProbe
pwsh -NoProfile -File scripts/build-windows.ps1 -TestOnly
node --test tests/*.test.mjs
cargo test --manifest-path crates/agent-runtime/Cargo.toml --locked --offline --all-targets
npm run build
```
