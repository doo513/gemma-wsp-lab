# AIRI Companion

## 0.3.2 배포 기준과 실측 자료

| 자료 | 범위 |
|---|---|
| [0.2.1 기준선](docs/agent-runtime/2026-12-23-interim/README.md) | 실제 Chrome 라이브 31분, CS50 강의 16분 32초 |
| [0.3.0 장기 시험 및 0.3.1~0.3.2 재검증](docs/agent-runtime/2026-12-24-study/README.md) | 라이브와 강의 각각 31분, 고정 질문 14개, 수정판의 짧은 시연과 설명 구간 |
| [0.3.2 성능 감사와 재현 절차](docs/agent-runtime/2026-12-24-performance/README.md) | 응답 단계별 비용, 재생 시각 대비 지연, 4,097번째 기록 조회, 대화 1만 개 부하 시험 |

0.3.2의 자발적 화면 요청은 짧은 구간에서 확인했다. 두 영상 모두 31분씩 시험한 버전은 0.3.0이다. 장기 회상에는 세션당 최근 4,096건의 검색 한도가 있고, 오래된 전사가 디스크에 남아 있어도 기본 도구에서 보이지 않을 수 있다.

## 0.3.2 · 대화와 기억

- 채팅 상단 **＋ 새 대화**로 기존 기록을 남기고 빈 대화를 시작한다. 제목을 열면 최근 세션 목록과 이름 변경을 사용할 수 있다. 창 또는 Chrome 공유를 유지해도 새 회차로 구분한다.
- **기억 · 기록 → 세션 메모리**에서 회차별 관찰, 자막, 자동 전사, 도구 결과를 확인한다. 전사는 근사 시간이며 인식 오류가 있을 수 있다. 원본 이미지와 음성은 이 로그에 남기지 않는다. 세션 SQLite 파일은 기존 보관 정책(최종 변경 후 7일, 파일당 20MB)을 사용한다. 화면에는 최근 최대 4,096건이 나타난다.
- **장기 메모리**에서 직접 추가, 수정, 삭제, 후보 승인과 변경 기록을 관리한다. 대화 기록에서 직접 고른 후보나 선택 기능인 로컬 자동 추천은 승인 전에는 대화에 쓰지 않는다. 자동 추천은 기본 꺼짐이며 지원하는 로컬 두 슬롯 모델에서 일반 대화를 마치고 영상·작업 공유가 없을 때만 작동한다. 설정의 고정 메모는 별도다.
- **대화 기록**에는 실제 문답과 자동 평가·먼저 한 말 구분, 응답별 관찰 순번, 도구 실행 요약과 근거가 있다. 새 대화에는 이전 대화 이력이 자동으로 넘어가지 않는다. 현재 스레드의 메시지 비우기, 세션 기록 삭제, 승인 메모 삭제는 독립적이다. 다른 영역에 인용된 텍스트가 함께 삭제되지는 않는다.
- Windows 앱 데이터의 `com.local.airi-companion/library.sqlite3`에 대화와 장기 기억을 저장한다. 일반 SQLite 파일이므로 PC에 접근 가능한 사용자의 열람을 고려해야 한다. `memory/chat-*.sqlite3`는 세션 자료다. 예전 `chat-history-v2.json`은 첫 실행 때 이전 대화로 가져오고 원본은 그대로 둔다. 불확실한 예전 방송 기록은 새 회차에 병합하지 않는다.
- [설계 배경](docs/agent-runtime/memory-and-response.ko.md) · [0.3.0 실제 장기 시험과 패치 검증](docs/agent-runtime/2026-12-24-study/README.md)
- 일반 실행에는 자동 질문이 없다. 재평가할 때만 `airi-companion.exe --watch-study`로 실행하고 실제 확장과 연결한다. 영상·회차별 유효 시청 1·6·12·18·23·27·31분에 질문을 보낸다. `python scripts/analyze-watch-study.py --since <시작 Unix 밀리초> --out <로컬 결과 폴더>`로 자료를 읽는다. JSON 원본에는 관찰 및 평가 답변이 있으므로 공개 공유 전 확인한다.

## Local Agent

The shipped desktop app uses [the role-based runtime](src-tauri/src/agent/mod.rs) and [the platform session](web/companion-session.mjs). Live playback admits video samples. Ordinary videos provide timed metadata and captions. A current frame requires a matching one-use request from the app. Use the [0.2.0 extension](extension/README.md) with this build.

See [the Windows build and YouTube test report](docs/agent-runtime/windows-youtube.ko.md) for measured results, limitations and setup. The older notes below describe the original application.

## Earlier versions

A standalone Windows desktop app for chatting with the locally running llama.cpp model. Its compact Tauri v2 shell has a bottom composer, a collapsible messenger to its right and a separate settings surface. Drag the header or composer grip to move it. Set a local responder photo under **대화와 말투**; the default is a neutral profile icon.

## Historical behavior

- Opens directly into chat.
- Opens model connection settings from the chat window.
- Connects to a local OpenAI-compatible llama.cpp server. The initial endpoint is `http://127.0.0.1:9931/v1` and the initial model id is `unsloth/gemma-4-E4B-it-GGUF:Q4_K_M`.
- Sends Gemma 4 requests with template thinking disabled so the short interactive response is not consumed by a reasoning-only token budget.
- Can start the configured `llama.exe serve -hf` process on demand, stream its logs to the app log directory, and stop only the process it started.
- Places app-started llama.cpp processes in a Windows Job Object so Windows terminates those children if the app exits unexpectedly. A pre-existing external E4B server is never added to the job or terminated by the app.
- Streams responses into the chat and saves settings and chat history in the app's local configuration directory.
- If a server is already listening at the configured endpoint, it connects without taking ownership or stopping that server.
- Starts capture for the selected window or display. E4B examines one current image with a short previous observation. A scene change can supply two timestamped images in order. A confirmed observation is available to chat before a proactive comment is considered.
- In **사용자 화면 공유 → 관찰 범위와 공백**, inspect the last 30 seconds of the current or most recently saved source region. A 250 ms bin distinguishes received samples, inspected images, unchanged-pixel confirmation, a sampled video span, skipped work and unavailable capture. A checked image covers its sample, and a video span represents the input sent to the model. Cropping, changing sources or starting another share starts a new scope.
- Timestamp and coverage metadata is checkpointed locally per conversation, share and capture scope in one-minute blocks. Late observations fill the original bins. After an interrupted process the last saved checkpoint bounds the available history. [Chrome comparison procedure](../screen-vision-benchmark/README.md#chrome-observation-coverage)
- WebCodecs retains up to 30 seconds or 12 MiB of VP8 data locally. When the observer needs the middle of an action, it requests the matching short WebM clip (up to two adjoining blocks). Stopping sharing releases the buffer. EmbeddingGemma and MediaPipe can support older-scene search.
- For a video inside a browser, select **영상 본편 영역 지정** and drag across the player in the share preview. Subsequent video, question images and preview use that rectangle. Selecting **전체 창으로 복원** starts a fresh sequence from the full window.
- Keeps up to 30 seconds of recent frames and a 96 MiB keyframe budget. Low-resolution motion measurements are attached as evidence candidates alongside the captured images and time-stamped observations.
- Uses separate E4B requests for observation and answers. The app-started llama.cpp server uses two slots. A question freezes its evidence at submission while enabled Tier-1 observations can commit during the streamed reply. Optional embedding and scene summaries yield to the live requests.
- Stops the selected display stream and the app-owned embedding server when sharing ends. A screen-model diagnostic uses a synthetic image and never captures the desktop.

In **사용자 화면 공유**, select a window and press **공유 시작**. The native window handle and PID bind both the picture and the app audio. Application loopback includes the process tree, which can include other tabs of the same browser. Use the chat badge to mute or resume just that audio. Closing the panel keeps sharing active. Stopping the share or closing the selected window stops both. A monitor share starts silently; its separate PC audio switch enables system loopback.

E4B can receive up to 2.4 seconds of recent WAV audio during an ongoing utterance. Images and speech carry capture times. Older audio remains available to the scene archive with its own interval, and the latest image can be interpreted immediately. The observation loop continues with **먼저 말하기** turned off.

If the model explicitly rejects native audio input, the same audio session can use the bundled multilingual whisper.cpp Small Q5_1 model on CPU. Detection starts in automatic language mode. Korean, English or Japanese can also be selected while live transcription is active. Speech recognition candidates keep their original intervals and source. Turning audio off clears its working memory and stops capture.

During a screen share, select a UTF-8 SRT or WebVTT file, enter the player's current position, and choose **이 시각부터 동기화**. At normal playback speed a question includes up to 12 captions from the preceding 15 seconds as evidence. After pausing or seeking in the external player, use the subtitle pause/sync controls.

## Saved sharing sessions

**대화 기록** opens conversation sessions and their saved share notes. The first session adopts the existing Companion conversation. **AIRI 대화 가져오기** accepts the original AIRI session export and brings in visible dialogue by session ID.

A share produces a text note in its conversation every 15 minutes. A period can also be sealed before trimming the model context or when the share ends. The output model writes a due note before starting the next answer. An answer already in progress finishes, and screen and audio observation continue during the write. Selecting another conversation ends the current share and associates its final note with the original conversation.

The session record contains the capture time, completion time, and the frame IDs or clip span used for the observation. While captured pixels stay identical, the app can advance the verified time on the same record. The audio observer timestamps its own WAV and listening notes. Confirmed overlap can link a note to an image. A question pins the capture cutoff at send time and can include a subsequently completed interpretation of earlier footage. Chat uses recent completed observations. Proactive decisions can also receive a bounded group of unread records. A successful chat response acknowledges only IDs that survived context fitting and request routing. The proactive decision has an independent receipt. Important preview images expire when switching conversations or closing the app.

Enable **공유 종료 후 장면·전사 텍스트 저장** to export from that point in the share. Stopping the share seals the captured interval, runs CPU Whisper when audio was shared, and publishes `기록.md` and structured text under the app's local `screen-records/saved` directory. The report marks subtitles, speech recognition, and E4B observations by source. Temporary audio is cleaned up after publication. Earlier records can still open their saved images. A failed or interrupted draft can be retried from **저장한 기록**.

Choose **질문에 연결** on a saved record to give the next questions access to that session's word and elapsed-time search. The library also opens the record folder, saves a user correction for a specific scene, and deletes a selected record. Personal profile notes remain in the model settings.

## Build prerequisites

- Windows 10 1903 or later, Windows 11 recommended.
- Rust stable for `x86_64-pc-windows-msvc`.
- Visual Studio Build Tools with the MSVC C++ build tools and a Windows SDK.
- Microsoft Edge WebView2 Runtime.
- Node.js and npm for the Tauri CLI.
- A running local llama.cpp server that exposes `/v1/models` and `/v1/chat/completions`.

Install the frontend CLI and run the desktop app:

```powershell
npm install
npm run dev
```

Build the Windows installer:

```powershell
npm run build
```

The Windows build script uses an ASCII Cargo target directory under LocalAppData (AiriCompanionBuild), installs its private libclang build dependency if needed, and verifies the multilingual Small Q5_1 model against its SHA-256 before bundling it for offline use. The verified installer is copied to `src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/`. Python and the CMake component of Visual Studio Build Tools are build prerequisites.

The local model server can be started from the chat settings. The default executable is `llama.exe`, resolved through the Windows app execution alias or PATH. Set a full path there if llama.cpp is installed elsewhere. The app starts the configured model with the selected endpoint's loopback host and port; it never terminates a server it did not start.

Screen-model files are discovered from a sibling `screen-vision-benchmark/artifacts` directory when the app is built or run in this workspace. The settings screen stores their local paths. **화면 모델 연결 확인** tests generated image inputs, retrieval and MediaPipe classification. Conditional motion review uses WebView2's VP8 encoder and a video-capable llama.cpp with FFmpeg and FFprobe on its PATH. Ordinary observations use JPEG images. Embedding and decision scores support optional scene retrieval.

## Screen-sharing responses

The output harness selects a dedicated response policy when the chat turn belongs to the registered live share. In **설정 → AI 모델 역할 → 화면 공유 중 말투**, select the normal companion voice register, informal Korean, or polite Korean. The setting applies to replies, unsolicited comments and verified watch notifications during sharing.

Questions about a message or argument use the existing intent-routing call. The app can supply up to five distinct content excerpts (1,500 UTF-8 bytes in this selection) from visual facts, earlier relevant events, supplied captions and attributed listening notes. Capture times, the question cutoff and input receipts preserve provenance. Literal questions still request the specific fact. Ordinary shared replies stream with one short system policy in place of the general policy. Evidence, personal preferences and media still use context. The chat history contains the conversation instead of copies of the response policy.

An unsolicited shared comment needs a stored event. The existing draft review checks whether its contribution is grounded and useful, whether it repeats a point and whether it follows the selected register. Plain descriptions normally stay silent. An explicit briefing can report a relevant new fact.

## Settings

Type **코딩 중에는 먼저 말하지 마. Atlas.zip 다운로드가 완료되면 한 번 알려줘.** to set a conversation rule and request a one-time notification. Start sharing the relevant window. While the companion answers a question, the observation slot can keep evidence of the requested event. The output slot checks the target and event against that evidence. A confirmed notification has one persisted chat message ID, including after restart.

Open **대화 기록 → 대화 지시·맡긴 알림** to inspect the original request, edit its scope or cancel it. The default scope is the current conversation. Users can explicitly select all conversations, today or this share. Ordinary proactive comments also offer activity-specific frequency controls. For shares saved with evidence, the source button under an answer opens the original frame and the latest scene correction.

During a screen share, **먼저 말하기** controls optional Korean comments. The app checks the evidence's age, recent comments, user activity, and the active watch goal. A new question takes priority on the answer slot. Spoken comments wait while shared dialogue is active.

Open **설정 → 로컬 모델 연결** from the chat title bar. The server address, model id, and chat history are stored under Tauri's app config directory for `com.local.airi-companion`. The initial `9931` server remains owned by the process that started it.

## Agent tools

The response model receives the recent dialogue, current session instructions and brief observations already available at send time. It can answer or ask a question immediately. Enabled tools are optional. A tool call is validated and its result is fed back to the same conversation. Screen inspection uses the frame frozen at submission. Record retrieval and preference changes run when requested by the model or explicitly selected in the UI. In **설정 → 도구와 권한** the user can disable web, Edge and workspace tools within the host policy.

Only typed chat submissions enter the Rust agent harness. Observation, proactive comments, scene summaries and model diagnostics keep their original tool-free paths. The host offers the tools permitted by the current settings and host policy. The model can stream an ordinary reply or select a function. The host validates the name and arguments, executes an allowed call, and returns its result under the same call ID. Turns have bounded rounds, output and runtime. Escape cancels an active chat request.

The policy is read from `harness.json` beside `settings.json` at the beginning of each turn. Without a policy file only web/Edge capabilities are available. Example:

```json
{
  "workspace": "C:\\projects\\my-project",
  "web": true,
  "edge": true,
  "edits": true,
  "checks": {}
}
```

- Web search returns Bing RSS hits. Page reading extracts static public HTTPS text. Opening Bing in Edge reports the opened URL. These are separate capabilities.
- Project tools support literal search, text reads, Git status and unstaged diff. Source access excludes hidden directories and reparse points. A named check has an absolute executable and a fixed array of arguments in its policy. Configure checks only for trusted code: a test process runs with the Windows user's permissions.
- Edits return a before/after preview. Type `/apply edit-…` within 15 minutes to apply the exact proposal. Changing the file or workspace invalidates it.
- Type `/terminal` to open or inspect the Companion-owned interactive tmux session in Ubuntu-24.04. Type `/terminal <line>` to send a literal line and Enter to the foreground program. Use `/terminal` again to inspect later output, `/terminal --interrupt` for Ctrl+C, and `/terminal --close` to end that terminal. The same WSL session can survive closing Companion while WSL and tmux remain running. Input is accepted only from the chat composer; terminal output is transient and excluded from model history.

After source selection, screen sharing connects E4B. Enabling older-scene search also connects the embedding server. Chat becomes available as soon as E4B is ready. A proactive decision can preempt a background scene summary, and an interrupted summary remains pending.

### Tracing spontaneous comments

The observer records what it saw and may compare concrete before and after states. The output model judges proactive comments from those stored observations. A grounded retrospective comment can follow a camera cut within the capture deadline. Current-scene alerts still check the present source. Raw audio observations may use the spare output slot until a higher-priority answer or comment needs it.

On Windows the local decision trace is in `%LOCALAPPDATA%\com.local.airi-companion\logs\proactive.jsonl`. Its previous 1 MiB file is retained as `proactive.previous.jsonl`. Follow an event ID from `observation` to `end`. Each visual record reports its input kind, number of frames, capture time, inference request time and completion time. `responder_input` identifies the stored evidence sent for a proactive decision. Model choices, app deferrals and final outcomes have separate stages. A delivered comment links its saved message ID. `answer_input` includes the IDs that reached the successful chat request and the first text time. The trace stores decision metadata and short drafts. Raw media remains in the session buffers.

For a public HTTPS page, type a request such as `curl로 https://example.com 에 HEAD 요청해줘`. The harness can execute Windows curl with a validated URL and GET or HEAD and report the HTTP status. Custom headers, redirects and shell flags are not passed to this tool. For a general terminal request the agent can propose a one-line WSL bash command for its configured workspace. Only typing the displayed `/run cmd-…` within five minutes executes that proposal, once, as the Windows user's WSL account. This noninteractive command runs separately from the user-operated tmux terminal.
