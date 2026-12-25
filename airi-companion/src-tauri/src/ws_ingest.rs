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

mod wire;
mod audience;
#[cfg(test)]
mod browser_test;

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
        #[serde(default, alias="bridgeVersion")]
        bridge_version: String,
        #[serde(default, alias="shareId")]
        share_id: String,
        #[serde(default,alias="adaptiveVod")]
        adaptive_vod: bool,
    },
    LiveChat {
        #[serde(alias="videoId")]
        video_id:String,
        #[serde(alias="frameEpoch")]
        frame_epoch:u64,
        lines:Vec<audience::Line>,
        #[serde(default)]
        dropped:u64,
    },
    MediaState {
        #[serde(default,alias="chatReady")]
        chat_ready:bool,
        #[serde(default,alias="chatState")]
        chat_state:String,
        #[serde(default,alias="chatStats")]
        chat_stats:audience::ChatStats,
        #[serde(default,alias="audioTrack")]
        audio_track:bool,
        #[serde(default,alias="audioContext")]
        audio_context:String,
        #[serde(default,alias="adaptiveVod")]
        adaptive_vod: bool,
        #[serde(default, alias="videoId")]
        video_id: String,
        #[serde(default, alias="frameEpoch")]
        frame_epoch: u64,
        #[serde(default)]
        chapter: Option<String>,
        #[serde(default,alias="domPatch")]
        dom_patch: bool,
        #[serde(default)]
        site: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        channel: Option<String>,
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
        #[serde(default = "legacy_player_ready", alias = "playerReady")]
        player_ready: bool,
        #[serde(default = "default_rate", alias = "playbackRate")]
        playback_rate: f32,
    },
    CaptionOrChat {
        #[serde(default,alias="endMs")]
        end_ms:Option<u64>,
        #[serde(default, alias="videoId")]
        video_id: String,
        #[serde(default, alias="frameEpoch")]
        frame_epoch: u64,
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
        #[serde(default,alias="playerMs")]
        player_ms:Option<u64>,
        #[serde(default,alias="presentedMs")]
        presented_ms:Option<u64>,
        #[serde(default,alias="frameUs")]
        decoder_us:Option<i64>,
        #[serde(default,alias="adaptiveSample")]
        adaptive_sample: bool,
        #[serde(default)]
        selection: String,
        #[serde(default,alias="regionHint")]
        region_hint: Option<[u8;4]>,
        #[serde(default)]
        regions:Vec<[u8;4]>,
        #[serde(default, alias="requestId")]
        request_id: String,
        #[serde(default, alias="videoId")]
        video_id: String,
        #[serde(default, alias="frameEpoch")]
        frame_epoch: u64,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        trigger: String,
        #[serde(default, alias="acquireUs")]
        acquire_us: u64,
        #[serde(default, alias="drawUs")]
        draw_us: u64,
        #[serde(default, alias="encodeUs")]
        encode_us: u64,
        #[serde(default, alias = "jpegBase64")]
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
    FrameError {
        #[serde(alias="requestId")]
        request_id: String,
        reason: String,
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
// Extensions before 0.2.1 did not send an explicit readiness flag.
fn legacy_player_ready() -> bool { true }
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
    pub bridge_version: String,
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
    pub captions_received: u64, // legacy aggregate
    pub caption_lines: u64,
    pub chat_lines: u64,
    pub chat_state:String,
    pub chat_stats:audience::ChatStats,
    pub asr_lines: u64,
    pub connection_seq: u64,
    pub share_id: String,
    pub video_id: String,
    pub frame_epoch: u64,
    pub adaptive_vod: bool,
    pub scene_samples: u64,
    pub audio_track:bool,
    pub audio_context:String,
    pub pcm_packets:u64,
    pub pcm_dropped:u64,
    pub asr_failures:u64,
    #[serde(skip)]
    pub accepted_samples: Vec<u64>,
    pub binary_frames: u64,
    pub frame_payload_bytes: u64,
    pub last_frame_input: Option<serde_json::Value>,
    pub last_frame_error: Option<String>,
    pub player_ready: bool,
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
            bridge_version: String::new(),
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
            caption_lines: 0,
            chat_lines: 0,chat_state:"off".into(),chat_stats:Default::default(),
            asr_lines: 0,
            connection_seq: 0,
            share_id: String::new(),
            video_id: String::new(),
            frame_epoch: 0,
            audio_track:false,audio_context:String::new(),pcm_packets:0,pcm_dropped:0,asr_failures:0,
            adaptive_vod:false,scene_samples:0,accepted_samples:Vec::new(),
            binary_frames: 0,
            frame_payload_bytes: 0,
            last_frame_input: None,
            last_frame_error: None,
            player_ready: false,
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
    pub end_ms:Option<u64>,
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
    pub video_id:String,
    pub kind: String, // "caption" | "chat" | "asr"
    pub text: String,
    pub author: Option<String>,
    pub media_pos_ms: Option<u64>,
    pub end_ms: Option<u64>,
    pub wall_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsMediaEvent {
    pub adaptive_vod: bool,
    pub frame_epoch: u64,
    pub connection_seq: u64,
    pub share_id: String,
    pub chapter: String,
    pub player_ready: bool,
    pub playback_rate:f32,
    pub sampled_at_ms:u64,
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
    review_at_ms:Option<u64>,
    frame_epoch:u64,
    video_id: String,
    deadline: std::time::Instant,
    reply: tokio::sync::oneshot::Sender<crate::visual_sensing::StoredKeyframe>,
}

struct WsIngestInner {
    audience: Mutex<audience::Audience>,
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
                audience: Mutex::default(),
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
        return lower.contains("/embed/") || lower.contains("/watch")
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
    #[cfg(test)]
    pub async fn request_frame(&self, media_key:&str) -> Option<crate::visual_sensing::StoredKeyframe> {
        self.request_still(media_key,"user").await
    }

    pub async fn request_still(&self, media_key:&str, priority:&str) -> Option<crate::visual_sensing::StoredKeyframe> {
        self.pull_frame(media_key,priority,None).await
    }

    async fn pull_frame(&self,media_key:&str,priority:&str,review_at_ms:Option<u64>)->Option<crate::visual_sensing::StoredKeyframe>{
        static SEQ:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
        let st=self.status();
        let video_id=st.video_id.clone();
        if !st.connected || !st.watchable || st.is_ad || st.is_live || video_id.is_empty()
            || format!("video:{video_id}")!=media_key {return None}
        let request_id=format!("shot-{}",SEQ.fetch_add(1,std::sync::atomic::Ordering::Relaxed));
        let tx=self.inner.control_tx.lock().unwrap().clone()?;
        let (reply,rx)=tokio::sync::oneshot::channel();
        let timeout=Duration::from_secs(if review_at_ms.is_some(){10}else{6});
        let request=FrameRequest{review_at_ms,frame_epoch:st.frame_epoch,video_id:video_id.clone(),deadline:std::time::Instant::now()+timeout,reply};
        {
            let mut queue=self.inner.requests.lock().unwrap();
            queue.retain(|_,r| !r.reply.is_closed() && r.deadline>std::time::Instant::now());
            if queue.len()>=2{return None}
            queue.insert(request_id.clone(),request);
        }
        self.inner.status.lock().unwrap().last_frame_error=None;
        let sent=tx.send(json!({"type":"request_frame","priority":priority,"reviewAtMs":review_at_ms,"videoId":video_id,"frameEpoch":st.frame_epoch,"requestId":request_id}).to_string()).is_ok();
        let out=if sent {tokio::time::timeout(timeout,rx).await.ok().and_then(Result::ok)}else{None};
        if self.inner.requests.lock().unwrap().remove(&request_id).is_some() && out.is_none() {
            self.inner.status.lock().unwrap().last_frame_error=Some(if sent {"timeout"}else{"unavailable"}.into());
        }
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
        protocol_version,
        client,bridge_version,share_id,adaptive_vod: opt_in,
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

    let v2 = protocol_version >= 2;
    let share_id = if v2 && wire::key(&share_id) { share_id } else { String::new() };
    let mut last_video_id = String::new();
    let mut clock = LiveClock::default();
    let connection_seq;
    let local_observer = || app_state.is_none_or(|state| {
        let cfg=state.settings.read().unwrap();
        cfg.beat_observer_enabled && !crate::is_remote_endpoint(&cfg.base_url)
    });
    let negotiated = protocol_version>=3 && opt_in && !share_id.is_empty() && local_observer();
    let mut prior_live=None;
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<String>();
    let owns = || ws_state.inner.control_tx.lock().unwrap().as_ref()
        .is_some_and(|owner| owner.same_channel(&ctrl_tx));
    let client_label = if client.trim().is_empty() {
        "airi-ext-mv3".to_string()
    } else {
        client.trim().chars().take(48).collect()
    };
    {
        let mut owner = ws_state.inner.control_tx.lock().unwrap();
        if let Some(prev_tx) = owner.replace(ctrl_tx.clone()) {
            let _ = prev_tx.send(json!({"type":"disconnect","reason":"replaced_by_new_connection"}).to_string());
        }
        ws_state.inner.requests.lock().unwrap().clear();
        let previous = ws_state.status();
        if !share_id.is_empty() && previous.share_id == share_id &&
            current_unix_ms().saturating_sub(previous.last_event_ms) < 20000 {
            last_video_id = previous.video_id;
            prior_live=Some(previous.is_live);
            if previous.is_live { clock.elapsed = previous.position_ms; }
        } else {
            visual.reset();
        }
        audio.stop_any_active();
        asr.reset();
        let mut st = ws_state.inner.status.lock().unwrap();
        st.connection_seq += 1;
        connection_seq=st.connection_seq;
        st.share_id=share_id.clone();
        st.bridge_version=bridge_version.chars().take(20).filter(|c|c.is_ascii_digit() || *c=='.').collect();
        st.adaptive_vod=false;
        st.chat_lines=0;
        st.chat_state="off".into();
        st.chat_stats=Default::default();
        ws_state.inner.audience.lock().unwrap().update(false,0,true,0);
        st.accepted_samples.clear();
        st.video_id=last_video_id.clone();
        st.last_frame_error=None;
        st.last_frame_input=None;
        st.connected = true;
        st.watchable = false;
        st.player_ready = false;
        st.paused = true;
        st.is_live = false;
        st.is_ad = false;
        st.asr_active = false;
        st.caption_active = false;
        st.position_ms = 0;
        st.duration_ms = 0;
        st.url.clear();
        st.title.clear();
        st.channel.clear();
        st.site.clear();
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
            json!({ "type": "hello_ack", "ok": true, "exclusive": true, "binaryJpeg":v2, "adaptiveVod":negotiated, "domPatch":v2,"liveChat":v2 && local_observer(),"protocolVersion":protocol_version.clamp(1,3) }).to_string(),
        ))
        .await;
    if let Some(app) = app_handle {
        let _ = app.emit("ws-ingest-status", ws_state.status());
    }

    let connected_at = std::time::Instant::now();
    // One ordered ASR consumer per connection. Keep at most four PCM packets.
    // The socket continues to serve frames and one-shot replies during inference.
    struct AudioJob {epoch:u64,id:String,pcm:String,start:u64,end:u64,pos:u64}
    let (audio_tx,mut audio_rx)=mpsc::channel::<AudioJob>(4);
    let audio_epoch=std::sync::atomic::AtomicU64::new(1);
    let mut last_anchor=0;
    let mut page:Option<((String,String,u64,bool),[String;3])>=None;
    let worker=async{
        use std::sync::atomic::Ordering::Relaxed;
        while let Some(job)=audio_rx.recv().await{
            if audio_epoch.load(Relaxed)!=job.epoch || !asr.is_active(){continue}
            let Some(state_ref)=app_state else {continue};
            let settings=state_ref.settings.read().unwrap().clone();
            let result=asr.ingest_audio_pcm(app_handle,&state_ref.client,&settings,
                &job.pcm,job.start,job.end).await;
            if audio_epoch.load(Relaxed)!=job.epoch || !asr.is_active(){continue}
            if !owns() { break }
            match result{
                Ok(lines)=> for line in lines {
                    {
                        let mut st=ws_state.inner.status.lock().unwrap();
                        if !st.connected || !st.is_live || st.paused || st.is_ad || !st.watchable
                            || st.video_id!=job.id {continue}
                        st.captions_received+=1;
                        st.asr_lines+=1;
                        st.last_event_ms=current_unix_ms();
                    }
                    let project=|wall|job.pos.saturating_sub(job.end.saturating_sub(wall));
                    let from=project(line.start);
                    let until=project(line.end);
                    audio.push_external_transcript_line(line.end,&line.text);
                    if let Some(app)=app_handle{
                        let _=app.emit("ws-ingest-caption",WsCaptionEvent{
                            video_id:job.id.clone(),kind:"asr".into(),text:line.text,author:None,
                            media_pos_ms:Some(from),end_ms:(until>from).then_some(until),wall_ms:line.end});
                    }
                },
                Err(_)=>{ws_state.inner.status.lock().unwrap().asr_failures+=1;
                    if let Some(app)=app_handle{let _=app.emit("ws-ingest-gap","음성 전사 실패");}}
            }
        }
    };
    tokio::pin!(worker);
    let mut cleanup=tokio::time::interval(Duration::from_secs(2));

    loop {
        tokio::select! {
            _ = &mut worker => break,
            _ = cleanup.tick() => {
                let mut st=ws_state.inner.status.lock().unwrap();
                if st.connection_seq!=connection_seq {break}
                let mut a=ws_state.inner.audience.lock().unwrap();
                let now=current_unix_ms();
                if st.is_live && (now.saturating_sub(last_anchor)>8500 || !local_observer()){
                    a.update(false,0,true,now);
                    st.chat_lines=0;
                    st.chat_state="stale".into();
                }else{a.expire(now)}
                st.chat_stats=a.stats(&st.chat_stats);
            }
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
                if !owns() {continue}
                let payload_bytes=msg.len() as u64;
                let (packet,binary) = match &msg {
                    Message::Text(t) => match serde_json::from_str::<IngestPacket>(t) {
                        Ok(packet)=>(packet,None),
                        Err(_)=>continue
                    },
                    Message::Binary(b) if v2 => match wire::decode(b) {
                        Some((packet,jpeg))=>(packet,Some(jpeg)),
                        None=>continue
                    },
                    Message::Ping(p) => {
                        let _ = sink.send(Message::Pong(p.clone())).await;
                        continue;
                    }
                    Message::Close(_) => break,
                    _ => continue,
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
                        video_id:explicit_id, frame_epoch, dom_patch,chapter,chat_ready,chat_state,chat_stats, site, adaptive_vod,audio_track,audio_context,
                        url,
                        title,
                        channel,
                        is_live,
                        is_ad,
                        paused,
                        seeked,
                        position_ms,
                        duration_ms,
                        playback_rate, player_ready,
                    } => {
                        let key=(url.clone(),explicit_id.clone(),frame_epoch,is_live);
                        let prev=if dom_patch {
                            let Some((_,fields))=page.take().filter(|(k,_)|k==&key) else{continue};
                            fields
                        }else{Default::default()};
                        let [old_title,old_channel,old_chapter]=prev;
                        let title=title.unwrap_or(old_title);
                        let channel=channel.unwrap_or(old_channel);
                        let chapter=chapter.unwrap_or(old_chapter);
                        page=Some((key,[title.clone(),channel.clone(),chapter.clone()]));
                        let privacy_blocked = crate::desktop_observer::is_sensitive_privacy_context(&url, &title);
                        let video_id = if v2 && site=="web" {
                            if wire::key(&explicit_id) && explicit_id.starts_with("web-") {explicit_id} else {String::new()}
                        } else {extract_video_id(&url)};
                        let watchable = player_ready && !video_id.is_empty() && is_watchable_url(&site, &url) && !privacy_blocked;
                        let adaptive_vod = negotiated && adaptive_vod && !is_live && watchable && !is_ad && local_observer();
                        let changed_epoch=ws_state.status().frame_epoch!=frame_epoch;
                        if changed_epoch || seeked==Some(true) {asr.discontinuity();}
                        if changed_epoch {
                            ws_state.inner.requests.lock().unwrap().clear();
                            audio_epoch.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                        }
                        last_anchor=now_ms;
                        if video_id!=last_video_id || !is_live || paused || is_ad || !watchable || seeked==Some(true){
                            audio_epoch.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                        }
                        if watchable && !is_ad && video_id==last_video_id && prior_live.is_some_and(|old|old!=is_live) {
                            visual.change_media_clock(&video_id);
                            clock=LiveClock::default();
                            ws_state.inner.requests.lock().unwrap().clear();
                        }
                        if watchable && !is_ad {prior_live=Some(is_live)}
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
                        let tick=connected_at.elapsed().as_millis() as u64;
                        // A missing v2 heartbeat (normally every 3 s) is a gap in coverage.
                        if v2 && clock.since.is_some_and(|t|tick.saturating_sub(t)>8500) {clock.since=None}
                        let elapsed = clock.update(tick, is_playing && is_live);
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
                            if st.connection_seq!=connection_seq {continue}
                            let reset=st.video_id!=video_id || st.frame_epoch!=frame_epoch || st.is_live!=is_live || seeked==Some(true);
                            let eligible=v2 && !share_id.is_empty() && is_live && is_playing && site=="youtube" && local_observer();
                            let mut chat=ws_state.inner.audience.lock().unwrap();
                            chat.update(eligible && chat_ready,playback_gen,reset,now_ms);
                            st.chat_state=audience::Audience::state(chat_ready,&chat_state,eligible);
                            st.chat_stats=chat.stats(&chat_stats);
                            st.chat_lines=st.chat_stats.accepted;
                            drop(chat);
                            if st.video_id!=video_id || st.frame_epoch!=frame_epoch || st.is_live!=is_live || !is_playing ||
                                (!is_live && !adaptive_vod) || seeked==Some(true) {
                                st.accepted_samples.clear();
                            }
                            st.adaptive_vod=adaptive_vod;
                            st.audio_track=audio_track;
                            st.audio_context=audio_context.chars().take(18).collect();
                            if st.video_id != video_id || st.frame_epoch != frame_epoch {
                                st.last_frame_input=None;
                                st.last_frame_error=None;
                            }
                            if watchable && !is_ad { st.video_id=video_id.clone(); }
                            st.frame_epoch=frame_epoch;
                            st.site = site.clone();
                            st.url = url.clone();
                            st.title = title.clone();
                            st.channel = channel.clone();
                            st.is_live = is_live;
                            st.is_ad = is_ad;
                            st.watchable = watchable;
                            st.player_ready = player_ready;
                            st.paused = paused;
                            st.position_ms = position_ms;
                            st.duration_ms = duration_ms;
                            st.caption_active = asr.has_recent_captions(now_ms);
                            st.asr_mode = asr_mode.as_str().into();
                            st.asr_active = want_audio;
                            st.last_event_ms = now_ms;
                            if is_ad {
                                st.ads_filtered += 1;
                            }
                        }

                        if let Some(app) = app_handle {
                            let is_shorts = url.contains("/shorts/")
                                || (duration_ms > 0 && duration_ms <= 75_000);
                            let _ = app.emit(
                                "ws-ingest-media",
                                WsMediaEvent {
                                    connection_seq,frame_epoch,adaptive_vod,share_id:share_id.clone(),chapter:chapter.chars().take(120).collect(),
                                    player_ready, playback_rate,sampled_at_ms:now_ms,player_ms,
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
                    IngestPacket::LiveChat {video_id,frame_epoch,lines,dropped} => {
                        if !v2 || !local_observer() {continue}
                        let mut st=ws_state.inner.status.lock().unwrap();
                        if st.connection_seq!=connection_seq || st.video_id!=video_id || st.frame_epoch!=frame_epoch ||
                            !st.is_live || !st.watchable || st.paused || st.is_ad {continue}
                        let mut chat=ws_state.inner.audience.lock().unwrap();
                        chat.accept(lines,dropped,now_ms,last_anchor,st.position_ms);
                        st.chat_stats=chat.stats(&st.chat_stats);
                        st.chat_lines=st.chat_stats.accepted;
                    }
                    IngestPacket::CaptionOrChat {
                        video_id,frame_epoch,kind,end_ms,
                        text,
                        author,
                        media_pos_ms,
                        wall_ms,
                    } => {
                        if v2 && (video_id!=last_video_id || frame_epoch!=ws_state.status().frame_epoch) {continue}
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
                        // Legacy aggregate above is retained for diagnostics. Unscoped
                        // viewer packets never become captions or enter a new session.
                        if !kind.eq_ignore_ascii_case("caption"){continue}
                        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        if clean.chars().count() < 2 {
                            continue;
                        }
                        let eff_wall = if wall_ms > 0 { wall_ms } else { now_ms };
                        let eff_pos = if live { Some(cur_pos+eff_wall.saturating_sub(last_anchor).min(3500)) } else { media_pos_ms.or(Some(cur_pos)) };
                        let is_caption = kind.eq_ignore_ascii_case("caption");
                        {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            st.caption_lines += 1;
                        }
                        if is_caption {
                            audio_epoch.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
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
                                    video_id:last_video_id.clone(),kind: "caption".into(),
                                    text: clean,
                                    author,
                                    media_pos_ms: eff_pos,
                                    end_ms:end_ms.filter(|end|!live && eff_pos.is_some_and(|p|p<*end) && *end<=9_007_199_254_740_991),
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
                        if v2 && (video_id!=last_video_id || !cur_watchable || ws_state.status().is_live) {continue}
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
                                    end_ms:s.end_ms.filter(|end|*end>s.start_ms && *end<=9_007_199_254_740_991),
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
                    IngestPacket::FrameError { request_id,reason } => {
                        if ws_state.inner.requests.lock().unwrap().remove(&request_id).is_some() {
                            let mut st=ws_state.inner.status.lock().unwrap();
                            st.last_frame_error=Some(match reason.as_str(){
                                "restricted"|"outside"|"busy"|"stale"|"unavailable"|"timeout"|"restore_failed"=>reason,
                                _=>"unavailable".into()
                            });
                        }
                    }
                    IngestPacket::VideoFrame {
                        player_ms,presented_ms,decoder_us,
                        adaptive_sample,selection,region_hint,regions,request_id,video_id,frame_epoch,provider,trigger,acquire_us,draw_us,encode_us,
                        jpeg_base64,
                        width,
                        height,
                        media_pos_ms,
                        wall_ms,
                        scene_cut,
                    } => {
                        if adaptive_sample && (!negotiated || !local_observer() || !request_id.is_empty()
                            || !matches!(provider.as_str(),"video_frame"|"canvas")
                            || !matches!(selection.as_str(),"opening"|"cut"|"change"|"motion")) {continue}
                        let (blocked, title, fallback_pos, live) = {
                            let mut st = ws_state.inner.status.lock().unwrap();
                            let block = st.is_ad || !st.watchable;
                            if block {
                                st.ads_filtered += 1;
                            }
                            if v2 && (frame_epoch!=st.frame_epoch || video_id!=st.video_id || (st.is_live && st.paused)
                                || wall_ms>now_ms+1000 || now_ms.saturating_sub(wall_ms)>6500) {continue}
                            if adaptive_sample && (!st.adaptive_vod || st.paused || st.is_live ||
                                media_pos_ms.is_none_or(|p|p.abs_diff(st.position_ms)>12_000 ||
                                    (st.duration_ms>0 && p>st.duration_ms.saturating_add(250)))) {continue}
                            (block, st.title.clone(), st.position_ms,st.is_live)
                        };
                        if blocked {
                            continue;
                        }
                        if !video_id.is_empty() && video_id!=last_video_id {continue}
                        let demand=if !live && !adaptive_sample {
                            let Some(request)=ws_state.inner.requests.lock().unwrap().remove(&request_id) else {continue};
                            if request.reply.is_closed() || request.frame_epoch!=frame_epoch || request.video_id!=last_video_id || video_id!=last_video_id ||
                                request.deadline<=std::time::Instant::now() {continue}
                            Some(request)
                        }else{
                            if !request_id.is_empty(){continue}
                            None
                        };
                        if demand.as_ref().is_some_and(|r|r.review_at_ms.is_some()) {
                            let review=demand.unwrap();
                            let t=review.review_at_ms.unwrap();
                            if media_pos_ms.is_some_and(|p|p.abs_diff(t)<=650 && p<=fallback_pos.saturating_add(250)) {
                                let temp=VisualSensingState::default();
                                if temp.ingest_external_frame(&jpeg_base64,binary,width,height,media_pos_ms,wall_ms,true,None).is_ok() {
                                    if let Some(img)=temp.current_at_question(u64::MAX){let _=review.reply.send(img);}
                                }
                            }
                            continue;
                        }
                        let eff_pos = if live { None } else { media_pos_ms.or((fallback_pos>0).then_some(fallback_pos)) };
                        if visual
                            .ingest_timed_frame(
                                &jpeg_base64,binary,
                                width,
                                height,
                                eff_pos,
                                if wall_ms > 0 { wall_ms } else { now_ms },
                                scene_cut || demand.is_some(),
                                if title.is_empty() { None } else { Some(title.as_str()) },
                                crate::visual_sensing::FrameTiming{received_ms:Some(now_ms), player_ms, presented_ms, decoder_us},
                            )
                            .is_ok()
                        {
                            let sample = if adaptive_sample || (live && v2 && local_observer()) {
                                visual.current_at_question(u64::MAX).filter(|f|
                                    f.at_ms==wall_ms && f.episode_id==video_id &&
                                    if live {f.media_position_ms.is_some()} else {f.media_position_ms==media_pos_ms})
                            } else {None};
                            let mut st = ws_state.inner.status.lock().unwrap();
                            if st.connection_seq!=connection_seq {continue}
                            if let Some(f)=&sample {
                                if st.accepted_samples.contains(&f.id) { continue }
                                if st.accepted_samples.len()>=24 {st.accepted_samples.remove(0);}
                                st.accepted_samples.push(f.id);
                                if adaptive_sample {st.scene_samples+=1;}
                            }
                            st.frames_received += 1;
                            st.binary_frames+=u64::from(binary.is_some());
                            st.frame_payload_bytes=st.frame_payload_bytes.saturating_add(payload_bytes);
                            st.last_frame_error=None;
                            st.last_frame_input=Some(json!({"provider":match provider.as_str(){
                                "video_frame"|"canvas"|"tab_crop"=>provider.as_str(),_=>"legacy"},
                                "rvfc":trigger=="rvfc","playerMs":media_pos_ms,"acquireUs":acquire_us,
                                "drawUs":draw_us,"encodeUs":encode_us,"binary":binary.is_some(),
                                "bytes":payload_bytes,"ingressAgeMs":now_ms.saturating_sub(wall_ms)}));
                            st.last_event_ms = now_ms;
                            drop(st);
                            if live{if let Some(app)=app_handle{let _=app.emit("ws-ingest-frame-ready",());}}
                            if let (Some(app),Some(f))=(app_handle,sample) {
                                let _=app.emit("ws-ingest-scene",json!({"videoId":video_id,"connectionSeq":connection_seq,
                                    "frameEpoch":frame_epoch,"frameId":f.id,"playbackGen":f.playback_gen,
                                    "mediaPosMs":f.media_position_ms,"capturedAt":f.at_ms,"selection":selection,
                                    "live":live,"sceneCut":f.scene_cut,"still":f.motion.kind=="still",
                                    "regions":regions.iter().filter(|v|v[0]<=100&&v[1]<=100).take(6).collect::<Vec<_>>(),
                                    "regionHint":region_hint.filter(|v| v.iter().all(|&x|x<=100))}));
                            }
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
                        let st=ws_state.status();
                        if !st.asr_active || !st.is_live || st.is_ad || !st.watchable || st.paused {continue}
                        let end=if end_ms>0{end_ms.min(now_ms)}else{now_ms};
                        let job=AudioJob{epoch:audio_epoch.load(std::sync::atomic::Ordering::Relaxed),
                            id:last_video_id.clone(),pcm:pcm16k_base64,start:start_ms,end,
                            pos:st.position_ms.saturating_sub(last_anchor.saturating_sub(end)).saturating_add(end.saturating_sub(last_anchor).min(3500))};
                        ws_state.inner.status.lock().unwrap().pcm_packets+=1;
                        if audio_tx.try_send(job).is_err(){
                            ws_state.inner.status.lock().unwrap().pcm_dropped+=1;
                            if let Some(app)=app_handle{let _=app.emit("ws-ingest-gap","전사 큐 포화 · 음성 일부 누락");}
                        }
                    }
                }
            }
        }
    }

    // A replaced handler must not clear another connection's state or pending frames.
    let mut owner = ws_state.inner.control_tx.lock().unwrap();
    if owner.as_ref().is_some_and(|tx| !tx.same_channel(&ctrl_tx)) { return Ok(()) }
    *owner = None;
    ws_state.inner.requests.lock().unwrap().clear();
    asr.reset();
    {
        let mut st = ws_state.inner.status.lock().unwrap();
        st.connected = false;
        st.chat_lines=0;
        st.chat_state="off".into();
        st.chat_stats=Default::default();
        st.watchable = false;
        st.player_ready = false;
        st.adaptive_vod = false;
        ws_state.inner.audience.lock().unwrap().update(false,0,true,0);
        st.accepted_samples.clear();
        st.asr_active = false;
        st.caption_active = false;
    }
    if let Some(app) = app_handle {
        let _ = app.emit("ws-ingest-status", ws_state.status());
    }
    Ok(())
}

/// Only the explicit UI confirmation button can issue this command.
/// A temporary inspection image is never admitted as the current frame.
#[tauri::command]
pub async fn revisit_video_frame(ws:State<'_,WsIngestState>,state:State<'_,AppState>,
        video_id:String,share_id:String,connection_seq:u64,frame_epoch:u64,position_ms:u64,observed_from_ms:u64)->Result<serde_json::Value,String>{
    if crate::is_remote_endpoint(&state.settings.read().unwrap().base_url){return Err("로컬 모델에서만 다시 볼 수 있습니다.".into())}
    let st=ws.status();
    if !st.connected || !st.watchable || st.is_ad || st.is_live || st.video_id!=video_id ||
        st.share_id.is_empty() || st.share_id!=share_id || observed_from_ms>position_ms ||
        st.connection_seq!=connection_seq || st.frame_epoch!=frame_epoch || position_ms>st.position_ms ||
        st.duration_ms==0 || position_ms>st.duration_ms {return Err("재생 상태가 달라 재확인하지 않았습니다.".into())}
    let f=ws.pull_frame(&format!("video:{video_id}"),"user",Some(position_ms)).await
        .ok_or_else(||ws.status().last_frame_error.unwrap_or_else(||"해당 시점에 접근할 수 없습니다.".into()))?;
    let after=ws.status();
    if !after.connected || !after.watchable || after.is_ad || after.is_live || after.share_id!=share_id ||
       after.video_id!=video_id || after.connection_seq!=connection_seq || after.frame_epoch!=frame_epoch {
        return Err("공유 대상이 변경되어 결과를 취소했습니다.".into())
    }
    Ok(json!({"image":f.data_url,"positionMs":f.media_position_ms,"capturedAt":f.at_ms}))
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
    async fn replacing_a_socket_keeps_the_new_connection_alive_and_ignores_unready_players() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let bridge = WsIngestState::default();
        let mut tasks = Vec::new();
        let mut clients = Vec::new();
        for _ in 0..2 {
            let b = bridge.clone();
            let (client, server) = tokio::join!(connect_async(format!("ws://{addr}/ingest")),async {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    handle_ws_connection(stream,b,&VisualSensingState::default(),
                        &AppAudio::default(),&AsrRouterState::default(),None,None).await
                })
            });
            let (mut client, _) = client.unwrap();
            client.send(Message::Text(json!({"type":"hello","token":bridge.token()}).to_string())).await.unwrap();
            assert!(client.next().await.unwrap().unwrap().to_string().contains("hello_ack"));
            tasks.push(server);
            clients.push(client);
        }
        tokio::time::timeout(Duration::from_secs(2),tasks.remove(0)).await.unwrap().unwrap().unwrap();
        assert!(bridge.status().connected);
        assert_eq!(bridge.status().connection_seq,2);
        assert!(bridge.inner.control_tx.lock().unwrap().is_some());
        let mut client=clients.pop().unwrap();
        for ready in [false,true] {
            client.send(Message::Text(json!({"type":"media_state","site":"youtube","playerReady":ready,
                "url":"https://www.youtube.com/watch?v=sample","positionMs":0,"durationMs":42000}).to_string())).await.unwrap();
            client.send(Message::Text(json!({"type":"ping"}).to_string())).await.unwrap();
            assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
            assert_eq!(bridge.status().watchable,ready);
        }
        client.close(None).await.unwrap();
        tasks.pop().unwrap().await.unwrap().unwrap();
        assert!(!bridge.status().connected);
    }

    #[tokio::test]
    async fn delta_heartbeat_keeps_the_live_batch_and_isolates_viewer_comments() {
        let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let bridge=WsIngestState::default();
        let b=bridge.clone();
        let visual=Arc::new(VisualSensingState::default());
        let video=visual.clone();
        let server=tokio::spawn(async move {
            let (stream,_)=listener.accept().await.unwrap();
            handle_ws_connection(stream,b,&video,&AppAudio::default(),
                &AsrRouterState::default(),None,None).await.unwrap();
        });
        let (mut client,_)=connect_async(format!("ws://{addr}/ingest")).await.unwrap();
        let message=|value:serde_json::Value|Message::Text(value.to_string());
        client.send(message(json!({"type":"hello","protocolVersion":3,
            "shareId":"session-one","token":bridge.token()}))).await.unwrap();
        let ack:serde_json::Value=serde_json::from_str(&client.next().await.unwrap().unwrap().to_string()).unwrap();
        assert_eq!(ack["domPatch"],true);
        assert_eq!(ack["liveChat"],true);
        let mut media=json!({"type":"media_state","site":"youtube","url":"https://www.youtube.com/watch?v=demo",
            "videoId":"demo","isLive":true,"frameEpoch":4,"chatReady":true,"title":"field","channel":"home"});
        client.send(message(media.clone())).await.unwrap();
        media["domPatch"]=json!(true);
        media.as_object_mut().unwrap().remove("title");
        media["channel"]=json!("");
        for _ in 0..4 {
            client.send(message(json!({"type":"video_frame","provider":"canvas","sceneCut":true,
                "videoId":"demo","frameEpoch":4,"wallMs":current_unix_ms(),
                "width":1,"height":1,"mediaPosMs":880000,"jpegBase64":VALID_TINY_JPEG_B64}))).await.unwrap();
            client.send(message(media.clone())).await.unwrap();
        }
        let chat=message(json!({"type":"live_chat","videoId":"demo","frameEpoch":4,
            "lines":[{"text":"viewer reaction","wallMs":current_unix_ms()}]}));
        client.send(chat.clone()).await.unwrap();
        client.send(message(json!({"type":"ping"}))).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
        let st=bridge.status();
        assert_eq!((&st.title[..],&st.channel[..]),("field",""));
        assert_eq!((st.chat_lines,st.caption_lines,st.captions_received),(1,0,0));
        assert_eq!(st.accepted_samples.len(),4);
        let frames=visual.observation_scenes(&st.accepted_samples,current_unix_ms(),10000);
        assert_eq!(frames.len(),4);
        let scope=crate::companion::Scope{media_key:"video:demo".into(),live:true,scene_epoch:4,
            scene_connection:st.connection_seq,generation:frames[0].playback_gen,position_ms:Some(9000),audience:true,..Default::default()};
        assert!(bridge.audience_enabled(&scope));
        assert_eq!(bridge.read_audience(&scope,current_unix_ms(),"",None)["evidence"][0]["text"],"viewer reaction");
        let runtime=crate::companion::Runtime::default();
        let mut job=runtime.dialogue(&scope,true,false,false).unwrap();
        assert!(job.begin("read_live_chat",json!({})).is_ok());
        media["paused"]=json!(true);
        client.send(message(media)).await.unwrap();
        client.send(chat).await.unwrap();
        client.send(message(json!({"type":"ping"}))).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
        assert!(!bridge.audience_enabled(&scope));
        assert_eq!(bridge.read_audience(&scope,current_unix_ms(),"",None)["found"],false);
        assert_eq!(bridge.status().chat_lines,0);
        client.close(None).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn vod_scenes_require_negotiation_epoch_and_permission_while_playing() {
        for opt_in in [false,true] {
            let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr=listener.local_addr().unwrap();
            let bridge=WsIngestState::default();
            let b=bridge.clone();
            let server=tokio::spawn(async move {
                let (stream,_)=listener.accept().await.unwrap();
                handle_ws_connection(stream,b,&VisualSensingState::default(),&AppAudio::default(),
                    &AsrRouterState::default(),None,None).await.unwrap();
            });
            let (mut client,_)=connect_async(format!("ws://{addr}/ingest")).await.unwrap();
            client.send(Message::Text(json!({"type":"hello","protocolVersion":3,
                "shareId":"test-session","token":bridge.token(),"adaptiveVod":opt_in}).to_string())).await.unwrap();
            let ack:serde_json::Value=serde_json::from_str(&client.next().await.unwrap().unwrap().to_string()).unwrap();
            assert_eq!(ack["adaptiveVod"],opt_in);
            let state=|epoch:u64,enabled:bool,paused:bool,ad:bool| Message::Text(json!({
                "type":"media_state","site":"web","url":"https://example.org/","videoId":"web-selected",
                "frameEpoch":epoch,"adaptiveVod":enabled,"paused":paused,"isAd":ad,
                "positionMs":1000,"durationMs":100000}).to_string());
            let sample=|epoch:u64,source:&str,pos:u64|Message::Text(json!({
                "type":"video_frame","provider":source,"adaptiveSample":true,"selection":"opening",
                "videoId":"web-selected","frameEpoch":epoch,"wallMs":current_unix_ms(),
                "width":1,"height":1,"mediaPosMs":pos,"jpegBase64":VALID_TINY_JPEG_B64}).to_string());
            let ping=||Message::Text(json!({"type":"ping"}).to_string());
            for (on,pause,ad) in [(false,false,false),(true,true,false),(true,false,true)] {
                client.send(state(1,on,pause,ad)).await.unwrap();
                client.send(sample(1,"canvas",1000)).await.unwrap();
            }
            client.send(state(2,true,false,false)).await.unwrap();
            client.send(sample(1,"canvas",1000)).await.unwrap();
            client.send(sample(2,"tab_crop",1000)).await.unwrap();
            client.send(sample(2,"video_frame",80000)).await.unwrap();
            client.send(ping()).await.unwrap();
            assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
            assert_eq!(bridge.status().frames_received,0);
            client.send(sample(2,"video_frame",1000)).await.unwrap();
            client.send(ping()).await.unwrap();
            assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
            assert_eq!(bridge.status().scene_samples,u64::from(opt_in));
            assert_eq!(bridge.status().accepted_samples.len(),usize::from(opt_in));
            client.send(state(3,true,false,false)).await.unwrap();
            client.send(ping()).await.unwrap();
            assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
            assert!(bridge.status().accepted_samples.is_empty());
            client.close(None).await.unwrap();
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn web_binary_jpeg_is_one_shot_scoped_and_cancelled_on_seek() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let bridge=WsIngestState::default();
        let b=bridge.clone();
        let server=tokio::spawn(async move {
            let (stream,_)=listener.accept().await.unwrap();
            handle_ws_connection(stream,b,&VisualSensingState::default(),&AppAudio::default(),
                &AsrRouterState::default(),None,None).await.unwrap();
        });
        let (mut client,_)=connect_async(format!("ws://{addr}/ingest")).await.unwrap();
        client.send(Message::Text(json!({"type":"hello","protocolVersion":2,
            "shareId":"session-A","token":bridge.token()}).to_string())).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("binaryJpeg"));
        let media=|epoch:u64|Message::Text(json!({"type":"media_state","site":"web","videoId":"web-example",
            "url":"https://example.org/","frameEpoch":epoch,"positionMs":3100,
            "durationMs":36000,"seeked":epoch==3}).to_string());
        let shot=|id:&str,epoch:u64|{
            let header=json!({"type":"video_frame","videoId":"web-example","frameEpoch":epoch,
                "wallMs":current_unix_ms(),"requestId":id,"mediaPosMs":3100,"width":512,"height":288}).to_string();
            let mut frame=b"AIR2".to_vec();
            frame.extend((header.len() as u32).to_be_bytes());
            frame.extend(header.as_bytes());
            frame.extend(STANDARD.decode(VALID_TINY_JPEG_B64).unwrap());
            Message::Binary(frame)
        };
        let ping=||Message::Text(json!({"type":"ping"}).to_string());
        client.send(media(2)).await.unwrap();
        client.send(shot("",2)).await.unwrap();
        client.send(ping()).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
        assert_eq!(bridge.status().video_id,"web-example");
        assert_eq!(bridge.status().frames_received,0);
        for position in [3100,1000]{
            let b=bridge.clone();
            let pending=tokio::spawn(async move{b.pull_frame("video:web-example","user",Some(position)).await});
            let cmd=tokio::time::timeout(Duration::from_secs(2),client.next()).await.unwrap().unwrap().unwrap();
            let cmd:serde_json::Value=serde_json::from_str(&cmd.to_string()).unwrap();
            assert_eq!(cmd["reviewAtMs"],position);
            client.send(shot(cmd["requestId"].as_str().unwrap(),2)).await.unwrap();
            assert_eq!(pending.await.unwrap().is_some(),position==3100);
            assert_eq!(bridge.status().frames_received,0);
        }
        for seek in [false,true] {
            let b=bridge.clone();
            let pending=tokio::spawn(async move{b.request_frame("video:web-example").await});
            let cmd=tokio::time::timeout(Duration::from_secs(2),client.next()).await.unwrap().unwrap().unwrap();
            let cmd:serde_json::Value=serde_json::from_str(&cmd.to_string()).unwrap();
            let id=cmd["requestId"].as_str().unwrap();
            assert_eq!(cmd["frameEpoch"],2);
            if seek {client.send(media(3)).await.unwrap();}
            client.send(shot(id,1)).await.unwrap();
            client.send(shot(id,2)).await.unwrap();
            client.send(shot(id,2)).await.unwrap();
            let result=pending.await.unwrap();
            assert_eq!(result.is_some(),!seek);
            if let Some(frame)=result {
                assert_eq!(frame.media_position_ms,Some(3100));
                assert!(frame.data_url.unwrap().ends_with(VALID_TINY_JPEG_B64));
            }
        }
        client.send(ping()).await.unwrap();
        assert!(client.next().await.unwrap().unwrap().to_string().contains("pong"));
        assert_eq!(bridge.status().binary_frames,1);
        assert_eq!(bridge.status().frames_received,1);
        client.close(None).await.unwrap();
        server.await.unwrap();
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
