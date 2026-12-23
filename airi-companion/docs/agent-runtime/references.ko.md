# Codex · Antigravity · Hermes Agent 비교

[전체 설계](README.md) · [실험 및 한계](evaluation.ko.md) · 2026년 12월 23일 확인

비교의 단위는 한 사용자의 요청이 도구를 거쳐 답변이 되는 과정이다. Codex는 OpenAI의 구조 설명과 공개 Rust 코드를, Antigravity는 Google이 공개한 제품 문서와 SDK의 동작 계약을, Hermes는 Nous Research의 문서와 Python 구현을 확인했다. SDK에서 지원하는 기능을 특정 데스크톱 제품의 비공개 내부 구현으로 단정하지 않는다. 코드 링크는 공개 저장소의 기본 브랜치를 가리킨다.

## 1. Codex에서 가져올 실행 수명 관리

**요청의 수명.** [OpenAI의 App Server 설명](https://openai.com/index/unlocking-the-codex-harness/)은 지속되는 대화 단위인 Thread, 요청 한 번의 처리 단위인 Turn, 그 안의 입력·출력·도구 작업인 Item을 구분한다. 한 번의 요청에서 다수의 진행 이벤트가 나오고, 승인을 기다리는 중에도 UI와 실행 계층이 상태를 주고받는다. [에이전트 루프 설명](https://openai.com/index/unrolling-the-codex-agent-loop/)에서는 모델이 요청한 함수 호출과 그 결과를 다음 추론에 연결하고, 컨텍스트 한도에 이르기 전에 입력을 압축한다.

**노출과 실행.** 공개 코드의 [router.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/router.rs)는 모델에 보이는 명세와 등록된 도구, 지연 탐색 경로를 구분한다. [registry.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/registry.rs)는 호출 처리기, 실행 전후 훅, 결과와 취소 동작을 연결한다. [parallel.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/parallel.rs)는 병렬 실행 가능한 도구와 배타 실행할 도구에 서로 다른 잠금을 사용하고, 실행 대기와 취소를 다룬다. 이것은 도구 실행 동시성에 관한 코드다. AIRI의 GPU 슬롯 수를 결정하는 근거는 별도 실측이다.

**AIRI 적용.** 대화마다 `turn_id`, 도구마다 `call_id`, 오래 이어지는 사용자 목표마다 `task_id`를 둔다. 도구가 결과를 반환한 시각과 사용자가 마지막 답변을 본 시각을 분리한다. 새 질문이 끼어들면 이전 출력만 취소할 수 있어야 한다. 독립적인 읽기는 함께 처리하고 같은 창의 변경은 순서대로 처리한다. 하나의 장시간 관찰을 하나의 거대한 대화 턴으로 남기면 새로운 질문과 취소 범위가 섞이므로 관찰은 짧은 사건 단위로 별도 기록한다.

## 2. Antigravity에서 가져올 역할 경계

**정보 격리.** Google의 [Subagents SDK](https://antigravity.google/docs/sdk/subagents/)는 독립 문맥에서 집중된 작업을 수행한 뒤 필요한 결과를 넘기는 위임 방식을 제공한다. 역할별 지시, 도구, 모델과 스킬 노출 범위를 정할 수 있다. [Tools and skills](https://antigravity.google/docs/sdk/tools/)는 내장 기능과 커스텀 함수, 재사용 절차를 구분한다. [MCP 문서](https://antigravity.google/docs/mcp/)는 연결된 서버의 도구를 확장하는 경로를 설명한다.

**검사 지점.** [Lifecycle hooks](https://antigravity.google/docs/sdk/lifecycle/)는 호출 전 결정, 호출 후 처리, 오류 변환, 대화 압축, 종료 등의 시점에 개입할 수 있게 한다. [Sessions and context](https://antigravity.google/docs/sdk/sessions/)는 프롬프트에서 사라진 과거 단계도 대화 이력에서 추적할 수 있도록 한다. 따라서 압축된 입력과 보존한 실행 기록을 별도로 설계할 수 있다.

**AIRI 적용.** 관찰자는 계속 살아 있는 사건 소비자다. 사용자가 질문할 때마다 하위 에이전트를 새로 생성할 필요가 없다. 관찰자는 장면의 의미·불확실성·근거를 만들고, 응대자는 직전 제안과 사용자의 의사를 해석한다. 관찰자가 보낸 문장이 응대자의 사용자 메시지로 들어가면 안 된다. 사용자가 요청한 과거 근거는 같은 인터페이스로 조회하고 해당 근거의 범위만 넘긴다. 발화와 도구 실행 전에는 권한·대상·현재 유효성을 다시 확인한다.

## 3. Hermes에서 가져올 도구 등록과 기억

**등록.** [registry.py](https://github.com/NousResearch/hermes-agent/blob/main/tools/registry.py)는 내장 모듈의 로딩 순서를 명시하고 도구마다 입력 명세, 실행 함수, 도구 그룹, 사용 가능 여부를 등록한다. [schemas.py](https://github.com/NousResearch/hermes-agent/blob/main/tools/schemas.py)는 활성 그룹과 가용성, 모델별 스키마 정리, 지연 노출을 처리한다. [calls.py](https://github.com/NousResearch/hermes-agent/blob/main/tools/calls.py)는 실행과 훅을 담당한다. 내장 함수의 정의는 코드에 존재한다. 중요한 성질은 앱의 여러 곳에서 이름·권한·구현을 다시 열거할 필요가 없다는 점이다.

**도구 수가 늘 때.** [Tool Search](https://hermesagent.com/docs/user-guide/features/tool-search)와 [deferral.py](https://github.com/NousResearch/hermes-agent/blob/main/tools/deferral.py)는 도구를 찾고, 필요한 입력 명세를 읽고, 검증한 인자로 호출하는 경로를 둔다. 카탈로그가 커지면 이름, 짧은 설명, 서버별 요약으로 노출량을 조절한다. 보이지 않는 기능은 모델이 존재를 모를 수 있다. 그래서 무엇을 발견할 수 있는지는 알려 주어야 한다.

**기억.** [아키텍처](https://hermesagent.com/docs/developer-guide/architecture)와 [Persistent Memory](https://hermesagent.com/docs/user-guide/features/memory)는 세션 저장과 짧은 지속 기억을 구분한다. 세션 시작 때 담은 사용자 정보와 메모를 고정해 프롬프트 앞부분을 유지하고, 새 자료는 도구로 조회할 수 있다.

**AIRI 적용.** 장기 선호와 도구 설명은 안정적으로 유지한다. 경기 점수, 현재 VM 설정, 기다리는 검색은 질문 시각에 맞춰 별도 공급한다. 사용자의 즉시 정정이나 삭제는 다음 세션까지 기다리지 않고 해당 사실과 관련 캐시를 무효화한다. 작은 도구 집합에는 전체 명세를 바로 보이는 편이 유리할 수 있다. 이번 비교에서는 공개 도구 5개 기준으로 [직접 노출과 지연 노출을 모두 시험했다](evaluation.ko.md).

## 4. 같은 요청에서 세 원리가 만나는 지점

| 순서 | “아까 자료랑 다른 근거도 찾아줘” 처리 | 실패하면 남길 정보 |
|---|---|---|
| 1 | Rust가 질문 시점의 사건 순번과 접근 범위를 고정한다 | 공유가 끊긴 대상과 읽을 수 없는 구간 |
| 2 | 응대자가 직전 작업·출처와 이번 요청을 연결한다 | 연결할 작업이 두 개면 대상 확인 질문 |
| 3 | 등록된 기능 중 직접 쓸 수 있는 도구와 추가로 발견 가능한 기능을 본다 | 미연결, 권한 부족, 없는 기능을 각각 구분 |
| 4 | 모델이 조회 방법과 인자를 제안한다. 실행기가 유효성과 중복을 확인한다 | 제안된 인자, 거절 이유, 실제 실행 여부 |
| 5 | 조회 중에도 관찰자가 다른 사건을 기록한다 | 대기·만료 구간, 늦게 끝난 관찰의 원래 시각 |
| 6 | 응대자가 이번에 얻은 결과와 직전 근거를 비교해 답한다 | 출처가 불충분하면 추가 조회 또는 한계 표시 |
| 7 | 다음 질문은 5단계에 생긴 사건도 볼 수 있다 | 이전 답변·해당 사건의 근거 ID와 처리 시각 |

## 5. AIRI가 별도로 풀어야 하는 문제

세 제품의 공개 설명만으로 라이브 영상의 탐색 판정, 한 GPU에서의 두 멀티모달 요청, 반복되는 화면의 점수 변경, 음성 출력 중 사용자 끼어들기를 결정할 수 없다. 이 설계는 **서로 다른 수명의 두 실행 흐름을 하나의 시간 기록으로 연결하는 것**에 초점을 맞춘다. 이를 검증하는 핵심 지표는 과거 질문의 시점 정확도와 다음 질문의 사건 회수율이다. 도구 호출 수나 카탈로그 크기 자체는 성과 지표로 쓰지 않는다.
