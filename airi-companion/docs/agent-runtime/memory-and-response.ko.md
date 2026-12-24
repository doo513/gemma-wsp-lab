# AIRI의 기억, 도구 선택과 선제 발화 설계

2026년 12월 23일 · AIRI 0.2.1 [fb2bca6](https://github.com/doo513/gemma-wsp-lab/tree/fb2bca6c1399f0a02b7c7eaa9d0a60bd7c79520f/airi-companion) 기준 · 설계 검토용

**세션은 지금 함께 하는 일을 정하고, 장기 기억은 다음에도 유지할 정보를 정하며, 대화 기록은 누가 무슨 말을 했는지 보존한다.** 방송에서 한 말은 시청 회차의 증거다. AIRI가 그 말을 어떻게 설명했는지는 대화 기록이다. 한쪽이 틀려도 다른 쪽의 원본은 남아야 한다.

## 1. 실측에서 드러난 문제

[실사용 중간 평가](2026-12-23-interim/README.md) · [질문 및 평가 방법](watch-protocol.ko.md) · [슬롯 비교](../v3/validation.ko.md)

- 실제 Chrome 확장으로 라이브 31분 1초, 일반 영상 16분 32초를 평가했다. 관찰 완료와 DB 대조는 각각 268/268, 193/193이었다. 자동 질문 10회 중 완전 충족은 1회였고 기억 조회를 요구한 4회 중 실행이 확인된 건은 0회였다. 이 중 1회는 응답 실패다. 일반 영상 30분 결과나 모든 미완료 처리까지 포함한 수치는 아니다.
- 라이브는 플레이어 음소거 중 발화 0줄, 해제 후 17:18에 8줄을 확인했다. 입력이 없던 구간, 원문은 있었으나 요약에서 빠진 구간, 조회했으나 다른 문장을 선택한 경우는 각각 다른 실패다. 화면에 표시되는 ASR 요청 상태만으로 전사 성공을 판정할 수 없다.
- 질문에서 지정한 17:03~17:15는 관찰 경과 1,023~1,035초다. 모델은 615초의 이미지 한 장을 받았다. 후속 전사 검색에는 관련 문장과 관계없는 문장이 함께 있었고 시각이 없었다. 일반 영상의 수강생 비율은 검색어를 빼고 545~565초를 지정하자 2/3을 찾았다. 검색 조건이 여러 개 바뀌어 특정 키워드 하나를 실패 원인으로 확정할 수 없다.
- 일반 영상은 193회 동안 자동 화면 제안·요청·반환이 모두 0이었다. 이 표본에서는 불필요한 상시 전송이 없었다. 화면이 반드시 필요한 정답 세트가 없어서 요청 재현율은 아직 계산할 수 없다.

### 다시 읽어 본 저장 기록

이전 결과를 바탕으로 원본 SQLite를 읽기 전용으로 다시 조회했다. 이번 라이브의 첫 유효 신호를 회차 경계로 삼고, 동일한 `sessionId`와 `appOrUrl`의 완료된 관찰을 전후로 분리했다.

| 범위 | 종전 회차 | 이번 회차 | 개선안의 기본 검색 후보 |
|---|---:|---:|---:|
| 라이브 첫 60초, 0 이상 60초 미만 | 256 | 10 | 이번 10건 |
| 그중 5초 이상 8초 미만 | 38 | 1 | 이번 1건 |
| CS50 545~565초 | 0 | 4 | 이번 4건 중 2건에 비율 존재 |

라이브 첫 60초의 구기록 256건도 모두 `playbackGen=1`이었다. 영상 ID, 복원된 세션 ID, 재생 세대만으로 분리할 수 없다. CS50은 이전 회차가 없는데도 첫 0.526초 관찰에 직전 파이썬 강의 제목이 들어갔다. 회차 경계와 새 영상의 메타데이터 확정이 둘 다 필요하다.

추가로 [기억 입력 구성](../../src-tauri/src/memory_store.rs#L821)의 사건 순번 표본 추출을 오프라인에서 재구성했다. 질문 완료 시각에서 첫 출력 지연을 뺀 값과 그 직전 완료 관찰의 위치를 근사 경계로 썼다. 12분 질문의 네 표본 중 세 개가 구기록이고 그중 6.582초 기록은 오답의 박수·시간 제한 안내와 일치했다. 31분의 네 표본 중 세 개도 구기록이고 13.017초 기록이 답변의 엉뚱한 조언과 일치했다. **당시 전송된 전체 프롬프트를 보존한 실험은 아니다.** 자동 선택 경로로 오염이 가능하다는 재구성이며 모델이 어느 문장을 직접 인용했는지는 단정하지 않는다.

## 2. 현재 채팅 모델이 실제로 받는 정보

| 경로 | 매번 조립되는 내용과 조건 | 영향 |
|---|---|---|
| [웹의 대화 준비](../../web/companion-session.mjs#L220) · [호출부](../../web/app.js#L1370) | 시청 중에는 해당 에피소드의 이력, 그 외에는 화면 대화의 일부에서 최근 **8개 메시지**를 각 450자까지 전달한다. 앞부분의 단독 assistant 메시지는 제거한다. | 화면에 남은 기록과 모델이 읽는 범위가 다르다. |
| [기본 지시](../../src-tauri/src/companion.rs#L9) · [채팅 조립](../../src-tauri/src/agent/dialogue.rs#L166) | 역할·말투·사용자 메모 최대 320자, 도구 사용 지시, 라이브 시계 설명, 이력, 자료 묶음, 수신 확인용 assistant 메시지, 이번 질문·선택 첨부 | 수신 확인용 문구도 모델에는 과거 발언처럼 보인다. |
| [현재 매체](../../web/companion-session.mjs#L171) | 제목·채널·시각·챕터와 최근 30초의 스크립트 및 자막·전사를 합쳐 최대 5개 문자열 | 시각·종류·원문 ID가 문장마다 붙지 않는다. 발화와 화면을 섞어 요약하면 나중에 분리하기 어렵다. |
| [활성 관찰](../../src-tauri/src/companion.rs#L140) · [세션 스냅샷](../../crates/agent-runtime/src/session.rs#L105) | 시작 관찰, 최신 3건, 미처리와 공백의 개수. 첫 관찰은 256건의 순환 보관 한도 밖에서도 고정한다. | 잘못된 첫 관찰이 계속 들어갈 수 있다. |
| [저장 기억](../../src-tauri/src/memory_store.rs#L821) | 상태 최대 8개, 작업 2개, 활성 문맥이 비었을 때만 최근 기록 최대 4개. 관찰 12건부터 사건 순번 0·¼·½·¾의 요약 4건을 추가한다. | 실제 시간 구간이나 질문 관련도로 고른 기록이 아니다. 작업 인자도 들어간다. |
| [전사 도구](../../src-tauri/src/agent/providers.rs#L76) · [원문 보관](../../src-tauri/src/app_audio.rs#L897) | 브라우저 전사는 메모리에서 최대 240줄. 검색은 문자열 중심이고 모델에 전달할 때 시각을 버리고 최대 8줄만 준다. | 시간 지정 발화 질문이 검색어 추측 문제로 바뀐다. |
| [채팅 파일](../../src-tauri/src/main.rs#L900) · [상태 저장](../../src-tauri/src/memory_store.rs#L554) | 화면 대화는 JSON 최근 80개. 관찰과 체크포인트는 SQLite. 검색은 메모리에 올린 사본을 사용한다. | 디스크에 남았다는 사실과 현재 모델이 접근할 수 있다는 사실이 다르다. |
| [도구 루프](../../crates/agent-runtime/src/lib.rs#L80) · [응대](../../src-tauri/src/agent/dialogue.rs#L204) | 역할별 도구, 호출 ID와 결과, 중복 검사, 4회 예산, 45초 한도가 있다. 첫 응답에 물음표나 미실행 함수명이 있을 때 제한적인 읽기 재검토를 한다. | 확신하는 오답, 성공했지만 엉뚱한 시각의 도구 결과를 충분히 검증하지 못한다. |

기존 로컬 지표에서 도구를 쓰지 않고 완료한 자동 질문 8개의 보고된 프롬프트 토큰은 1,286~2,224개였다. 현재 화면 도구를 쓴 라이브 23분 질문은 여러 추론을 합해 5,066개였다. 후자는 단일 입력 길이와 비교하지 않는다. 관찰 요청의 토큰 중앙값은 라이브 551개, 일반 영상 295개다. [라이브 관찰표](2026-12-23-interim/live-9EZUtxxfR1Y-observations.csv) · [일반 관찰표](2026-12-23-interim/vod-3LPJfIKxwWc-observations.csv)

## 3. 네 프로젝트의 판단과 실행 경계

| 대상 | 모델 판단 | 실행 계층 | 참고할 기억 구조 |
|---|---|---|---|
| Codex | [답변·호출·후속 추론](https://openai.com/index/unrolling-the-codex-agent-loop/) | [Thread·Turn·Item](https://openai.com/index/unlocking-the-codex-harness/) · [도구 노출](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/router.rs) · [실행 훅](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/registry.rs) | [사용·기여 분리, 백그라운드 정리](https://developers.openai.com/codex/memories/) |
| Google Antigravity, agy | [위임·역할별 문맥](https://antigravity.google/docs/sdk/subagents/) | [사전 결정·사후 검토·오류·종료 훅](https://antigravity.google/docs/sdk/lifecycle/) · [CLI 권한](https://antigravity.google/docs/permissions/?tab=cli) | [단계 이력·문맥 압축](https://antigravity.google/docs/sdk/sessions/) |
| Nous Hermes Agent | [도구 발견·명세 조회·호출](https://hermesagent.com/docs/user-guide/features/tool-search) | [등록](https://github.com/NousResearch/hermes-agent/blob/main/tools/registry.py) · [노출](https://github.com/NousResearch/hermes-agent/blob/main/tools/schemas.py) · [호출 처리](https://github.com/NousResearch/hermes-agent/blob/main/tools/calls.py) | [세션 시작 시 고정된 USER.md·MEMORY.md, 과거 세션 검색](https://hermesagent.com/docs/user-guide/features/memory) |
| Stanford OpenJarvis | [응답·함수 선택·결과 재판단](https://open-jarvis.github.io/OpenJarvis/user-guide/agents/) | [실행기·호출 예산·권한·예약](https://github.com/open-jarvis/OpenJarvis) | 사실 저장소 · 검색 문서 · 완료 이벤트 · 채널 세션 |

Antigravity는 공개 SDK 계약과 CLI 문서 범위다. Google 앱 내부의 비공개 구현을 추정하지 않았다. OpenJarvis는 동명의 프로젝트 중 Stanford의 `open-jarvis/OpenJarvis`를 기준으로 했다.

**기타 고려 키워드** · 권한 최소화 · 신뢰 출처 · 사용자 정정 · 삭제 전파 · 멱등성 · 취소 · 역압 · 캐시 적중 · 언어별 검색 · 시계 편차 · 선제 발화 피로도 · 관찰 공백 · 재현성

## 4. OpenJarvis에서 실제로 일어나는 일

소스 기준을 [6b53aac](https://github.com/open-jarvis/OpenJarvis/tree/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce)로 고정했다. 아래는 공개 소스 분석이며, 별도 실행한 두 부품 시험은 다음 절에 표시했다.

### 일반 응답과 기억

1. [CLI 채팅](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/cli/chat_cmd.py#L488-L564)은 대화 이력을 유지하고, 기억 주입이 켜져 있으면 이번 질문으로 자료를 검색한다. 에이전트를 쓰면 현재 질문과 앞선 이력을 구분해 넘기고 직접 추론 경로에서는 보강한 메시지 배열을 사용한다. [서버](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/server/routes.py#L159-L212)는 클라이언트가 자체 도구를 제공했는지, 스트리밍 여부, 서버 에이전트 가용성에 따라 경로를 나눈다.
2. [문맥 구성](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/tools/storage/context.py#L141-L222)은 저장 사실과 검색 문서를 구분한다. 신뢰 여부를 거르고 검색 점수와 토큰 상한을 적용한다. 둘 다 있으면 사실에 최대 절반을 먼저 배정하며 중요한 첫 검색 문서가 밀릴 경우 사실을 덜어낼 수도 있다. AIRI의 방송 자막은 시스템 지시로 올리지 않고 출처가 명시된 자료로 유지한다.
3. [완료 이벤트와 기억 서비스](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/memory/service.py#L101-L166)는 완료 대화를 비동기 작업으로 넘긴다. [추출과 저장](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/memory/service.py#L212-L247)에서 후보를 검토하고 [사실 저장소](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/memory/store.py#L129-L204)에 신뢰 상태를 붙인다. [채널 세션](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/server/session_store.py#L56-L141)은 별도다. AIRI도 사실 승격을 응답 대기 시간 밖에 두고, 영상 속 타인의 발언은 사용자 정보가 되지 않게 한다.

### 모델이 도구를 고르는 범위

- [SimpleAgent](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/simple.py)는 한 번 응답한다. [Python OrchestratorAgent](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/orchestrator.py#L415-L475)는 함수 명세를 제공하고 모델이 응답 또는 도구 호출을 택한다. 호출이 없으면 응답 완결성을 점검하고 끝낸다. 별도의 구조화 출력 방식도 있다.
- [복수 호출 경로](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/orchestrator.py#L495-L594)는 정책을 요청 순서대로 확인하고, 병렬 설정에서 승인된 호출을 병렬 실행한 뒤 원래 순서로 결과와 호출 ID를 대화에 넣는다. [실행기](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/tools/_stubs.py#L251-L446)가 인자 처리와 설정된 제한을 맡는다. [반복 제어](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/loop_guard.py#L15-L106)는 조건부다. 같은 호출을 막는 기능만으로 시간이나 의미가 맞는 결과인지 보장하지 못한다.
- [MonitorOperativeAgent](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/monitor_operative.py#L681-L747)는 이전 상태와 실행 이력을 다시 읽고 보존할 수 있다. 이 이름만으로 매번 실시간 영상의 발화 시점을 선택하는 모듈이라고 볼 근거는 없다.

### 선제 행동과 말을 시작하는 시점

| 기능 | 실행 시점 | 실제 결과 |
|---|---|---|
| [ProactiveAgent 설정](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/core/config.py#L1242-L1251) · [예약 등록](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/proactive_agent.py#L584-L676) | 기본 비활성, 등록 시 기본 표현식 `0 5 * * *`, 설정 기본 시간대 America/Los_Angeles, 이전 24시간 | 격리된 예약 작업. 같은 예약의 중복과 일시정지를 관리한다. 설치하면 자동으로 매일 말한다는 뜻은 아니다. |
| [능동 작업](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/proactive_agent.py#L390-L529) | 예약 또는 호출로 실행 시작 | 미처리 자료 수집 → 모델이 행동 후보·등급 제안 → 저장된 거절·허용 규칙 및 등급에 따라 대기·실행 → 설정한 채널로 알림. 자동 승인 규칙을 AIRI의 PC 변경에 그대로 적용하지 않는다. |
| [Morning Digest](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/agents/morning_digest.py#L189-L237) | 브리핑 작업 실행 시 | 요약을 음성으로 합성할 수 있다. 실시간 대화의 틈을 찾는 절차와 구별한다. |
| [CLI 음성 입력](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/cli/_voice_chat.py#L201-L254) · [무음 감지](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/speech/voice_io.py#L12-L82) | 사용자가 녹음을 시작한 후 기본적으로 발화 뒤 1.5초 무음 | 녹음 종료 판단이다. 이 시간을 영상 도중 말을 거는 기준으로 쓰지 않는다. |
| [웹 응답 자동 낭독](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/frontend/src/components/Chat/ChatArea.tsx#L32-L87) · [재생 제어](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/frontend/src/lib/tts.ts#L39-L153) | 현재 대화의 응답 스트림이 끝난 후, 음성 옵션·가용성·최신 메시지·중복 여부 재확인 | 한 번에 하나만 재생한다. 이전 합성을 취소하고 늦게 끝난 결과는 세대 번호로 무시한다. |

**결론** · 확인한 OpenJarvis 경로에서 자발적 업무 제안, 답변 낭독, 발화 종료 판정은 서로 분리돼 있다. 방송의 대사와 사용자의 주의를 계속 살피며 끼어들 타이밍을 고르는 기능은 확인되지 않았다. [워싱턴대의 별도 연구 Jarvis](https://jarvis.cs.washington.edu/)는 근거가 있고 아직 해결되지 않은 문제를 찾아 발언 기회를 기다린다. [논문 3.3.1절](https://homes.cs.washington.edu/~gshyam/Papers/Jarvis.pdf#page=7)은 참여자 무음과 소리 크기를 함께 확인하고 발언 재개 시 출력을 중단한다. 회의용 수치를 방송에 그대로 적용한다는 근거는 없다.

### 직접 재사용 검토

| 구성요소 | 확인한 상태 | AIRI에서의 선택 |
|---|---|---|
| [shouldAutoplayFinishedReply](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/frontend/src/lib/tts.ts#L40-L53) | 원본 순수 함수를 분리해 동일 대화 완료, 이전 스트림 없음, 대화 변경, 생성 중, 메시지 없음, 사용자 메시지, 중복, 새 답변 8개 조건을 Node에서 확인 | **직접 재사용 후보.** TypeScript 타입을 처리하고 conversation ID, message ID, 완료 상태를 연결한다. React·Zustand 전체를 넣을 필요가 없다. 선제 발화 승인에는 별도 규칙이 필요하다. |
| [Rust LoopGuard](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-agents/src/loop_guard.rs) | 원본 파일과 sha2 0.11로 분리 빌드. 기존 테스트 4개와 동작 확인 2개 통과. JSON 키 순서가 바뀌면 다른 호출로 봤고, 인자와 구간이 달라도 A-B-A-B 순서면 차단했다. | **수정 후 사용.** AIRI의 기존 구조화 인자 비교를 유지한다. 회차·시간 범위·증거 증가까지 포함하고 진전 없는 반복만 중지한다. 추가 시험 통과는 두 한계의 재현을 뜻한다. |
| [TypedRegistry](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-core/src/registry.rs) · [EventBus](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-core/src/events.rs#L132-L184) | Rust 모듈이 존재한다. 이벤트 구독자가 동기 실행되고 이력을 켜면 쌓인다. | **선택적 도입.** 기존 AIRI 등록부가 있어 우선 이벤트 규약만 맞춘다. 미디어 처리 경로에서 구독자가 추론을 기다리지 않게 한다. |
| [ApprovalStore](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/src/openjarvis/tools/approval_store.py#L145-L308) · [예약 중복 테스트](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/tests/agents/test_proactive_agent.py#L39-L96) | SQLite 대기·만료·기억된 결정, 중복 예약 제거와 일시정지 보존 사례 | **구조와 테스트 재사용.** 발화 후보와 변경 권한 승인을 분리한다. Python 실행기를 상주시킬 필요는 없다. |
| [Rust 세션](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-sessions/src/lib.rs#L203-L243) · [저장소](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-tools/src/storage/sqlite.rs#L61-L99) | 세션 압축은 오래된 메시지를 삭제하고 건수 표시로 대체한다. 검색은 FTS5를 지원한다. | **저장소 전체 이식 보류.** 발화 원문 보존이 필요하다. [상위 의존성](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/Cargo.toml) rusqlite 0.43과 [AIRI](../../src-tauri/Cargo.toml#L13) 0.32의 SQLite 링크 호환성도 선확인이 필요하다. |
| [Rust OrchestratorAgent](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-agents/src/orchestrator.rs#L52-L99) · [Rust ToolExecutor](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/rust/crates/openjarvis-tools/src/executor.rs#L51-L112) | 해당 Rust 에이전트 구현은 한 번 채팅 후 빈 도구 결과와 turns=1을 반환한다. 실행기는 동기 호출 후 경과 시간을 검사한다. | **대체하지 않는다.** Python의 반복 경로를 Rust 구현에도 있다고 가정하면 안 된다. 기존 AIRI의 비동기 취소와 호출 ID를 유지한다. |

분리 시험은 위 두 부품에 한정했다. OpenJarvis 전체 앱이나 AIRI 통합판의 성능 시험은 하지 않았다. 원본 프로젝트의 [Apache 2.0 라이선스](https://github.com/open-jarvis/OpenJarvis/blob/6b53aac159c1c9f011bec070a9d26fbb5bc7a9ce/LICENSE)를 확인했다. 실제 소스 도입 시 라이선스 사본, 해당 고지, 변경 표시와 의존성 조건을 함께 검토한다.

## 5. 제안하는 저장 형식과 읽기 정책

사용자에게는 세 가지 보기와 답변별 근거 보기를 제공한다. 물리적으로는 **한 SQLite 데이터베이스의 구분된 테이블과 별도 휘발성 버퍼**로 시작한다. 개인 프로필 경계를 분리하고 세션 식별자를 키에 포함한다. AI 요약을 원본 위에 덮어쓰지 않는다.

| 보기 | 저장할 데이터 | 매 턴 읽는 데이터 | 필요할 때만 읽는 데이터 |
|---|---|---|---|
| 세션 메모리 | 시청 회차, 원문 구간, 장면과 변화, 현재 사실, 추론 대기, 수신 공백, 미해결 질문 | 현재 회차·시계·입력 상태·활성 주제·관련 변화 소수 | 과거 전사 구간, 그때 상태, 인접 구간, 남아 있는 이미지 |
| 장기 메모리 | 사용자가 확정한 선호·정정, 합의한 프로젝트 결정, 사용자가 보존할 가치가 있다고 지정한 이전 회차 요약 | 세션 시작 시 읽은 작은 기본 선호와 적용 중인 정정 | 관련된 과거 결정·다른 시청 회차·근거 원문 링크 |
| 대화 기록 | 사용자 메시지, 실제 전달한 답변, 자발적 발언 여부, 정정 연결, 도구 실행 내역 | 현재 대화에서 해석에 필요한 최근 2~4쌍, 열린 질문 | 과거 답변 원문·재조회·도구 실행 경과·다른 대화 |

**매 턴 사용과 매 턴 디스크 조회는 다르다.** 안정된 역할 지시와 선호는 버전별로 캐시한다. 사용자가 변경하거나 삭제한 항목은 즉시 무효화한다. 진행 중인 관찰과 직전 대화는 메모리 사본에서 읽고 과거 원문은 시각 인덱스로 찾는다. 프로젝트의 영구 규칙과 실행 권한은 설정으로 관리하고 모델이 추출한 기억이 권한을 부여하지 못하게 한다.

### 저장 계약

| 테이블 | 핵심 필드 | 필수 동작 |
|---|---|---|
| `watch_runs` | `run_id, session_id, source_key, connection_id, clock_kind, opened_at, closed_at, status` | 동일 생방송 재연결도 기본은 새 회차다. 이전 회차를 이어 볼 때는 명시적으로 연결하고 시각을 합산하지 않는다. |
| `evidence` | `id, run_id, generation, seq, kind, start_ms, end_ms, player_ms, captured_at, received_at, text, language, confidence, expires_at, payload_json` | 발화·플랫폼 자막·OCR·화면·상태·공백을 분리한다. 시간·종류는 검색 가능한 열, 장치별 부가 정보만 JSON으로 둔다. |
| `observations`, `observation_evidence` | `id, run_id, generation, committed_seq, interpreted_at, summary, supersedes_id`와 원본 ID 연결 | 화면 설명과 발화 요지의 근거를 분리한다. 미해석 원문도 즉시 검색 가능해야 한다. |
| `state_changes` | `run_id, generation, key, value, valid_from_ms, valid_to_ms, evidence_id, status` | 713 → 730 → 748의 변화를 유지한다. 마지막 하나로 과거를 덮어쓰지 않는다. |
| `memories`, `memory_sources` | `owner_id, scope, key, value, status, version, valid_from, valid_to, evidence_id, turn_id` | 후보·승인·대체·삭제를 구분한다. 출처가 지워지면 파생 기억과 색인도 재검사한다. |
| `threads`, `turns`, `messages` | `thread_id, turn_id, role, origin, run_id, text, created_at, delivered_at, correction_of` | 대화와 시청 수명이 다르다. 자동 평가 질문, 자발적 발언, 사용자 발언을 구별한다. |
| `tool_calls`, `turn_evidence` | `turn_id, call_id, provider, scope, normalized_args, result_status, evidence_ids, elapsed_ms, reject_reason` | 자동으로 넣은 근거와 모델이 요청한 근거를 분리한다. 설명 문장을 실행 증명으로 세지 않는다. |

권장 인덱스는 `(run_id, generation, kind, start_ms)`, `(thread_id, created_at)`, `(owner_id, scope, key, status)`다. 중복 입력은 회차·입력원·원본 시퀀스로 판별한다. 반복해서 같은 말을 한 실제 발언은 보존한다. 시각은 정수 밀리초, 절대 시각은 UTC, 구간은 시작 포함·끝 제외로 통일한다. 전사 시각이 근삿값이면 오차 범위도 함께 반환한다.

- **원문 우선** · 전사 수신 즉시 기록 → 확정/수정 버전 연결 → 의미 요약을 별도 작성한다. 첫 단계에서 실패하면 공백을 남긴다. 자막과 ASR이 겹치면 출처를 유지하고 표시만 합친다.
- **휘발성 자료** · 라이브의 프레임은 용량 제한 버퍼를 유지한다. 일반 영상은 플랫폼 정보와 요청한 한 장만 쓴다. 원음은 기본 비저장으로 둔다. 다시 듣기는 사용자가 별도로 허용한 경우의 짧은 순환 버퍼에서만 제공한다. 만료되거나 처음부터 못 받은 구간은 재청취 불가로 표시한다.
- **보관 수명** · 세션 자료는 재시작 복구용으로 저장하되 기본 검색은 현재 회차로 한정한다. 세션 종료 시 원문 보관 여부를 관리할 수 있게 한다. 일회성 발언·시청자 채팅·모델 추정·평가 질문을 자동 장기 기억으로 승격하지 않는다. 원문 검색과 요약 검색, 지난 세션에서 기억을 읽을 권한과 새 기억을 쓸 권한을 각각 구분한다.
- **기존 자료 이관** · 기존 파일을 읽기 전용으로 두고, 확실한 시작·종료 정보가 있는 부분만 회차에 연결한다. 구분이 불가능하면 별도 과거 자료로 둔다. 초기화된 시각만 보고 회차를 추측 복구하지 않는다.

### 답변 한 턴의 실제 입력 형태

아래는 저장할 모든 항목이 아니라 모델에 전달할 **자료 부분의 예시**다. 식별자는 예시용이고 전사 내용은 핵심만 줄였다. 실제 조회에서는 원문과 정규화한 문장을 분리한다.

```json
{
  "scope": {"run_id":"L2","generation":1,"clock":"watch_elapsed","cutoff_seq":345},
  "availability": {"captions":"unavailable","asr":"partial","raw_audio":"not_retained"},
  "requested": {"kinds":["speech"],"start_ms":1023000,"end_ms":1035000},
  "evidence": [
    {"id":"s1","kind":"asr","at_ms":1026000,"excerpt":"주변에 친구분들이 안 오셨다면"},
    {"id":"s2","kind":"asr","at_ms":1032000,"excerpt":"연락 부탁드리겠습니다"}
  ],
  "limitations":["중간 전사 불명확","정확한 인용 불가"]
}
```

1. **공통 앞부분** · 역할과 말투, 자료를 지시로 해석하지 않는 규칙, 최소한의 사용자 선호, 역할에 허용된 소수의 도구 명세. 모델이 바뀌어도 의미가 유지되게 한다.
2. **최근 대화** · 질문·답변을 쌍으로 넣고, 다른 회차의 장면 설명은 필요할 때만 붙인다. 과거 답변은 과거 발언이라는 꼬리표를 유지한다.
3. **현재 상태** · 이번 회차와 시간축, 최근 발화·변화, 자료의 가용성, 근거 ID. 최근 항목과 시작점이 같으면 한 번만 포함한다.
4. **질문과 선택한 근거** · 이번 사용자 문장을 보존한다. 시간을 명시한 질문은 해당 구간의 작은 자료 묶음을 먼저 읽을 수 있다. 자료가 부족할 때만 원문·이미지·이전 대화 등으로 확장한다.
5. **실제 도구 결과** · 실행한 경우에만 요청 ID와 같은 ID로 결과를 돌려준다. 이미지·도구 응답 전체·긴 대화·다른 회차 요약을 다음 턴에 자동 반복하지 않는다.

시작 실험값으로 평상시 텍스트 입력은 약 2,200토큰, 근거 확장 시 약 4,000토큰을 목표로 둔다. 공통 지시와 도구 900, 대화 600, 현재 상태 350, 질문 350을 평상시 배분 예로 잡는다. 실제 토크나이저로 명세까지 재고 이미지와 출력 예약량을 따로 계산한다. 긴 사용자 질문은 자르지 않고 관련도가 낮은 이력부터 줄인다. 선호가 바뀌지 않는 동안 고정 앞부분 순서를 유지한다. 이 값은 성능 보장이 아니다.

### 사용자가 볼 수 있는 형태

- **세션**에는 회차 시작 시각, 자막·전사·화면 수신 상태, 시각별 원문, 관찰 요약, 변경 전후, 빈 구간을 보여 준다.
- **장기 기억**에는 무엇을 언제 어떤 근거로 기억했는지, 범위·수정·삭제·고정 기능을 둔다.
- **대화**에는 실제 문답과 정정 이력을 두고, 답변을 펼치면 기본 입력·추가 조회·제외 사유·도구 반환 시각과 근거를 보여 준다. 내부 추론문은 저장하지 않는다.
- 화면 수신량은 연결 누계와 현재 회차 증가량을 구분한다. 일반 영상에서 보인 1,047장은 이전 연결 누계였고 실제 증가량은 0장이었다.

## 6. 모델과 실행 계층이 나눠 맡을 일

**질문의 의미와 필요한 근거는 모델이 정하고, 시간 계산·자료 접근 범위·실행 사실은 호스트가 확인한다.** 특정 한국어 표현을 발견하면 특정 함수로 보내는 표를 만들지 않는다.

| 단계 | 모델의 판단 | 호스트의 책임 |
|---|---|---|
| 질문 접수 | 대상·지시어·비교 기준·필요한 자료 종류 이해 | `run_id + generation + cutoff_seq + cutoff_time`을 고정한다. 시각 표기는 후보로 파싱하고 원문 위치와 함께 보존한다. |
| 자료 선택 | 지금 답하기, 관련 자료 추가 조회, 되묻기, 확인 불가 중 선택 | 설정과 장치 상태에 따라 등록된 기능을 노출한다. 관찰자는 관찰에 필요한 읽기 기능만, 응대는 현재 허용된 기능만 사용한다. |
| 조회 | 같은 자료의 다른 구간 또는 다른 종류의 근거가 필요한지 판단 | 문자열 시각을 정수 범위로 변환하고 회차·미래·만료·불허 범위를 검사한다. 사용자가 원문에 쓴 시각을 모델의 임의 초 숫자로 덮어쓰지 않는다. |
| 재검토 | 반환된 내용이 질문을 실제로 해결하는지 판정 | 종류·시각·근거 ID·가용성·호출 성공을 확인한다. 빈 결과와 실행 오류를 구분하고 실패 원인을 모델에 돌려준다. |
| 전송 | 인용·요지·추정을 구별하고 부족하면 한계를 밝힌다. | 회차가 변경되었거나 취소된 응답은 버린다. 발언 인용에는 발화 원본, 실행 주장에는 성공한 호출 기록이 있어야 한다. |

### 도구 설계

- 기존 [등록부](../../crates/agent-runtime/src/tools.rs)와 [호스트 연결](../../src-tauri/src/companion.rs#L61)을 유지한다. 일반 기능은 제공자가 명세·입력 형식·권한·결과 종류·비용·취소 가능 여부를 한 곳에서 등록한다. 새 제공자가 생겨도 자연어 라우팅 규칙을 추가하지 않는다. 외부 도구는 신뢰된 연결에서만 가져오고 권한을 별도로 확인한다.
- 응대 모델의 흔한 조회는 한 개의 범위 검색으로 시작한다. 예를 들어 `retrieve_evidence(kinds, time_ref, query?, neighbors?)`를 제안한다. 시간 범위가 명확하면 해당 범위 안의 원문을 우선 반환하고 키워드는 순위 정렬에 쓴다. 시간만으로 충분하면 검색어를 만들 필요가 없다. 시각이 불분명하면 현재 회차의 원문·요약을 어휘 검색과 의미 검색으로 결합한다. 과거 회차는 사용자의 요청 범위에 들어갈 때만 연다.
- 모델에 노출할 이름을 줄여도 내부의 전사, 과거 화면, 대화, 승인된 기억은 구분한다. 제공자 결과에는 `call_id, kind, run_id, requested_range, actual_range, source_id, status, evidence_ids`를 포함한다. 상태는 성공·부분·일치 없음·미수집·만료·권한 없음·오류를 구분한다. 읽을 때마다 저장 시각과 자료 시각이 뒤섞이지 않게 한다.
- 이미지 원본 열기와 외부 변경 권한은 별개다. 필요한 기능 몇 개는 즉시 노출하고 나머지는 목록과 명세를 필요할 때 연다. 도구 수가 적을 때 발견 단계를 강제하면 작은 모델에서 오히려 단계가 늘어난다.
- 현재도 [호출 예산과 중복 검사](../../crates/agent-runtime/src/lib.rs#L79-L151)가 있다. 실패 후에는 같은 근거를 되풀이하지 않고 조건이 달라진 읽기 재시도 한 번부터 평가한다. 시간 초과, 새 사용자 입력, 확인 불가에는 끝낸다. 재시도로 PC 변경 권한을 넓히지 않는다.
- `tool_choice=auto`만으로 검색 필요성이 보장되지 않는다. 이미 근거가 충분하면 도구를 쓰지 않아도 된다. 저장 기록 직접 확인을 요청받은 경우에는 실제 읽기 결과를 증빙한다. 자동 선조회와 모델의 자발 호출을 서로 다른 지표로 남긴다. 모든 질문에 별도의 계획·판정 모델 호출을 추가하지 않는다.

### 관찰과 응대의 분담

[기존 두 슬롯](../../src-tauri/src/main.rs#L497-L529)은 유지한다. `-np 2 -no-kvu -c 24576`은 대상 로컬 모델의 구성이다. 두 슬롯이 GPU를 공유하므로 배경 작업이 길어질 때는 추가 요약과 장기 기억 정리를 먼저 늦춘다.

- **관찰 슬롯 1** · 플랫폼, 전사, 화면의 원본 이벤트를 먼저 기록한다. 발화 요지, 화면 상태, 이전과 달라진 점, 증거 ID를 각각 남긴다. 변화가 없는 장면은 기존 상태의 유지 시간만 연장한다. 발화는 화면이 정지해도 독립적으로 갱신한다.
- **일반 영상** · 플랫폼 정보로 먼저 관찰한다. 자료를 이해하는 데 꼭 필요한 시각 정보가 빠졌다면 미해결 대상과 확인할 내용을 남겨 한 장을 요청한다. 단순 시간 경과·자막 부재는 자동 연속 수신 사유가 아니다. 요청 중 광고나 영상 전환이 있었거나 응답 화면이 이미 다른 장면이면 폐기한다.
- **라이브** · 연속 수신한 프레임과 같은 시각의 발화를 함께 참조한다. 영상 프레임이 정지하거나 전사가 지연되면 그 상태를 따로 표시한다. 질문 시점에 아직 처리 중인 자료는 ‘대기 중’으로 구분한다.
- **응대 슬롯 0** · 질문 시점의 자료 선택, 조회, 설명과 발화 결정을 담당한다. 질문 이후의 관찰은 계속 저장하되 이미 시작한 답변에 임의로 끼워 넣지 않는다. 늦게 도착한 전사가 필요하면 질문 시각 이전에 실제로 발생한 자료에 한해 새 스냅샷으로 명시적으로 다시 확인한다.

## 7. 선제 발화는 내용 판단과 재생 시점을 나눈다

AIRI의 [현재 조건](../../web/app.js#L985-L1020)은 영상 수다 설정, 입력·응대·재생 상태, 직전 발언 후 20초, 사용자 턴 후 5초, 광고, 후보 중복을 본다. [agent_react](../../src-tauri/src/agent/dialogue.rs#L5-L46)는 요약과 발언 후보로 짧은 한마디 또는 침묵을 결정한다. [음성 출력](../../web/app.js#L181-L216)에는 이미 이전 발화 취소와 번호 검사가 있다.

**바꿀 점** · 새 관찰이 오면 무조건 이전 후보를 폐기하거나 단순히 시간이 지나면 발화하는 방식의 한계를 줄인다.

1. 관찰자가 `event_id, change, evidence_ids, valid_until, supersedes`를 담은 후보를 낸다. 빈 후보가 정상이다. 같은 사건은 최신 상태로 합친다.
2. 응대자가 사용자 관심사와 직전 대화를 고려해 가치와 전달 방식만 판단한다. 예를 들어 사용자가 정족수를 궁금해한 경우 새 인원수는 의미가 있다. 같은 숫자가 매 프레임 반복된다는 사실에는 새 소식이 없다.
3. 호스트는 설정·근거·회차·만료·정정·사용자 입력·진행 중인 응대·광고·최근 동일 사건 전달 여부를 확인한다. 우선순위는 사용자 질문, 요청한 알림, 자발적 한마디 순으로 둔다.
4. 방송 대사가 이어지면 화면에만 표시하거나 후보를 보류한다. 실제 발화 종료 신호가 있고 사용자도 대화 중이 아닐 때 음성을 허용한다. 음소거와 입력 실패는 ‘조용한 순간’으로 보지 않는다. 사용자 마이크를 새로 상시 수집할 필요는 없다.
5. 전송 직전 다시 확인하고 새 질문에는 즉시 양보한다. 같은 사건의 근거가 아직 유효하면 다음 틈까지 기다릴 수 있다. 강의 주제가 바뀌거나 정정되면 폐기한다. 실제 재생된 문장과 중단 지점만 대화 기록에 표시한다.

기존 20초·5초는 첫 비교 기준으로 남긴다. 20초마다 말을 거는 주기가 아니다. 선제 발화의 적절성은 기존 자동 질문 시각으로 평가할 수 없다.

## 8. 개선 후 예상 행동과 검증 순서

| 실제 사례 | 기대하는 동작 | 통과 조건 |
|---|---|---|
| 재연결 후 초반 회상 | 새 회차 관찰만 제시한다. 이전 시청 비교 요청이 있으면 각각의 회차명과 시각을 표시한다. | 과거 회차 자동 혼입 0건. 이번 구간 전사가 없으면 이전 발언 인용 0건 |
| 17:03~17:15에 무슨 부탁을 했나 | 해당 구간의 친구 언급과 연락 요청을 함께 찾아 요지를 답하고 전사 불명확 구간을 표시한다. | 615초의 사진을 발화 근거로 채택하지 않는다. 근거 두 줄과 시각이 맞는다. |
| CS50의 해당 비율은 얼마인가 | 원문·관찰을 함께 찾아 09:09~09:12의 2/3과 설명 취지를 연결한다. | 도구명·초 단위 정답 범위·답을 질문에 주지 않은 상태에서 성공한다. |
| 처음 물었을 때 뭐라고 답했나 | 처음엔 찾지 못했고 나중에 기록으로 정정했다고 답한다. | 당시 모델의 답과 실제 강의 사실을 구별한다. |
| 일반 영상의 시연 | 화면이 필요한 장면만 요청하고 해당 프레임으로 새 정보가 확인되는지 기록한다. | 화면 필수·불필요 표본별 요청 재현율과 정밀도, 정답 개선, 오버헤드를 따로 계산한다. |
| “바뀌면 알려 줘” 이후 방송 대사 지속 | 변화를 한 번만 표시하고, 대사를 가리거나 이미 지나간 소식을 읽지 않는다. | 재생 전 취소·중복·광고·만료·무음 오인 사례를 별도 시험한다. |

**도입 순서**

1. 회차 ID와 영상 전환 확정, 수신 상태, 원문 시각, 채팅·도구 출처를 먼저 정리한다. 회차를 고정한 뒤 현재 선택 방식과 새 선택 방식에 같은 질문을 넣어 근거 혼입을 비교한다.
2. 발화와 관찰의 독립 기록, 시간 우선 조회, 정정·삭제 연동, 답변별 근거 보기를 추가한다. 화면 해석과 전사 품질, 검색 성공, 답변 사실성을 별도 측정한다.
3. 도구가 잘못된 자료를 가져왔을 때만 재검토한다. 실제 화면이 필요한 장면과 필요하지 않은 장면을 사람이 먼저 표시한다. 응대가 요청한 화면은 관찰자 성적으로 세지 않는다.
4. 선제 발화 후보를 처음에는 무음으로 기록하고 사람이 적절성을 평가한 뒤 화면 표시와 음성을 단계적으로 비교한다. 새 질문을 가린 횟수, 중복률, 만료 후 발화, 대사와 겹친 시간, 음성 중단 지연을 측정한다.

다음 실험은 같은 모델·두 슬롯·동일한 질문 세트로 기존판과 개선판을 비교한다. 보존되지 않은 원음과 원본 화면은 과거 로그만으로 복원할 수 없으므로 새 라이브 및 일반 영상 각각 30분 이상을 다시 측정한다. 일반 영상은 언어·자막 종류도 기록한다. 모델 입력 토큰, 도구 횟수, 첫 표시와 전체 응답 p50/p95, 관찰 공백, 실패를 함께 보고한다. **이 문서는 예상 동작과 합격 기준을 제시한다. 개선 후 정확도나 지연은 아직 측정하지 않았다.**
