# AIRI 모듈별 검증 기록과 계측 계획

[모듈 설계로 돌아가기](companion-modules.ko.md) · [기준 코드 f077fe4](https://github.com/doo513/gemma-wsp-lab/tree/f077fe472e98d510599497db8957a8e2cee0d6b9/airi-companion)

## 1. 이번에 확인한 동작

웹 모듈의 실제 함수와 기존 테스트를 사용했다. 입력은 통제된 값이다. 브라우저·Gemma·GPU를 이용한 새 성능 측정이나 실제 영상의 누락률 판정은 수행하지 않았다.

| 확인 대상 | 입력과 결과 | 해석의 범위 |
|---|---|---|
| [일반 영상 장면 선택](../../web/companion-session.mjs#L310) | 같은 회차·세대·연결에서 1초 간격으로 ID 1·2·3을 넣었다. 수신은 모두 성공했고 다음 관찰 요청은 1·3, 남은 대기열은 비어 있었다. | 2번이 그 요청에서 빠졌다. 원본 이미지가 모든 저장소에서 사라졌다는 뜻은 아니다. |
| [숫자·시간 추출](../../web/companion-session.mjs#L58) | 재생 10분에 ‘00:30 화면은 어땠어?’, ‘최근 30초 동안 무슨 말 했어?’, ‘두 장면을 30초 안에 정리해 줘’에서 모두 `[30000]`이 나왔다. | 위치, 상대 기간, 답변 시간 제약이 같은 후보가 된다. 실제 모델이 어떤 도구를 고를지는 별도 문제다. |
| 같은 추출기의 구간 표기 | ‘5분부터 10분 사이에 발표한 수치는?’은 빈 배열, ‘05:00~10:00 사이에 발표한 수치는?’은 `[300000,600000]`이었다. | 빈 배열이면 모델이 범위를 직접 정할 여지가 있다. 구간 검색이 반드시 실패한다고 해석할 수 없다. |
| 기존 자동 테스트 | 아래 네 파일에서 21개 통과 | 현행 동작의 회귀 여부를 확인했다. 새 설계가 구현됐다는 검증은 아니다. |

### 재현 방법

`airi-companion`에서 실행한다. 아래 스크립트는 현재 웹 모듈만 불러오며 앱과 개인 기록에 연결하지 않는다.

```sh
node --test tests/evidence-boundaries.test.mjs tests/memory-runs.test.mjs tests/temporal-input.test.mjs tests/runtime-integration.test.mjs
```

아래 코드는 같은 디렉터리에서 Node의 모듈 입력 모드인 `node --input-type=module`에 표준 입력으로 전달한다.

```js
import { CompanionSession } from './web/companion-session.mjs'
const s = new CompanionSession()
const scope = {videoId:'a', shareId:'v', frameEpoch:1, connectionSeq:1, playbackGen:1}
s.syncMedia({...scope, adaptiveVod:true, positionMs:0, isLive:false, playbackStatus:'playing'}, 1000)
const accepted = [1,2,3].map(i => s.ingestScene({
  ...scope, frameId:i, capturedAt:1000+i*1000, mediaPosMs:i*1000
}, 1000+i*1000))
const sample = s.takeObservation(4150)
console.log(accepted, sample?.scope.sceneIds, s.scenes.map(f=>f.frameId))
const chat = new CompanionSession()
chat.syncMedia({...scope, positionMs:600000, playbackStatus:'playing'}, 1)
for (const q of ['00:30 화면은 어땠어?', '최근 30초 동안 무슨 말 했어?',
  '두 장면을 30초 안에 정리해 줘', '5분부터 10분 사이에 발표한 수치는?',
  '05:00~10:00 사이에 발표한 수치는?']) {
  console.log(q, chat.prepareRuntimeTurn(q).scope.timeRefs)
}
```

## 2. 코드에서 확인한 경계

아래 내용은 실행 경로를 읽어 확인했다. 실제 발생 빈도와 사용자에게 미친 영향은 별도 계측 대상이다.

| 경계 | 근거와 확인할 동작 |
|---|---|
| 대기와 원본 | [웹의 대기열](../../web/companion-session.mjs#L337)은 8초가 지난 후보를 지우고 [Rust의 선택](../../src-tauri/src/visual_sensing.rs#L1252)은 14초 신선도와 최대 2장 조건을 적용한다. [최근 승인 목록](../../src-tauri/src/ws_ingest.rs#L1248)은 8개다. 대기열 하나만 늘렸을 때 원본 접근이 계속 가능한지 확인해야 한다. |
| 사건 저장 | [관찰자](../../src-tauri/src/agent/observer.rs#L294)는 요약 220자, 변경 최대 3개를 취하고 한 대표 시각에 한 관찰을 남긴다. [실행 코어의 반영](../../src-tauri/src/agent/observer.rs#L317)이 DB 반영보다 앞서며 [저장 실패](../../src-tauri/src/memory_store.rs#L675) 시 RAM 전용 상태로 바뀔 수 있다. |
| 늦게 도착한 사건 | [현재 상태 갱신](../../src-tauri/src/memory_store.rs#L610)에서 더 작은 재생 위치를 되감기로 해석한다. 같은 세대의 늦은 결과와 다른 세대로 이동한 후 도착한 결과를 분리해 시험한다. |
| 질문 시각 | [단일 숫자에서 범위 계산](../../src-tauri/src/companion.rs#L56)과 [조회 인자 적용 순서](../../src-tauri/src/agent/grounding.rs#L111)를 보면 30초가 절대 시각으로 들어오면 해당 경로에서 27.000~33.999초가 `last_seconds`보다 우선한다. |
| 검색 | [일반 검색](../../src-tauri/src/memory_store/archive.rs#L157)과 [사건 탐색](../../src-tauri/src/memory_store/archive.rs#L278)의 범위·검색어 동시 처리에 차이가 있다. [승인 메모 검색](../../src-tauri/src/journal.rs#L85)은 일치 개수로 정렬하되 일치하지 않는 최근 메모도 포함할 수 있다. |
| 응대 | [영상 전용 분기](../../src-tauri/src/agent/dialogue.rs#L241)는 일반 문맥 조립 앞에 있다. [계획](../../src-tauri/src/agent/grounding.rs#L345)은 최근 메시지 최대 3개를 각 140자까지 사용한다. [결과 확인](../../src-tauri/src/agent/grounding.rs#L251)은 참조 존재와 사용 도구 이름을 확인한다. 같은 도구로 서로 다른 두 시점을 조회했을 때 답이 두 시점을 모두 다뤘는지는 따로 확인해야 한다. |

## 3. 향후 계측은 제품 실행과 독립적으로 구성한다

관찰 대기·재시도·원본 만료·저장 여부는 계측을 꺼도 제품이 알아야 한다. 계측기는 상태 전환에서 발행된 ID·시각·결과 사유를 읽기만 한다. 계측 기록의 누락은 별도 오류로 집계한다. 관찰 상태를 바꾸거나 모델에게 질문하는 동작은 계측기에 넣지 않는다.

- **질문을 주입하는 시험 도구**는 명시적으로 시작한 평가에서만 동작한다. 현재 [시청 시험](../../web/watch-study.mjs)에서 질문 일정과 기록을 분리할 때 이 원칙을 적용한다.
- **품질 판정**에는 모델 입력과 독립적으로 정리한 시각별 정답 표본을 쓴다. 프레임 수 차이로 사건 누락을 판정하지 않는다. 같은 사건이 여러 프레임에 남거나 한 프레임이 여러 사건의 근거가 될 수 있다.
- **성능 계측**은 동일 자료에 묶음 크기와 동시 작업 조건을 바꿔 비교한다. 실제 라이브의 서로 다른 경기 결과는 환경 참고값으로 표시한다. 원본 영상·개인 대화·비밀 값은 기본 성능 로그에서 제외한다.

| 분리할 질문 | 확인할 자료와 판정 기준 |
|---|---|
| 받은 장면이 판독됐는가 | 동일한 입력 ID로 수신·대기·실제 모델 전달·저장·대체·만료·거절을 추적한다. 재시도는 별도 시도 ID로 기록한다. 끝나지 않은 건은 미결로 표시한다. |
| 사건을 놓친 지점은 어디인가 | 독립 표본별로 원본 확보, 선별, 전달, 판독, 저장, 검색, 최종 인용 중 처음 확인된 실패를 기록한다. 증거가 부족하면 미상이다. 화면·발화·두 출처 결합을 분리한다. |
| 기억과 조회가 맞는가 | 같은 시각의 다른 회차, 되감기, 늦은 정정, 검색어와 시간 결합, 만료된 이미지, 서로 다른 언어와 표현, 질문 뒤 들어온 자료를 검증한다. |
| 도구가 답에 기여했는가 | 조회 필요·불필요·금지 문항을 나눈다. 선택, 실행, 관련 자료 반환, 주장별 근거 일치, 미확인 표시를 판정한다. |
| 부하가 쌓이는가 | 동일 클립의 1·2·4장 처리, 관찰 단독과 응대 동시, 폭증 이후 회복을 비교한다. 큐 대기, 완료 시 자료 나이, 첫 표시·최종 응답 지연, 입력·출력·이미지 토큰, GPU 메모리를 따로 본다. |
| 선제 발화가 도움이 됐는가 | 새 사건, 이미 말한 사건, 입력 중인 사용자, 늦게 도착한 후보를 구분한다. 적절한 침묵과 놓친 알림을 따로 채점한다. |

기존 비교 자료는 [0.6.0 실제 시청](2026-12-24-real-watch/README.md)과 [0.7.0 평가 계획](2026-12-24-evidence/protocol.md)으로 구분한다. 이 문서에는 0.7.0의 새로운 실시간 시청 수치가 없다.
