# personal_mento와 개인 맞춤형 동반자 프로젝트의 코드 비교

2026년 11월 22일 · Windows 독립 앱 `airi-companion` 작업본 · GitHub 11개 프로젝트

비교표와 재현 사례의 ‘현재’는 11월 22일의 변경 전 작업본을 가리킨다. 이후 세션 지시, 일회 알림, 근거 회상과 활동별 빈도 조절을 독립 앱에 반영했다. 시험 프로그램은 전용 Windows 프로필과 로컬 E4B를 사용한다. [반복 시험 코드](../tests/live_personal.py) · [실제 앱 측정값](../../screen-vision-benchmark/artifacts/companion-personal/acceptance.json) · [지시·반응 검증](../../screen-vision-benchmark/artifacts/companion-personal/preferences.json)

11월 23일 RTX 4060 Laptop에서 제어한 창을 공유하고 두 차례 시험했다. ATLAS.zip과 NOVA.zip 모두 다른 파일이 먼저 완료된 동안 대기했고, 지정한 파일의 완료 알림을 채팅에 한 건씩 저장했다. 긴 화면 질문의 첫 글자는 각각 4.24초와 4.64초에 표시됐고, 답변 도중 새 장면은 노출 뒤 2.53초와 2.40초에 관찰로 확정됐다. 답변 종료부터 확인한 알림 저장까지는 각각 5.01초와 4.88초였다. 재시작 후 중복은 0건이었다. 전날로 날짜를 옮긴 시험 기록도 새 대화에서 최신 사용자 정정과 이미지로 열렸다. [저장 장면 화면](../../screen-vision-benchmark/artifacts/companion-personal/NOVA.zip-evidence.png)

**제품 목표는 한 사람의 취향과 경계를 기억하고, 함께 있는 상황에 맞춰 말하거나 기다리는 개인 맞춤형 동반자다.** 사용자가 코딩할 때는 집중하도록 두고, 영화를 같이 볼 때는 원할 때만 이야기하고, 다음 날에는 어디까지 함께 봤는지 기억하는 경험을 기준으로 삼았다. 강의와 실습은 이 동반자를 사용할 수 있는 여러 상황 중 하나다.

**개인화에서 가장 가까운 비교 대상은 N.E.K.O., FullyLocal, Miru다.** N.E.K.O.는 대화에서 명시적으로 거절한 화제를 추출해 캐릭터별로 저장하고 먼저 말할 때 다시 검사한다. FullyLocal은 사용자의 반응을 다음 개입 간격과 횟수에 반영한다. Miru는 사용자가 입력한 신원 정보, 동반자가 갱신할 수 있는 핵심 기억, 과거 기억 색인, 진행 중인 약속을 같은 대화 문맥에 넣는다. **화면·재생 음성을 함께 처리하는 Windows 구조에서는 AI Jarvis가 가장 가깝다.** [N.E.K.O. 화제 저장][n-direct] · [FullyLocal 반응 반영][f-rate-use] · [Miru의 대화 입력][m-context] · [Jarvis 멀티모달 처리][j-duplex]

**현 구현에서 가장 명확한 차이는 질문을 보낸 뒤에도 다음 장면을 관찰하고 두 시점을 다시 가리킬 수 있는 처리 순서다.** 고정 프로필, 먼저 말하기, 한국어 말투, 화면 인식, 과거 기억 검색에는 각각 이미 대안이 있다. 11개 프로젝트에서 같은 조건의 종단 간 성공률을 측정한 자료는 확보하지 못했다. 아래의 대체 판단은 해당 사용자 행동을 구현한 코드와 직접 실행한 함수에 근거한다. [질문 시점 고정][l-submit] · [관찰 결과 선택][l-window-events] · [Jarvis의 채팅 진입점][j-chat]

## 현재 앱에서 무엇을 개인화하는가

| 사용자가 하는 일 | 처리 순서 | 얼마나 오래 남는가 |
| --- | --- | --- |
| “코딩할 땐 짧게 답해”를 고정 기억에 적고 해요체를 선택한다. | 설정의 `userProfile`을 Rust가 빈 줄 제거 후 **최대 5줄·한 줄 120자**로 저장한다. 일반 채팅·도구 채팅은 `companion_system_prompt`, 먼저 말하기는 `build_spark_decision_prompt`로 같은 프로필과 말투를 읽는다. 각각 모델의 답변·발화 판단에 주는 지시다. [설정 입력][l-profile-ui] · [일반 프롬프트][l-profile] · [먼저 말하기 프롬프트][l-profile-spark] | 앱 설정이므로 대화를 바꾸거나 앱을 다시 열어도 적용된다. 채팅으로 한 번 말한 선호를 자동으로 이 목록에 쓰는 경로는 현 작업본에서 확인되지 않았다. [설정 저장][l-profile-save] |
| 공유를 켜거나 다른 창으로 옮겨 간다. | 화면을 공유하면 조용한 관찰이 계속된다. 먼저 말하기가 켜져 있을 때는 창 제목·자리 복귀·감각 변화를 후보로 만든다. 입력 중이거나 방금 말을 보냈으면 대기한다. 모델은 말하기·침묵·나중에 할 말 보류 중 하나를 내고 앱이 중복과 현재 상태를 다시 검사한다. [관찰][l-observe] · [창 전환][l-focus] · [발화 전후 판단][l-voice-gate] | 짧은 작업 기억은 최근 6건이다. 화면 공유 밖에서 먼저 말을 건 뒤 답을 받지 못하면 추가 선제 발화를 제한한다. 현재 간격과 상한은 코드에 고정되어 있다. [작업 기억][l-working] · [발화 조건][l-dispatch] |
| “다운로드가 끝나면 알려줘”처럼 나중에 할 일을 맡긴다. | 공유 감시 목표는 `director.goal`로 관찰 문맥에 들어간다. 이와 별도로 모델이 `hold_thought`를 선택하거나 대화 뒤 후속 계획을 만들면 `AgentMind`가 조건을 저장한다. 새 관찰 시 주제 단어의 일치 또는 포함 관계로 조건을 찾아 한 번 꺼낸다. [감시 설정][l-goal] · [후속 계획][l-plan] · [조건 매칭][l-intent] | 보류 항목은 기본 2개·항목당 30분이다. 대화를 전환하면 새 `ProactiveDirector`를 만들어 기존 보류 항목과 감시 목표가 초기화된다. 같은 채팅에 돌아왔을 때의 이력 복원과는 수명이 다르다. [대화 전환][l-switch] · [대화 기록][l-chat-store] |
| “아까 그 장면에서 한 말이 뭐였지?”라고 묻고 잘못 들은 내용을 정정한다. | 실시간 질문은 시각과 프레임을 고정한다. 기록 옵션을 켰던 공유는 종료 후 이미지·전사·출처가 있는 기록으로 발행할 수 있다. 사용자가 기록을 질문에 연결하면 단어·시간 검색 결과를 전달한다. 장면 정정은 해당 기록의 버전과 기록문을 갱신한다. [질문 시각][l-submit] · [발행][l-finish] · [장면 정정][l-correct] | 고정 프로필, 15분 단위 또는 공유 종료 시점의 대화별 메모, 사용자가 저장한 장면은 따로 남는다. 새 채팅의 저장 기록 연결은 초기화된다. 장면에서 “그 사람은 내가 아니야”라고 고쳐도 그 정정은 해당 장면에 적용된다. [대화 전환][l-switch] · [공유 메모][l-notes] · [정정 적용][l-scene-label] |

## 11개 프로젝트에서 대신 쓸 수 있는 기능

표의 대체 범위는 각 행의 사용자 경험에 한정된다. 입력 범위·실행 조건·결과의 출처까지 필요한 경우에는 어떤 부분이 다른지도 적었다. 기존 9개와 함께, 개인화된 기억이 주기능인 Miru와 Warashi를 추가로 확인했다.

| 프로젝트 | 대체 가능한 사용자 경험과 구현 | 부분 대체에 그치는 지점 또는 개인화 격차 |
| --- | --- | --- |
| **N.E.K.O.** | **대체 가능**한 기능은 대화에서 거절한 화제를 기억하고 다음에 먼저 꺼내지 않는 것이다. `record_from_text`가 표현을 인식해 캐릭터별 항목을 기록한다. 선제 발화 경로가 초안에서 금지 화제를 검사해 전송을 보류한다. 한국어 규칙도 있다. 서로 모순되는 사용자 관련 기억은 별도 대기열에서 검토한다. [저장][n-direct] · [발화 보류][n-block] · [한국어 표현][n-ko] · [기억 충돌 검토][n-corrections] | **부분 대체**인 공동 시청도 구현돼 있다. 일반 화면 공유에서는 프레임을 스트리밍하고, 별도 공동 시청 모드에서는 준비된 영상의 재생 위치까지 사건을 선택한다. 이 코드에서 Companion과 같은 ‘첫 답변 중 새로 확정한 장면’ 조건까지는 확인되지 않았다. [실시간 화면 전송][n-screen] · [영상 사건 선택][n-compose] · [플러그인 알림 대기열][n-inbox] |
| **FullyLocal AI DesktopCompanion** | **대체 가능**한 기능은 로컬 동반자가 먼저 말을 걸고, 싫어하는 상황에서 점점 덜 개입하는 것이다. `Learning.record`가 사이트·말 건 방식·시점별 반응을 저장한다. `Orchestrator`가 사이트별 배수를 다음 발화의 대기시간과 횟수에 적용한다. [반응 저장][f-learning] · [대기시간·횟수 계산][f-rate-use] · [발화 전 검사][f-attention] | Companion의 화면 변화·자리 복귀·중복 억제와 상당 부분 겹친다. 현재 Companion의 고정 규칙에는 사용자별 반응을 다음 실행에 반영하는 동등한 경로가 확인되지 않았다. FullyLocal의 오디오 수집 코드가 여는 것은 스피커의 재생 장치이고, Companion에는 선택한 앱의 프로세스 트리 캡처 경로가 있다. [FullyLocal 발화 진행][f-poll] · [스피커 캡처][f-audio] · [Companion 프로세스 오디오][l-proc-audio] |
| **Miru** | **대체 가능**한 기능은 나를 기억하는 동반자와 다시 대화하는 것이다. `_build_chat_context`가 사용자가 정한 신원, 핵심 기억, 과거 색인, 진행 중인 약속을 읽는다. 핵심 기억은 사용자(`human`)와 캐릭터(`persona`)를 따로 갱신한다. [대화 문맥 조립][m-context] · [핵심 기억 저장][m-block] | **부분 대체**인 화면 동반 기능도 있다. 기기별 직전 화면 해석을 새 이미지와 함께 보고, 새 관찰의 중요도·이전 기록·열린 약속을 평가한 뒤 기록 여부를 정한다. ‘화면을 보고 내 관심사에 반응한다’는 아이디어 자체가 겹친다. [화면 분석][m-screen] · [관찰과 약속 연결][m-gate] |
| **Warashi** | **대체 가능**한 기능은 대화 중 밝힌 호칭·취향을 다음 대화에 반영하는 것이다. 장기 기억을 켜면 설정한 턴 간격마다 대화로 핵심 기억을 재작성하고, 다음 턴에 변경된 기억을 다시 읽는다. [정보 추출과 파일 저장][h-memory] · [다음 턴의 입력][h-read] · [갱신 일정][h-write] | Companion 사용자는 고정 프로필 입력란을 직접 편집할 수 있다. 같은 취향을 채팅으로 말했을 때 이를 지속 선호로 옮기는 기능은 Warashi 쪽에서 확인된다. 이 방식의 잘못된 자동 추출률과 한국어 성능은 별도 측정이 필요하다. [Companion의 설정 저장][l-profile-ui] |
| **Project AIRI** | **대체 가능**한 기능은 성격·말투를 정하고 오래 기억할 사실을 추가·수정·삭제하는 것이다. 캐릭터 카드에서 시스템 프롬프트를 만들고, 현재 캐릭터 기억과 공통 기억을 ID로 조회한다. [캐릭터 카드][a-card] · [기억 범위][a-mem] · [기억 도구][a-tools] | 공개 AIRI도 이미지·텍스트·캡처 시각을 담아 현재 문맥을 갱신한다. 영상 탭이 안정된 뒤 한 번 알리는 대기·중복 억제 로직도 있다. 독립 Companion에서 새로 비교할 부분은 서로 다른 시각의 사건을 같은 대화에서 분리해 회수하는 처리다. AIRI 대화 내보내기 가져오기도 지원한다. [대화 가져오기][l-import] · [공개 화면 문맥][a-vision] · [영상 알림 조건][a-video] · [Companion 사건 선택][l-window-events] |
| **AI Jarvis** | **대체 가능**한 기능은 Windows에서 화면·재생 음성을 로컬 모델로 처리하고, 전사·대표 이미지를 Markdown으로 보관하는 것이다. 일자별 기억 요약과 단어 검색도 구현한다. [입력 처리][j-duplex] · [저장·복구][j-course] · [날짜별 요약][j-daily] · [기억 검색][j-search] | 채팅을 시작할 때 일반 배경 관찰 세션이 돌고 있으면 중지한 뒤 재개한다. 기본 재생 장치를 여는 오디오 경로와 Companion의 앱별 캡처 사이에도 차이가 있다. [채팅 시 중단·재개][j-chat] · [Jarvis의 캡처 범위][j-audio] |
| **Komorebi** | **대체 가능**한 기능은 사용자를 이름으로 부르고 관계 변화에 따라 말투를 바꾸는 것이다. 채팅 시 이름·상호작용을 처리하고 누적 점수로 관계 단계를 정해 호칭과 말투 지시를 넣는다. [채팅 진입점][k-affinity] · [점수 계산][k-score] · [호칭·말투][k-persona] | 이 점수는 ‘사용자가 게임 중 힌트를 얼마나 원하는가’와 다른 정보다. 게임 코치는 활성 창·전체 화면과 발화 간격을 확인한다. 시각 힌트는 OpenRouter를 쓰며, 텍스트 힌트는 로컬 모델을 쓸 수 있다. [코치 조건][k-coach] · [모델 분기][k-route] |
| **Screenpipe** | **대체 가능**한 기능은 이전에 본 화면과 들은 대목을 시각·단어로 찾고 기억을 원본 프레임과 연결하는 것이다. 기억 행에 `source_context`와 선택적인 `frame_id`를 저장하고 프레임·전사를 각각 검색한다. [프레임 색인][s-fts] · [기억과 프레임 연결][s-memory] · [프레임 검색][s-frame] · [전사 검색][s-audio] | 과거 근거 검색은 강한 대안이다. 선제 발화의 타이밍은 이 검색 경로 밖에서 정해야 한다. Companion에서 세션을 지정해 대표 화면·전사·정정을 대화에 가져오는 경험과는 수집 범위·입력 방식이 다르다. 해당 Screenpipe 커밋에는 별도 상용 라이선스가 명시돼 있다. [라이선스][s-license] · [Companion 검색][l-search] · [모델 입력 첨부][l-attach] |
| **WatchBuddy** | **대체 가능**한 기능은 브라우저에서 현재 재생 중인 영상의 특정 대목을 묻는 것이다. 플레이어 `currentTime`과 근처 자막을 읽는다. [재생 위치][w-context] · [자막 선택][w-rows] | 재생 위치 앞뒤를 고르므로 미래 자막까지 답변 근거가 될 수 있다. Companion은 외부 앱 창도 공유하고 질문 시각까지 보인 자막을 고른다. 대신 현재 외부 플레이어와의 자막 시계는 사용자가 맞춰야 한다. [Companion 자막 시계][l-caption] |
| **IRIS** | **대체 가능**한 기능은 커서 근처의 UI를 설명하고 예전 대화를 다시 쓰는 것이다. 커서가 머문 영역을 잘라 시각 모델에 묻고, 채팅에서는 사용자 ID로 Mem0를 검색해 문맥을 붙이며 대화 뒤 기억을 저장한다. [커서 주변 설명][i-teach] · [사용자별 검색][i-memory] · [채팅 연결][i-chat] | 창 속 특정 요소를 설명하는 사용성은 IRIS에 이미 있다. Companion은 선택한 창의 이전·현재 사건과 앱 소리를 함께 해석하는 경로가 있고, IRIS의 해당 영역 설명은 Gemini를 호출한다. [IRIS 시각 요청][i-teach] · [Companion의 시각·청각 결합][l-time] |
| **Open-LLM-VTuber** | **대체 가능**한 기능은 캐릭터 음성 대화, 이전 대화 불러오기, 사용자가 끼어들면 재생을 멈추는 것이다. 기본 에이전트는 캐릭터·대화 ID로 기록을 복원하며, 한 턴에 음성과 선택 이미지를 받는다. [대화 복원][v-history] · [입력][v-turn] · [중단][v-stop] | 음성으로 대화할 동반자가 목적이면 직접적인 대안이다. 현재 Companion의 앱 재생 음성은 관찰 자료이고, 사용자의 일반 질문은 채팅으로 입력하며 응답은 선택적으로 Windows WebView 음성으로 읽는다. [질문 처리][l-submit] · [선택적 낭독][l-speak] |

## 어떤 기능 조합에서 차이가 남는가

**함께 있던 시각을 구분하는 대화.** `submitChat`이 질문을 보낸 시각 A의 자료를 먼저 잡는다. Rust의 `Initiative::begin`은 답변과 관찰 자리를 따로 두므로 생성 중에도 B 관찰을 확정할 수 있다. 후속 질문은 관찰 시각과 확정 시각이 그 답변 구간에 들어오는지, 어느 프레임에 속하는지를 본다. 앱 오디오는 선택한 프로세스 트리에서 받아 구간을 표시한다. 같은 브라우저 프로세스 트리에 속한 탭들의 소리는 포함될 수 있다. [질문 고정][l-submit] · [두 요청의 우선순위][l-scheduler] · [구간별 관찰 회수][l-window-events] · [오디오 범위][l-proc-audio]

단일 기능에는 대응 사례가 있다. Jarvis는 로컬 화면·음성을 처리하지만 `pet_chat`에서 배경 관찰 세션을 잠시 멈춘다. N.E.K.O.는 재생 중 개입에 미래 사건을 거르고, Miru는 기기별 관찰 시각을 보존하며, Screenpipe는 기억과 원본 프레임을 연결한다. **같은 외부 창에서 A로 답하기 → 답변 종료 전 B 관찰 확정 → 후속 질문에 B 회수 → 선택한 기록에서 해당 장면 정정**까지 모두 충족하는 단일 대안은 이번에 읽은 경로에서 확인되지 않았다. 비교 대상에 동일 Windows·GPU 시나리오를 실행해야 제품 간 성능 우위를 판정할 수 있다. [Jarvis의 실제 중단·재개][j-chat] · [N.E.K.O.의 시각 제한][n-compose] · [Miru 관찰 시각][m-screen] · [Screenpipe 프레임 연결][s-memory] · [Companion 수용 시험][l-live]

**먼저 말하는 것 자체는 대체 가능하다.** Companion은 사건 발생 뒤 정해진 규칙을 통과한 후보를 모델이 다시 판정한다. FullyLocal은 이 순서에 사이트별 반응 이력을 반영하고, N.E.K.O.는 사용자가 싫다고 한 화제를 발화 직전에 검사한다. 개인에게 맞는 개입을 목표로 할 때 두 프로젝트가 이미 제공하는 동작이다. [Companion의 결정][l-director] · [FullyLocal의 대기 조건][f-poll] · [N.E.K.O.의 출력 검사][n-block]

**PC 작업 보조도 겹친다.** Komorebi는 모델 텍스트에서 도구 호출을 읽고 실행 결과를 다음 호출에 넣는다. Companion은 typed chat에서 구조화된 함수 호출과 결과 ID를 연결하고, 파일 변경을 제안한 뒤 사용자가 `/apply`를 입력하면 적용한다. 승인 방식과 실행 범위는 차이가 있지만 개인의 취향을 학습하는 기능과는 별개다. [Komorebi 도구 루프][k-tools] · [Companion 변경 처리][l-harness] · [결과 연결][l-harness-result]

## 함수에 같은 조건을 넣어 확인한 결과

| 확인한 행동 | 실제 결과와 해석 |
| --- | --- |
| **프로필에 “공포 영화 이야기 그만”을 썼을 때** | 현 작업본의 프롬프트 생성 함수를 Windows Rust로 컴파일했다. 같은 메모가 일반·도구 채팅과 선제 발화 입력에 모두 들어갔고, 여섯 번째 메모는 제외됐으며 150자 입력은 120자로 잘렸다. 이어서 모델이 “공포 영화가 시작됐어.”라는 `speak` 초안을 이미 냈다고 가정해 최종 JS 처리기에 넣자 발화 가능한 결과가 나왔다. **프로필이 모델 입력에 반영되는 것과 앱이 출력에서 금지어를 집행하는 것은 별개다.** N.E.K.O.의 실제 한국어 추출 함수는 같은 지시에서 ‘공포 영화’를 뽑았고, 초안 대조 함수는 이 문장에 일치, ‘배경 음악이 바뀌었어.’에 불일치를 냈다. 선제 발화 경로는 일치하면 전송을 중단한다. 이 시험은 모델의 실제 위반 빈도를 측정하지 않았다. [로컬 프로필][l-profile] · [로컬 최종 판단][l-director] · [N.E.K.O. 표현][n-ko] · [대조 구현][n-match] · [발화 보류][n-block] |
| **같은 상황에서 선제 발화를 세 번 싫다고 했을 때** | FullyLocal의 `Learning`에 한 사이트의 부정 반응 세 건을 기록했다. 사이트 배수가 1.0에서 0.4로 변했고, 저장 파일을 새 인스턴스로 열어도 0.4였다. 다른 사이트는 1.0이었다. 이 배수는 확률 측정값이 아니며, 코드가 해당 페이지의 최소 대기시간을 배수로 나누고 횟수도 조정한다. Companion은 최근 발화 중복, 사용자 입력, 미응답 여부를 검사한다. 비교한 경로에는 동등한 영속 반응 집계가 없다. [반응 공식][f-learning] · [실제 적용][f-rate-use] · [Companion의 규칙][l-dispatch] |
| **보류한 약속과 관찰을 다른 대화까지 가져가는가** | `ProactiveDirector`에 관찰 7건을 넣으니 마지막 6건만 남았다. 보류 항목 1건과 감시 목표를 설정한 뒤, 실제 세션 전환과 같은 새 인스턴스를 생성하자 관찰 0건, 보류 0건, 목표는 빈 문자열이었다. 설정 파일의 고정 프로필과 저장해 둔 대화에는 별도 보존 경로가 있다. [보류 항목][l-intent] · [실제 전환 호출][l-switch] · [대화 저장][l-chat-store] |
| **‘다운로드 완료’를 기다리는 동안 ‘다운로드 진행 중’이 보이면** | 보류 조건을 넣은 뒤 ‘다운로드 진행 중’, ‘다운로드 완료’를 차례로 `onSensoryPerception`에 넣었다. 첫 관찰에서 ‘다운로드’ 단어가 겹쳐 조건 일치 후보가 생기고 보류 항목이 소모됐다. 실제 완료 관찰에서는 후보가 나오지 않았다. 따라서 현 매칭은 관련 주제 탐지에는 쓸 수 있지만 완료 사실을 보장하지 않는다. 이 시험은 후보 생성까지이고 실제 사용자 알림은 다음 모델 판단을 거친다. [조건 비교와 제거][l-intent] · [관찰 처리][l-sensory] |
| **첫 질문 뒤 생긴 사건과 뒤늦은 해석을 구분하는가** | 합성 시각을 넣어 `questionFrames`와 `observationsDuring`을 실행했다. 질문 전에는 A만, 답변 도중 화면에 뜨고 종료 전 해석도 끝난 B는 후속 회상에 포함됐다. 그 구간에 보였지만 종료 뒤 해석된 C는 ‘답변 도중 확정한 관찰’에서 빠졌다. 실제 화면을 모델이 정확히 읽는지는 Windows 앱 수용 시험의 별도 조건이다. [프레임 선택][l-qframes] · [관찰 회수][l-window-events] · [실제 앱 시험][l-live] |

## 개인 맞춤형 동반자의 개발 순서

**첫 출시에서 증명할 경험**은 같은 사람이 “코딩할 때는 일이 끝날 때만 알려줘. 영화 볼 때는 내가 물어보면 이야기해”라고 한 뒤, 같은 PC에서 다음 날에도 그 선호를 다시 설명할 필요가 없는 것이다. 사용자가 “오늘은 영화 보면서 편하게 말 걸어도 돼”라고 하면 그날의 예외를 적용하고, 나중에 함께 본 장면을 물으면 실제 보관한 근거를 찾아준다. 다음 항목은 제안하는 동작과 수용 조건이다.

| 우선순위 | 구현할 동작 | 사용자가 확인할 수 있는 통과 기준 |
| --- | --- | --- |
| **1 · 말로 알려준 선호를 행동에 연결** | 기존 5줄 메모와 말투 설정을 읽어 호환성을 유지한다. 대화로 명시한 선호에는 적용 상황, 행동(먼저 말하기·기다리기 등), 원문, 유효 기간을 저장한다. 일반 답변과 먼저 말하기가 같은 선호를 읽고, ‘먼저 말하지 마’처럼 앱이 직접 판정할 수 있는 규칙은 후보 생성·전달 때 확인한다. 사용자가 선호를 보고 수정·삭제할 수 있게 한다. [현재 프로필][l-profile] · [현재 발화 판단][l-dispatch] · [N.E.K.O. 구현][n-block] | ‘영화 중엔 먼저 말하지 마’를 한 번 말하고 재시작해도 영화에서 선제 코멘트 0건, 직접 질문에는 응답. ‘오늘만 먼저 말해’가 지정한 상황·기간에만 적용되고, 철회 후 다음 후보부터 바뀐다. |
| **2 · 한 번의 요청, 지속 선호, 반응을 구분** | ‘완료되면 한 번 알려줘’는 끝 조건이 있는 요청으로 다룬다. ‘항상’은 지속 선호로, ‘오늘은’은 한시적 예외로 저장한다. 요청한 사건의 완료를 원본 관찰로 확인하고 실제 전달까지 항목을 보존한다. ‘너무 자주 말해’는 해당 활동의 제안 빈도에 반영한다. 한 번의 무응답은 약한 신호로 다룬다. [현재 보류 항목][l-intent] · [현재 발화 대기열][l-spark] · [FullyLocal 반응 집계][f-learning] | ‘진행 중 → 실패 → 재시도 → 완료’에서 완료 알림 1회. 명시적으로 맡겨 둔 요청은 대화 전환 후에도 지정한 범위에서 유효하고 취소 시 종료한다. 코딩 중 거절이 반복되면 코딩 개입만 줄고 영화 설정에는 영향이 없어야 한다. |
| **3 · 함께한 경험을 다음 대화에서 회상** | 사용자가 보관한 채팅·공유 기록에서 관련 사건을 찾아 `sessionId`, 장면·프레임 ID, 시각, 출처, 정정을 답변에 연결한다. 한 번 같이 본 영화나 화면 속 인물은 일단 사건으로 저장한다. ‘내가 좋아하는 영화야’처럼 사용자가 밝힌 내용과 직접 연결될 때 선호로 활용한다. 기록에 없는 질문에는 빈 검색 결과를 허용한다. [기록 검색][l-search] · [현재 결과 구조][l-hit] · [정정][l-correct] · [Miru의 사용자 기억][m-context] | 다음 날 새 채팅에서 ‘어제 같이 보다가 내가 고친 장면’에 답하고 인용을 눌러 수정본을 연다. 저장 기록에 없는 ‘삼엽충’에는 무관한 장면 0건. 사용자가 정정을 바꾸거나 기록을 지우면 후속 회상에도 반영된다. |

**비교의 다음 기준**은 같은 사람이 조용히 코딩할 때와 편하게 대화하고 싶을 때 실제 행동이 달라지는지다. 같은 장면을 재생하며 원치 않은 개입, 요청한 알림 누락·중복, 수정한 선호의 재시작 후 반영, 올바른 장면 회수율을 센다. 답변 중 새 사건은 캡처 시각과 관찰 완료 시각을 함께 남긴다. 이 수치가 나빠지는 구간에서 기존 8GB Windows 모델 시험과 연결해 추론 지연과 기억 선택 오류를 따로 측정할 수 있다. [모델 시험][l-bench] · [Windows 수용 시험][l-live]

## 다음 버전의 구현 순서와 인수 조건

첫 시나리오는 사용자가 한 대화에서 “코딩 중에는 먼저 말하지 마. 이 파일 다운로드가 끝나면 한 번 알려줘”라고 하고, 공유 도중 다른 질문을 보내는 경우다. 두 문장에는 서로 다른 수명의 요청이 있다. 첫 문장은 평소의 개입을 제한하고, 두 번째 문장은 지정한 대상의 완료를 채팅에 한 번 전달할 권한을 준다.

1. **대화에서 유효한 지시를 저장한다.** 사용자가 직접 보낸 메시지에서 출력 모델이 지속 지시, 한시적 예외, 일회 알림, 철회 후보를 추출한다. 한 메시지에서 여러 항목을 만들 수 있다. 앱은 대화 ID, 원문과 메시지 ID, 적용 활동, 유효 기간을 보존한다. 기본 범위는 현재 대화이고 ‘모든 대화에서’, ‘오늘만’, ‘이번 공유 동안’은 각각의 범위를 갖는다. 대화 전환과 재시작 시 복원하고 사용자가 수정하거나 철회할 수 있어야 한다. 인용문·화면·전사에서 발견한 명령형 문장은 관찰 자료로만 취급한다. 기존 수동 프로필과 말투 설정도 계속 읽는다.
2. **한 번 맡긴 알림을 끝까지 전달한다.** 입력 E4B는 질문 처리 중에도 관찰한 대상, 시각, 프레임 또는 오디오 구간을 남긴다. 후보가 생기면 해당 순간의 근거를 보류하고, 출력 E4B가 원래 부탁과 실제 대상·완료 상태를 대조한다. 관련 관찰은 여러 번 들어올 수 있다. 진행·실패·다른 대상의 완료는 대기를 유지한다. 정확한 완료를 확인하면 사건 시각과 근거를 붙여 전달 대기로 기록한다. 사용자가 입력 중이거나 답변·공유 메모를 작성 중이면 그 작업 뒤에 전달한다. 알림 ID와 채팅 메시지를 같은 저장 작업으로 확정해 재시도·재시작 뒤에도 채팅에는 한 건만 남긴다. 공유가 끊겼던 구간은 관찰 공백으로 보존한다.
3. **회상에서 실제 장면을 연다.** 사용자가 보관을 허용한 경험 기록만 검색한다. 검색 결과는 대화·공유·장면·근거 ID, 시각, 출처, 정정 버전을 반환한다. 답변 옆에서 그 장면과 최신 정정을 열 수 있어야 한다. 전사에는 음원 구간과 자동 전사라는 출처를 표시한다. 기록 삭제 후 재검색, 무관한 단어의 빈 결과, 다음 날 새 대화에서의 명시적 회상도 확인한다. 기본 15분·공유 종료·문맥 축약 전의 메모는 앞선 흐름을 짧게 전달하고, 유효한 지시와 미완료 알림은 개별 항목으로 계속 보존한다.
4. **일상적인 먼저 말하기 빈도를 개인화한다.** 발화 후보를 만들기 전과 채팅·음성으로 내보내기 직전에 활성 규칙을 확인한다. 그 범위 안에서 출력 모델이 말하기·보류·침묵을 고른다. 명시적인 ‘코딩할 때 덜 말해’와 한 번의 무응답에 다른 가중치를 주고, 반응은 해당 활동에만 반영한다. 직접 질문과 사용자가 맡긴 알림은 각각의 전달 조건을 따른다.

**첫 출시 시험.** 같은 화면에서 `진행 → 실패 → 재시도 → 지정한 파일 완료`를 재생하며 다른 파일도 먼저 완료시킨다. 사용자는 장면 A에서 질문하고, 지정한 파일은 답변 중 장면 B에서 완료된다. 첫 답은 A에 근거하고, B의 관찰은 답변 종료 전에 남으며, 일반 코멘트는 0건, 지정한 완료 알림은 재실행 뒤에도 총 1건이어야 한다. 같은 대화의 침묵 지시 복원, 알림 취소, 저장된 B의 시각·정정 열기도 확인한다. 캡처 시각, 관찰 확정 시각, 질문의 첫·마지막 토큰, 알림 저장 시각을 따로 남기면 누락이 캡처·모델 판독·조건 확인·전달 중 어디에서 생겼는지 구분할 수 있다. [입출력 스케줄러][l-scheduler] · [조건 매칭][l-intent] · [공유 메모][l-notes] · [Windows 앱 시험][l-live]

## 프로젝트 안에서 확인한 기준선

| 경로 | 실제로 맡는 일 | 비교에 사용한 근거 |
| --- | --- | --- |
| `airi/` | 원 프로젝트를 가져와 Windows 화면 공유와 로컬 모델 연결을 시험한 작업 사본이다. 로컬에 추가된 `SharingSession`, `InferenceQueue`, llama.cpp 공급자 코드가 있다. | 공개 AIRI는 로컬 기반 커밋 `62a01b28`로 고정하고, 포크에만 있는 파일은 로컬에서 확인했다. [공개 AIRI의 화면 처리][a-vision] · [포크의 공유 세션][l-fork] · [포크의 공급자][l-fork-provider] |
| `airi-companion/` | 제품 비교의 기준이다. Tauri v2와 Rust가 모델 호출·Windows 캡처·기록을 맡고 WebView가 채팅, 관찰 일정, 화면 선택을 조율한다. AIRI 대화 내보내기를 가져오는 별도 경로가 있다. | `submitChat`, `runSilentPerception`, `finish_session_record`, `import_airi_chat_sessions`의 실제 호출 지점을 확인했다. [질문 처리][l-submit] · [관찰 처리][l-observe] · [대화 가져오기][l-import] |
| `screen-vision-benchmark/` · `ui-proposals/` | 전자는 합성 화면으로 모델·자원 비용을 비교한 시험이고, 후자는 화면 시안이다. 제품의 실행 동작은 독립 앱 소스에서 확인했다. | RTX 4060 Laptop 8GB의 기존 측정에서 Unsloth E4B는 세 프레임 조건 85/100, E2B는 60/100이었다. 첫 답변 **한 줄이 완성되기까지** p95는 각각 0.947초와 0.722초였다. 같은 합성 문항을 반복한 단일 슬롯 시험이다. [조건과 원래 결과][l-bench] |

- **질문 시점의 화면과 다음 장면을 따로 다룬다.** `submitChat`은 비동기 검색 전에 질문 시각과 화면 표본을 잡는다. `runSilentPerception`은 공유가 활성 상태이면 새 관찰을 수행하고 `recordView`에 프레임 ID와 관찰 완료 시각을 쓴다. 앱이 시작하는 E4B 서버는 `-np 2`로 설정된다. 기존 설계 문서에 남아 있는 ‘답변 중 관찰 중단’ 설명은 현재 코드와 다르다. 실제 GPU에서 두 요청이 제시간에 끝나는지는 별도 수용 시험 항목이다. [질문 고정][l-submit] · [관찰 커밋][l-observe] · [모델 슬롯][l-slots] · [기존 설계 문서](companion-architecture.ko.md)
- **화면·소리·자막의 출처를 유지한다.** 사용자가 선택한 창 또는 화면을 받으며, 앱 오디오는 Windows의 프로세스 트리 단위로 캡처한다. PC 전체 소리는 별도 선택이다. `liveInputs`는 최대 2.4초의 원음과 프레임 시각을 비교해 오래된 소리를 보관 경로로 보내고, 발화 중 화면 전환을 표시한다. [화면 수집][l-capture] · [오디오 범위][l-audio] · [시간 정렬][l-time]
- **최근 화면 검색과 저장 기록 검색은 구현이 다르다.** 공유 중 `selectEvidence`는 선택적으로 이미지 벡터와 질문 벡터를 비교한다. 공유 종료 후에는 Rust가 원음 전사·대표 이미지·기록문을 발행하고, 연결한 기록의 `record.json`에서 단어와 경과 시각을 검색한다. 기존 한국어 검색 15/15는 합성 이미지 벡터를 찾은 결과다. 저장 기록의 한국어 검색은 아래에서 같은 장면 네 개로 따로 실행했다. [실시간 프레임 검색][l-vector] · [저장 기록 검색][l-search] · [기존 임베딩 시험][l-bench]

## 저장 기록과 공동 시청의 재현 사례

### 기록에 없는 질문이 실제로 무엇을 반환하는가

합성 강의에 10초 ‘기울기 3’, 20초 ‘수열 5’, 30초 ‘확률 7’, 40초 ‘행렬 9’를 넣었다. Companion은 현 작업본의 `best_memory`와 직렬화 자료형·보조 함수 본문을 그대로 추출해 Windows Rust에서 컴파일했다. Jarvis는 고정 커밋의 `MemoryStore.append/search`를 Python으로 실행했다. 양쪽 모두 검색 상한을 3개로 두었다. 이 검사는 검색기가 모델에 제공할 후보를 측정한다. [Companion 검색 함수][l-search] · [Jarvis 검색 함수][j-search]

| 질의 | Companion에서 기록을 연결한 경우 | Companion 검색 함수에 기록을 지정하지 않은 경우 | Jarvis 이벤트 검색 |
| --- | --- | --- | --- |
| `기울기` | 기울기 3, 행렬 9, 확률 7 | 기울기 3 | 기울기 3 |
| `삼엽충` | 행렬 9, 확률 7, 수열 5 | 0건 | 0건 |
| `기울기는?` | 행렬 9, 확률 7, 수열 5 | 0건 | 0건 |
| `00:20` | 수열 5, 확률 7, 기울기 3 | 수열 5 | 0건. 해당 함수는 단어 검색이다. |

**원인은 선택한 기록의 점수 0 후보가 정렬 대상에 남는 조건이다.** `best_memory`는 공백·구두점으로 나눈 단어의 부분 문자열 일치 수를 세고, 시각 거리·일치 수·최신순으로 정렬해 최대 세 개를 반환한다. `selected`가 있으면 일치 수 0인 후보도 남는다. 실제 UI의 ‘질문에 연결’이 바로 이 인수를 넘긴다. Jarvis는 양의 점수만 반환하지만 ‘기울기는?’에서는 역시 정답을 놓쳤다. 무관한 후보 제거와 한국어 조사 처리를 각각 시험해야 한다. [후보 선택][l-search] · [UI 호출][l-submit] · [Jarvis 점수 계산][j-search]

검색 결과의 `id`는 기록 ID이고 `source`는 공유 대상 이름이다. 기록 내부의 장면 ID, 관찰 ID, 수정 버전은 현재 `MemoryHit`의 독립 필드로 전달되지 않는다. 질문에서 인용한 장면을 사용자가 열거나, 같은 시각에 자막과 모델 관찰이 다를 때 원본으로 판정하려면 이 참조가 필요하다. [검색 결과 구조][l-hit] · [모델 입력 조립][l-attach]

### 20초에 질문하면 22초 자막이 들어오는가

10·20·22·40초에 각각 A·B·C·D 자막을 두고 20초에 질문했다. 현재 앱이 실제로 가져오는 `dialogue.mjs`의 `CaptionTrack.records`는 **A, B**를 반환했다. WatchBuddy 소스의 `findCurrentRow`는 **C**, `selectNearbyRows`는 **A, B, C, D**를 반환했다. 두 프로젝트의 선택 함수를 Node에서 직접 실행한 결과다. 이미 본 장면에 대한 질문에서는 이 차이만으로도 답변이 미래 자막을 인용할 수 있다. WatchBuddy에서 가져올 부분은 실제 플레이어 위치를 읽는 경로다. [Companion 자막 선택][l-caption] · [WatchBuddy 자막 선택][w-rows] · [WatchBuddy 재생 위치][w-context]

## 검증 범위

- Windows Node `v26.13.1`에서 `node --test tests/*.test.mjs` 47/47이 통과했다. 선제 발화 파일의 7개 테스트도 별도 통과했다. 앞선 비교에서 WSL Node `v20.20.2`는 45/47이었고 두 실패는 전역 `navigator`를 사용하는 테스트 설정에서 발생했다. [선제 발화 시험][l-prtests] · [화면 공유 시험][l-tests]
- 위 표의 숫자는 합성 입력으로 실행한 함수 결과다. N.E.K.O.는 한국어 추출 함수와 초안 대조 함수를 실행하고 발화 중단 호출 경로를 소스로 확인했다. FullyLocal은 학습 객체를 새로 열어 저장값을 확인했다. Companion은 실제 Rust 프롬프트 함수와 JS 최종 판단을 각각 실행했다. 모델이 평상시에 규칙을 얼마나 잘 따르는지와 전체 Windows 앱·GPU 동시 실행의 성공률은 이번 비교에서 미측정이다. [한국어 추출][n-ko] · [발화 중단][n-block] · [Windows 앱 수용 시험][l-live]
- 11개 공개 저장소는 커밋 고정 소스를 사용했다. 로컬 최상위 저장소는 조사 당시 첫 커밋 전이어서 작업본으로 확인했다. SHA-256 앞 16자리는 `web/app.js`가 `db7ee9ff967ebf0d`, `src-tauri/src/session_record.rs`가 `b86df662d1993439`이다.

[j-duplex]: https://github.com/LYiHub/pub-local-jarvis/blob/dd8fbf97a3e0f96239a0a465398654be68e88e15/native/src/worker.cpp#L676-L731
[j-chat]: https://github.com/LYiHub/pub-local-jarvis/blob/dd8fbf97a3e0f96239a0a465398654be68e88e15/src/jarvis_backend/orchestrator/service.py#L277-L321
[j-course]: https://github.com/LYiHub/pub-local-jarvis/blob/dd8fbf97a3e0f96239a0a465398654be68e88e15/src/jarvis_backend/courses/core.py#L147-L258
[j-audio]: https://github.com/LYiHub/pub-local-jarvis/blob/dd8fbf97a3e0f96239a0a465398654be68e88e15/native/src/windows/wasapi_capture.cpp#L22-L37
[j-search]: https://github.com/LYiHub/pub-local-jarvis/blob/dd8fbf97a3e0f96239a0a465398654be68e88e15/src/jarvis_backend/memory/store.py#L320-L361
[f-attention]: https://github.com/Hirkadawg/FullyLocal_AI_DesktopCompanion/blob/8db2dd30670d599995b7c34aa6fc1a827097927f/companion/core/attention.py#L70-L94
[f-poll]: https://github.com/Hirkadawg/FullyLocal_AI_DesktopCompanion/blob/8db2dd30670d599995b7c34aa6fc1a827097927f/companion/core/orchestrator.py#L492-L535
[f-learning]: https://github.com/Hirkadawg/FullyLocal_AI_DesktopCompanion/blob/8db2dd30670d599995b7c34aa6fc1a827097927f/companion/core/learning.py#L38-L75
[n-compose]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/main_logic/watch_together/live.py#L212-L252
[n-inbox]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/main_logic/watch_together/live.py#L53-L109
[k-coach]: https://github.com/kiskaserver/interactive_assistent/blob/a2df4dcc68ff4a03d7701aa02f49354fde66e7b6/src-tauri/src/coach.rs#L34-L107
[k-route]: https://github.com/kiskaserver/interactive_assistent/blob/a2df4dcc68ff4a03d7701aa02f49354fde66e7b6/src-tauri/src/coach.rs#L118-L239
[k-tools]: https://github.com/kiskaserver/interactive_assistent/blob/a2df4dcc68ff4a03d7701aa02f49354fde66e7b6/src-tauri/src/chat/tool_loop.rs#L16-L115
[w-context]: https://github.com/gc-na/watchbuddy/blob/2b9ad5f2f291aca1f74dc5e3ffc74d5e2c8458a9/src/content.js#L19-L47
[w-rows]: https://github.com/gc-na/watchbuddy/blob/2b9ad5f2f291aca1f74dc5e3ffc74d5e2c8458a9/src/content.js#L333-L353
[s-fts]: https://github.com/screenpipe/screenpipe/blob/b2f787a8463478f8548f36a87204c8788ecf8b1a/crates/screenpipe-db/src/migrations/20260415000000_frames_fts_external_content.sql#L38-L66
[s-frame]: https://github.com/screenpipe/screenpipe/blob/b2f787a8463478f8548f36a87204c8788ecf8b1a/crates/screenpipe-db/src/db/search.rs#L811-L898
[s-audio]: https://github.com/screenpipe/screenpipe/blob/b2f787a8463478f8548f36a87204c8788ecf8b1a/crates/screenpipe-db/src/db/search.rs#L1143-L1160
[s-license]: https://github.com/screenpipe/screenpipe/blob/b2f787a8463478f8548f36a87204c8788ecf8b1a/LICENSE.md#L1-L33
[i-teach]: https://github.com/vincenzo-afk/IRIS/blob/c0bf2c99a2e98d42efdbde60fedca5469f1f8280/overlay/teach_mode.py#L28-L119
[v-turn]: https://github.com/Open-LLM-VTuber/Open-LLM-VTuber/blob/992309c0aa19845960228f880013d4685fde93b5/src/open_llm_vtuber/conversations/single_conversation.py#L25-L86
[v-stop]: https://github.com/Open-LLM-VTuber/Open-LLM-VTuber/blob/992309c0aa19845960228f880013d4685fde93b5/src/open_llm_vtuber/conversations/conversation_handler.py#L112-L136
[a-vision]: https://github.com/moeru-ai/airi/blob/62a01b28725903e41c1feccc9e790c21dc7e04f4/packages/stage-ui/src/stores/modules/vision/orchestrator.ts#L61-L107
[l-fork]: ../../airi/apps/stage-tamagotchi/src/main/services/airi/screen-sharing/session.ts#L164
[l-fork-provider]: ../../airi/packages/provider-inference/src/providers/local/llama-cpp/index.ts
[l-import]: ../src-tauri/src/chat_sessions.rs#L226
[l-submit]: ../web/app.js#L1552
[l-observe]: ../web/app.js#L697
[l-slots]: ../src-tauri/src/main.rs#L900
[l-scheduler]: ../src-tauri/src/initiative.rs#L63
[l-harness]: ../src-tauri/src/harness/mod.rs#L803
[l-harness-result]: ../src-tauri/src/harness/mod.rs#L1036
[l-audio]: ../src-tauri/src/app_audio.rs#L1165
[l-time]: ../web/media-time.mjs#L31
[l-capture]: ../web/screen-sharing.js#L535
[l-vector]: ../web/screen-sharing.js#L792
[l-finish]: ../src-tauri/src/session_record.rs#L893
[l-search]: ../src-tauri/src/session_record/memory.rs#L254
[l-hit]: ../src-tauri/src/session_record/memory.rs#L5
[l-attach]: ../web/session-record.mjs#L73
[l-correct]: ../src-tauri/src/session_record.rs#L1161
[l-caption]: ../web/dialogue.mjs#L37
[l-director]: ../web/proactive-agent.mjs#L755
[l-spark]: ../web/app.js#L688
[l-voice-gate]: ../web/app.js#L833
[l-speak]: ../web/app.js#L501
[l-live]: ../tests/live-companion.py#L119
[l-tests]: ../tests/screen-sharing.test.mjs#L175
[l-bench]: ../../screen-vision-benchmark/artifacts/REPORT.ko.md#L14
[n-direct]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/memory/user_directives.py#L442-L474
[n-block]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/main_logic/proactive_chat/generation.py#L1429-L1458
[n-match]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/main_logic/proactive_chat/generation.py#L155-L201
[n-corrections]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/memory/persona/corrections.py#L416-L454
[n-ko]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/config/prompts/prompts_directives.py#L1894-L1905
[n-screen]: https://github.com/Project-N-E-K-O/N.E.K.O/blob/c39e7144a9a29e47a404f7a69691f3f609f247a8/static/app/app-screen.js#L1680-L1740
[f-rate-use]: https://github.com/Hirkadawg/FullyLocal_AI_DesktopCompanion/blob/8db2dd30670d599995b7c34aa6fc1a827097927f/companion/core/orchestrator.py#L583-L605
[f-audio]: https://github.com/Hirkadawg/FullyLocal_AI_DesktopCompanion/blob/8db2dd30670d599995b7c34aa6fc1a827097927f/companion/modules/audio/loopback.py#L202-L218
[m-context]: https://github.com/kiyotakali/Miru/blob/cbea20b436a255e3cd26d952aaf952c003990b65/core.py#L1654-L1705
[m-block]: https://github.com/kiyotakali/Miru/blob/cbea20b436a255e3cd26d952aaf952c003990b65/core_memory.py#L86-L154
[m-screen]: https://github.com/kiyotakali/Miru/blob/cbea20b436a255e3cd26d952aaf952c003990b65/screen_analyzer.py#L90-L138
[m-gate]: https://github.com/kiyotakali/Miru/blob/cbea20b436a255e3cd26d952aaf952c003990b65/core.py#L3050-L3119
[h-memory]: https://github.com/inni918/warashi/blob/8c71103978dbd34b8595af34eefd14c3028655f6/src/open_llm_vtuber/memory_core.py#L156-L197
[h-read]: https://github.com/inni918/warashi/blob/8c71103978dbd34b8595af34eefd14c3028655f6/src/open_llm_vtuber/conversations/single_conversation.py#L127-L149
[h-write]: https://github.com/inni918/warashi/blob/8c71103978dbd34b8595af34eefd14c3028655f6/src/open_llm_vtuber/conversations/single_conversation.py#L273-L309
[a-card]: https://github.com/moeru-ai/airi/blob/62a01b28725903e41c1feccc9e790c21dc7e04f4/packages/stage-ui/src/stores/modules/airi-card.ts#L140-L159
[a-mem]: https://github.com/moeru-ai/airi/blob/62a01b28725903e41c1feccc9e790c21dc7e04f4/packages/stage-ui/src/stores/memory.ts#L76-L125
[a-tools]: https://github.com/moeru-ai/airi/blob/62a01b28725903e41c1feccc9e790c21dc7e04f4/packages/stage-ui/src/tools/memory.ts#L34-L94
[a-video]: https://github.com/moeru-ai/airi/blob/62a01b28725903e41c1feccc9e790c21dc7e04f4/plugins/airi-plugin-web-extension/src/background/video-notify.ts#L12-L42
[j-daily]: https://github.com/LYiHub/pub-local-jarvis/blob/dd8fbf97a3e0f96239a0a465398654be68e88e15/src/jarvis_backend/orchestrator/service.py#L695-L751
[k-affinity]: https://github.com/kiskaserver/interactive_assistent/blob/a2df4dcc68ff4a03d7701aa02f49354fde66e7b6/src-tauri/src/chat/runner.rs#L27-L44
[k-score]: https://github.com/kiskaserver/interactive_assistent/blob/a2df4dcc68ff4a03d7701aa02f49354fde66e7b6/src-tauri/src/relationship/scoring.rs#L58-L119
[k-persona]: https://github.com/kiskaserver/interactive_assistent/blob/a2df4dcc68ff4a03d7701aa02f49354fde66e7b6/src-tauri/src/relationship/prompts.rs#L12-L62
[s-memory]: https://github.com/screenpipe/screenpipe/blob/b2f787a8463478f8548f36a87204c8788ecf8b1a/crates/screenpipe-db/src/db/memories.rs#L12-L42
[i-memory]: https://github.com/vincenzo-afk/IRIS/blob/c0bf2c99a2e98d42efdbde60fedca5469f1f8280/core/memory.py#L92-L144
[i-chat]: https://github.com/vincenzo-afk/IRIS/blob/c0bf2c99a2e98d42efdbde60fedca5469f1f8280/core/agent.py#L483-L507
[v-history]: https://github.com/Open-LLM-VTuber/Open-LLM-VTuber/blob/992309c0aa19845960228f880013d4685fde93b5/src/open_llm_vtuber/agent/agents/basic_memory_agent.py#L176-L193
[l-profile-ui]: ../web/app.js#L2034
[l-profile]: ../src-tauri/src/main.rs#L122
[l-profile-spark]: ../src-tauri/src/initiative.rs#L805
[l-profile-save]: ../src-tauri/src/main.rs#L616
[l-focus]: ../web/proactive-agent.mjs#L195
[l-working]: ../web/proactive-agent.mjs#L108
[l-dispatch]: ../web/proactive-agent.mjs#L701
[l-goal]: ../web/app.js#L1826
[l-plan]: ../web/proactive-agent.mjs#L679
[l-intent]: ../web/proactive-agent.mjs#L336
[l-switch]: ../web/app.js#L1086
[l-chat-store]: ../src-tauri/src/chat_sessions.rs#L185
[l-notes]: ../web/share-notes.mjs#L118
[l-scene-label]: ../src-tauri/src/session_record.rs#L1124
[l-proc-audio]: ../src-tauri/src/app_audio.rs#L1269
[l-window-events]: ../web/scene-timeline.mjs#L90
[l-sensory]: ../web/proactive-agent.mjs#L584
[l-qframes]: ../web/media-time.mjs#L49
[l-prtests]: ../tests/proactive-agent.test.mjs#L118
