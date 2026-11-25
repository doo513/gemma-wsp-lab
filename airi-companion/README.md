# AIRI Companion

A standalone Windows desktop app for chatting with the locally running llama.cpp model. It uses the chat and settings layout developed for this project, hosted in Tauri v2.

## Current behavior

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
- Uses separate E4B requests for observation and answers. The app-started llama.cpp server uses two slots. A question freezes its evidence at submission while new observations can commit during the streamed reply. Optional embedding and scene summaries yield to the live requests.
- Stops the selected display stream and the app-owned embedding server when sharing ends. A screen-model diagnostic uses a synthetic image and never captures the desktop.

During screen sharing, select an audio source and enable the audio toggle. Application loopback captures the selected process tree, which can include other tabs of the same browser. PC-wide audio requires selecting its dedicated option. Ending the share or closing a natively selected target window also stops its audio.

E4B can receive up to 2.4 seconds of recent WAV audio during an ongoing utterance. Images and speech carry capture times. Older audio remains available to the scene archive with its own interval, and the latest image can be interpreted immediately. The observation loop continues with **먼저 말하기** turned off.

If the model explicitly rejects native audio input, the same audio session can use the bundled multilingual whisper.cpp Small Q5_1 model on CPU. Detection starts in automatic language mode. Korean, English or Japanese can also be selected while live transcription is active. Speech recognition candidates keep their original intervals and source. Turning audio off clears its working memory and stops capture.

During a screen share, select a UTF-8 SRT or WebVTT file, enter the player's current position, and choose **이 시각부터 동기화**. At normal playback speed a question includes up to 12 captions from the preceding 15 seconds as evidence. After pausing or seeking in the external player, use the subtitle pause/sync controls.

## Saved sharing sessions

**대화 기록** opens conversation sessions and their saved share notes. The first session adopts the existing Companion conversation. **AIRI 대화 가져오기** accepts the original AIRI session export and brings in visible dialogue by session ID.

A share produces a text note in its conversation every 15 minutes. A period can also be sealed before trimming the model context or when the share ends. The output model writes a due note before starting the next answer. An answer already in progress finishes, and screen and audio observation continue during the write. Selecting another conversation ends the current share and associates its final note with the original conversation.

The session record contains the capture time, completion time, and the frame IDs or clip span used for the observation. While captured pixels stay identical, the app can advance the verified time on the same record. The audio observer timestamps its own WAV and listening notes. Confirmed overlap can link a note to an image. A question pins the capture cutoff at send time and can include a subsequently completed interpretation of earlier footage. Each responder receives current evidence and a bounded group of important records it has yet to read. A successful chat response acknowledges only IDs that survived context fitting and request routing. The proactive decision has an independent receipt. Important preview images expire when switching conversations or closing the app.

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

## Settings

Type **코딩 중에는 먼저 말하지 마. Atlas.zip 다운로드가 완료되면 한 번 알려줘.** to set a conversation rule and request a one-time notification. Start sharing the relevant window. While the companion answers a question, the observation slot can keep evidence of the requested event. The output slot checks the target and event against that evidence. A confirmed notification has one persisted chat message ID, including after restart.

Open **대화 기록 → 대화 지시·맡긴 알림** to inspect the original request, edit its scope or cancel it. The default scope is the current conversation. Users can explicitly select all conversations, today or this share. Ordinary proactive comments also offer activity-specific frequency controls. For shares saved with evidence, the source button under an answer opens the original frame and the latest scene correction.

During a screen share, **먼저 말하기** controls optional Korean comments. The app checks the evidence's age, recent comments, user activity, and the active watch goal. A new question takes priority on the answer slot. Spoken comments wait while shared dialogue is active.

Open **AI 모델 연결** from the chat title area. The server address, model id, and chat history are stored under Tauri's app config directory for `com.local.airi-companion`. The initial `9931` server remains owned by the process that started it.

## Agent tools

Only typed chat submissions enter the Rust agent harness. Observation, proactive comments, scene summaries and model diagnostics keep their original tool-free paths. The local model first classifies the typed request; the host intersects that classification with the configured capabilities. It supplies native function schemas, checks the returned tool name and arguments, executes the tool, and feeds the result back under its call ID. Turns have bounded rounds, output and runtime. Escape cancels an active chat request.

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
