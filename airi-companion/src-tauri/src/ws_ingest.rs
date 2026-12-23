//! Local WebSocket Ingest Server (`ws://127.0.0.1:9935`) for Browser MV3 Extension & Game Adapters.
//!
//! Security & Architecture Invariants:
//! 1. Loopback-only (`127.0.0.1:9935`) + strict HTTP Upgrade `Origin` validation:
//!    - Allows `chrome-extension://`, `extension://`, `moz-extension://`, or empty Origin (native adapters).
//!    - Rejects ALL `http://` / `https://` web origins with HTTP `403 Forbidden` (prevents CSWSH).
//! 2. Constant-time 256-bit persistent shared token authentication (`bridge-token.txt`) required via
//!    first-message `hello` handshake within 3 seconds before ANY packet is processed.
//! 3. Exclusive Input: when an authenticated extension connects and streams media, OS GDI 5 FPS capture
//!    (`VisualSensingState::stop_worker`) and OS WASAPI/Whisper (`AppAudio::stop_any_active`) are immediately
//!    stopped so resident RAM stays ~220–260 MB.
//! 4. Ad & Non-Watch Filtering: `is_ad == true` or non-watch URLs are dropped at Layer 2 before frames
//!    or captions ever enter `VisualSensingState`, `BeatLog`, or LLM requests.

use crate::{
    app_audio::{current_unix_ms, AppAudio},
    asr_router::{AsrFallbackMode, AsrRouterState},
    visual_sensing::VisualSensingState,
    AppState,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{ErrorResponse, Request, Response},
        http::StatusCode,
        Message,
    },
};

pub const WS_INGEST_ADDR: &str = "127.0.0.1:9935";
pub const WS_INGEST_URL: &str = "ws://127.0.0.1:9935/ingest";

// Live observation time is independent of the player's moving DVR origin.
// Only active intervals accrue. The raw player cursor is kept for study telemetry.
#[derive(Default)]
struct LiveClock {
    elapsed: u64,
    since: Option<u64>,
}

impl LiveClock {
    fn update(&mut self, now: u64, running: bool) -> u64 {
        if let Some(previous) = self.since {
            self.elapsed = self.elapsed.saturating_add(now.saturating_sub(previous));
        }
        self.since = running.then_some(now);
        self.elapsed.max(1)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IngestPacket {
    Hello {
        token: String,
        #[serde(default = "default_proto_ver", alias = "protocolVersion")]
        protocol_version: u32,
        #[serde(default)]
        client: String,
    },
    MediaState {
        #[serde(default)]
        site: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        channel: String,
        #[serde(default, alias = "isLive")]
        is_live: bool,
        #[serde(default, alias = "isAd")]
        is_ad: bool,
        #[serde(default)]
        paused: bool,
        #[serde(default)]
        seeked: Option<bool>,
        #[serde(default, alias = "positionMs")]
        position_ms: u64,
        #[serde(default, alias = "durationMs")]
        duration_ms: u64,
        #[serde(default = "default_rate", alias = "playbackRate")]
        playback_rate: f32,
    },
    CaptionOrChat {
        kind: String, // "caption" | "chat"
        text: String,
        #[serde(default)]
        author: Option<String>,
        #[serde(default, alias = "mediaPosMs")]
        media_pos_ms: Option<u64>,
        #[serde(default, alias = "wallMs")]
        wall_ms: u64,
    },
    VodIndex {
        #[serde(default, alias = "videoId")]
        video_id: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        channel: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        chapters: Vec<VodChapter>,
        #[serde(default)]
        segments: Vec<VodTranscriptSegment>,
        #[serde(default, alias = "wallMs")]
        wall_ms: u64,
    },
    VideoFrame {
        #[serde(default, alias="requestId")]
        request_id: String,
        #[serde(default, alias="videoId")]
        video_id: String,
        #[serde(alias = "jpegBase64")]
        jpeg_base64: String,
        #[serde(default)]
        width: u32,
        #[serde(default)]
        height: u32,
        #[serde(default, alias = "mediaPosMs")]
        media_pos_ms: Option<u64>,
        #[serde(default, alias = "wallMs")]
        wall_ms: u64,
        #[serde(default, alias = "sceneCut")]
        scene_cut: bool,
    },
    AudioPcm {
        #[serde(alias = "pcm16kBase64")]
        pcm16k_base64: String,
        #[serde(default, alias = "startMs")]
        start_ms: u64,
        #[serde(default, alias = "endMs")]
        end_ms: u64,
    },
    Ping {
        #[serde(default, alias = "tsMs")]
        ts_ms: u64,
    },
}

fn default_proto_ver() -> u32 {
    1
}
fn default_rate() -> f32 {
    1.0
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsIngestStatus {
    pub running: bool,
    pub listen_url: String,
    pub connected: bool,
    pub client: String,
    pub site: String,
    pub url: String,
    pub title: String,
    pub channel: String,
    pub is_live: bool,
    pub is_ad: bool,
    pub watchable: bool,
    pub paused: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub caption_active: bool,
    pub asr_mode: String,
    pub asr_active: bool,
    pub frames_received: u64,
    pub captions_received: u64,
    pub ads_filtered: u64,
    pub last_event_ms: u64,
}

impl Default for WsIngestStatus {
    fn default() -> Self {
        Self {
            running: false,
            listen_url: WS_INGEST_URL.into(),
            connected: false,
            client: String::new(),
            site: String::new(),
            url: String::new(),
            title: String::new(),
            channel: String::new(),
            is_live: false,
            is_ad: false,
            watchable: false,
            paused: true,
            position_ms: 0,
            duration_ms: 0,
            caption_active: false,
            asr_mode: "cloud".into(),
            asr_active: false,
            frames_received: 0,
            captions_received: 0,
            ads_filtered: 0,
            last_event_ms: 0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VodChapter {
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VodTranscriptSegment {
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsVodIndexEvent {
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub channel: String,
    pub description: String,
    pub chapters: Vec<VodChapter>,
    pub segments: Vec<VodTranscriptSegment>,
    pub wall_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsCaptionEvent {
    pub kind: String, // "caption" | "chat" | "asr"
    pub text: String,
    pub author: Option<String>,
    pub media_pos_ms: Option<u64>,
    pub wall_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsMediaEvent {
    pub player_ms: u64,
    pub seeked: bool,
    pub site: String,
    pub url: String,
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub is_live: bool,
    pub is_ad: bool,
    pub watchable: bool,
    pub is_shorts: bool,
    pub playback_status: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playback_gen: u64,
    pub jump: Option<String>,
    pub resumed: bool,
}

#[derive(Clone)]
pub struct WsIngestState {
    inner: Arc<WsIngestInner>,
}

struct FrameRequest {
    video_id: String,
    deadline: std::time::Instant,
    reply: tokio::sync::oneshot::Sender<crate::visual_sensing::StoredKeyframe>,
}

struct WsIngestInner {
    requests: Mutex<std::collections::HashMap<String, FrameRequest>>,
    token: RwLock<String>,
    token_path: Mutex<Option<PathBuf>>,
    status: Mutex<WsIngestStatus>,
    control_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
}

impl Default for WsIngestState {
    fn default() -> Self {
        Self {
            inner: Arc::new(WsIngestInner {
                token: RwLock::new(generate_bridge_token()),
                token_path: Mutex::new(None),
                status: Mutex::new(WsIngestStatus::default()),
                control_tx: Mutex::new(None),
                requests: Mutex::new(Default::default()),
            }),
        }
    }
}

/// Constant-time equality comparison for shared bridge tokens.
pub fn ct_token_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() || ab.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Strict CSWSH protection: rejects ALL `http://` and `https://` web page origins.
/// Allows Chrome/Edge/Firefox extensions (`chrome-extension://`, `extension://`, `moz-extension://`)
/// or native local tools with no Origin header (which still must pass the 256-bit `hello` token).
pub fn is_allowed_ws_origin(origin: Option<&str>) -> bool {
    let Some(raw) = origin.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("chrome-extension://")
        || lower.starts_with("extension://")
        || lower.starts_with("moz-extension://")
}

/// Determines whether `url` is an active watch/live video page rather than a homepage, feed, or search list.
pub fn is_watchable_url(site: &str, url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let site_lower = site.trim().to_ascii_lowercase();
    if site_lower.contains("youtube") || lower.contains("youtube.com") || lower.contains("youtu.be") {
        return lower.contains("/watch")
            || lower.contains("/live/")
            || lower.contains("/shorts/")
            || lower.contains("youtu.be/");
    }
    true
}

/// Extracts a deterministic episode/video identifier from a browser URL (e.g. YouTube `v=...` / `/shorts/<id>` / `/live/<id>`).
pub fn extract_video_id(url: &str) -> String {
    if let Ok(parsed) = reqwest::Url::parse(url) {
        if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
            let clean = v.trim();
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if segs.len() >= 2 && matches!(segs[0], "shorts" | "live" | "embed") {
            return segs[1].to_string();
        }
        if parsed.host_str().is_some_and(|h| h.ends_with("youtu.be")) && !segs.is_empty() {
            return segs[0].to_string();
        }
    }
    url.trim().to_string()
}

fn generate_bridge_token() -> String {
    let mut bytes = [0u8; 32];
    #[cfg(windows)]
    {
        use windows::Security::Cryptography::CryptographicBuffer;
        if let Ok(buf) = CryptographicBuffer::GenerateRandom(32) {
            let mut arr = windows::core::Array::<u8>::new();
            if CryptographicBuffer::CopyToByteArray(&buf, &mut arr).is_ok() && arr.len() >= 32 {
                bytes.copy_from_slice(&arr[..32]);
                return bytes.iter().map(|b| format!("{b:02x}")).collect();
            }
        }
    }
    // Fallback entropy mixer if WinRT RNG unavailable
    let mut seed = current_unix_ms()
        ^ (std::process::id() as u64).wrapping_mul(0x9e3779b97f4a7c15)
        ^ (&bytes as *const _ as u64);
    for b in &mut bytes {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *b = (seed & 0xff) as u8;
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl WsIngestState {
    pub fn init_token_file(&self, path: &Path) -> String {
        *self.inner.token_path.lock().unwrap() = Some(path.to_path_buf());
        if let Ok(existing) = fs::read_to_string(path) {
            let trimmed = existing.trim().to_string();
            if trimmed.len() >= 32 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                *self.inner.token.write().unwrap() = trimmed.clone();
                return trimmed;
            }
        }
        let fresh = generate_bridge_token();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, &fresh);
        *self.inner.token.write().unwrap() = fresh.clone();
        fresh
    }

    pub fn token(&self) -> String {
        self.inner.token.read().unwrap().clone()
    }

    pub fn rotate_token(&self) -> String {
        let fresh = generate_bridge_token();
        *self.inner.token.write().unwrap() = fresh.clone();
        if let Some(path) = self.inner.token_path.lock().unwrap().as_ref() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, &fresh);
        }
        // Disconnect any currently connected client so old token is immediately invalidated
        if let Some(tx) = self.inner.control_tx.lock().unwrap().take() {
            let _ = tx.send(json!({ "type": "disconnect", "reason": "token_rotated" }).to_string());
        }
        let mut st = self.inner.status.lock().unwrap();
        st.connected = false;
        fresh
    }

    pub fn status(&self) -> WsIngestStatus {
        self.inner.status.lock().unwrap().clone()
    }

    pub fn set_running(&self, running: bool, listen_url: String) {
        let mut st = self.inner.status.lock().unwrap();
        st.running = running;
        st.listen_url = listen_url;
    }

    /// A VOD image must correspond to an outstanding, single-use request for this video.
    pub async fn request_frame(&self, media_key:&str) -> Option<crate::visual_sensing::StoredKeyframe> {
        static SEQ:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
        let st=self.status();
        let video_id=extract_video_id(&st.url);
        if !st.connected || !st.watchable || st.is_ad || st.is_live || video_id.is_empty()
            || format!("video:{video_id}")!=media_key {return None}
        let request_id=format!("shot-{}",SEQ.fetch_add(1,std::sync::atomic::Ordering::Relaxed));
        let tx=self.inner.control_tx.lock().unwrap().clone()?;
        let (reply,rx)=tokio::sync::oneshot::channel();
        let timeout=Duration::from_secs(6);
        let request=FrameRequest{video_id:video_id.clone(),deadline:std::time::Instant::now()+timeout,reply};
        {
            let mut queue=self.inner.requests.lock().unwrap();
            queue.retain(|_,r| !r.reply.is_closed() && r.deadline>std::time::Instant::now());
            if queue.len()>=2{return None}
            queue.insert(request_id.clone(),request);
        }
        let sent=tx.send(json!({"type":"request_frame","videoId":video_id,"requestId":request_id}).to_string()).is_ok();
        let out=if sent {tokio::time::timeout(timeout,rx).await.ok().and_then(Result::ok)}else{None};
        self.inner.requests.lock().unwrap().remove(&request_id);
        out
    }

    fn send_control_audio(&self, enabled: bool) {
        if let Some(tx) = self.inner.control_tx.lock().unwrap().as_ref() {
            let _ = tx.send(
                json!({
                    "type": "control",
                    "audioCapture": enabled
                })
                .to_string(),
            );
        }
    }
}

/// Starts the background `ws://127.0.0.1:9935/ingest` server inside the Tauri Tokio runtime.
pub fn spawn_ws_server(app: AppHandle) {
    let ws_state = app.state::<WsIngestState>().inner().clone();
    tauri::async_runtime::spawn(async move {
        let listener = match TcpListener::bind(WS_INGEST_ADDR).await {
            Ok(l) => l,
            Err(_) => {
                ws_state.set_running(false, WS_INGEST_URL.into());
                return;
            }
        };
        ws_state.set_running(true, WS_INGEST_URL.into());
        let _ = app.emit("ws-ingest-status", ws_state.status());

        loop {
            let Ok((stream, _peer)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let app_clone = app.clone();
            tokio::spawn(async move {
                let ws_state = app_clone.state::<WsIngestState>().inner().clone();
                let visual = app_clone.state::<VisualSensingState>().inner();
                let audio = app_clone.state::<AppAudio>().inner();
                let asr = app_clone.state::<AsrRouterState>().inner();
                let app_state = app_clone.state::<AppState>().inner();
                let _ = handle_ws_connection(
                    stream,
                    ws_state,
                    visual,
                    audio,
                    asr,
                    Some(app_state),
                    Some(&app_clone),
                )
                .await;
            });
        }
    });
}

/// Core WebSocket connection handler (callable both in production Tauri runtime and headless Tokio tests).
pub async fn handle_ws_connection(
    stream: TcpStream,
    ws_state: WsIngestState,
    visual: &VisualSensingState,
    audio: &AppAudio,
    asr: &AsrRouterState,
    app_state: Option<&AppState>,
    app_handle: Option<&AppHandle>,
) -> Result<(), String> {
    let origin_check = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let origin = req
            .headers()
            .get("origin")
            .and_then(|v| v.to_str().ok());
        if !is_allowed_ws_origin(origin) {
            let err = Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Some("Forbidden WebSocket origin".into()))
                .unwrap();
            return Err(err);
        }
        Ok(resp)
    };

    let ws_stream = accept_hdr_async(stream, origin_check)
        .await
        .map_err(|e| format!("WS handshake rejected: {e}"))?;
    let (mut sink, mut source) = ws_stream.split();

    // Require authenticated `hello` packet within 3 seconds
    let auth_msg = tokio::time::timeout(Duration::from_secs(3), source.next())
        .await
        .map_err(|_| "WS 인증 시간 초과(3초)".to_string())?
        .ok_or_else(|| "WS 연결이 인증 전 종료됨".to_string())?
        .map_err(|e| format!("WS 읽기 오류: {e}"))?;

    let Message::Text(hello_txt) = auth_msg else {
        let _ = sink.close().await;
        return Err("첫 메시지는 JSON hello 패킷이어야 합니다.".into());
    };
    let Ok(IngestPacket::Hello {
        token,
        protocol_version: _,
        client,
    }) = serde_json::from_str::<IngestPacket>(&hello_txt)
    else {
        let _ = sink.close().await;
        return Err("유효하지 않은 hello 패킷입니다.".into());
    };

    let expected_token = ws_state.token();
    if !ct_token_eq(token.trim(), &expected_token) {
        let _ = sink
            .send(Message::Text(
                json!({ "type": "error", "code": "unauthorized" }).to_string(),
            ))
            .await;
        let _ = sink.close().await;
        return Err("브리지 토큰 인증 실패".into());
    }

    // Exclusive Input: immediately shut down OS GDI 5 FPS worker and OS WASAPI/Whisper!
    visual.reset();
    audio.stop_any_active();
    asr.reset();

    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<String>();
    if let Some(prev_tx) = ws_state.inner.control_tx.lock().unwrap().replace(ctrl_tx) {
        let _ = prev_tx.send(json!({ "type": "disconnect", "reason": "replaced_by_new_connection" }).to_string());
    }

    let client_label = if client.trim().is_empty() {
        "airi-ext-mv3".to_string()
    } else {
        client.trim().chars().take(48).collect()
    };
    {
        let mut st = ws_state.inner.status.lock().unwrap();
        st.connected = true;
        st.client = client_label;
        st.last_event_ms = current_unix_ms();
        if let Some(s) = app_state {
            st.asr_mode = AsrFallbackMode::from_setting(&s.settings.read().unwrap().asr_fallback_mode)
                .as_str()
                .into();
        }
    }
    let _ = sink
        .send(Message::Text(
            json!({ "type": "hello_ack", "ok": true, "exclusive": true }).to_string(),
        ))
        .await;
    if let Some(app) = app_handle {
        let _ = app.emit("ws-ingest-status", ws_state.status());
    }

    let mut last_video_id = String::new();
    let connected_at = std::time::Instant::now();
    let mut clock = LiveClock::default();

    loop {
        tokio::select! {
            Some(ctrl_json) = ctrl_rx.recv() => {
                if ctrl_json.contains("\"disconnect\"") {
                    let _ = sink.send(Message::Text(ctrl_json)).await;
                    let _ = sink.close().await;
                    break;
                }
                if sink.send(Message::Text(ctrl_json)).await.is_err() {
                    break;
                }
            }
            next_msg = source.next() => {
                let Some(Ok(msg)) = next_msg else {
                    break;
                };
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Ping(p) => {
                        let _ = sink.send(Message::Pong(p)).await;
                        continue;
                    }
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(packet) = serde_json::from_str::<IngestPacket>(&text) else {
                    continue;
                };
                let now_ms = current_unix_ms();

                match packet {
                    IngestPacket::Ping { ts_ms } => {
                        let _ = sink
                            .send(Message::Text(json!({ "type": "pong", "tsMs": ts_ms }).to_string()))
                            .await;
                    }
                    IngestPacket::Hello { .. } => {}
                    IngestPacket::MediaState {
                        site,
                        url,
                        title,
                        channel,
                        is_live,
                        is_ad,
                        paused,
                        seeked,
                        position_ms,
                        duration_ms,
                        playback_rate: _,
                    } => {
                        let privacy_blocked = crate::desktop_observer::is_sensitive_privacy_context(&url, &title);
                        let watchable = is_watchable_url(&site, &url) && !privacy_blocked;
                        let video_id = extract_video_id(&url);
                        if watchable && !is_ad && !video_id.is_empty() && video_id != last_video_id {
                            clock = LiveClock::default();
                            ws_state.inner.requests.lock().unwrap().clear();
                            last_video_id = video_id.clone();
                            asr.reset();
                            audio.clear_external_transcripts();
                        }

                        let asr_mode = app_state
                            .map(|s| AsrFallbackMode::from_setting(&s.settings.read().unwrap().asr_fallback_mode))
                            .unwrap_or(AsrFallbackMode::Cloud);
                        let is_playing = watchable && !paused && !is_ad;
                        if seeked==Some(true) || is_ad || !watchable {ws_state.inner.requests.lock().unwrap().clear();}
                        let (want_audio, asr_changed) =
                            asr.evaluate_media_state(is_playing && is_live, is_ad, asr_mode, now_ms);
                        if asr_changed {
                            ws_state.send_control_audio(want_audio);
                        }

                        let player_ms = position_ms;
                        let elapsed = clock.update(connected_at.elapsed().as_millis() as u64, is_playing && is_live);
                        let position_ms = if is_live { elapsed } else { player_ms };
                        let duration_ms = if is_live { 0 } else { duration_ms };
                        let (playback_gen, jump, resumed) = if watchable && !is_ad {
                            visual.sync_player_state(
                                &video_id,
                                position_ms,
                                duration_ms,
                                is_playing,
                                now_ms,
                                if is_live { Some(false) } else { seeked },
                            )
                        } else {
                            (1, None, false)
                        };

                        {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            st.site = site.clone();
                            st.url = url.clone();
                            st.title = title.clone();
                            st.channel = channel.clone();
                            st.is_live = is_live;
                            st.is_ad = is_ad;
                            st.watchable = watchable;
                            st.paused = paused;
                            st.position_ms = position_ms;
                            st.duration_ms = duration_ms;
                            st.caption_active = asr.has_recent_captions(now_ms);
                            st.asr_mode = asr_mode.as_str().into();
                            st.asr_active = want_audio;
                            st.last_event_ms = now_ms;
                            if is_ad || !watchable {
                                st.ads_filtered += 1;
                            }
                        }

                        if let Some(app) = app_handle {
                            let is_shorts = url.contains("/shorts/")
                                || (duration_ms > 0 && duration_ms <= 75_000);
                            let _ = app.emit(
                                "ws-ingest-media",
                                WsMediaEvent {
                                    player_ms,
                                    seeked:seeked.unwrap_or(false),
                                    site,
                                    url,
                                    video_id,
                                    title,
                                    artist: channel,
                                    is_live,
                                    is_ad,
                                    watchable,
                                    is_shorts,
                                    playback_status: if paused || is_ad || !watchable {
                                        "paused".into()
                                    } else {
                                        "playing".into()
                                    },
                                    position_ms,
                                    duration_ms,
                                    playback_gen,
                                    jump,
                                    resumed,
                                },
                            );
                            let _ = app.emit("ws-ingest-status", ws_state.status());
                        }
                    }
                    IngestPacket::CaptionOrChat {
                        kind,
                        text,
                        author,
                        media_pos_ms,
                        wall_ms,
                    } => {
                        let (blocked, cur_pos, live) = {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            let block = st.is_ad || !st.watchable;
                            if block {
                                st.ads_filtered += 1;
                            } else {
                                st.captions_received += 1;
                                st.last_event_ms = now_ms;
                            }
                            (block, st.position_ms, st.is_live)
                        };
                        if blocked {
                            continue;
                        }
                        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        if clean.chars().count() < 2 {
                            continue;
                        }
                        let eff_wall = if wall_ms > 0 { wall_ms } else { now_ms };
                        let eff_pos = if live { Some(cur_pos) } else { media_pos_ms.or(Some(cur_pos)) };
                        let is_caption = kind.eq_ignore_ascii_case("caption");
                        if is_caption {
                            let turned_off = asr.note_caption(now_ms);
                            if turned_off {
                                ws_state.send_control_audio(false);
                            }
                            let mut st = ws_state.inner.status.lock().unwrap();
                            st.caption_active = true;
                            st.asr_active = false;
                            // Strictly keep viewer live chat OUT of `search_transcript`!
                            audio.push_external_transcript_line(eff_wall, &clean);
                        }
                        if let Some(app) = app_handle {
                            let _ = app.emit(
                                "ws-ingest-caption",
                                WsCaptionEvent {
                                    kind: if is_caption { "caption".into() } else { "chat".into() },
                                    text: clean,
                                    author,
                                    media_pos_ms: eff_pos,
                                    wall_ms: eff_wall,
                                },
                            );
                        }
                    }
                    IngestPacket::VodIndex {
                        video_id,
                        url,
                        title,
                        channel,
                        description,
                        chapters,
                        segments,
                        wall_ms,
                    } => {
                        let privacy_blocked =
                            crate::desktop_observer::is_sensitive_privacy_context(&url, &title);
                        let (is_ad, cur_watchable) = {
                            let st = ws_state.inner.status.lock().unwrap();
                            (st.is_ad, st.watchable)
                        };
                        if privacy_blocked || is_ad || (!url.is_empty() && !is_watchable_url("", &url)) || (url.is_empty() && !cur_watchable) {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            st.ads_filtered += 1;
                            continue;
                        }
                        let clean_desc: String = description
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(600)
                            .collect();
                        let clean_chapters: Vec<VodChapter> = chapters
                            .into_iter()
                            .filter_map(|c| {
                                let t: String = c
                                    .title
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .chars()
                                    .take(80)
                                    .collect();
                                (!t.is_empty()).then_some(VodChapter {
                                    start_ms: c.start_ms,
                                    title: t,
                                })
                            })
                            .take(40)
                            .collect();
                        let clean_segments: Vec<VodTranscriptSegment> = segments
                            .into_iter()
                            .filter_map(|s| {
                                let t: String = s
                                    .text
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .chars()
                                    .take(180)
                                    .collect();
                                (t.chars().count() >= 2).then_some(VodTranscriptSegment {
                                    start_ms: s.start_ms,
                                    text: t,
                                })
                            })
                            .take(8000)
                            .collect();
                        if !clean_segments.is_empty() {
                            let turned_off = asr.note_caption(now_ms);
                            if turned_off {
                                ws_state.send_control_audio(false);
                            }
                            let mut st = ws_state.inner.status.lock().unwrap();
                            st.caption_active = true;
                            st.asr_active = false;
                            st.last_event_ms = now_ms;
                        }
                        if let Some(app) = app_handle {
                            let _ = app.emit(
                                "ws-ingest-vod-index",
                                WsVodIndexEvent {
                                    video_id: if video_id.trim().is_empty() {
                                        extract_video_id(&url)
                                    } else {
                                        video_id.trim().to_string()
                                    },
                                    url,
                                    title,
                                    channel,
                                    description: clean_desc,
                                    chapters: clean_chapters,
                                    segments: clean_segments,
                                    wall_ms: if wall_ms > 0 { wall_ms } else { now_ms },
                                },
                            );
                        }
                    }
                    IngestPacket::VideoFrame {
                        request_id, video_id,
                        jpeg_base64,
                        width,
                        height,
                        media_pos_ms,
                        wall_ms,
                        scene_cut,
                    } => {
                        let (blocked, title, fallback_pos, live) = {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            let block = st.is_ad || !st.watchable;
                            if block {
                                st.ads_filtered += 1;
                            }
                            (block, st.title.clone(), st.position_ms,st.is_live)
                        };
                        if blocked {
                            continue;
                        }
                        if !video_id.is_empty() && video_id!=last_video_id {continue}
                        let demand=if !live {
                            let Some(request)=ws_state.inner.requests.lock().unwrap().remove(&request_id) else {continue};
                            if request.reply.is_closed() || request.video_id!=last_video_id || video_id!=last_video_id ||
                                request.deadline<=std::time::Instant::now() {continue}
                            Some(request)
                        }else{
                            if !request_id.is_empty(){continue}
                            None
                        };
                        let eff_pos = if live { None } else { media_pos_ms.or((fallback_pos>0).then_some(fallback_pos)) };
                        if visual
                            .ingest_external_frame(
                                &jpeg_base64,
                                width,
                                height,
                                eff_pos,
                                if wall_ms > 0 { wall_ms } else { now_ms },
                                scene_cut || demand.is_some(),
                                if title.is_empty() { None } else { Some(title.as_str()) },
                            )
                            .is_ok()
                        {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            st.frames_received += 1;
                            st.last_event_ms = now_ms;
                            drop(st);
                            if let Some(r)=demand {
                                if let Some(frame)=visual.current_at_question(u64::MAX) { let _=r.reply.send(frame); }
                            }
                        }
                    }
                    IngestPacket::AudioPcm {
                        pcm16k_base64,
                        start_ms,
                        end_ms,
                    } => {
                        let (blocked, cur_pos) = {
                            let st = ws_state.inner.status.lock().unwrap();
                            (st.is_ad || !st.watchable || st.paused, st.position_ms)
                        };
                        if blocked {
                            continue;
                        }
                        if let Some(state_ref) = app_state {
                            let settings = state_ref.settings.read().unwrap().clone();
                            if let Ok(Some(transcript)) = asr
                                .ingest_audio_pcm(
                                    app_handle,
                                    &state_ref.client,
                                    &settings,
                                    &pcm16k_base64,
                                    start_ms,
                                    if end_ms > 0 { end_ms } else { now_ms },
                                )
                                .await
                            {
                                audio.push_external_transcript_line(now_ms, &transcript);
                                {
                                    let mut st = ws_state.inner.status.lock().unwrap();
                                    st.captions_received += 1;
                                    st.last_event_ms = now_ms;
                                }
                                if let Some(app) = app_handle {
                                    let _ = app.emit(
                                        "ws-ingest-caption",
                                        WsCaptionEvent {
                                            kind: "asr".into(),
                                            text: transcript,
                                            author: None,
                                            media_pos_ms: if cur_pos > 0 { Some(cur_pos) } else { None },
                                            wall_ms: now_ms,
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Clean disconnect
    ws_state.inner.requests.lock().unwrap().clear();
    *ws_state.inner.control_tx.lock().unwrap() = None;
    asr.reset();
    {
        let mut st = ws_state.inner.status.lock().unwrap();
        st.connected = false;
        st.asr_active = false;
        st.caption_active = false;
    }
    if let Some(app) = app_handle {
        let _ = app.emit("ws-ingest-status", ws_state.status());
    }
    Ok(())
}

#[tauri::command]
pub fn ws_ingest_status(ws: State<'_, WsIngestState>) -> WsIngestStatus {
    ws.status()
}

#[tauri::command]
pub fn get_bridge_token(ws: State<'_, WsIngestState>) -> String {
    ws.token()
}

#[tauri::command]
pub fn rotate_bridge_token(ws: State<'_, WsIngestState>) -> String {
    ws.rotate_token()
}

#[cfg(test)]
mod tests {
    #[test]
    fn elapsed_live_clock_excludes_ads_and_pause() {
        let mut clock=super::LiveClock::default();
        assert_eq!(clock.update(12_000,true),1);
        assert_eq!(clock.update(72_000,true),60_000);
        assert_eq!(clock.update(130_000,false),118_000);
        assert_eq!(clock.update(145_000,false),118_000);
        assert_eq!(clock.update(180_000,true),118_000);
        assert_eq!(clock.update(183_000,true),121_000);
    }
    use super::*;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::client::IntoClientRequest,
    };

    const VALID_TINY_JPEG_B64: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AVN//2Q==";

    #[test]
    fn enforces_origin_and_watchable_url_boundaries() {
        assert!(is_allowed_ws_origin(Some("chrome-extension://abcdefghijklmnop")));
        assert!(is_allowed_ws_origin(Some("extension://edge-ext-id")));
        assert!(is_allowed_ws_origin(None));
        assert!(!is_allowed_ws_origin(Some("https://evil.example.com")));
        assert!(!is_allowed_ws_origin(Some("http://localhost:3000")));

        assert!(is_watchable_url("youtube", "https://www.youtube.com/watch?v=abc123XYZ"));
        assert!(is_watchable_url("youtube", "https://www.youtube.com/live/live999"));
        assert!(is_watchable_url("youtube", "https://www.youtube.com/shorts/short888"));
        assert!(!is_watchable_url("youtube", "https://www.youtube.com/"));
        assert!(!is_watchable_url("youtube", "https://www.youtube.com/feed/subscriptions"));
        assert!(!is_watchable_url("youtube", "https://www.youtube.com/results?search_query=ai"));

        assert_eq!(extract_video_id("https://www.youtube.com/watch?v=IsHv2WVAPVw&t=12s"), "IsHv2WVAPVw");
        assert_eq!(extract_video_id("https://www.youtube.com/shorts/oNvzYXsY5Rw"), "oNvzYXsY5Rw");
    }

    #[tokio::test]
    async fn vod_requires_a_matching_one_use_request_even_when_captions_are_absent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let bridge=WsIngestState::default();
        let server_bridge=bridge.clone();
        let server=tokio::spawn(async move {
            let (stream,_)=listener.accept().await.unwrap();
            let _=handle_ws_connection(stream,server_bridge,&VisualSensingState::default(),&AppAudio::default(),
                &AsrRouterState::default(),None,None).await;
        });
        let (mut client,_)=connect_async(format!("ws://{addr}/ingest")).await.unwrap();
        client.send(Message::Text(json!({"type":"hello","token":bridge.token()}).to_string())).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("hello_ack"));
        client.send(Message::Text(json!({"type":"media_state","site":"youtube",
            "url":"https://www.youtube.com/watch?v=sample","title":"LIVE replay","isLive":false,
            "durationMs":90000,"positionMs":42000}).to_string())).await.unwrap();
        let shot=|id:&str|Message::Text(json!({"type":"video_frame","videoId":"sample",
            "jpegBase64":VALID_TINY_JPEG_B64,"requestId":id,"width":512,"height":288}).to_string());
        client.send(shot("")).await.unwrap();
        client.send(shot("unknown")).await.unwrap();
        client.send(Message::Text(json!({"type":"ping"}).to_string())).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
        assert_eq!(bridge.status().frames_received,0);
        let b=bridge.clone();
        let job=tokio::spawn(async move{b.request_frame("video:sample").await});
        let msg=tokio::time::timeout(Duration::from_secs(2),client.next()).await.unwrap().unwrap().unwrap();
        let request:serde_json::Value=serde_json::from_str(&msg.to_string()).unwrap();
        let id=request["requestId"].as_str().unwrap();
        client.send(shot(id)).await.unwrap();
        assert!(job.await.unwrap().is_some());
        client.send(shot(id)).await.unwrap();
        client.send(Message::Text(json!({"type":"ping"}).to_string())).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
        assert_eq!(bridge.status().frames_received,1);
        client.close(None).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn ws_server_rejects_web_origin_and_bad_token_and_ingests_frames_with_ad_filtering() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_state = WsIngestState::default();
        let valid_token = ws_state.token();
        let visual = Arc::new(VisualSensingState::default());
        let audio = Arc::new(AppAudio::default());
        let asr = Arc::new(AsrRouterState::default());

        let srv_ws = ws_state.clone();
        let srv_vis = visual.clone();
        let srv_aud = audio.clone();
        let srv_asr = asr.clone();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = handle_ws_connection(
                    stream,
                    srv_ws.clone(),
                    &srv_vis,
                    &srv_aud,
                    &srv_asr,
                    None,
                    None,
                )
                .await;
            }
        });

        // 1) Malicious web origin MUST be rejected with HTTP 403
        let mut bad_origin_req = format!("ws://{addr}/ingest").into_client_request().unwrap();
        bad_origin_req
            .headers_mut()
            .insert("Origin", "https://evil.example.com".parse().unwrap());
        assert!(connect_async(bad_origin_req).await.is_err());

        // 2) Extension origin with WRONG token MUST receive unauthorized & close
        let mut bad_tok_req = format!("ws://{addr}/ingest").into_client_request().unwrap();
        bad_tok_req
            .headers_mut()
            .insert("Origin", "chrome-extension://testext123".parse().unwrap());
        let (mut bad_ws, _) = connect_async(bad_tok_req).await.unwrap();
        bad_ws
            .send(Message::Text(
                json!({ "type": "hello", "token": "wrong-token", "client": "test" }).to_string(),
            ))
            .await
            .unwrap();
        let err_reply = bad_ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(err_reply.contains("unauthorized"));

        // 3) Valid extension origin + valid token -> ingests watch frame + caption, filters ad frame!
        let mut ok_req = format!("ws://{addr}/ingest").into_client_request().unwrap();
        ok_req
            .headers_mut()
            .insert("Origin", "chrome-extension://testext123".parse().unwrap());
        let (mut ok_ws, _) = connect_async(ok_req).await.unwrap();
        ok_ws
            .send(Message::Text(
                json!({ "type": "hello", "token": valid_token, "client": "airi-ext-test" }).to_string(),
            ))
            .await
            .unwrap();
        let ack = ok_ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(ack.contains("hello_ack"));

        // Send watch media_state + valid JPEG frame at 00:42 + clean caption
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "media_state",
                    "site": "youtube",
                    "url": "https://www.youtube.com/watch?v=IsHv2WVAPVw",
                    "title": "앤트로픽 인사이트",
                    "channel": "AI 비밀무기",
                    "isLive": true,
                    "isAd": false,
                    "paused": false,
                    "positionMs": 42_000,
                    "durationMs": 600_000,
                    "playbackRate": 1.0
                })
                .to_string(),
            ))
            .await
            .unwrap();
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "video_frame",
                    "jpegBase64": VALID_TINY_JPEG_B64,
                    "width": 1024,
                    "height": 576,
                    "mediaPosMs": 42_000,
                    "wallMs": 100_000,
                    "sceneCut": true
                })
                .to_string(),
            ))
            .await
            .unwrap();
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "caption_or_chat",
                    "kind": "caption",
                    "text": "야코비안 추측의 반례를 발견했습니다",
                    "mediaPosMs": 42_000,
                    "wallMs": 100_000
                })
                .to_string(),
            ))
            .await
            .unwrap();
        // Send noisy viewer live chat -> MUST NOT enter `search_transcript_lines`!
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "caption_or_chat",
                    "kind": "chat",
                    "author": "spammer",
                    "text": "시청자 채팅 도배 텍스트",
                    "mediaPosMs": 43_000,
                    "wallMs": 101_000
                })
                .to_string(),
            ))
            .await
            .unwrap();

        // Switch to AD -> frame & caption MUST be dropped!
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "media_state",
                    "site": "youtube",
                    "url": "https://www.youtube.com/watch?v=IsHv2WVAPVw",
                    "title": "광고",
                    "channel": "AD",
                    "isLive": false,
                    "isAd": true,
                    "paused": false,
                    "positionMs": 5_000,
                    "durationMs": 15_000
                })
                .to_string(),
            ))
            .await
            .unwrap();
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "video_frame",
                    "jpegBase64": VALID_TINY_JPEG_B64,
                    "width": 1024,
                    "height": 576,
                    "mediaPosMs": 5_000,
                    "wallMs": 105_000,
                    "sceneCut": true
                })
                .to_string(),
            ))
            .await
            .unwrap();
        ok_ws
            .send(Message::Text(
                json!({
                    "type": "caption_or_chat",
                    "kind": "caption",
                    "text": "지금 할인 쿠폰 받으세요",
                    "mediaPosMs": 5_000,
                    "wallMs": 105_000
                })
                .to_string(),
            ))
            .await
            .unwrap();

        ok_ws.close(None).await.unwrap();
        server.await.unwrap();

        // Live time starts at connection. An unrelated player time (42 s) is not our session clock.
        let found = visual.select_frame_near_timestamp(0, 1);
        assert_eq!(found.status, crate::visual_sensing::EvidenceStatus::Found);
        assert_eq!(found.selected.len(), 1);
        assert_eq!(found.selected[0].frame.at_ms,100_000);
        assert!(found.selected[0].frame.media_position_ms.unwrap()<1_000);
        assert_eq!(visual.select_frame_near_timestamp(42,1).status,crate::visual_sensing::EvidenceStatus::NotFound);

        // Clean caption searchable via `search_transcript_lines` with 0 MB local Whisper,
        // while BOTH ad caption AND viewer live chat spam are strictly excluded!
        let cap_hits = audio.search_transcript_lines(None, "야코비안", 5);
        assert_eq!(cap_hits.len(), 1);
        assert!(cap_hits[0].1.contains("야코비안 추측"));
        assert!(audio.search_transcript_lines(None, "할인 쿠폰", 5).is_empty());
        assert!(audio.search_transcript_lines(None, "도배 텍스트", 5).is_empty());

        let st = ws_state.status();
        assert_eq!(st.frames_received, 1);
        assert_eq!(st.captions_received, 2);
        assert!(st.ads_filtered >= 2);
    }
}
