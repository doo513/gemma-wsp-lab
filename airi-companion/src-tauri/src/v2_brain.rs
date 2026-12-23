//! AIRI Companion v2 — Clean Frontier + Local Single-Slot Brain with Native 2-Step Tool Calling,
//! Append-Only BeatLog Observation (`v2_observe_beat`), and Live Image Pipeline Self-Verification.
//!
//! Architecture invariants:
//! - Priority preemption: `Observe (0) < Proactive (1) < Foreground (2)`. Owner chat ALWAYS preempts immediately.
//! - Zero dead `메모:/말:` `TwoLineStreamFilter`: streams clean UTF-8 content deltas directly from Token #1.
//! - Raw `user_query` is extracted strictly BEFORE `dynamic_system_suffix` folding so Whisper/title text
//!   never hijacks `visual_sensing::select_evidence_structured`.
//! - Supports BOTH HTTPS Frontier OpenAI-compatible APIs (Gemini, OpenAI, OpenRouter with Bearer auth)
//!   AND local `llama-server` (`http://127.0.0.1:PORT/v1`).
//! - Native 2-step OpenAI `tools` loop: model voluntarily calls `inspect_past_frames`, `zoom_current_frame`,
//!   `search_transcript`, `inspect_work_window`, or `propose_desktop_action` (strictly Rust-verified approval card).

use crate::{
    app_audio::AppAudio,
    desktop_observer::{capture_permitted_desktop_frame_1280, DesktopObserverState},
    local_model_supports_dual_slot,
    memory_store::MemoryStore,
    model_adapter::{
        build_agent_tools_schema, build_chat_request_body, build_chat_request_body_for_persona,
        build_chat_request_body_for_persona_slot, build_system_prompt_with_persona,
        describe_tool_catalog, resolve_capabilities, PromptMode,
    },
    normalize_base_url,
    persona::{load_persona, PersonaSpec},
    turn_audit::{append_audit_trace, save_replay_bundle, SelectedFrameAudit, TurnAuditRecord},
    visual_sensing::{EvidenceStatus, LabeledEvidence, VisualSensingState},
    AppSettings, AppState, ChatMessage,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{
    future::{AbortHandle, AbortRegistration, Abortable},
    StreamExt,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{Emitter, State};

const MAX_CACHED_MEDIA_TURNS: usize = 2;
const MAX_TOOL_STEPS: usize = 4;
const TOOL_LOOP_BUDGET_MS: u64 = 45_000;
const MAX_CONSECUTIVE_TOOL_ERRORS: usize = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTraceStep {
    pub tool: String,
    pub args: String,
    pub result_summary: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrainInputMessage {
    pub role: String,
    pub content: Value,
    #[serde(default)]
    pub media_id: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatDelta {
    request_id: String,
    content: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedDesktopAction {
    pub kind: String,
    pub target_hwnd: usize,
    pub target_title: String,
    pub label: String,
    pub control_id: Option<String>,
    pub control_name: Option<String>,
    pub reason: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStreamResult {
    pub reply: String,
    pub attached_image: bool,
    pub attached_count: usize,
    pub attached_audio: bool,
    pub audio_duration_ms: u64,
    pub newest_frame_ms: u64,
    pub newest_audio_ms: u64,
    pub media_id: Option<String>,
    pub evidence_status: String,
    pub replay_dir: Option<String>,
    pub prompt_cached_tokens: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub eval_ms: Option<f64>,
    pub eval_tokens: Option<u64>,
    pub tools_used: Vec<String>,
    pub tool_steps: Vec<ToolTraceStep>,
    pub proposed_action: Option<ProposedDesktopAction>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatFinished {
    request_id: String,
    attached_image: bool,
    attached_count: usize,
    attached_audio: bool,
    audio_duration_ms: u64,
    newest_frame_ms: u64,
    newest_audio_ms: u64,
    media_id: Option<String>,
    evidence_status: String,
    replay_dir: Option<String>,
    prompt_cached_tokens: Option<u64>,
    prompt_ms: Option<f64>,
    eval_ms: Option<f64>,
    eval_tokens: Option<u64>,
    tools_used: Vec<String>,
    tool_steps: Vec<ToolTraceStep>,
    proposed_action: Option<ProposedDesktopAction>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserveBeatResult {
    pub beat: String,
    pub media_pos_ms: Option<u64>,
    pub newest_frame_ms: u64,
    pub attached_count: usize,
    pub attached_audio: bool,
    pub frame_ids: Vec<u64>,
    pub wall_ms: u64,
    pub prompt_cached_tokens: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StateDeltaItem {
    pub op: String, // "set" | "upsert_entity" | "close_thread"
    pub key: String,
    #[serde(default)]
    pub val: String,
    #[serde(default = "default_delta_conf")]
    pub conf: String, // "confirmed" | "uncertain"
}

fn default_delta_conf() -> String {
    "uncertain".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserveAndReactResult {
    pub beat: String,
    pub action: String, // "speak" | "stay_silent"
    pub message: String,
    #[serde(default)]
    pub state_delta: Vec<StateDeltaItem>,
    pub media_pos_ms: Option<u64>,
    pub newest_frame_ms: u64,
    pub newest_audio_ms: u64,
    pub attached_count: usize,
    pub attached_audio: bool,
    pub audio_duration_ms: u64,
    pub media_id: Option<String>,
    pub frame_ids: Vec<u64>,
    pub wall_ms: u64,
    pub prompt_tokens: Option<u64>,
    pub prompt_cached_tokens: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub eval_ms: Option<f64>,
    // Phase 1 span & 4-stage pipeline telemetry (`REQ-OBS-02`)
    #[serde(default)]
    pub span_start_ms: u64,
    #[serde(default)]
    pub span_end_ms: u64,
    #[serde(default)]
    pub gap_detected: bool,
    #[serde(default)]
    pub sent_at_ms: u64,
    #[serde(default)]
    pub interpreted_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImagePipelineCheckResult {
    pub ok: bool,
    pub source: String,
    pub frame_count: usize,
    pub frame_id: u64,
    pub jpeg_bytes: usize,
    pub jpeg_magic_valid: bool,
    pub jpeg_dims: Option<(u32, u32)>,
    pub endpoint_url: String,
    pub is_remote_api: bool,
    pub model: String,
    pub wall_ms: u64,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub model_reply: String,
    pub replay_dir: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProactiveReply {
    pub action: String,
    pub message: String,
    #[serde(default)]
    pub attached_count: usize,
    #[serde(default)]
    pub attached_audio: bool,
    #[serde(default)]
    pub audio_duration_ms: u64,
    #[serde(default)]
    pub newest_frame_ms: u64,
    #[serde(default)]
    pub newest_audio_ms: u64,
    #[serde(default)]
    pub media_id: Option<String>,
    #[serde(default)]
    pub prompt_cached_tokens: Option<u64>,
    #[serde(default)]
    pub prompt_ms: Option<f64>,
    #[serde(default)]
    pub eval_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnTimings {
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub eval_tokens: Option<u64>,
    pub eval_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccumulatedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Default)]
pub struct SseStreamAccumulator {
    pub pending: Vec<u8>,
    pub content: String,
    pub finish_reason: Option<String>,
    pub timings: TurnTimings,
    tool_calls_by_idx: BTreeMap<usize, AccumulatedToolCall>,
}

impl SseStreamAccumulator {
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(bytes);
        let mut deltas = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            if let Some(delta) = self.ingest_sse_line(&line) {
                deltas.push(delta);
            }
        }
        deltas
    }

    pub fn finish_pending(&mut self) -> Vec<String> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let tail = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
        self.ingest_sse_line(&tail).into_iter().collect()
    }

    fn ingest_sse_line(&mut self, line: &str) -> Option<String> {
        let data = line.trim().strip_prefix("data:")?.trim();
        if data.is_empty() || data == "[DONE]" {
            return None;
        }
        let val: Value = serde_json::from_str(data).ok()?;
        extract_timings_from_value(&val, &mut self.timings);

        if let Some(fr) = val
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.finish_reason = Some(fr.to_string());
        }

        if let Some(tc_arr) = val
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            for (fallback_idx, item) in tc_arr.iter().enumerate() {
                let idx = item
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(fallback_idx);
                let entry = self.tool_calls_by_idx.entry(idx).or_default();
                if let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    entry.id = id.to_string();
                }
                if let Some(name) = item
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    entry.name.push_str(name);
                }
                if let Some(args) = item
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                {
                    entry.arguments.push_str(args);
                }
            }
        }

        let delta = val
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)?;
        self.content.push_str(&delta);
        Some(delta)
    }

    pub fn tool_calls(&self) -> Vec<AccumulatedToolCall> {
        self.tool_calls_by_idx
            .values()
            .enumerate()
            .filter(|(_, tc)| !tc.name.trim().is_empty())
            .map(|(i, tc)| AccumulatedToolCall {
                id: if tc.id.is_empty() {
                    format!("call_{i}")
                } else {
                    tc.id.clone()
                },
                name: tc.name.trim().to_string(),
                arguments: if tc.arguments.trim().is_empty() {
                    "{}".into()
                } else {
                    tc.arguments.clone()
                },
            })
            .collect()
    }
}

#[derive(Clone)]
struct CachedTurnMedia {
    id: String,
    frames: Vec<(String, String)>,
    audio_b64: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BrainTask {
    Observe = 0,    // Continuous Append-Only BeatLog observer (lowest priority)
    Proactive = 1,  // Background proactive chatter / desktop help proposal
    Foreground = 2, // Highest priority: owner chat & verification (preempts everything!)
}

struct ActiveJob {
    id: String,
    task: BrainTask,
    serial: u64,
    abort: AbortHandle,
}

#[derive(Default)]
struct BrainSlotInner {
    active: Option<ActiveJob>,
    observe_active: Option<ActiveJob>,
    serial: u64,
    media_cache: VecDeque<CachedTurnMedia>,
}

#[derive(Default)]
pub struct BrainSlot(Mutex<BrainSlotInner>);

pub struct BrainLease<'a> {
    slot: &'a BrainSlot,
    serial: u64,
    is_observe_sidecar: bool,
}

impl Drop for BrainLease<'_> {
    fn drop(&mut self) {
        let mut inner = self.slot.0.lock().unwrap();
        if self.is_observe_sidecar {
            if inner
                .observe_active
                .as_ref()
                .is_some_and(|j| j.serial == self.serial)
            {
                inner.observe_active.take();
            }
        } else if inner.active.as_ref().is_some_and(|j| j.serial == self.serial) {
            inner.active.take();
        }
    }
}

impl BrainSlot {
    fn acquire(&self, id: &str, task: BrainTask) -> Option<(BrainLease<'_>, AbortRegistration)> {
        self.acquire_with_concurrency(id, task, false)
    }

    /// Acquires either the main priority-preempting slot (local `-np 1` single-slot or Foreground/Proactive output)
    /// or a concurrent `observe_active` sidecar slot when `allow_concurrent_observe` is enabled (HTTPS APIs),
    /// ensuring background observation continues seamlessly while the user types or the AI replies (`REQ-OBS-03`).
    fn acquire_with_concurrency(
        &self,
        id: &str,
        task: BrainTask,
        allow_concurrent_observe: bool,
    ) -> Option<(BrainLease<'_>, AbortRegistration)> {
        let mut inner = self.0.lock().unwrap();
        if allow_concurrent_observe && task == BrainTask::Observe {
            if inner.observe_active.is_some() {
                return None;
            }
            inner.serial += 1;
            let serial = inner.serial;
            let (abort, reg) = AbortHandle::new_pair();
            inner.observe_active = Some(ActiveJob {
                id: id.to_string(),
                task,
                serial,
                abort,
            });
            return Some((
                BrainLease {
                    slot: self,
                    serial,
                    is_observe_sidecar: true,
                },
                reg,
            ));
        }
        if let Some(active) = inner.active.as_ref() {
            if task == BrainTask::Foreground || task > active.task {
                if let Some(old) = inner.active.take() {
                    old.abort.abort();
                }
            } else {
                return None;
            }
        }
        inner.serial += 1;
        let serial = inner.serial;
        let (abort, reg) = AbortHandle::new_pair();
        inner.active = Some(ActiveJob {
            id: id.to_string(),
            task,
            serial,
            abort,
        });
        Some((
            BrainLease {
                slot: self,
                serial,
                is_observe_sidecar: false,
            },
            reg,
        ))
    }

    fn store_media(
        &self,
        id: String,
        frames: Vec<(String, String)>,
        audio_b64: Option<String>,
    ) {
        if frames.is_empty() && audio_b64.is_none() {
            return;
        }
        let mut inner = self.0.lock().unwrap();
        inner.media_cache.retain(|m| m.id != id);
        inner.media_cache.push_back(CachedTurnMedia {
            id,
            frames,
            audio_b64,
        });
        while inner.media_cache.len() > MAX_CACHED_MEDIA_TURNS {
            inner.media_cache.pop_front();
        }
    }

    fn lookup_media(&self, id: &str) -> Option<(Vec<(String, String)>, Option<String>)> {
        let inner = self.0.lock().unwrap();
        inner
            .media_cache
            .iter()
            .find(|m| m.id == id)
            .map(|m| (m.frames.clone(), m.audio_b64.clone()))
    }

    pub fn clear_media_cache(&self) {
        self.0.lock().unwrap().media_cache.clear();
    }

    /// Aborts any background (`Observe` or `Proactive`) request without interrupting owner chat.
    pub fn abort_background(&self) -> bool {
        let mut inner = self.0.lock().unwrap();
        if inner
            .active
            .as_ref()
            .is_some_and(|j| j.task != BrainTask::Foreground)
        {
            if let Some(old) = inner.active.take() {
                old.abort.abort();
                return true;
            }
        }
        false
    }

    pub fn cancel(&self, id: Option<&str>) {
        let mut inner = self.0.lock().unwrap();
        let should_cancel = match (inner.active.as_ref(), id) {
            (Some(_), None) => true,
            (Some(j), Some(target)) => j.id == target,
            (None, _) => false,
        };
        if should_cancel {
            if let Some(old) = inner.active.take() {
                old.abort.abort();
            }
        }
    }
}

pub fn extract_timings_from_value(val: &Value, out: &mut TurnTimings) {
    if let Some(n) = val
        .pointer("/timings/cache_n")
        .or_else(|| val.pointer("/usage/prompt_tokens_details/cached_tokens"))
        .and_then(Value::as_u64)
    {
        out.cached_tokens = Some(n);
    }
    if let Some(n) = val
        .pointer("/usage/prompt_tokens")
        .or_else(|| val.pointer("/timings/prompt_n"))
        .and_then(Value::as_u64)
    {
        out.prompt_tokens = Some(n);
    }
    if let Some(ms) = val.pointer("/timings/prompt_ms").and_then(Value::as_f64) {
        out.prompt_ms = Some((ms * 10.0).round() / 10.0);
    }
    if let Some(n) = val
        .pointer("/timings/predicted_n")
        .or_else(|| val.pointer("/usage/completion_tokens"))
        .and_then(Value::as_u64)
    {
        out.eval_tokens = Some(n);
    }
    if let Some(ms) = val.pointer("/timings/predicted_ms").and_then(Value::as_f64) {
        out.eval_ms = Some((ms * 10.0).round() / 10.0);
    }
}

/// Shared HTTP POST builder attaching Bearer API key whenever configured (Frontier HTTPS or local proxy).
fn build_completion_post(
    client: &reqwest::Client,
    settings: &AppSettings,
    body: &Value,
    timeout_secs: u64,
) -> reqwest::RequestBuilder {
    let url = format!("{}/chat/completions", normalize_base_url(&settings.base_url));
    let mut req = client
        .post(&url)
        .json(body)
        .timeout(Duration::from_secs(timeout_secs));
    if !settings.api_key.trim().is_empty() {
        req = req.bearer_auth(settings.api_key.trim());
    }
    req
}

/// Validates JPEG magic bytes (`FFD8 ... FFD9`) and extracts `(width, height)` from SOF0/SOF2 markers.
pub fn inspect_jpeg_data_url(data_url: &str) -> (usize, bool, Option<(u32, u32)>) {
    let Some((_, b64)) = data_url.split_once("base64,") else {
        return (0, false, None);
    };
    let Ok(bytes) = STANDARD.decode(b64) else {
        return (0, false, None);
    };
    let len = bytes.len();
    let magic_ok = len >= 4
        && bytes[0] == 0xFF
        && bytes[1] == 0xD8
        && bytes[len - 2] == 0xFF
        && bytes[len - 1] == 0xD9;
    let mut dims = None;
    if magic_ok {
        let mut i = 2usize;
        while i + 8 < len {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
                i += 2;
                continue;
            }
            let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if matches!(marker, 0xC0 | 0xC1 | 0xC2) && i + 9 < len {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                dims = Some((w, h));
                break;
            }
            if seg_len < 2 {
                break;
            }
            i += 2 + seg_len;
        }
    }
    (len, magic_ok, dims)
}

/// Strips supplementary pictorial emojis while preserving technical symbols (`✓`, `✗`, `⚠`).
pub fn strip_chat_emojis(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !matches!(
                ch as u32,
                0x1F300..=0x1FAFF | 0xFE0E..=0xFE0F | 0x200D
            )
        })
        .collect()
}

/// Strips standalone jamo laugh/cry runs (`ㅋㅋ`, `ㅠㅠ`, `ㅜㅜ`, `ㅎㅎ`) inline and trailing.
pub fn strip_jamo_laugh_cry_tail(text: &str) -> String {
    let trimmed = text.trim();
    let is_jamo_lc = |c: char| matches!(c, 'ㅠ' | 'ㅜ' | 'ㅋ' | 'ㅎ');
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    let mut i = 0usize;
    while i < chars.len() {
        if is_jamo_lc(chars[i]) {
            let start = i;
            while i < chars.len() && is_jamo_lc(chars[i]) {
                i += 1;
            }
            if i - start >= 2 || i == chars.len() {
                continue;
            }
            for &ch in &chars[start..i] {
                out.push(ch);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    let normalized = out
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(|c| matches!(c, 'ㅠ' | 'ㅜ' | 'ㅋ' | 'ㅎ' | ';'))
        .trim()
        .to_string();
    if normalized.chars().count() >= 2 {
        normalized
    } else {
        trimmed.to_string()
    }
}

fn strip_internal_control_prefixes(text: &str) -> &str {
    let mut cur = text.trim();
    loop {
        let next = cur
            .strip_prefix("[Notice]")
            .or_else(|| cur.strip_prefix("[notice]"))
            .or_else(|| cur.strip_prefix("[NOTICE]"))
            .or_else(|| cur.strip_prefix("Notice:"))
            .or_else(|| cur.strip_prefix("AIRI:"))
            .or_else(|| cur.strip_prefix("AIRI :"))
            .map(|s| s.trim_start_matches([':', '：', '-', ' ']));
        match next {
            Some(stripped) => cur = stripped.trim(),
            None => return cur,
        }
    }
}

/// Normalizes any `[SILENT]` control variant including inner/outer whitespace (`[ SILENT ]`, `[ silent ]`).
pub fn is_silent_control_token(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let compact: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase();
    compact == "SILENT"
        || compact == "[SILENT]"
        || compact.starts_with("[SILENT")
        || compact == "침묵"
        || compact == "없음"
        || compact == "NULL"
        || compact == "NONE"
}

pub fn sanitize_foreground_chat_reply(reply: &str, is_polite: bool, has_media: bool) -> String {
    let clean_emoji = strip_chat_emojis(reply);
    let trimmed = strip_internal_control_prefixes(&clean_emoji);
    let is_silent_leak = is_silent_control_token(trimmed);
    if is_silent_leak {
        if has_media {
            if is_polite {
                "지금 잡힌 화면·소리 정보만으로는 그 부분이 정확히 안 보여요. 어떤 장면인지 한 번만 짚어주실래요?".into()
            } else {
                "지금 잡힌 화면·소리 정보만으로는 그 부분이 정확히 안 잡히네. 어떤 장면인지 한 번만 짚어줄래?".into()
            }
        } else if is_polite {
            "응답을 생성하지 못했어요. 다시 한 번 말씀해 주실래요?".into()
        } else {
            "응답이 비어 버렸네. 다시 한 번 물어봐 줄래?".into()
        }
    } else {
        trimmed.to_string()
    }
}

const META_LEAK_MARKERS: &[&str] = &[
    "[영상 시청 타임라인",
    "[확인된 사실]",
    "[직전 영상 대사]",
    "[참고 배경",
    "[이전 대화 요약]",
    "[직전 에이전트 발언]",
    "[Context]",
    "Earlier Beats",
    "Session Memory",
    "Previous State",
];

fn is_vague_proactive_filler(text: &str) -> bool {
    if META_LEAK_MARKERS.iter().any(|p| text.contains(p)) {
        return true;
    }
    let passive_markers = [
        "새로운 전개 포인트는 없",
        "지켜봐야겠",
        "별다른 변화가 없",
        "특이한 점은 없",
    ];
    if passive_markers.iter().any(|p| text.contains(p)) {
        return true;
    }
    let has_vague_mood = (text.contains("표정") || text.contains("분위기"))
        && (text.contains("왠지 모르게") || text.contains("복잡해 보이") || text.contains("심각해 보이"));
    let has_confused_ask = ["무슨 일", "무슨 상황", "무슨 얘기", "무슨 이야기"]
        .iter()
        .any(|p| text.contains(p))
        && ["모르겠", "알려줄", "알려줘"].iter().any(|q| text.contains(q));
    has_vague_mood || has_confused_ask
}

/// Parses optional video-chatter output (`[SILENT]` or 1-line reaction). Uses actual `finish_reason`
/// rather than brittle character-ending guesswork to reject length-truncated outputs.
pub fn parse_proactive_chatter_reply(raw: &str, finish_reason: Option<&str>) -> ProactiveReply {
    let empty_silent = || ProactiveReply {
        action: "stay_silent".into(),
        message: String::new(),
        attached_count: 0,
        attached_audio: false,
        audio_duration_ms: 0,
        newest_frame_ms: 0,
        newest_audio_ms: 0,
        media_id: None,
        prompt_cached_tokens: None,
        prompt_ms: None,
        eval_ms: None,
    };
    if finish_reason == Some("length") {
        return empty_silent();
    }
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let no_emoji = strip_chat_emojis(first_line);
    let no_jamo = strip_jamo_laugh_cry_tail(&no_emoji);
    let trimmed = strip_internal_control_prefixes(&no_jamo)
        .replace("화면 속 인물이 ", "")
        .replace("화면 속 인물들이 ", "")
        .trim()
        .to_string();
    if is_silent_control_token(&trimmed) || is_vague_proactive_filler(&trimmed) {
        return empty_silent();
    }
    ProactiveReply {
        action: "speak".into(),
        message: trimmed,
        attached_count: 0,
        attached_audio: false,
        audio_duration_ms: 0,
        newest_frame_ms: 0,
        newest_audio_ms: 0,
        media_id: None,
        prompt_cached_tokens: None,
        prompt_ms: None,
        eval_ms: None,
    }
}

/// Parses Desktop Help Proposal output cleanly WITHOUT applying video-chatter tone/filler filters.
pub fn parse_desktop_proposal_reply(raw: &str) -> ProactiveReply {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let no_emoji = strip_chat_emojis(first_line);
    let trimmed = strip_internal_control_prefixes(&no_emoji).trim().to_string();
    if is_silent_control_token(&trimmed) {
        ProactiveReply {
            action: "stay_silent".into(),
            message: String::new(),
            attached_count: 0,
            attached_audio: false,
            audio_duration_ms: 0,
            newest_frame_ms: 0,
            newest_audio_ms: 0,
            media_id: None,
            prompt_cached_tokens: None,
            prompt_ms: None,
            eval_ms: None,
        }
    } else {
        ProactiveReply {
            action: "speak".into(),
            message: trimmed,
            attached_count: 0,
            attached_audio: false,
            audio_duration_ms: 0,
            newest_frame_ms: 0,
            newest_audio_ms: 0,
            media_id: None,
            prompt_cached_tokens: None,
            prompt_ms: None,
            eval_ms: None,
        }
    }
}

fn build_labeled_evidence_entries(
    items: &[LabeledEvidence],
) -> (Vec<(String, String)>, Vec<(SelectedFrameAudit, String)>) {
    let mut entries = Vec::with_capacity(items.len());
    let mut audits = Vec::with_capacity(items.len());
    for (order, item) in items.iter().enumerate() {
        if let Some(url) = item.frame.data_url.as_ref() {
            entries.push((item.label.clone(), url.clone()));
            audits.push((
                SelectedFrameAudit {
                    id: item.frame.id,
                    order,
                    source: item.frame.source.as_str().to_string(),
                    wall_ms: item.frame.at_ms,
                    media_pos_ms: item.frame.media_position_ms,
                    playback_gen: item.frame.playback_gen,
                    label: item.label.clone(),
                },
                url.clone(),
            ));
        }
    }
    (entries, audits)
}

fn parse_state_delta_items(val: &Value) -> Vec<StateDeltaItem> {
    let Some(arr) = val.get("state_delta").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter() {
        if out.len() >= 3 {
            break;
        }
        let op = item
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !matches!(op.as_str(), "set" | "upsert_entity" | "close_thread") {
            continue;
        }
        let key: String = item
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.')
            .take(40)
            .collect();
        if key.is_empty() {
            continue;
        }
        let val_text: String = item
            .get("val")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(100)
            .collect();
        if op != "close_thread" && val_text.is_empty() {
            continue;
        }
        let conf = match item
            .get("conf")
            .and_then(Value::as_str)
            .unwrap_or("uncertain")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "confirmed" => "confirmed",
            _ => "uncertain",
        };
        out.push(StateDeltaItem {
            op,
            key,
            val: val_text,
            conf: conf.into(),
        });
    }
    out
}

/// Parses unified 1-call `{"beat":"...","say":"...","state_delta":[...]}` JSON output.
pub fn parse_observe_and_react_output_with_delta(
    raw: &str,
    finish_reason: Option<&str>,
    allow_speak: bool,
) -> (String, ProactiveReply, Vec<StateDeltaItem>) {
    let trimmed = raw.trim();
    let unfenced = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .split_once('\n')
            .map(|(_, b)| b)
            .unwrap_or(rest);
        after_lang.trim().trim_end_matches("```").trim()
    } else {
        trimmed
    };
    let candidate_json = if let (Some(l), Some(r)) = (unfenced.find('{'), unfenced.rfind('}')) {
        if r > l {
            unfenced[l..=r].to_string()
        } else {
            unfenced.to_string()
        }
    } else if let Some(l) = unfenced.find('{') {
        // Recover missing closing brace seen on local 9B models (e.g. `{"beat":"...","say":"...?"`)
        let slice = unfenced[l..].trim_end();
        if slice.ends_with('"') {
            format!("{slice}}}")
        } else {
            format!("{slice}\"}}")
        }
    } else {
        unfenced.to_string()
    };

    let parsed_val = serde_json::from_str::<Value>(&candidate_json).ok().or_else(|| {
        let trimmed_c = candidate_json.trim_end();
        if trimmed_c.starts_with('{') && !trimmed_c.ends_with('}') {
            serde_json::from_str::<Value>(&format!("{trimmed_c}}}")).ok()
        } else {
            None
        }
    });

    if let Some(val) = parsed_val {
        let raw_beat = val.get("beat").and_then(Value::as_str).unwrap_or("");
        let beat = strip_chat_emojis(raw_beat)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches(['-', '•', ' '])
            .chars()
            .take(160)
            .collect::<String>();
        let raw_say = val.get("say").and_then(Value::as_str).unwrap_or("[SILENT]");
        let reply = if allow_speak {
            parse_proactive_chatter_reply(raw_say, finish_reason)
        } else {
            parse_proactive_chatter_reply("[SILENT]", None)
        };
        let deltas = parse_state_delta_items(&val);
        return (beat, reply, deltas);
    }

    // Graceful fallback if a smaller model emitted plain 1-line text instead of JSON
    let beat = strip_chat_emojis(unfenced)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !is_silent_control_token(l))
        .unwrap_or("")
        .trim_start_matches(['-', '•', ' '])
        .chars()
        .take(160)
        .collect::<String>();
    (beat, parse_proactive_chatter_reply("[SILENT]", None), Vec::new())
}

/// Parses unified 1-call `{"beat":"...","say":"..."}` JSON output (or gracefully falls back to 1-line beat).
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_observe_and_react_output(
    raw: &str,
    finish_reason: Option<&str>,
    allow_speak: bool,
) -> (String, ProactiveReply) {
    let (beat, reply, _) = parse_observe_and_react_output_with_delta(raw, finish_reason, allow_speak);
    (beat, reply)
}

/// Splits `dynamic_system_suffix` into:
/// - `stable_prefix`: append-only `[Context]`, `[확인된 사실]`, `[영상 시청 타임라인]`, `[이전 대화 요약]`
///   placed STRICTLY BEFORE volatile `image_url` parts to activate OpenAI automatic Prompt Caching!
/// - `volatile_suffix`: per-turn `[직전 영상 대사]` / `[참고 배경]` placed AFTER `image_url` parts.
pub fn split_stable_and_volatile_context(dynamic_context: Option<&str>) -> (String, String) {
    let Some(raw) = dynamic_context.map(str::trim).filter(|s| !s.is_empty()) else {
        return (String::new(), String::new());
    };
    let mut stable = Vec::new();
    let mut volatile = Vec::new();
    for block in raw.split("\n\n").map(str::trim).filter(|s| !s.is_empty()) {
        if block.starts_with("[직전 영상 대사]") || block.starts_with("[참고 배경") {
            volatile.push(block);
        } else {
            stable.push(block);
        }
    }
    (stable.join("\n\n"), volatile.join("\n\n"))
}

/// Places cache-stable prefix text BEFORE volatile `image_url` + `input_audio` parts,
/// and keeps the volatile turn text/question AFTER media parts.
pub fn attach_evidence_with_stable_prefix(
    msg: &mut ChatMessage,
    stable_prefix: Option<&str>,
    frame_entries: &[(String, String)],
    audio_wav_b64: Option<&str>,
) -> (usize, bool) {
    let prefix_clean = stable_prefix.map(str::trim).filter(|s| !s.is_empty());
    if prefix_clean.is_none() && frame_entries.is_empty() && audio_wav_b64.is_none() {
        return (0, false);
    }
    let mut parts: Vec<Value> = Vec::new();
    if let Some(p) = prefix_clean {
        parts.push(json!({ "type": "text", "text": p }));
    }
    for (label, url) in frame_entries {
        if !label.is_empty() {
            parts.push(json!({ "type": "text", "text": label }));
        }
        parts.push(json!({
            "type": "image_url",
            "image_url": { "url": url }
        }));
    }
    let img_count = frame_entries.len();
    let mut has_audio = false;
    if let Some(wav) = audio_wav_b64.filter(|s| !s.is_empty()) {
        parts.push(json!({
            "type": "input_audio",
            "input_audio": {
                "data": wav,
                "format": "wav"
            }
        }));
        has_audio = true;
    }

    match &mut msg.content {
        Value::String(text) => {
            let owned = std::mem::take(text);
            if !owned.trim().is_empty() {
                parts.push(json!({ "type": "text", "text": owned }));
            }
            msg.content = Value::Array(parts);
            (img_count, has_audio)
        }
        Value::Array(existing) => {
            let mut combined = parts;
            combined.append(existing);
            *existing = combined;
            (img_count, has_audio)
        }
        _ => (0, false),
    }
}

/// Attaches chronological `(label, image_url)` evidence + optional native `input_audio` WAV to a message.
pub fn attach_evidence_to_message(
    msg: &mut ChatMessage,
    frame_entries: &[(String, String)],
    audio_wav_b64: Option<&str>,
) -> (usize, bool) {
    attach_evidence_with_stable_prefix(msg, None, frame_entries, audio_wav_b64)
}

fn prepend_context_to_message(msg: &mut ChatMessage, context: &str) {
    let clean = context.trim();
    if clean.is_empty() {
        return;
    }
    match &mut msg.content {
        Value::String(text) => {
            let owned = std::mem::take(text);
            *text = if owned.trim().is_empty() {
                clean.to_string()
            } else {
                format!("{clean}\n\n{owned}")
            };
        }
        Value::Array(parts) => {
            if let Some(last_text) = parts
                .iter_mut()
                .rev()
                .find(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|p| p.get_mut("text"))
            {
                if let Some(existing) = last_text.as_str() {
                    *last_text = json!(format!("{clean}\n\n{existing}"));
                    return;
                }
            }
            parts.push(json!({ "type": "text", "text": clean }));
        }
        _ => {}
    }
}

/// Extracts raw user text from input messages BEFORE `dynamic_context` is folded so Whisper/title text
/// can never hijack `visual_sensing::select_evidence_structured`.
pub fn extract_raw_last_user_query(input_messages: &[BrainInputMessage]) -> String {
    let Some(last_u) = input_messages.iter().rev().find(|m| m.role == "user") else {
        return String::new();
    };
    let full = match &last_u.content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                (p.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| p.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    // If frontend prefixed `사용자: <utterance>` after context blocks, isolate strictly the user line!
    if let Some((_, after)) = full.rsplit_once("사용자:") {
        after.trim().to_string()
    } else {
        full.trim().to_string()
    }
}

/// Converts finalized 6-beat immutable timeline blocks into separate prior `(user, assistant)`
/// message pairs inserted directly after `messages[0]` (`system`), enabling OpenAI Prompt Caching
/// to cache past the system-prompt boundary across long videos!
pub fn build_frozen_beat_chunk_messages(chunks: Option<&[String]>) -> Vec<ChatMessage> {
    let Some(list) = chunks else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.len() * 2);
    for (idx, raw) in list.iter().enumerate() {
        let clean = raw.trim();
        if clean.is_empty() {
            continue;
        }
        out.push(ChatMessage {
            role: "user".into(),
            content: json!(format!("[고정 시청 타임라인 블록 #{}]\n{}", idx + 1, clean)),
        });
        out.push(ChatMessage {
            role: "assistant".into(),
            content: json!("확인."),
        });
    }
    out
}

pub fn assemble_folded_messages(
    frozen_system_prompt: String,
    dynamic_context: Option<&str>,
    input_messages: Vec<BrainInputMessage>,
    brain: &BrainSlot,
    rehydrate_media: bool,
) -> Vec<ChatMessage> {
    let mut system_parts = Vec::new();
    if !frozen_system_prompt.trim().is_empty() {
        system_parts.push(frozen_system_prompt);
    }
    let mut body_msgs = Vec::with_capacity(input_messages.len());
    for item in input_messages {
        if item.role == "system" {
            if let Some(txt) = item.content.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                system_parts.push(txt.to_string());
            }
            continue;
        }
        let mut msg = ChatMessage {
            role: item.role,
            content: item.content,
        };
        if rehydrate_media && msg.role == "user" {
            if let Some(mid) = item.media_id.as_deref() {
                if let Some((frames, audio)) = brain.lookup_media(mid) {
                    attach_evidence_to_message(&mut msg, &frames, audio.as_deref());
                }
            }
        }
        body_msgs.push(msg);
    }

    if let Some(dyn_ctx) = dynamic_context.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(last_user) = body_msgs.iter_mut().rev().find(|m| m.role == "user") {
            prepend_context_to_message(last_user, dyn_ctx);
        } else {
            system_parts.push(dyn_ctx.to_string());
        }
    }

    let mut out = Vec::with_capacity(body_msgs.len() + 1);
    if !system_parts.is_empty() {
        out.push(ChatMessage {
            role: "system".into(),
            content: json!(system_parts.join("\n\n")),
        });
    }
    out.extend(body_msgs);
    out
}

/// Persists turn audit trace and optional decoded media replay bundle off the Tokio async worker.
async fn persist_turn_audit_async(
    trace_path: std::path::PathBuf,
    logs_dir: std::path::PathBuf,
    save_replay: bool,
    body: Value,
    audit_frames: Vec<(SelectedFrameAudit, String)>,
    audio_b64: Option<String>,
    mut record: TurnAuditRecord,
) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        if save_replay {
            let _ = save_replay_bundle(
                &logs_dir,
                &body,
                &audit_frames,
                audio_b64.as_deref(),
                &mut record,
            );
        }
        append_audit_trace(&trace_path, &record);
        record.replay_dir
    })
    .await
    .ok()
    .flatten()
}

struct ExecutedToolOutcome {
    tool_message: Value,
    extra_images: Vec<(String, String)>,
    extra_audits: Vec<(SelectedFrameAudit, String)>,
    proposed_action: Option<ProposedDesktopAction>,
    trace_step: ToolTraceStep,
    is_error: bool,
}

async fn execute_agent_tool_call(
    tc: &AccumulatedToolCall,
    client: &reqwest::Client,
    visual: &VisualSensingState,
    audio: &AppAudio,
    desktop: &DesktopObserverState,
    memory: &MemoryStore,
    audio_token: Option<&str>,
) -> ExecutedToolOutcome {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    let mut extra_images = Vec::new();
    let mut extra_audits = Vec::new();
    let mut proposed_action = None;

    let result_json = match tc.name.as_str() {
        "inspect_past_frames" => {
            let ts_sec = args.get("timestamp_sec").and_then(Value::as_u64).unwrap_or(0);
            let sel = visual.select_frame_near_timestamp(ts_sec, 2);
            if sel.status == EvidenceStatus::Found && !sel.selected.is_empty() {
                let (entries, audits) = build_labeled_evidence_entries(&sel.selected);
                let count = entries.len();
                let labels: Vec<String> = entries.iter().map(|(l, _)| l.clone()).collect();
                extra_images.extend(entries);
                extra_audits.extend(audits);
                json!({
                    "found": true,
                    "timestamp_sec": ts_sec,
                    "frame_count": count,
                    "labels": labels,
                    "note": "조회된 과거 화면 이미지를 아래 user 메시지에 첨부했습니다."
                })
            } else {
                json!({
                    "found": false,
                    "timestamp_sec": ts_sec,
                    "reason": sel.reason,
                    "note": "요청한 과거 시점의 저장된 키프레임이 없습니다. 추측하지 말고 모른다고 솔직히 답하세요."
                })
            }
        }
        "zoom_current_frame" => {
            let target = args
                .get("focus_target")
                .and_then(Value::as_str)
                .unwrap_or("현재 화면");
            if let Some(hd) = visual.latest_hd_keyframe_1280() {
                if let Some(url) = hd.data_url.clone() {
                    let label = format!("[1280px 고해상도 확대 · {target}]");
                    extra_images.push((label.clone(), url.clone()));
                    extra_audits.push((
                        SelectedFrameAudit {
                            id: hd.id,
                            order: 0,
                            source: "video_hd".into(),
                            wall_ms: hd.at_ms,
                            media_pos_ms: hd.media_position_ms,
                            playback_gen: hd.playback_gen,
                            label,
                        },
                        url,
                    ));
                    json!({
                        "found": true,
                        "resolution": "1280px",
                        "note": "고해상도 1280px 이미지를 아래 user 메시지에 첨부했습니다."
                    })
                } else {
                    json!({ "found": false, "reason": "no_hd_data_url" })
                }
            } else {
                json!({ "found": false, "reason": "no_raw_frame_available" })
            }
        }
        "search_transcript" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let hits = audio.search_transcript_lines(audio_token, query, 8);
            if hits.is_empty() {
                json!({
                    "found": false,
                    "query": query,
                    "lines": [],
                    "note": "해당 키워드와 일치하는 음성 전사·자막 기록이 없습니다."
                })
            } else {
                let lines: Vec<String> = hits.into_iter().map(|(_, text)| text).collect();
                json!({
                    "found": true,
                    "query": query,
                    "lines": lines
                })
            }
        }
        "web_search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            crate::web_search::execute_web_search(client, query).await
        }
        "query_memory" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let source = args.get("source").and_then(Value::as_str);
            let since_sec = args.get("since_sec").and_then(Value::as_i64);
            let until_sec = args.get("until_sec").and_then(Value::as_i64);
            memory.query_memory(query, source, since_sec, until_sec, Some(6))
        }
        "inspect_work_window" => {
            let targets = desktop.permitted_targets();
            if let Some(target) = targets.first().cloned() {
                let snap = desktop.poll_target_sync(Some(target.hwnd));
                if let Ok(url) = capture_permitted_desktop_frame_1280(desktop, target.hwnd) {
                    let label = format!("[허용된 작업 창 1280px · {}]", snap.document_title);
                    extra_images.push((label.clone(), url.clone()));
                    extra_audits.push((
                        SelectedFrameAudit {
                            id: target.hwnd as u64,
                            order: 0,
                            source: "desktop".into(),
                            wall_ms: snap.observed_at_ms,
                            media_pos_ms: None,
                            playback_gen: 0,
                            label,
                        },
                        url,
                    ));
                }
                json!({
                    "found": true,
                    "title": snap.document_title,
                    "url": snap.url,
                    "is_media_page": snap.is_media_playback_url,
                    "errors": snap.errors.iter().map(|e| json!({"category": e.category, "summary": e.summary})).collect::<Vec<_>>(),
                    "controls": snap.interactive_controls.iter().take(12).map(|c| json!({"control_id": c.control_id, "name": c.name, "type": c.control_type})).collect::<Vec<_>>(),
                })
            } else {
                json!({
                    "found": false,
                    "reason": "허용된 작업 창이 설정되어 있지 않습니다."
                })
            }
        }
        "propose_desktop_action" => {
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("");
            let control_id = args
                .get("control_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("사용자 요청 작업 실행")
                .to_string();
            let targets = desktop.permitted_targets();
            if let Some(target) = targets.first().cloned() {
                if !desktop.is_permitted_hwnd(target.hwnd) {
                    json!({ "proposed": false, "reason": "허용되지 않은 창입니다." })
                } else if kind == "uia_invoke_control" {
                    if let Some(cid) = control_id.as_deref() {
                        if let Some(verified) = desktop.find_verified_control(target.hwnd, cid) {
                            proposed_action = Some(ProposedDesktopAction {
                                kind: kind.to_string(),
                                target_hwnd: target.hwnd,
                                target_title: target.title.clone(),
                                label: format!("'{}'의 [{}] 버튼 실행", target.title, verified.name),
                                control_id: Some(verified.control_id.clone()),
                                control_name: Some(verified.name.clone()),
                                reason: reason.clone(),
                            });
                            json!({
                                "proposed": true,
                                "approval_required": true,
                                "control_name": verified.name,
                                "note": "사용자에게 승인 카드를 띄웠습니다. 아직 자동 실행하지 않았음을 안내하세요."
                            })
                        } else {
                            json!({ "proposed": false, "reason": "검증된 UIA 목록에 없는 control_id입니다." })
                        }
                    } else {
                        json!({ "proposed": false, "reason": "control_id가 필요합니다." })
                    }
                } else if matches!(kind, "browser_reload" | "focus_window") {
                    let label = if kind == "browser_reload" {
                        format!("'{}' 페이지 새로고침", target.title)
                    } else {
                        format!("'{}' 창 앞으로 가져오기", target.title)
                    };
                    proposed_action = Some(ProposedDesktopAction {
                        kind: kind.to_string(),
                        target_hwnd: target.hwnd,
                        target_title: target.title.clone(),
                        label,
                        control_id: None,
                        control_name: None,
                        reason: reason.clone(),
                    });
                    json!({
                        "proposed": true,
                        "approval_required": true,
                        "note": "사용자에게 승인 카드를 띄웠습니다. 아직 자동 실행하지 않았음을 안내하세요."
                    })
                } else {
                    json!({ "proposed": false, "reason": "지원하지 않는 액션 종류입니다." })
                }
            } else {
                json!({ "proposed": false, "reason": "허용된 작업 창이 없습니다." })
            }
        }
        "list_tools" => {
            let category = args.get("category").and_then(Value::as_str).unwrap_or("all");
            describe_tool_catalog(
                category,
                audio_token.is_some() || visual.latest_hd_keyframe_1280().is_some(),
                !desktop.permitted_targets().is_empty(),
            )
        }
        other => json!({ "error": format!("알 수 없는 도구: {other}") }),
    };

    let err_msg = result_json
        .get("error")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(160).collect::<String>());
    let is_error = err_msg.is_some();
    let result_summary: String = result_json.to_string().chars().take(220).collect();
    let trace_step = ToolTraceStep {
        tool: tc.name.clone(),
        args: tc.arguments.chars().take(200).collect(),
        result_summary,
        error: err_msg,
    };

    ExecutedToolOutcome {
        tool_message: json!({
            "role": "tool",
            "tool_call_id": tc.id,
            "name": tc.name,
            "content": result_json.to_string(),
        }),
        extra_images,
        extra_audits,
        proposed_action,
        trace_step,
        is_error,
    }
}

/// Executes one SSE streaming POST to `/v1/chat/completions`, emitting `"chat-delta"` chunks live
/// and returning accumulated content + any OpenAI `tool_calls`.
async fn run_sse_completion(
    app: &tauri::AppHandle,
    client: &reqwest::Client,
    settings: &AppSettings,
    body: &Value,
    request_id: &str,
    emit_deltas: bool,
) -> Result<SseStreamAccumulator, String> {
    let resp = build_completion_post(client, settings, body, 60)
        .send()
        .await
        .map_err(|e| format!("모델 서버 요청 실패: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err_txt = resp.text().await.unwrap_or_default();
        return Err(format!(
            "모델 응답 오류 ({status}): {}",
            err_txt.chars().take(240).collect::<String>()
        ));
    }
    let mut stream = resp.bytes_stream();
    let mut acc = SseStreamAccumulator::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("스트림 중단: {e}"))?;
        for raw_delta in acc.push_bytes(&chunk) {
            if emit_deltas {
                let visible = strip_chat_emojis(&raw_delta);
                if !visible.is_empty() {
                    let _ = app.emit(
                        "chat-delta",
                        ChatDelta {
                            request_id: request_id.to_string(),
                            content: visible,
                        },
                    );
                }
            }
        }
    }
    for raw_delta in acc.finish_pending() {
        if emit_deltas {
            let visible = strip_chat_emojis(&raw_delta);
            if !visible.is_empty() {
                let _ = app.emit(
                    "chat-delta",
                    ChatDelta {
                        request_id: request_id.to_string(),
                        content: visible,
                    },
                );
            }
        }
    }
    Ok(acc)
}

fn resolve_active_persona(state: &AppState, settings: &AppSettings) -> PersonaSpec {
    load_persona(Some(state.personas_dir.as_path()), &settings.persona_id)
}

#[tauri::command]
pub async fn v2_chat_stream(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    visual: State<'_, VisualSensingState>,
    audio: State<'_, AppAudio>,
    desktop: State<'_, DesktopObserverState>,
    memory: State<'_, MemoryStore>,
    request_id: String,
    messages: Vec<BrainInputMessage>,
    dynamic_system_suffix: Option<String>,
    frozen_beat_chunks: Option<Vec<String>>,
    intent_kind: Option<String>,
    target_desktop_hwnd: Option<usize>,
    attach_frame: bool,
    since_frame_ms: Option<u64>,
    attach_pair: Option<bool>,
    hd_detail: Option<bool>,
    extra_image_url: Option<String>,
    audio_token: Option<String>,
    attach_audio: Option<bool>,
    since_audio_ms: Option<u64>,
    media_turn_id: Option<String>,
) -> Result<ChatStreamResult, String> {
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Foreground) else {
        return Err("이전 답변을 중단하는 중입니다.".into());
    };
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    let persona = resolve_active_persona(&state, &settings);
    let frozen_prompt = build_system_prompt_with_persona(&settings, &persona, PromptMode::Chat);
    let desktop_hwnd = target_desktop_hwnd.unwrap_or(0);
    let intent_label = intent_kind.clone().unwrap_or_else(|| "live_chat".into());

    // CRITICAL FIX: Extract raw user question BEFORE folding `dynamic_system_suffix` so Whisper text
    // or video titles containing "3분 전" NEVER hijack `visual.select_evidence_structured`!
    let raw_user_query = extract_raw_last_user_query(&messages);

    let will_attach_fresh_media = extra_image_url
        .as_deref()
        .is_some_and(|s| s.starts_with("data:image/"))
        || desktop_hwnd != 0
        || (attach_frame && caps.supports_vision)
        || (attach_audio.unwrap_or(false) && caps.supports_audio);
    let (stable_ctx, volatile_ctx) = split_stable_and_volatile_context(dynamic_system_suffix.as_deref());
    let mut full = assemble_folded_messages(
        frozen_prompt,
        if volatile_ctx.is_empty() { None } else { Some(volatile_ctx.as_str()) },
        messages,
        &brain,
        !will_attach_fresh_media,
    );
    let chunk_msgs = build_frozen_beat_chunk_messages(frozen_beat_chunks.as_deref());
    if !chunk_msgs.is_empty() && !full.is_empty() && full[0].role == "system" {
        let tail = full.split_off(1);
        full.extend(chunk_msgs);
        full.extend(tail);
    }

    let mut collected_frame_ids: Vec<u64> = Vec::new();
    let mut audit_frames: Vec<(SelectedFrameAudit, String)> = Vec::new();
    let mut evidence_status = "none".to_string();
    let mut newest_frame_ms = 0u64;

    let frame_entries: Vec<(String, String)> =
        if let Some(url) = extra_image_url.filter(|s| s.starts_with("data:image/")) {
            evidence_status = "found".into();
            if caps.supports_vision {
                audit_frames.push((
                    SelectedFrameAudit {
                        id: 0,
                        order: 0,
                        source: "user_upload".into(),
                        wall_ms: crate::app_audio::current_unix_ms(),
                        media_pos_ms: None,
                        playback_gen: 0,
                        label: "[사용자 첨부 이미지]".into(),
                    },
                    url.clone(),
                ));
                vec![("[사용자 첨부 이미지]".into(), url)]
            } else {
                Vec::new()
            }
        } else if desktop_hwnd != 0 {
            if caps.supports_vision {
                match capture_permitted_desktop_frame_1280(&desktop, desktop_hwnd) {
                    Ok(url) => {
                        evidence_status = "found".into();
                        let now = crate::app_audio::current_unix_ms();
                        audit_frames.push((
                            SelectedFrameAudit {
                                id: desktop_hwnd as u64,
                                order: 0,
                                source: "desktop".into(),
                                wall_ms: now,
                                media_pos_ms: None,
                                playback_gen: 0,
                                label: "[허용된 작업 창]".into(),
                            },
                            url.clone(),
                        ));
                        vec![("[허용된 작업 창]".into(), url)]
                    }
                    Err(_) => {
                        evidence_status = "not_found".into();
                        Vec::new()
                    }
                }
            } else {
                evidence_status = "partial".into();
                Vec::new()
            }
        } else if attach_frame && caps.supports_vision {
            let live_cap = if matches!(intent_label.as_str(), "compare_past_current" | "past_recall") {
                4
            } else {
                3
            };
            let want = if attach_pair.unwrap_or(true) {
                caps.max_images_per_turn.min(live_cap)
            } else {
                1
            };
            let mut sel = visual.select_evidence_structured(
                &raw_user_query,
                intent_kind.as_deref(),
                since_frame_ms.unwrap_or(0),
                want,
            );
            collected_frame_ids = sel.collected_ids;
            evidence_status = format!("{}:{}", sel.status.as_str(), sel.reason);
            // CRITICAL FIX: Only upgrade to live 1280px HD when selection is strictly `live_recent` —
            // NEVER overwrite past/relative/comparison frames with the current live frame!
            if hd_detail.unwrap_or(false)
                && sel.reason == "live_recent"
                && matches!(intent_label.as_str(), "live_chat" | "visual_detail")
                && !sel.selected.is_empty()
            {
                if let Some(hd) = visual.latest_hd_keyframe_1280() {
                    if let Some(last) = sel.selected.last_mut() {
                        last.frame = hd;
                    }
                }
            }
            newest_frame_ms = sel.selected.last().map(|e| e.frame.at_ms).unwrap_or(0);
            if sel.status == EvidenceStatus::NotFound
                && matches!(
                    intent_label.as_str(),
                    "relative_offset" | "compare_past_current" | "past_recall"
                )
            {
                if let Some(last_u) = full.last_mut().filter(|m| m.role == "user") {
                    prepend_context_to_message(
                        last_u,
                        "[근거 확인 불가] 요청한 과거 시점의 저장된 화면 프레임이 아직 없습니다. 최근 장면으로 대신 추측하지 말고, 화면 근거가 없어 확인할 수 없는 부분을 솔직히 밝혀라.",
                    );
                }
            }
            let (entries, audits) = build_labeled_evidence_entries(&sel.selected);
            audit_frames = audits;
            entries
        } else {
            Vec::new()
        };

    let audio_clip = if attach_audio.unwrap_or(false) && caps.supports_audio && desktop_hwnd == 0 {
        audio_token.as_deref().and_then(|tok| {
            audio.pull_native_wav(tok, 5_000, since_audio_ms.unwrap_or(0), 15_000)
        })
    } else {
        None
    };
    let audio_duration_ms = audio_clip.as_ref().map(|c| c.duration_ms).unwrap_or(0);
    let audio_window_ms = audio_clip.as_ref().map(|c| (c.start_ms, c.end_ms));
    let newest_audio_ms = audio_clip.as_ref().map(|c| c.end_ms).unwrap_or(0);
    let audio_b64 = audio_clip.map(|c| c.wav_base64);

    let (mut attached_count, attached_audio) =
        if let Some(last) = full.last_mut().filter(|m| m.role == "user") {
            attach_evidence_with_stable_prefix(
                last,
                if stable_ctx.is_empty() { None } else { Some(stable_ctx.as_str()) },
                &frame_entries,
                audio_b64.as_deref(),
            )
        } else {
            (0, false)
        };
    let attached_image = attached_count > 0;

    let stored_media_id = if attached_image || attached_audio {
        let mid = media_turn_id.unwrap_or_else(|| request_id.clone());
        brain.store_media(mid.clone(), frame_entries, audio_b64.clone());
        Some(mid)
    } else {
        None
    };

    let include_video_tools = attach_frame || audio_token.is_some();
    let include_desktop_tools = !desktop.permitted_targets().is_empty();
    let tools_schema = if caps.supports_tools {
        build_agent_tools_schema(include_video_tools, include_desktop_tools)
    } else {
        Vec::new()
    };

    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let save_replay = settings.audit_replay_enabled;
    let started = Instant::now();

    let dual_slot = local_model_supports_dual_slot(&settings);
    let dialogue_slot = if dual_slot { Some(0) } else { None };
    let work = async {
        let step1_body = build_chat_request_body_for_persona_slot(
            &caps,
            &full,
            PromptMode::Chat,
            true,
            Some(&persona),
            if tools_schema.is_empty() {
                None
            } else {
                Some(&tools_schema)
            },
            if tools_schema.is_empty() {
                None
            } else {
                Some("auto")
            },
            dialogue_slot,
        );

        let step1 = run_sse_completion(&app, &state.client, &settings, &step1_body, &request_id, true)
            .await?;
        let mut pending_calls = step1.tool_calls();
        let mut pending_content = step1.content.clone();
        let mut final_body = step1_body;
        let mut final_raw = step1.content.clone();
        let mut final_timings = step1.timings.clone();
        let mut tools_used: Vec<String> = Vec::new();
        let mut tool_steps: Vec<ToolTraceStep> = Vec::new();
        let mut proposed_action: Option<ProposedDesktopAction> = None;

        // Multi-step budget-capped agent loop (`REQ-ACT-02`):
        // plan -> tool -> observe -> verify -> replan (max 4 rounds, 45s budget, dedup + error circuit breaker)
        if !pending_calls.is_empty() {
            let mut loop_messages: Vec<Value> = full
                .iter()
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();
            let mut seen_call_sigs: HashSet<String> = HashSet::new();
            let mut consecutive_errors: usize = 0;

            for step_idx in 0..MAX_TOOL_STEPS {
                let batch: Vec<AccumulatedToolCall> = pending_calls
                    .into_iter()
                    .filter(|tc| {
                        let sig = format!("{}:{}", tc.name, tc.arguments.trim());
                        seen_call_sigs.insert(sig)
                    })
                    .take(2)
                    .collect();
                if batch.is_empty() {
                    break;
                }

                let tc_json: Vec<Value> = batch
                    .iter()
                    .map(|tc| {
                        json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {
                                "name": tc.name,
                                "arguments": tc.arguments
                            }
                        })
                    })
                    .collect();
                loop_messages.push(json!({
                    "role": "assistant",
                    "content": if pending_content.is_empty() { Value::Null } else { json!(pending_content) },
                    "tool_calls": tc_json,
                }));

                let mut step_extra_images: Vec<(String, String)> = Vec::new();
                let mut round_had_error = false;
                for tc in &batch {
                    tools_used.push(tc.name.clone());
                    let outcome = execute_agent_tool_call(
                        tc,
                        &state.client,
                        &visual,
                        &audio,
                        &desktop,
                        &memory,
                        audio_token.as_deref(),
                    )
                    .await;
                    if outcome.is_error {
                        round_had_error = true;
                    }
                    tool_steps.push(outcome.trace_step);
                    loop_messages.push(outcome.tool_message);
                    step_extra_images.extend(outcome.extra_images);
                    audit_frames.extend(outcome.extra_audits);
                    if outcome.proposed_action.is_some() {
                        proposed_action = outcome.proposed_action;
                    }
                }
                if round_had_error {
                    consecutive_errors += 1;
                } else {
                    consecutive_errors = 0;
                }

                if !step_extra_images.is_empty() {
                    attached_count += step_extra_images.len();
                    let mut parts: Vec<Value> = Vec::new();
                    for (label, url) in &step_extra_images {
                        if !label.is_empty() {
                            parts.push(json!({ "type": "text", "text": label }));
                        }
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": url }
                        }));
                    }
                    parts.push(json!({
                        "type": "text",
                        "text": "위 도구 조회 결과와 이미지를 근거로 필요한 추가 조회가 없으면 사용자 질문에 간결하고 정확하게 답해라."
                    }));
                    loop_messages.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                }

                let budget_exhausted = started.elapsed().as_millis() as u64 >= TOOL_LOOP_BUDGET_MS;
                let force_finish = step_idx + 1 >= MAX_TOOL_STEPS
                    || budget_exhausted
                    || consecutive_errors >= MAX_CONSECUTIVE_TOOL_ERRORS
                    || proposed_action.is_some();
                if force_finish && (budget_exhausted || consecutive_errors >= MAX_CONSECUTIVE_TOOL_ERRORS) {
                    loop_messages.push(json!({
                        "role": "user",
                        "content": "도구 실행 예산 또는 오류 한도에 도달했다. 지금까지 실제로 확인한 사실과 아직 확인하지 못한 부분을 솔직하게 구분해 답해라."
                    }));
                }

                let next_tool_choice = if force_finish { "none" } else { "auto" };
                let mut step_body = build_chat_request_body_for_persona_slot(
                    &caps,
                    &[],
                    PromptMode::Chat,
                    true,
                    Some(&persona),
                    Some(&tools_schema),
                    Some(next_tool_choice),
                    dialogue_slot,
                );
                step_body["messages"] = json!(loop_messages);

                let next_step =
                    run_sse_completion(&app, &state.client, &settings, &step_body, &request_id, true)
                        .await?;
                final_body = step_body;
                final_raw = next_step.content.clone();
                final_timings = next_step.timings.clone();
                pending_content = next_step.content.clone();
                pending_calls = next_step.tool_calls();
                if force_finish || pending_calls.is_empty() {
                    break;
                }
            }
        }

        let is_polite = persona.is_polite();
        let generated =
            sanitize_foreground_chat_reply(&final_raw, is_polite, attached_count > 0 || attached_audio);

        let audit_rec = TurnAuditRecord {
            turn_id: request_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: PromptMode::Chat.as_trace_str().into(),
            prompt_mode: PromptMode::Chat,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: if tools_used.is_empty() {
                intent_label.clone()
            } else {
                format!("{}:tools({})", intent_label, tools_used.join(","))
            },
            evidence_status: evidence_status.clone(),
            collected_frame_ids,
            selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
            frames: attached_count,
            audio_attached: attached_audio,
            audio_ms: audio_duration_ms,
            audio_window_ms,
            desktop_error_fingerprint: None,
            prompt_tokens: final_timings.prompt_tokens,
            cached_tokens: final_timings.cached_tokens,
            prompt_ms: final_timings.prompt_ms,
            eval_tokens: final_timings.eval_tokens,
            eval_ms: final_timings.eval_ms,
            wall_ms: started.elapsed().as_millis() as u64,
            decision: if tools_used.is_empty() {
                "reply".into()
            } else {
                "tool_reply".into()
            },
            raw_output: final_raw.chars().take(480).collect(),
            final_reply: generated.chars().take(320).collect(),
            replay_dir: None,
        };
        let replay_dir = persist_turn_audit_async(
            trace_path,
            logs_dir,
            save_replay,
            final_body,
            audit_frames,
            audio_b64,
            audit_rec,
        )
        .await;

        let _ = app.emit(
            "chat-finished",
            ChatFinished {
                request_id: request_id.clone(),
                attached_image: attached_count > 0,
                attached_count,
                attached_audio,
                audio_duration_ms,
                newest_frame_ms,
                newest_audio_ms,
                media_id: stored_media_id.clone(),
                evidence_status: evidence_status.clone(),
                replay_dir: replay_dir.clone(),
                prompt_cached_tokens: final_timings.cached_tokens,
                prompt_ms: final_timings.prompt_ms,
                eval_ms: final_timings.eval_ms,
                eval_tokens: final_timings.eval_tokens,
                tools_used: tools_used.clone(),
                tool_steps: tool_steps.clone(),
                proposed_action: proposed_action.clone(),
            },
        );

        Ok(ChatStreamResult {
            reply: generated,
            attached_image: attached_count > 0,
            attached_count,
            attached_audio,
            audio_duration_ms,
            newest_frame_ms,
            newest_audio_ms,
            media_id: stored_media_id,
            evidence_status,
            replay_dir,
            prompt_cached_tokens: final_timings.cached_tokens,
            prompt_tokens: final_timings.prompt_tokens,
            prompt_ms: final_timings.prompt_ms,
            eval_ms: final_timings.eval_ms,
            eval_tokens: final_timings.eval_tokens,
            tools_used,
            tool_steps,
            proposed_action,
        })
    };

    Abortable::new(work, reg)
        .await
        .unwrap_or_else(|_| Err("__ABORTED__".into()))
}

/// Continuous Append-Only BeatLog observer (`BrainTask::Observe`, lowest priority):
/// captures 2 evenly-spaced frames from the latest 10s window + speech transcript/WAV and returns
/// 1 concise factual beat (`장소 | 인물(옷차림/호칭) | 핵심 행동·대사`). Instantly preempted on user chat!
#[tauri::command]
pub async fn v2_observe_beat(
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    visual: State<'_, VisualSensingState>,
    audio: State<'_, AppAudio>,
    request_id: String,
    window_label: String,
    recent_speech_text: Option<String>,
    prev_beat_hint: Option<String>,
    audio_token: Option<String>,
    since_audio_ms: Option<u64>,
) -> Result<Option<ObserveBeatResult>, String> {
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Observe) else {
        return Ok(None);
    };
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    if !caps.supports_vision {
        return Ok(None);
    }
    let now_ms = crate::app_audio::current_unix_ms();
    let (collected_frame_ids, frames) = visual.latest_beat_frames(10_000, 2, now_ms);
    if frames.is_empty() {
        return Ok(None);
    }
    let newest_frame_ms = frames.last().map(|f| f.at_ms).unwrap_or(0);
    let media_pos_ms = frames.last().and_then(|f| f.media_position_ms);
    let frame_ids: Vec<u64> = frames.iter().map(|f| f.id).collect();
    let labeled: Vec<LabeledEvidence> = frames
        .into_iter()
        .map(|f| {
            let lbl = f
                .media_position_ms
                .map(|mp| {
                    let s = mp / 1000;
                    format!("[영상 {:02}:{:02}]", s / 60, s % 60)
                })
                .unwrap_or_default();
            LabeledEvidence { label: lbl, frame: f }
        })
        .collect();
    let (frame_entries, audit_frames) = build_labeled_evidence_entries(&labeled);

    let audio_clip = if caps.supports_audio {
        audio_token.as_deref().and_then(|tok| {
            audio.pull_native_wav_filtered(tok, 8_000, since_audio_ms.unwrap_or(0), 10_000, false)
        })
    } else {
        None
    };
    let audio_duration_ms = audio_clip.as_ref().map(|c| c.duration_ms).unwrap_or(0);
    let audio_window_ms = audio_clip.as_ref().map(|c| (c.start_ms, c.end_ms));
    let audio_b64 = audio_clip.map(|c| c.wav_base64);

    let mut prompt_blocks = Vec::new();
    if let Some(hint) = prev_beat_hint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        prompt_blocks.push(format!("[직전 구간 참고] {hint}"));
    }
    prompt_blocks.push(format!("[이번 새 구간: {window_label}]"));
    if let Some(speech) = recent_speech_text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        prompt_blocks.push(format!("[로컬 음성 전사] {speech}"));
    }
    prompt_blocks.push("위 화면과 음성/자막을 종합해 이번 구간 핵심 사실만 1줄로 기록하라.".into());

    let persona = resolve_active_persona(&state, &settings);
    let sys = build_system_prompt_with_persona(&settings, &persona, PromptMode::VisualBeat);
    let mut full = vec![
        ChatMessage {
            role: "system".into(),
            content: json!(sys),
        },
        ChatMessage {
            role: "user".into(),
            content: json!(prompt_blocks.join("\n")),
        },
    ];
    let (attached_count, attached_audio) =
        attach_evidence_to_message(&mut full[1], &frame_entries, audio_b64.as_deref());
    if attached_count == 0 {
        return Ok(None);
    }

    let observe_slot = if local_model_supports_dual_slot(&settings) {
        Some(1)
    } else {
        None
    };
    let body = build_chat_request_body_for_persona_slot(
        &caps,
        &full,
        PromptMode::VisualBeat,
        false,
        Some(&persona),
        None,
        None,
        observe_slot,
    );
    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let save_replay = settings.audit_replay_enabled;
    let started = Instant::now();

    let work = async {
        let resp = build_completion_post(&state.client, &settings, &body, 25)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            let err_msg = format!(
                "HTTP {status}: {}",
                err_txt.chars().take(200).collect::<String>()
            );
            let err_rec = TurnAuditRecord {
                turn_id: request_id.clone(),
                ts_ms: crate::app_audio::current_unix_ms(),
                mode: PromptMode::VisualBeat.as_trace_str().into(),
                prompt_mode: PromptMode::VisualBeat,
                model: caps.model_id.clone(),
                capabilities: caps.clone(),
                intent_kind: "observe_beat".into(),
                evidence_status: "found".into(),
                collected_frame_ids,
                selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
                frames: attached_count,
                audio_attached: attached_audio,
                audio_ms: audio_duration_ms,
                audio_window_ms,
                desktop_error_fingerprint: None,
                prompt_tokens: None,
                cached_tokens: None,
                prompt_ms: None,
                eval_tokens: None,
                eval_ms: None,
                wall_ms: started.elapsed().as_millis() as u64,
                decision: "http_error".into(),
                raw_output: err_msg.clone(),
                final_reply: String::new(),
                replay_dir: None,
            };
            let _ = persist_turn_audit_async(
                trace_path,
                logs_dir,
                false,
                body,
                Vec::new(),
                None,
                err_rec,
            )
            .await;
            return Err(err_msg);
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let raw = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let beat = strip_chat_emojis(raw)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches(['-', '•', ' '])
            .chars()
            .take(160)
            .collect::<String>();
        let wall_ms = started.elapsed().as_millis() as u64;

        let audit_rec = TurnAuditRecord {
            turn_id: request_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: PromptMode::VisualBeat.as_trace_str().into(),
            prompt_mode: PromptMode::VisualBeat,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: "observe_beat".into(),
            evidence_status: "found".into(),
            collected_frame_ids,
            selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
            frames: attached_count,
            audio_attached: attached_audio,
            audio_ms: audio_duration_ms,
            audio_window_ms,
            desktop_error_fingerprint: None,
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_tokens: timings.eval_tokens,
            eval_ms: timings.eval_ms,
            wall_ms,
            decision: if beat.is_empty() { "empty".into() } else { "beat".into() },
            raw_output: raw.chars().take(240).collect(),
            final_reply: beat.clone(),
            replay_dir: None,
        };
        let _ = persist_turn_audit_async(
            trace_path,
            logs_dir,
            save_replay,
            body,
            audit_frames,
            audio_b64,
            audit_rec,
        )
        .await;

        if beat.chars().count() < 8 {
            return Ok(None);
        }
        Ok(Some(ObserveBeatResult {
            beat,
            media_pos_ms,
            newest_frame_ms,
            attached_count,
            attached_audio,
            frame_ids,
            wall_ms,
            prompt_cached_tokens: timings.cached_tokens,
        }))
    };

    Abortable::new(work, reg).await.unwrap_or(Ok(None))
}

/// Unified 1-call `observe_beat + proactive` (`{beat, say}`) on a 15~20s cadence:
/// - Places cache-stable `[Context] + [확인된 사실] + [영상 시청 타임라인]` STRICTLY BEFORE `image_url`
///   so OpenAI Prompt Caching hits automatically on Turn 2+ across the entire append-only timeline!
/// - Enforces post-cut anti-backtalk: if a major scene cut landed on the latest frame (<3.5s),
///   logs `beat` while suppressing `say` so the companion never reacts to an already-ended scene.
#[tauri::command]
pub async fn v2_observe_and_react(
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    visual: State<'_, VisualSensingState>,
    audio: State<'_, AppAudio>,
    request_id: String,
    window_label: String,
    frozen_beat_chunks: Option<Vec<String>>,
    stable_timeline_prefix: Option<String>,
    recent_speech_text: Option<String>,
    allow_speak: bool,
    audio_token: Option<String>,
    since_audio_ms: Option<u64>,
    since_frame_ms: Option<u64>,
    allow_concurrent_observe: Option<bool>,
    media_turn_id: Option<String>,
) -> Result<Option<ObserveAndReactResult>, String> {
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    let dual_slot = local_model_supports_dual_slot(&settings);
    let observe_slot = if dual_slot { Some(1) } else { None };
    let task_tier = if allow_speak {
        BrainTask::Proactive
    } else {
        BrainTask::Observe
    };
    let can_concurrent_observe = allow_concurrent_observe.unwrap_or(caps.is_remote_api || dual_slot)
        && (caps.is_remote_api || dual_slot)
        && task_tier == BrainTask::Observe;
    let Some((_lease, reg)) =
        brain.acquire_with_concurrency(&request_id, task_tier, can_concurrent_observe)
    else {
        return Ok(None);
    };
    if !caps.supports_vision {
        return Ok(None);
    }
    let now_ms = crate::app_audio::current_unix_ms();
    let span_sel = visual.select_beat_frames_since(
        since_frame_ms.unwrap_or(0),
        18_000,
        2,
        now_ms,
    );
    let collected_frame_ids = span_sel.collected_ids;
    let frames = span_sel.frames;
    let span_start_ms = span_sel.span_start_ms;
    let span_end_ms = span_sel.span_end_ms;
    let gap_detected = span_sel.gap_detected;
    if frames.is_empty() {
        return Ok(None);
    }

    // Post-cut anti-backtalk guard: if the latest frame just underwent a sharp scene cut (<3.5s ago),
    // record `beat` cleanly while suppressing `say` so we never react with stale pre-cut backtalk!
    let latest_just_cut = frames.len() >= 2
        && frames.last().is_some_and(|f| {
            f.scene_cut
                && f.hist_dist >= 0.30
                && now_ms.saturating_sub(f.at_ms) < 3_500
        });
    let effective_allow_speak = allow_speak && !latest_just_cut;

    let newest_frame_ms = frames.last().map(|f| f.at_ms).unwrap_or(0);
    let media_pos_ms = frames.last().and_then(|f| f.media_position_ms);
    let frame_ids: Vec<u64> = frames.iter().map(|f| f.id).collect();
    let frame_total = frames.len();
    let labeled: Vec<LabeledEvidence> = frames
        .into_iter()
        .enumerate()
        .map(|(idx, f)| {
            let role_tag = if idx + 1 == frame_total {
                "현재 최신 화면"
            } else {
                "구간 초반 화면"
            };
            let lbl = match f.media_position_ms {
                Some(mp) => {
                    let s = mp / 1000;
                    format!("[{role_tag} · 영상 {:02}:{:02}]", s / 60, s % 60)
                }
                None => format!("[{role_tag}]"),
            };
            LabeledEvidence { label: lbl, frame: f }
        })
        .collect();
    let (frame_entries, audit_frames) = build_labeled_evidence_entries(&labeled);

    let audio_clip = if caps.supports_audio {
        audio_token.as_deref().and_then(|tok| {
            audio.pull_native_wav_filtered(tok, 6_000, since_audio_ms.unwrap_or(0), 10_000, false)
        })
    } else {
        None
    };
    let audio_duration_ms = audio_clip.as_ref().map(|c| c.duration_ms).unwrap_or(0);
    let audio_window_ms = audio_clip.as_ref().map(|c| (c.start_ms, c.end_ms));
    let newest_audio_ms = audio_clip.as_ref().map(|c| c.end_ms).unwrap_or(0);
    let audio_b64 = audio_clip.map(|c| c.wav_base64);

    let mut volatile_blocks = Vec::new();
    volatile_blocks.push(format!("[이번 새 구간: {window_label}]"));
    if let Some(speech) = recent_speech_text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        volatile_blocks.push(format!("[최근 음성 전사]\n{speech}"));
    }
    if effective_allow_speak {
        volatile_blocks.push(
            "지시: beat에는 이번 구간 핵심 사실을 1줄 기록하고, say에는 [현재 최신 화면]에 지금 벌어지는 내용에만 친구처럼 자연스럽게 한 줄 반응하거나(중계체·뒷북 금지) 애매하면 [SILENT]로 답해라. 순수 JSON으로만 출력해라."
                .into(),
        );
    } else {
        volatile_blocks.push(
            "지시: 이번 턴은 침묵 관찰 전용이다. beat에 이번 구간 핵심 사실만 1줄 기록하고 say는 반드시 \"[SILENT]\"로 둔 순수 JSON만 출력해라."
                .into(),
        );
    }

    let persona = resolve_active_persona(&state, &settings);
    let sys = build_system_prompt_with_persona(&settings, &persona, PromptMode::ObserveReact);
    let mut full = vec![ChatMessage {
        role: "system".into(),
        content: json!(sys),
    }];
    full.extend(build_frozen_beat_chunk_messages(frozen_beat_chunks.as_deref()));
    full.push(ChatMessage {
        role: "user".into(),
        content: json!(volatile_blocks.join("\n")),
    });
    let (attached_count, attached_audio) = if let Some(last) = full.last_mut() {
        attach_evidence_with_stable_prefix(
            last,
            stable_timeline_prefix.as_deref(),
            &frame_entries,
            audio_b64.as_deref(),
        )
    } else {
        (0, false)
    };
    if attached_count == 0 {
        return Ok(None);
    }

    let body = build_chat_request_body_for_persona_slot(
        &caps,
        &full,
        PromptMode::ObserveReact,
        false,
        Some(&persona),
        None,
        None,
        observe_slot,
    );
    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let save_replay = settings.audit_replay_enabled;
    let sent_at_ms = crate::app_audio::current_unix_ms();
    let started = Instant::now();
    let mid_candidate = media_turn_id.unwrap_or_else(|| request_id.clone());

    let work = async {
        let resp = build_completion_post(&state.client, &settings, &body, 30)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            let err_msg = format!(
                "HTTP {status}: {}",
                err_txt.chars().take(200).collect::<String>()
            );
            let err_rec = TurnAuditRecord {
                turn_id: request_id.clone(),
                ts_ms: crate::app_audio::current_unix_ms(),
                mode: PromptMode::ObserveReact.as_trace_str().into(),
                prompt_mode: PromptMode::ObserveReact,
                model: caps.model_id.clone(),
                capabilities: caps.clone(),
                intent_kind: if effective_allow_speak {
                    "observe_and_react".into()
                } else {
                    "observe_only".into()
                },
                evidence_status: "found".into(),
                collected_frame_ids,
                selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
                frames: attached_count,
                audio_attached: attached_audio,
                audio_ms: audio_duration_ms,
                audio_window_ms,
                desktop_error_fingerprint: None,
                prompt_tokens: None,
                cached_tokens: None,
                prompt_ms: None,
                eval_tokens: None,
                eval_ms: None,
                wall_ms: started.elapsed().as_millis() as u64,
                decision: "http_error".into(),
                raw_output: err_msg.clone(),
                final_reply: String::new(),
                replay_dir: None,
            };
            let _ = persist_turn_audit_async(
                trace_path,
                logs_dir,
                false,
                body,
                Vec::new(),
                None,
                err_rec,
            )
            .await;
            return Err(err_msg);
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let raw = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        let finish_reason = val
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str);
        let (beat, parsed_say, state_delta) =
            parse_observe_and_react_output_with_delta(raw, finish_reason, effective_allow_speak);
        let wall_ms = started.elapsed().as_millis() as u64;

        let decision = if parsed_say.action == "speak" {
            "beat+speak"
        } else if !beat.is_empty() {
            "beat+silent"
        } else {
            "empty"
        };
        let audit_rec = TurnAuditRecord {
            turn_id: request_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: PromptMode::ObserveReact.as_trace_str().into(),
            prompt_mode: PromptMode::ObserveReact,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: if effective_allow_speak {
                "observe_and_react".into()
            } else {
                "observe_only".into()
            },
            evidence_status: "found".into(),
            collected_frame_ids,
            selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
            frames: attached_count,
            audio_attached: attached_audio,
            audio_ms: audio_duration_ms,
            audio_window_ms,
            desktop_error_fingerprint: None,
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_tokens: timings.eval_tokens,
            eval_ms: timings.eval_ms,
            wall_ms,
            decision: decision.into(),
            raw_output: raw.chars().take(320).collect(),
            final_reply: if parsed_say.action == "speak" {
                parsed_say.message.chars().take(180).collect()
            } else {
                beat.chars().take(160).collect()
            },
            replay_dir: None,
        };
        let _ = persist_turn_audit_async(
            trace_path,
            logs_dir,
            save_replay,
            body,
            audit_frames,
            audio_b64.clone(),
            audit_rec,
        )
        .await;

        let mut stored_mid = None;
        if parsed_say.action == "speak" {
            brain.store_media(mid_candidate.clone(), frame_entries, audio_b64);
            stored_mid = Some(mid_candidate);
        }

        if beat.chars().count() < 6 && parsed_say.action != "speak" {
            return Ok(None);
        }
        let interpreted_at_ms = crate::app_audio::current_unix_ms();
        Ok(Some(ObserveAndReactResult {
            beat,
            action: parsed_say.action,
            message: parsed_say.message,
            state_delta,
            media_pos_ms,
            newest_frame_ms,
            newest_audio_ms,
            attached_count,
            attached_audio,
            audio_duration_ms,
            media_id: stored_mid,
            frame_ids,
            wall_ms,
            prompt_tokens: timings.prompt_tokens,
            prompt_cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_ms: timings.eval_ms,
            span_start_ms,
            span_end_ms,
            gap_detected,
            sent_at_ms,
            interpreted_at_ms,
        }))
    };

    Abortable::new(work, reg).await.unwrap_or(Ok(None))
}

#[tauri::command]
pub async fn v2_proactive_check(
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    visual: State<'_, VisualSensingState>,
    audio: State<'_, AppAudio>,
    request_id: String,
    messages: Vec<BrainInputMessage>,
    dynamic_system_suffix: Option<String>,
    attach_frame: bool,
    since_frame_ms: Option<u64>,
    audio_token: Option<String>,
    attach_audio: Option<bool>,
    since_audio_ms: Option<u64>,
    media_turn_id: Option<String>,
) -> Result<Option<ProactiveReply>, String> {
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Proactive) else {
        return Ok(None);
    };
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    let persona = resolve_active_persona(&state, &settings);
    let frozen_prompt = build_system_prompt_with_persona(&settings, &persona, PromptMode::VideoChatter);
    let (stable_ctx, volatile_ctx) = split_stable_and_volatile_context(dynamic_system_suffix.as_deref());
    let mut full = assemble_folded_messages(
        frozen_prompt,
        if volatile_ctx.is_empty() { None } else { Some(volatile_ctx.as_str()) },
        messages,
        &brain,
        false,
    );

    let now_ms = crate::app_audio::current_unix_ms();
    let (collected_frame_ids, frames) = if attach_frame && caps.supports_vision {
        visual.recent_chronological_frames_since_bounded(
            caps.max_images_per_turn.min(2),
            since_frame_ms.unwrap_or(0),
            crate::visual_sensing::LIVE_FRAME_MAX_AGE_MS,
            now_ms,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    if attach_frame && caps.supports_vision && frames.is_empty() {
        return Ok(None);
    }
    let newest_frame_ms = frames.last().map(|f| f.at_ms).unwrap_or(0);
    let total_f = frames.len();
    let labeled: Vec<LabeledEvidence> = frames
        .into_iter()
        .enumerate()
        .map(|(idx, f)| LabeledEvidence {
            label: if idx + 1 == total_f {
                "[현재 최신 화면]".into()
            } else {
                "[이전 프레임]".into()
            },
            frame: f,
        })
        .collect();
    let (frame_entries, audit_frames) = build_labeled_evidence_entries(&labeled);

    let audio_clip = if attach_audio.unwrap_or(true) && caps.supports_audio {
        audio_token.as_deref().and_then(|tok| {
            audio.pull_native_wav_filtered(tok, 5_000, since_audio_ms.unwrap_or(0), 6_000, true)
        })
    } else {
        None
    };
    let audio_duration_ms = audio_clip.as_ref().map(|c| c.duration_ms).unwrap_or(0);
    let audio_window_ms = audio_clip.as_ref().map(|c| (c.start_ms, c.end_ms));
    let newest_audio_ms = audio_clip.as_ref().map(|c| c.end_ms).unwrap_or(0);
    // Bidirectional A/V drift guard: reject frames >3.0s behind audio OR audio >5.5s behind new frames
    if newest_frame_ms > 0
        && newest_audio_ms > 0
        && (newest_audio_ms > newest_frame_ms.saturating_add(3_000)
            || newest_frame_ms > newest_audio_ms.saturating_add(5_500))
    {
        return Ok(None);
    }
    let audio_b64 = audio_clip.map(|c| c.wav_base64);

    let (attached_count, attached_audio) =
        if let Some(last) = full.last_mut().filter(|m| m.role == "user") {
            attach_evidence_with_stable_prefix(
                last,
                if stable_ctx.is_empty() { None } else { Some(stable_ctx.as_str()) },
                &frame_entries,
                audio_b64.as_deref(),
            )
        } else {
            (0, false)
        };
    if attached_count == 0 && !attached_audio {
        return Ok(None);
    }

    let proactive_slot = if local_model_supports_dual_slot(&settings) {
        Some(0)
    } else {
        None
    };
    let body = build_chat_request_body_for_persona_slot(
        &caps,
        &full,
        PromptMode::VideoChatter,
        false,
        Some(&persona),
        None,
        None,
        proactive_slot,
    );
    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let save_replay = settings.audit_replay_enabled;
    let started = Instant::now();
    let mid_candidate = media_turn_id.unwrap_or_else(|| request_id.clone());

    let work = async {
        let resp = build_completion_post(&state.client, &settings, &body, 25)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            let err_msg = format!(
                "HTTP {status}: {}",
                err_txt.chars().take(200).collect::<String>()
            );
            let err_rec = TurnAuditRecord {
                turn_id: request_id.clone(),
                ts_ms: crate::app_audio::current_unix_ms(),
                mode: PromptMode::VideoChatter.as_trace_str().into(),
                prompt_mode: PromptMode::VideoChatter,
                model: caps.model_id.clone(),
                capabilities: caps.clone(),
                intent_kind: "video_chatter".into(),
                evidence_status: if attached_count > 0 { "found".into() } else { "none".into() },
                collected_frame_ids,
                selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
                frames: attached_count,
                audio_attached: attached_audio,
                audio_ms: audio_duration_ms,
                audio_window_ms,
                desktop_error_fingerprint: None,
                prompt_tokens: None,
                cached_tokens: None,
                prompt_ms: None,
                eval_tokens: None,
                eval_ms: None,
                wall_ms: started.elapsed().as_millis() as u64,
                decision: "http_error".into(),
                raw_output: err_msg.clone(),
                final_reply: String::new(),
                replay_dir: None,
            };
            let _ = persist_turn_audit_async(
                trace_path,
                logs_dir,
                false,
                body,
                Vec::new(),
                None,
                err_rec,
            )
            .await;
            return Err(err_msg);
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let raw = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        let finish_reason = val
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str);
        let mut parsed = parse_proactive_chatter_reply(raw, finish_reason);
        parsed.attached_count = attached_count;
        parsed.attached_audio = attached_audio;
        parsed.audio_duration_ms = audio_duration_ms;
        parsed.newest_frame_ms = newest_frame_ms;
        parsed.newest_audio_ms = newest_audio_ms;
        parsed.prompt_cached_tokens = timings.cached_tokens;
        parsed.prompt_ms = timings.prompt_ms;
        parsed.eval_ms = timings.eval_ms;

        let audit_rec = TurnAuditRecord {
            turn_id: request_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: PromptMode::VideoChatter.as_trace_str().into(),
            prompt_mode: PromptMode::VideoChatter,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: "video_chatter".into(),
            evidence_status: if attached_count > 0 { "found".into() } else { "none".into() },
            collected_frame_ids,
            selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
            frames: attached_count,
            audio_attached: attached_audio,
            audio_ms: audio_duration_ms,
            audio_window_ms,
            desktop_error_fingerprint: None,
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_tokens: timings.eval_tokens,
            eval_ms: timings.eval_ms,
            wall_ms: started.elapsed().as_millis() as u64,
            decision: parsed.action.clone(),
            raw_output: raw.chars().take(240).collect(),
            final_reply: parsed.message.chars().take(180).collect(),
            replay_dir: None,
        };
        let _ = persist_turn_audit_async(
            trace_path,
            logs_dir,
            save_replay,
            body,
            audit_frames,
            audio_b64.clone(),
            audit_rec,
        )
        .await;

        if parsed.action == "speak" {
            brain.store_media(mid_candidate.clone(), frame_entries, audio_b64);
            parsed.media_id = Some(mid_candidate);
        }
        Ok(Some(parsed))
    };

    Abortable::new(work, reg).await.unwrap_or(Ok(None))
}

#[tauri::command]
pub async fn v2_desktop_propose_help(
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    desktop: State<'_, DesktopObserverState>,
    request_id: String,
    target_hwnd: usize,
    error_fingerprint: String,
    messages: Vec<BrainInputMessage>,
) -> Result<Option<ProactiveReply>, String> {
    if !desktop.is_permitted_hwnd(target_hwnd) {
        return Ok(None);
    }
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Proactive) else {
        return Ok(None);
    };
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    let persona = resolve_active_persona(&state, &settings);
    let sys = build_system_prompt_with_persona(&settings, &persona, PromptMode::DesktopHelpProposal);
    let mut full = assemble_folded_messages(sys, None, messages, &brain, false);

    let mut frame_entries: Vec<(String, String)> = Vec::new();
    let mut audit_frames: Vec<(SelectedFrameAudit, String)> = Vec::new();
    if caps.supports_vision {
        if let Ok(url) = capture_permitted_desktop_frame_1280(&desktop, target_hwnd) {
            let now = crate::app_audio::current_unix_ms();
            frame_entries.push(("[허용된 작업 창]".into(), url.clone()));
            audit_frames.push((
                SelectedFrameAudit {
                    id: target_hwnd as u64,
                    order: 0,
                    source: "desktop".into(),
                    wall_ms: now,
                    media_pos_ms: None,
                    playback_gen: 0,
                    label: "[허용된 작업 창]".into(),
                },
                url,
            ));
        }
    }
    let (attached_count, _) = if let Some(last) = full.last_mut().filter(|m| m.role == "user") {
        attach_evidence_to_message(last, &frame_entries, None)
    } else {
        (0, false)
    };

    let body = build_chat_request_body_for_persona(
        &caps,
        &full,
        PromptMode::DesktopHelpProposal,
        false,
        Some(&persona),
        None,
        None,
    );
    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let save_replay = settings.audit_replay_enabled;
    let started = Instant::now();

    let work = async {
        let resp = build_completion_post(&state.client, &settings, &body, 25)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            let err_msg = format!(
                "HTTP {status}: {}",
                err_txt.chars().take(200).collect::<String>()
            );
            let err_rec = TurnAuditRecord {
                turn_id: request_id.clone(),
                ts_ms: crate::app_audio::current_unix_ms(),
                mode: PromptMode::DesktopHelpProposal.as_trace_str().into(),
                prompt_mode: PromptMode::DesktopHelpProposal,
                model: caps.model_id.clone(),
                capabilities: caps.clone(),
                intent_kind: "desktop_error_proposal".into(),
                evidence_status: if attached_count > 0 { "found".into() } else { "partial".into() },
                collected_frame_ids: vec![target_hwnd as u64],
                selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
                frames: attached_count,
                audio_attached: false,
                audio_ms: 0,
                audio_window_ms: None,
                desktop_error_fingerprint: Some(error_fingerprint),
                prompt_tokens: None,
                cached_tokens: None,
                prompt_ms: None,
                eval_tokens: None,
                eval_ms: None,
                wall_ms: started.elapsed().as_millis() as u64,
                decision: "http_error".into(),
                raw_output: err_msg.clone(),
                final_reply: String::new(),
                replay_dir: None,
            };
            let _ = persist_turn_audit_async(
                trace_path,
                logs_dir,
                false,
                body,
                Vec::new(),
                None,
                err_rec,
            )
            .await;
            return Err(err_msg);
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let raw = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        // Use dedicated desktop parser (never runs video-chatter polite/truncation filters!)
        let mut parsed = parse_desktop_proposal_reply(raw);
        parsed.attached_count = attached_count;
        parsed.prompt_cached_tokens = timings.cached_tokens;
        parsed.prompt_ms = timings.prompt_ms;
        parsed.eval_ms = timings.eval_ms;

        let audit_rec = TurnAuditRecord {
            turn_id: request_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: PromptMode::DesktopHelpProposal.as_trace_str().into(),
            prompt_mode: PromptMode::DesktopHelpProposal,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: "desktop_error_proposal".into(),
            evidence_status: if attached_count > 0 { "found".into() } else { "partial".into() },
            collected_frame_ids: vec![target_hwnd as u64],
            selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
            frames: attached_count,
            audio_attached: false,
            audio_ms: 0,
            audio_window_ms: None,
            desktop_error_fingerprint: Some(error_fingerprint),
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_tokens: timings.eval_tokens,
            eval_ms: timings.eval_ms,
            wall_ms: started.elapsed().as_millis() as u64,
            decision: parsed.action.clone(),
            raw_output: raw.chars().take(280).collect(),
            final_reply: parsed.message.chars().take(220).collect(),
            replay_dir: None,
        };
        let _ = persist_turn_audit_async(
            trace_path,
            logs_dir,
            save_replay,
            body,
            audit_frames,
            None,
            audit_rec,
        )
        .await;
        Ok(Some(parsed))
    };

    Abortable::new(work, reg).await.unwrap_or(Ok(None))
}

#[tauri::command]
pub async fn v2_action_verify_explain(
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    desktop: State<'_, DesktopObserverState>,
    request_id: String,
    target_hwnd: usize,
    summary_prompt: String,
    after_frame_data_url: Option<String>,
) -> Result<String, String> {
    if target_hwnd != 0 && !desktop.is_permitted_hwnd(target_hwnd) {
        return Err("허용된 작업 창이 아닙니다.".into());
    }
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Foreground) else {
        return Err("이전 작업을 정리하는 중입니다.".into());
    };
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    let persona = resolve_active_persona(&state, &settings);
    let sys = build_system_prompt_with_persona(&settings, &persona, PromptMode::ActionVerify);
    let mut full = assemble_folded_messages(
        sys,
        None,
        vec![BrainInputMessage {
            role: "user".into(),
            content: json!(summary_prompt),
            media_id: None,
        }],
        &brain,
        false,
    );

    let mut frame_entries = Vec::new();
    let mut audit_frames = Vec::new();
    if caps.supports_vision {
        if let Some(url) = after_frame_data_url.filter(|s| s.starts_with("data:image/")) {
            let now = crate::app_audio::current_unix_ms();
            frame_entries.push(("[실행 후 작업 창]".into(), url.clone()));
            audit_frames.push((
                SelectedFrameAudit {
                    id: target_hwnd as u64,
                    order: 0,
                    source: "desktop".into(),
                    wall_ms: now,
                    media_pos_ms: None,
                    playback_gen: 0,
                    label: "[실행 후 작업 창]".into(),
                },
                url,
            ));
        }
    }
    let (attached_count, _) = if let Some(last) = full.last_mut().filter(|m| m.role == "user") {
        attach_evidence_to_message(last, &frame_entries, None)
    } else {
        (0, false)
    };

    let body = build_chat_request_body_for_persona(
        &caps,
        &full,
        PromptMode::ActionVerify,
        false,
        Some(&persona),
        None,
        None,
    );
    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let save_replay = settings.audit_replay_enabled;
    let started = Instant::now();

    let work = async {
        let resp = build_completion_post(&state.client, &settings, &body, 30)
            .send()
            .await
            .map_err(|e| format!("검증 보고 요청 실패: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("검증 보고 오류 ({})", resp.status()));
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let raw = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_polite = persona.is_polite();
        let reply = sanitize_foreground_chat_reply(raw, is_polite, attached_count > 0);

        let audit_rec = TurnAuditRecord {
            turn_id: request_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: PromptMode::ActionVerify.as_trace_str().into(),
            prompt_mode: PromptMode::ActionVerify,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: "action_verify".into(),
            evidence_status: if attached_count > 0 { "found".into() } else { "partial".into() },
            collected_frame_ids: vec![target_hwnd as u64],
            selected_frames: audit_frames.iter().map(|(m, _)| m.clone()).collect(),
            frames: attached_count,
            audio_attached: false,
            audio_ms: 0,
            audio_window_ms: None,
            desktop_error_fingerprint: None,
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_tokens: timings.eval_tokens,
            eval_ms: timings.eval_ms,
            wall_ms: started.elapsed().as_millis() as u64,
            decision: "verified_report".into(),
            raw_output: raw.chars().take(280).collect(),
            final_reply: reply.chars().take(240).collect(),
            replay_dir: None,
        };
        let _ = persist_turn_audit_async(
            trace_path,
            logs_dir,
            save_replay,
            body,
            audit_frames,
            None,
            audit_rec,
        )
        .await;
        Ok(reply)
    };

    Abortable::new(work, reg)
        .await
        .unwrap_or_else(|_| Err("__ABORTED__".into()))
}

/// Built-in 1-click Image Delivery & Recognition Pipeline Self-Check:
/// Takes the current live captured frame (or supplied data URL), validates JPEG header/SOF dimensions,
/// sends it to the active Frontier/Local model, persists a decoded replay bundle, and returns full proof.
#[tauri::command]
pub async fn v2_verify_image_pipeline(
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    visual: State<'_, VisualSensingState>,
    test_image_data_url: Option<String>,
) -> Result<ImagePipelineCheckResult, String> {
    let req_id = format!("img-check-{}", crate::app_audio::current_unix_ms());
    let Some((_lease, reg)) = brain.acquire(&req_id, BrainTask::Foreground) else {
        return Err("이전 작업을 정리하는 중입니다.".into());
    };
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    if !caps.supports_vision {
        return Err("현재 설정된 모델은 비전(이미지 입력)을 지원하지 않습니다.".into());
    }

    let (source, frame_id, data_url, frame_count, audit_frame) =
        if let Some(url) = test_image_data_url.filter(|s| s.starts_with("data:image/")) {
            let now = crate::app_audio::current_unix_ms();
            let meta = SelectedFrameAudit {
                id: 0,
                order: 0,
                source: "self_test".into(),
                wall_ms: now,
                media_pos_ms: None,
                playback_gen: 0,
                label: "[파이프라인 점검 이미지]".into(),
            };
            ("provided_image".to_string(), 0u64, url, 1usize, meta)
        } else {
            let (ids, frames) = visual.recent_chronological_frames_since(1, 0);
            let frame = frames
                .into_iter()
                .last()
                .ok_or_else(|| "캡처된 공유 화면 프레임이 없습니다. 먼저 '영상 공유'로 창을 선택해 주세요.".to_string())?;
            let url = frame
                .data_url
                .clone()
                .ok_or_else(|| "프레임 JPEG 페이로드가 비어 있습니다.".to_string())?;
            let meta = SelectedFrameAudit {
                id: frame.id,
                order: 0,
                source: "video_live".into(),
                wall_ms: frame.at_ms,
                media_pos_ms: frame.media_position_ms,
                playback_gen: frame.playback_gen,
                label: "[현재 캡처 화면]".into(),
            };
            ("live_capture".to_string(), frame.id, url, ids.len(), meta)
        };

    let (jpeg_bytes, jpeg_magic_valid, jpeg_dims) = inspect_jpeg_data_url(&data_url);
    let mut user_msg = ChatMessage {
        role: "user".into(),
        content: json!("이 이미지에서 실제로 보이는 주요 대상, 색깔, 화면 글자·자막을 추측 없이 사실대로 2문장으로 설명해라."),
    };
    attach_evidence_to_message(&mut user_msg, &[("[파이프라인 검증 화면]".into(), data_url.clone())], None);
    let messages = vec![
        ChatMessage {
            role: "system".into(),
            content: json!("너는 입력된 이미지를 정확하게 판독하는 비전 검증기다. 이미지에 보이는 사실만 한국어 2문장으로 간결하게 답하라."),
        },
        user_msg,
    ];

    let body = build_chat_request_body(&caps, &messages, PromptMode::Chat, false);
    let endpoint_url = format!("{}/chat/completions", normalize_base_url(&settings.base_url));
    let trace_path = state.turn_trace_path();
    let logs_dir = state.logs_dir();
    let started = Instant::now();

    let work = async {
        let resp = build_completion_post(&state.client, &settings, &body, 45)
            .send()
            .await
            .map_err(|e| format!("이미지 검증 요청 실패: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            return Err(format!(
                "이미지 검증 HTTP 오류 ({status}): {}",
                err_txt.chars().take(240).collect::<String>()
            ));
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let reply = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let wall_ms = started.elapsed().as_millis() as u64;

        let audit_rec = TurnAuditRecord {
            turn_id: req_id.clone(),
            ts_ms: crate::app_audio::current_unix_ms(),
            mode: "image_check".into(),
            prompt_mode: PromptMode::Chat,
            model: caps.model_id.clone(),
            capabilities: caps.clone(),
            intent_kind: "image_pipeline_check".into(),
            evidence_status: if jpeg_magic_valid { "found".into() } else { "invalid_jpeg".into() },
            collected_frame_ids: vec![frame_id],
            selected_frames: vec![audit_frame.clone()],
            frames: 1,
            audio_attached: false,
            audio_ms: 0,
            audio_window_ms: None,
            desktop_error_fingerprint: None,
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            prompt_ms: timings.prompt_ms,
            eval_tokens: timings.eval_tokens,
            eval_ms: timings.eval_ms,
            wall_ms,
            decision: if !reply.is_empty() && jpeg_magic_valid { "ok".into() } else { "fail".into() },
            raw_output: reply.chars().take(480).collect(),
            final_reply: reply.chars().take(320).collect(),
            replay_dir: None,
        };
        let replay_dir = persist_turn_audit_async(
            trace_path,
            logs_dir,
            true, // Always save decoded JPEG + request_body.json for pipeline self-check!
            body,
            vec![(audit_frame, data_url)],
            None,
            audit_rec,
        )
        .await;

        Ok(ImagePipelineCheckResult {
            ok: jpeg_magic_valid && !reply.is_empty(),
            source,
            frame_count,
            frame_id,
            jpeg_bytes,
            jpeg_magic_valid,
            jpeg_dims,
            endpoint_url,
            is_remote_api: caps.is_remote_api,
            model: caps.model_id,
            wall_ms,
            prompt_tokens: timings.prompt_tokens,
            cached_tokens: timings.cached_tokens,
            model_reply: reply,
            replay_dir,
        })
    };

    Abortable::new(work, reg)
        .await
        .unwrap_or_else(|_| Err("__ABORTED__".into()))
}

#[tauri::command]
pub fn v2_clear_media_cache(brain: State<'_, BrainSlot>) {
    brain.clear_media_cache();
}

#[tauri::command]
pub fn v2_abort_background(brain: State<'_, BrainSlot>) -> bool {
    brain.abort_background()
}

#[tauri::command]
pub fn v2_cancel_brain(brain: State<'_, BrainSlot>, request_id: Option<String>) {
    brain.cancel(request_id.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_adapter::{build_chat_request_body_with_tools, build_system_prompt};

    #[test]
    fn raw_user_query_is_extracted_before_dynamic_context_folding() {
        let inputs = vec![BrainInputMessage {
            role: "user".into(),
            content: json!("[Context]\n- memory: 3분 전에 도착했어\n\n사용자: 지금 저 사람 표정 왜 저래?"),
            media_id: None,
        }];
        let q = extract_raw_last_user_query(&inputs);
        assert_eq!(q, "지금 저 사람 표정 왜 저래?");
        assert!(!q.contains("3분 전"));
    }

    #[test]
    fn sse_accumulator_handles_split_utf8_timings_and_streamed_tool_calls() {
        let mut acc = SseStreamAccumulator::default();
        let line1 = "data: {\"choices\":[{\"delta\":{\"content\":\"말하는 사람은 사장님이야.\"}}]}\n";
        let bytes = line1.as_bytes();
        // Split multibyte Korean char across TCP chunks
        assert!(acc.push_bytes(&bytes[..bytes.len() - 5]).is_empty());
        assert_eq!(acc.push_bytes(&bytes[bytes.len() - 5..]), vec!["말하는 사람은 사장님이야."]);

        let tool_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"type\":\"function\",\"function\":{\"name\":\"inspect_past\",\"arguments\":\"{\\\"timestamp\"}}]}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"_frames\",\"arguments\":\"_sec\\\":50,\\\"reason\\\":\\\"표정 확인\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1420,\"completion_tokens\":24,\"prompt_tokens_details\":{\"cached_tokens\":612}},\"timings\":{\"cache_n\":612,\"prompt_ms\":412.4,\"predicted_ms\":380.2}}\n",
            "data: [DONE]\n"
        );
        acc.push_bytes(tool_sse.as_bytes());
        let calls = acc.tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_abc");
        assert_eq!(calls[0].name, "inspect_past_frames");
        let parsed: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(parsed["timestamp_sec"], 50);
        assert_eq!(acc.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(acc.timings.cached_tokens, Some(612));
        assert_eq!(acc.timings.prompt_tokens, Some(1420));
    }

    #[test]
    fn folds_single_system_message_and_orders_multimodal_evidence() {
        let slot = BrainSlot::default();
        slot.store_media(
            "turn-1".into(),
            vec![
                ("[영상 00:10]".into(), "data:image/jpeg;base64,AAA".into()),
                ("[영상 00:15]".into(), "data:image/jpeg;base64,BBB".into()),
            ],
            Some("UklGRg==".into()),
        );
        let assembled = assemble_folded_messages(
            "sys-base".into(),
            Some("[영상 시청 타임라인]\n- 00:10: 사장님이 화냄"),
            vec![
                BrainInputMessage {
                    role: "system".into(),
                    content: json!("extra"),
                    media_id: None,
                },
                BrainInputMessage {
                    role: "user".into(),
                    content: json!("이 장면 어때?"),
                    media_id: Some("turn-1".into()),
                },
            ],
            &slot,
            true,
        );
        assert_eq!(assembled.iter().filter(|m| m.role == "system").count(), 1);
        let parts = assembled[1].content.as_array().unwrap();
        assert_eq!(parts[0]["text"], "[영상 00:10]");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[4]["type"], "input_audio");
        assert!(parts[5]["text"].as_str().unwrap().contains("[영상 시청 타임라인]"));
        assert!(parts[5]["text"].as_str().unwrap().contains("이 장면 어때?"));
    }

    #[tokio::test]
    async fn priority_hierarchy_preempts_observe_proactive_and_foreground_barge_in() {
        let slot = BrainSlot::default();
        let (_obs_lease, obs_reg) = slot.acquire("obs-1", BrainTask::Observe).unwrap();
        let (_pro_lease, pro_reg) = slot.acquire("pro-1", BrainTask::Proactive).unwrap();
        assert!(Abortable::new(std::future::ready(()), obs_reg).await.is_err());

        let (_fg1_lease, fg1_reg) = slot.acquire("chat-1", BrainTask::Foreground).unwrap();
        assert!(Abortable::new(std::future::ready(()), pro_reg).await.is_err());

        let (_fg2_lease, _fg2_reg) = slot.acquire("chat-2", BrainTask::Foreground).unwrap();
        assert!(Abortable::new(std::future::ready(()), fg1_reg).await.is_err());
    }

    #[test]
    fn desktop_proposal_parser_allows_technical_errors_and_proactive_respects_finish_reason() {
        let desk = parse_desktop_proposal_reply("결제 페이지에서 503 오류가 반복돼요. 다시 시도해 볼까요?");
        assert_eq!(desk.action, "speak");
        assert!(desk.message.contains("503"));

        assert_eq!(parse_desktop_proposal_reply("[SILENT]").action, "stay_silent");
        assert_eq!(parse_desktop_proposal_reply("[ SILENT ]").action, "stay_silent");
        assert_eq!(parse_proactive_chatter_reply("[ SILENT ]", Some("stop")).action, "stay_silent");
        assert_eq!(parse_proactive_chatter_reply("  [  silent  ]  ", Some("stop")).action, "stay_silent");
        assert!(sanitize_foreground_chat_reply("[ SILENT ]", false, true).contains("한 번만 짚어줄래"));

        // Unified ObserveReact JSON parsing (clean JSON, fenced JSON, [ SILENT ] with spaces, allow_speak=false)
        let (b1, r1) = parse_observe_and_react_output(
            r#"{"beat":"헬스장 | 남성 | 원판 달고 턱걸이함","say":"와 악력 진짜 미쳤다."}"#,
            Some("stop"),
            true,
        );
        assert!(b1.contains("턱걸이함"));
        assert_eq!(r1.action, "speak");
        assert_eq!(r1.message, "와 악력 진짜 미쳤다.");

        let (b2, r2) = parse_observe_and_react_output(
            "```json\n{\"beat\":\"설명 화면 | 인물 없음 | 장력 그래프\",\"say\":\"[ SILENT ]\"}\n```",
            Some("stop"),
            true,
        );
        assert!(b2.contains("장력 그래프"));
        assert_eq!(r2.action, "stay_silent");

        let (b3, r3) = parse_observe_and_react_output(
            r#"{"beat":"헬스장 | 남성 | 벤치프레스","say":"와 엄청 무거워 보이네"}"#,
            Some("stop"),
            false,
        );
        assert!(b3.contains("벤치프레스"));
        assert_eq!(r3.action, "stay_silent");

        // Recover JSON truncated right before closing `}` (observed on local Qwen3.5-9B!)
        let (b4, r4) = parse_observe_and_react_output(
            r#"{"beat":"YTN 뉴스 스튜디오 | 남성 앵커 | 하단 자막에 발언이 표시됨","say":"이 자막 내용, 꽤 강한 어조네.""#,
            Some("stop"),
            true,
        );
        assert!(b4.contains("YTN 뉴스"));
        assert_eq!(r4.action, "speak");
        assert!(r4.message.contains("강한 어조네"));

        // Optional state_delta parsing (caps at 3, rejects unknown ops & empty non-close vals)
        let (b5, r5, d5) = parse_observe_and_react_output_with_delta(
            r#"{"beat":"경기장 | 서울 vs 부산 | 후반 43분 서울 2:1","say":"[SILENT]","state_delta":[{"op":"set","key":"score","val":"서울 2:1 부산","conf":"confirmed"},{"op":"upsert_entity","key":"player_9","val":"경고 1장","conf":"confirmed"},{"op":"bad_op","key":"x","val":"y"},{"op":"close_thread","key":"corner_85"},{"op":"set","key":"ignored_4th","val":"overflow"}]}"#,
            Some("stop"),
            true,
        );
        assert!(b5.contains("2:1"));
        assert_eq!(r5.action, "stay_silent");
        assert_eq!(d5.len(), 3);
        assert_eq!(d5[0].op, "set");
        assert_eq!(d5[0].key, "score");
        assert_eq!(d5[0].conf, "confirmed");
        assert_eq!(d5[2].op, "close_thread");

        // Prompt-cache prefix layout: stable timeline BEFORE image_url, volatile speech AFTER image_url!
        let (stable, volatile) = split_stable_and_volatile_context(Some(
            "[Context]\n- media:now-playing: 힘줄\n\n[영상 시청 타임라인 (시간순)]\n- 00:15 힘줄 설명\n\n[직전 영상 대사]\n- 00:20 바로 힘줄입니다",
        ));
        assert!(stable.contains("[영상 시청 타임라인"));
        assert!(!stable.contains("[직전 영상 대사]"));
        assert!(volatile.contains("[직전 영상 대사]"));

        let mut msg = ChatMessage {
            role: "user".into(),
            content: json!(format!("{volatile}\n\n사용자: 지금 뭐야?")),
        };
        let (cnt, _) = attach_evidence_with_stable_prefix(
            &mut msg,
            Some(&stable),
            &[("[현재 최신 화면]".into(), "data:image/jpeg;base64,AAA".into())],
            None,
        );
        assert_eq!(cnt, 1);
        let parts = msg.content.as_array().unwrap();
        assert!(parts[0]["text"].as_str().unwrap().contains("[영상 시청 타임라인"));
        assert_eq!(parts[2]["type"], "image_url");
        assert!(parts[3]["text"].as_str().unwrap().contains("[직전 영상 대사]"));

        // Length-truncated proactive reply is cleanly rejected via finish_reason
        assert_eq!(
            parse_proactive_chatter_reply("여기 갔다오고 나서 싹", Some("length")).action,
            "stay_silent"
        );
        // Short replies like "맞아ㅋㅋ" cleanly strip inline/trailing jamo
        assert_eq!(strip_jamo_laugh_cry_tail("맞아ㅋㅋ"), "맞아");
        assert_eq!(
            strip_jamo_laugh_cry_tail("연말정산 때문에 ㅠㅠ 일이 많네."),
            "연말정산 때문에 일이 많네."
        );
        // Foreground reply preserves newlines and technical checkmarks (`✓`)!
        assert_eq!(
            sanitize_foreground_chat_reply("1. 상태 확인 ✓\n2. 정상 작동 중", false, true),
            "1. 상태 확인 ✓\n2. 정상 작동 중"
        );
    }

    #[cfg(windows)]
    #[test]
    fn synthetic_bgra_encodes_valid_jpeg_with_verified_magic_and_dimensions() {
        let (w, h) = (1280u32, 720u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // 4 distinct color quadrants (Red, Green, Blue, White) to prove non-black pixel fidelity
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                let (b, g, r) = match (x < 640, y < 360) {
                    (true, true) => (20, 20, 235),   // Red
                    (false, true) => (20, 235, 20),  // Green
                    (true, false) => (235, 20, 20),  // Blue
                    (false, false) => (240, 240, 240), // White
                };
                bgra[i] = b;
                bgra[i + 1] = g;
                bgra[i + 2] = r;
                bgra[i + 3] = 255;
            }
        }
        let encoded = crate::visual_sensing::encode_bgra_1280_jpeg_public(&bgra, w, h)
            .expect("WinRT JPEG encoding must succeed");
        let (bytes, magic_ok, dims) = inspect_jpeg_data_url(&encoded);
        assert!(magic_ok, "JPEG must have valid SOI/EOI magic markers");
        assert!(bytes > 5_000, "Encoded 4-quadrant JPEG should be non-trivial ({bytes} bytes)");
        assert_eq!(dims, Some((1280, 720)));
    }

    #[tokio::test]
    async fn frontier_openai_compat_http_payload_and_2step_tool_execution_e2e() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Spin up a real local HTTP mock representing a Frontier OpenAI-compatible API server
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let captured_requests = std::sync::Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let req_log = captured_requests.clone();

        let server = tokio::spawn(async move {
            for turn in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&buf[..pos]);
                            for line in hdr.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(he) = header_end {
                        if buf.len() >= he + content_len {
                            break;
                        }
                    }
                }
                let he = header_end.unwrap();
                let hdr_str = String::from_utf8_lossy(&buf[..he]).to_string();
                let body_val: Value = serde_json::from_slice(&buf[he..he + content_len]).unwrap();
                req_log.lock().unwrap().push((hdr_str, body_val));

                let sse_body = if turn == 0 {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"tc_past_1\",\"type\":\"function\",\"function\":{\"name\":\"inspect_past_frames\",\"arguments\":\"{\\\"timestamp_sec\\\":50,\\\"reason\\\":\\\"사장님 자세 확인\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"00:50 화면을 보니 붉은 상의 사장님이 가슴을 움켜쥐고 있네.\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":900,\"completion_tokens\":22,\"prompt_tokens_details\":{\"cached_tokens\":450}}}\n\n",
                        "data: [DONE]\n\n"
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let mut settings = AppSettings::default();
        settings.base_url = format!("http://{addr}/v1");
        settings.api_key = "test-frontier-secret-key".into();
        settings.model = "gemini-2.5-flash".into();

        // Populate VisualSensingState with a real past keyframe at 00:52 (52_000ms)
        let visual = VisualSensingState::default();
        let audio = AppAudio::default();
        let desktop = DesktopObserverState::default();
        let past_jpeg = "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AVN//2Q==";
        {
            let (g, _, _) = visual.sync_playback_clock("ep-test", 52_000, 240_000, true, 100_000);
            assert_eq!(g, 1);
            visual.insert_test_frame(52, 100_000, Some(52_000), past_jpeg.to_string());
            let past_sel = visual.select_frame_near_timestamp(50, 1);
            assert_eq!(past_sel.status, EvidenceStatus::Found);
            assert_eq!(past_sel.selected.len(), 1);
        }

        // Verify Step 1 request builds Bearer header + image_url + tools + parses SSE tool_call -> Step 2 with retrieved past JPEG!
        let caps = resolve_capabilities(&settings);
        let tools = build_agent_tools_schema(true, false);
        let mut user_msg = ChatMessage {
            role: "user".into(),
            content: json!("아까 50초쯤 사장님 자세 확인해줘"),
        };
        attach_evidence_to_message(&mut user_msg, &[("[현재 화면]".into(), past_jpeg.to_string())], None);
        let step1_msgs = vec![
            ChatMessage { role: "system".into(), content: json!(build_system_prompt(&settings, PromptMode::Chat)) },
            user_msg,
        ];
        let step1_body = build_chat_request_body_with_tools(&caps, &step1_msgs, PromptMode::Chat, true, Some(&tools), Some("auto"));

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp1 = build_completion_post(&client, &settings, &step1_body, 10).send().await.unwrap();
        let mut acc1 = SseStreamAccumulator::default();
        let mut st1 = resp1.bytes_stream();
        while let Some(c) = st1.next().await {
            acc1.push_bytes(&c.unwrap());
        }
        acc1.finish_pending();
        let tcs = acc1.tool_calls();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].name, "inspect_past_frames");

        let mem_dir = std::env::temp_dir().join(format!("airi_brain_tool_test_{}", std::process::id()));
        let memory = MemoryStore::new(mem_dir.clone());
        memory.append_event(crate::memory_store::StoredEventRecord {
            event_id: "evt-000001".into(),
            session_id: "ses-test".into(),
            source: "media".into(),
            observed_at_ms: 1000,
            interpreted_at_ms: None,
            app_or_url: "https://youtube.com/watch?v=test".into(),
            media_position_ms: Some(50_000),
            playback_gen: Some(1),
            event_type: "media_beat".into(),
            summary: "오프사이드 판독 후 선제골 취소됨".into(),
            uncertainty_note: None,
            evidence: vec!["frame-1".into()],
            status: "observed".into(),
            superseded_by: None,
        });
        let outcome = execute_agent_tool_call(&tcs[0], &client, &visual, &audio, &desktop, &memory, None).await;
        assert_eq!(outcome.extra_images.len(), 1, "inspect_past_frames(50) must return the 00:52 JPEG!");
        let q_tc = AccumulatedToolCall {
            id: "call_mem_1".into(),
            name: "query_memory".into(),
            arguments: r#"{"query":"오프사이드가 취소됐었나","source":"media"}"#.into(),
        };
        let q_out = execute_agent_tool_call(&q_tc, &client, &visual, &audio, &desktop, &memory, None).await;
        assert!(q_out.tool_message["content"].as_str().unwrap_or("").contains("오프사이드 판독 후 선제골 취소됨"));
        let _ = std::fs::remove_dir_all(&mem_dir);
        let mut step2_user_parts = vec![
            json!({ "type": "text", "text": outcome.extra_images[0].0 }),
            json!({ "type": "image_url", "image_url": { "url": outcome.extra_images[0].1 } }),
            json!({ "type": "text", "text": "조회된 과거 이미지를 보고 답해라." }),
        ];
        let mut step2_body = build_chat_request_body_with_tools(&caps, &[], PromptMode::Chat, true, Some(&tools), Some("none"));
        step2_body["messages"] = json!([
            { "role": "user", "content": "check" },
            outcome.tool_message,
            { "role": "user", "content": std::mem::take(&mut step2_user_parts) },
        ]);
        let resp2 = build_completion_post(&client, &settings, &step2_body, 10).send().await.unwrap();
        let mut acc2 = SseStreamAccumulator::default();
        let mut st2 = resp2.bytes_stream();
        while let Some(c) = st2.next().await {
            acc2.push_bytes(&c.unwrap());
        }
        acc2.finish_pending();
        assert!(acc2.content.contains("가슴을 움켜쥐고"));
        assert_eq!(acc2.timings.cached_tokens, Some(450));

        server.await.unwrap();
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        // Verify Authorization Bearer header, Step 1 image_url + tools, AND Step 2 retrieved past image_url!
        assert!(reqs[0].0.to_ascii_lowercase().contains("authorization: bearer test-frontier-secret-key"));
        let msg_parts = reqs[0].1["messages"][1]["content"].as_array().unwrap();
        assert_eq!(msg_parts[1]["type"], "image_url");
        assert!(msg_parts[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));
        assert_eq!(reqs[0].1["tools"].as_array().unwrap().len(), 6);
        let step2_parts = reqs[1].1["messages"][2]["content"].as_array().unwrap();
        assert_eq!(step2_parts[1]["type"], "image_url");
        assert!(step2_parts[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn frozen_beat_chunks_produce_immutable_prefix_message_pairs_after_system() {
        let chunks = vec![
            "- 00:04 비트1\n- 00:20 비트2".to_string(),
            "- 01:40 비트7\n- 01:56 비트8".to_string(),
        ];
        let pairs = build_frozen_beat_chunk_messages(Some(&chunks));
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs[0].role, "user");
        assert!(pairs[0].content.as_str().unwrap().starts_with("[고정 시청 타임라인 블록 #1]"));
        assert_eq!(pairs[1].role, "assistant");
        assert_eq!(pairs[1].content.as_str().unwrap(), "확인.");
        assert_eq!(pairs[2].role, "user");
        assert!(pairs[2].content.as_str().unwrap().starts_with("[고정 시청 타임라인 블록 #2]"));
        assert_eq!(pairs[3].role, "assistant");
    }

    #[tokio::test]
    async fn concurrent_observe_sidecar_runs_alongside_foreground_without_preemption() {
        let slot = BrainSlot::default();
        // Remote API mode: Observe sidecar does NOT get aborted by Foreground chat!
        let (_obs_lease, obs_reg) = slot
            .acquire_with_concurrency("obs-sidecar", BrainTask::Observe, true)
            .unwrap();
        let (_fg_lease, _fg_reg) = slot
            .acquire_with_concurrency("fg-chat", BrainTask::Foreground, false)
            .unwrap();
        // Duplicate sidecar observe is suppressed cleanly
        assert!(slot
            .acquire_with_concurrency("obs-sidecar-2", BrainTask::Observe, true)
            .is_none());
        // Sidecar lease stayed alive through Foreground acquisition!
        assert!(Abortable::new(std::future::ready(()), obs_reg).await.is_ok());
        drop(_fg_lease);

        // Single-slot local mode: Proactive/Observe on main slot still yields to Foreground
        let (_pro_lease, pro_reg) = slot
            .acquire_with_concurrency("pro-1", BrainTask::Proactive, false)
            .unwrap();
        let (_fg2_lease, _fg2_reg) = slot
            .acquire_with_concurrency("fg-chat-2", BrainTask::Foreground, false)
            .unwrap();
        assert!(Abortable::new(std::future::ready(()), pro_reg).await.is_err());
    }

    #[test]
    fn phase2_dynamic_tool_catalog_reports_permissions_cleanly() {
        let cat = describe_tool_catalog("all", true, false);
        let list = cat["tools"].as_array().unwrap();
        assert!(list.iter().any(|t| t["name"] == "inspect_past_frames" && t["available"] == true));
        assert!(list.iter().any(|t| t["name"] == "web_search" && t["permission"] == "read_only_untrusted"));
        assert!(list.iter().any(|t| t["name"] == "propose_desktop_action" && t["available"] == false));

        let desktop_only = describe_tool_catalog("desktop", false, true);
        let dlist = desktop_only["tools"].as_array().unwrap();
        assert_eq!(dlist.len(), 2);
        assert!(dlist.iter().all(|t| t["available"] == true));
    }
}
