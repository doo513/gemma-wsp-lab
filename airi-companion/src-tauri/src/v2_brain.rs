//! Single-Slot Multimodal Brain combining:
//! - **AIRI (`moeru-ai/airi`)**: Grounded silent chronological observation (`screen-sharing/index.ts`),
//!   chronological 3-frame `addEvidence()` with timestamps & motion metadata, and quiet-notice reactions.
//! - **OpenJarvis (`open-jarvis/OpenJarvis`)**: `SystemPromptBuilder` (`frozen_prefix` vs `dynamic_suffix`
//!   for KV-cache stability) and `BaseAgent._build_messages` (single leading system message folding).
//! - **Native Multimodal Audio**: Direct 16kHz mono WAV (`input_audio`) for Gemma 4 E4B + true Barge-in abort.

use crate::{
    app_audio::AppAudio,
    normalize_base_url,
    visual_sensing::{StoredKeyframe, VisualSensingState},
    AppSettings, AppState, ChatMessage,
};
use futures_util::{
    future::{AbortHandle, AbortRegistration, Abortable},
    StreamExt,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, State};

const MAX_CACHED_MEDIA_TURNS: usize = 1;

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
pub struct ChatDelta {
    pub request_id: String,
    pub content: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatFinished {
    pub request_id: String,
    pub error: Option<String>,
    pub attached_image: bool,
    pub attached_count: usize,
    pub attached_audio: bool,
    pub audio_duration_ms: u64,
    pub newest_frame_ms: u64,
    pub newest_audio_ms: u64,
    pub media_id: Option<String>,
    pub scene_note: Option<String>,
    pub prompt_cached_tokens: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub eval_ms: Option<f64>,
    pub eval_tokens: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProactiveReply {
    pub action: String,
    pub message: String,
    #[serde(default)]
    pub scene_note: Option<String>,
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

#[derive(Clone)]
struct CachedTurnMedia {
    id: String,
    frames: Vec<(String, String)>, // (caption_label, image_data_url)
    audio_b64: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BrainTask {
    Proactive = 1,  // Background proactive reaction (instantly preempted by user!)
    Foreground = 2, // Highest priority: owner chat (preempts everything including prior Foreground!)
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
    serial: u64,
    media_cache: VecDeque<CachedTurnMedia>,
}

#[derive(Default)]
pub struct BrainSlot(Mutex<BrainSlotInner>);

pub struct BrainLease<'a> {
    slot: &'a BrainSlot,
    serial: u64,
}

impl Drop for BrainLease<'_> {
    fn drop(&mut self) {
        let mut inner = self.slot.0.lock().unwrap();
        if inner.active.as_ref().is_some_and(|j| j.serial == self.serial) {
            inner.active.take();
        }
    }
}

impl BrainSlot {
    fn acquire(&self, id: &str, task: BrainTask) -> Option<(BrainLease<'_>, AbortRegistration)> {
        let mut inner = self.0.lock().unwrap();
        if let Some(active) = inner.active.as_ref() {
            // Foreground ALWAYS preempts any active job; higher-priority tasks preempt lower ones (Observe < Proactive < Foreground).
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
        Some((BrainLease { slot: self, serial }, reg))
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

    /// Aborts any background (`Observe` or `Proactive`) HTTP request without interrupting active owner chat.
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

/// OpenJarvis `SystemPromptBuilder._build_frozen_prefix()` — 100% cache-stable across turns.
/// Keeps proactive checks 1-line / immediate `[SILENT]` (4 tokens = ~74ms) with realistic moving-scene
/// `[SILENT]` few-shots, and lets user Q&A stream visible Korean directly from token #1.
pub fn build_frozen_prefix(settings: &AppSettings) -> String {
    let is_polite = settings.companion_tone.eq_ignore_ascii_case("polite");
    let (tone_rule, sample_audio, sample_visual) = if is_polite {
        (
            "구어체 해요체(~요, ~네요, ~군요)로만 답하세요. 반말·이모지·ㅋㅋ·ㅠㅠ 금지.",
            "아니 소금을 저렇게 부어놓고 비법이라니 너무 짜겠어요.",
            "하단 자막 보니까 저 공격을 손쉽게 맞받아쳤네요, 실력 차이가 확 나요.",
        )
    } else {
        (
            "옆자리 친한 친구처럼 자연스러운 반말(~어, ~지, ~네, ~구나)로 말해라. 이모지·ㅋㅋ·ㅠㅠ·감탄사 반복 금지.",
            "아니 소금을 저렇게 부어놓고 비법이라니 너무 짜겠다.",
            "하단 자막 보니까 저 공격을 손쉽게 맞받아쳤네, 실력 차이가 확 난다.",
        )
    };

    let mut sections = vec![format!(
        "## Agent Persona\n\n\
         너는 사용자 옆자리에서 영상을 같이 보며 수다 떠는 친구 AIRI다(해설·요약 봇 아님).\n\
         {tone_rule}\n\n\
         [출력 규칙]\n\
         - 사용자 질문: 절대 [SILENT]를 출력하지 말고, 들린 대사·화면 자막·맥락(## Earlier Beats, ## Session Memory) 근거로 바로 1~2문장(15~65자) 답해라(정보가 부족하면 모른다고 솔직히 말해라).\n\
         - [Notice] 선제 반응: 방금 들린 대사, 하단 자막 문구, 또는 눈에 띄는 행동·장면 변화가 보이면(소리가 작거나 없어도 자막·액션이 뚜렷하면) 한 줄(15~45자)로 자연스럽게 반응해라.\n\
         - [Notice] 침묵([SILENT]): 상단 고정 제목 배너만 보이거나, 새 대사·자막·행동 변화 없이 막연한 표정 추측이나 직전 말 반복뿐일 때만 첫 토큰부터 [SILENT]만 출력.\n\n\
         [예시]\n\
         - 셰프가 소금을 한 주먹 쏟아붓고 \"이게 비법\"이라고 말함 → {sample_audio}\n\
         - 화면에 격투 장면과 함께 \"손쉽게 맞받아칩니다\" 자막이 뜸 → {sample_visual}\n\
         - 새 대사·자막·행동 변화 없이 상단 고정 제목과 같은 표정만 반복됨 → [SILENT]"
    )];

    let notes: Vec<String> = settings
        .user_profile
        .iter()
        .map(|s| s.trim().chars().take(120).collect::<String>())
        .filter(|s| !s.is_empty())
        .take(5)
        .collect();
    if !notes.is_empty() {
        let profile = notes
            .into_iter()
            .map(|n| format!("- {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("## User Profile\n\n{profile}"));
    }

    sections.join("\n\n")
}

pub fn build_kv_chat_body(model: &str, messages: &[ChatMessage], stream: bool) -> Value {
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": stream,
        "cache_prompt": true,
        "temperature": 0.42,
        "repeat_penalty": 1.12,
        "max_tokens": 160,
        "reasoning_budget_tokens": 0,
        "chat_template_kwargs": {
            "enable_thinking": false
        }
    });
    if stream {
        body["stream_options"] = json!({ "include_usage": true });
    }
    body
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

pub fn parse_sse_line(line: &str, timings: Option<&mut TurnTimings>) -> Option<String> {
    let data = line.trim().strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let val: Value = serde_json::from_str(data).ok()?;
    if let Some(t) = timings {
        extract_timings_from_value(&val, t);
    }
    val.pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[allow(dead_code)]
pub fn parse_sse_delta(line: &str) -> Option<String> {
    parse_sse_line(line, None)
}

pub fn drain_sse_bytes_with_timings(pending: &mut Vec<u8>, timings: &mut TurnTimings) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
        let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line_bytes);
        if let Some(delta) = parse_sse_line(&line, Some(timings)) {
            out.push(delta);
        }
    }
    out
}

#[allow(dead_code)]
pub fn drain_sse_bytes(pending: &mut Vec<u8>) -> Vec<String> {
    let mut unused = TurnTimings::default();
    drain_sse_bytes_with_timings(pending, &mut unused)
}

fn append_turn_trace(path: &Path, entry: Value) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        if let Ok(line) = serde_json::to_string(&entry) {
            let _ = writeln!(file, "{line}");
        }
    }
}

pub fn strip_chat_emojis(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{1F300}'..='\u{1FAFF}'
                    | '\u{2600}'..='\u{27BF}'
                    | '\u{FE0E}'..='\u{FE0F}'
                    | '\u{200D}'
            )
        })
        .collect()
}

const HARD_META_LEAK_PATTERNS: &[&str] = &[
    "Frame 1",
    "Frame 2",
    "Frame 3",
    "[1/2",
    "[2/2",
    "[1/3",
    "[2/3",
    "[3/3",
    "시스템 메시지",
    "자막이 깨",
    "암호 같",
    "스크롤되고 있",
    "영상 시작 전이",
    "제목이랑 소개글",
];

/// Structural proactive anti-spam gate replacing 48 whack-a-mole strings:
/// rejects vague hedges ("뭔가 ~것 같아"), contentless face/mood commentary ("표정이 심각/복잡"),
/// passive filler ("지켜봐야겠", "별다른 변화가 없"), and viewer-quizzing ("무슨 상황인지 알려줄 수 있어?").
pub fn is_vague_proactive_filler(text: &str) -> bool {
    if HARD_META_LEAK_PATTERNS.iter().any(|p| text.contains(p)) {
        return true;
    }
    let passive_markers = [
        "새로운 전개 포인트는 없",
        "특별히 눈에 띄는",
        "아직 뭐가 보이지 않",
        "다음 프레임에서",
        "별다른 변화가 없",
        "지켜봐야겠",
        "조용히 봐야",
        "조용히 보자",
        "다음 얘기로 넘어가",
        "얘기로 넘어가겠",
        "새로운 장면이 나왔",
        "화면이 바뀌면서",
        "큰일이 난 듯",
    ];
    if passive_markers.iter().any(|p| text.contains(p)) {
        return true;
    }
    // 1) Vague guessing / hedging without concrete facts
    let has_vague_prefix = ["뭔가", "왠지", "진지하게", "심각하게", "새로운 주제"]
        .iter()
        .any(|p| text.contains(p));
    let has_hedge_suffix = ["것 같", "보여", "보이네", "느낌", "인가 봐", "듯하"]
        .iter()
        .any(|s| text.contains(s));
    if has_vague_prefix && has_hedge_suffix {
        return true;
    }
    // 2) Contentless facial-expression / atmosphere commentary
    let has_mood_subject = ["표정", "분위기"].iter().any(|s| text.contains(s));
    let has_vague_adj = ["심각", "복잡", "절박", "긴장", "어둡", "어두", "강렬", "진지"]
        .iter()
        .any(|a| text.contains(a));
    if has_mood_subject && has_vague_adj {
        return true;
    }
    // 3) Confusion / asking the user to explain the video
    let has_confused_what = ["무슨 일", "무슨 상황", "무슨 말", "무슨 소리", "어떤 내용인지"]
        .iter()
        .any(|w| text.contains(w));
    let has_ask_or_dunno = ["모르겠", "궁금", "알려줄", "알려줘", "벌어지는 거야", "하는 거야"]
        .iter()
        .any(|q| text.contains(q));
    has_confused_what && has_ask_or_dunno
}

fn strip_jamo_laugh_cry_tail(text: &str) -> String {
    let trimmed = text.trim();
    let stripped = trimmed
        .trim_end_matches(|c| matches!(c, 'ㅠ' | 'ㅜ' | 'ㅋ' | 'ㅎ' | ';'))
        .trim();
    if stripped.chars().count() >= 4 {
        stripped.to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_scene_note(raw: &str) -> Option<String> {
    let emoji_free = strip_chat_emojis(raw);
    let cut_notice = emoji_free
        .split("[Notice]")
        .next()
        .unwrap_or(&emoji_free)
        .split("[SILENT]")
        .next()
        .unwrap_or(&emoji_free);
    let clean: String = cut_notice
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '/' | '-' | '·'))
        .trim()
        .chars()
        .take(110)
        .collect();
    if clean.chars().count() < 6 {
        return None;
    }
    let empty_markers = [
        "별다른 새 대사",
        "뚜렷한 대사나 자막이 없",
        "대사 없음",
        "새 대사나 사건 없",
        "정적 화면만 유지",
    ];
    if empty_markers.iter().any(|m| clean.contains(m)) {
        return None;
    }
    Some(clean)
}

fn strip_line_tag<'a>(line: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let trimmed = line.trim();
    for p in prefixes {
        if let Some(rest) = trimmed.strip_prefix(p) {
            let rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) {
                return Some(after.trim());
            }
        }
    }
    None
}

/// Parses grounded 2-line output (`메모: ...\n말: ...`) into `(Option<scene_note>, spoken_reply)`.
/// Transparently handles plain single-line outputs when no `메모:` prefix is emitted.
pub fn parse_two_line_output(raw: &str) -> (Option<String>, String) {
    let emoji_free = strip_chat_emojis(raw);
    let mut memo: Option<String> = None;
    let mut say_parts: Vec<String> = Vec::new();
    let mut saw_memo_tag = false;
    let mut saw_say_tag = false;

    for raw_line in emoji_free.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = strip_line_tag(line, &["메모", "장면", "상황"]) {
            saw_memo_tag = true;
            if memo.is_none() {
                memo = sanitize_scene_note(rest);
            }
            continue;
        }
        if let Some(rest) = strip_line_tag(line, &["말", "답", "반응", "AIRI"]) {
            saw_say_tag = true;
            if !rest.is_empty() {
                say_parts.push(rest.to_string());
            }
            continue;
        }
        if saw_say_tag || saw_memo_tag || !saw_memo_tag {
            say_parts.push(line.to_string());
        }
    }

    let joined = if saw_memo_tag && !saw_say_tag && say_parts.is_empty() {
        String::new()
    } else {
        say_parts.join(" ")
    };
    let clean_say = strip_jamo_laugh_cry_tail(joined.trim().trim_matches('"').trim());
    (memo, clean_say)
}

/// Streaming state machine that hides the short internal `메모: ...` grounding line
/// from the chat bubble and emits only the `말:` reply tokens live to the user.
struct TwoLineStreamFilter {
    passthrough: bool,
    saw_memo_line: bool,
    buf: String,
    full_raw: String,
    emitted: String,
}

impl TwoLineStreamFilter {
    fn new(expect_two_line: bool) -> Self {
        Self {
            passthrough: !expect_two_line,
            saw_memo_line: false,
            buf: String::new(),
            full_raw: String::new(),
            emitted: String::new(),
        }
    }

    fn push(&mut self, delta: &str) -> String {
        let clean = strip_chat_emojis(delta);
        if clean.is_empty() {
            return String::new();
        }
        self.full_raw.push_str(&clean);
        if self.passthrough {
            self.emitted.push_str(&clean);
            return clean;
        }
        self.buf.push_str(&clean);
        let mut out = String::new();

        // Check if model skipped `메모:` altogether and started speaking directly
        if !self.saw_memo_line {
            let trimmed_start = self.buf.trim_start();
            let upper_start = trimmed_start.to_ascii_uppercase();
            let may_be_silent_tag = "[SILENT]".starts_with(&upper_start) || upper_start.starts_with("[SILENT");
            if may_be_silent_tag && trimmed_start.chars().count() <= 10 {
                return String::new();
            }
            let starts_with_memo_prefix = ["메모", "장면", "상황", "말", "답", "반응"]
                .iter()
                .any(|tag| tag.starts_with(trimmed_start) || trimmed_start.starts_with(tag));
            if !starts_with_memo_prefix && trimmed_start.chars().count() >= 4 {
                let flush = std::mem::take(&mut self.buf);
                self.passthrough = true;
                self.emitted.push_str(&flush);
                return flush;
            }
        }

        // Process complete lines until we reach `말:` (or a body line after `메모:`)
        while let Some(nl) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=nl).collect();
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if strip_line_tag(trimmed, &["메모", "장면", "상황"]).is_some() {
                self.saw_memo_line = true;
                continue;
            }
            if let Some(rest) = strip_line_tag(trimmed, &["말", "답", "반응", "AIRI"]) {
                self.passthrough = true;
                if !rest.is_empty() {
                    out.push_str(rest);
                }
                if !self.buf.is_empty() {
                    let tail = std::mem::take(&mut self.buf);
                    if !out.is_empty() && !tail.starts_with(char::is_whitespace) {
                        out.push(' ');
                    }
                    out.push_str(tail.trim_start());
                }
                break;
            }
            if self.saw_memo_line {
                self.passthrough = true;
                out.push_str(trimmed);
                if !self.buf.is_empty() {
                    let tail = std::mem::take(&mut self.buf);
                    out.push_str(&tail);
                }
                break;
            }
        }

        // Also handle `말:` arriving mid-line (without a trailing newline yet!)
        if !self.passthrough {
            let trimmed = self.buf.trim_start();
            if let Some(rest) = strip_line_tag(trimmed, &["말", "답", "반응", "AIRI"]) {
                let rest_owned = rest.to_string();
                self.buf.clear();
                self.passthrough = true;
                if !rest_owned.is_empty() {
                    out.push_str(&rest_owned);
                }
            }
        }

        if !out.is_empty() {
            self.emitted.push_str(&out);
        }
        out
    }

    fn finish(mut self) -> (Option<String>, String, String) {
        let (memo, parsed_say) = parse_two_line_output(&self.full_raw);
        let mut tail_emit = String::new();
        if !self.passthrough && !self.buf.trim().is_empty() {
            let trimmed = self.buf.trim();
            if strip_line_tag(trimmed, &["메모", "장면", "상황"]).is_none() {
                let text = strip_line_tag(trimmed, &["말", "답", "반응", "AIRI"])
                    .unwrap_or(trimmed);
                if !text.is_empty() {
                    tail_emit.push_str(text);
                    self.emitted.push_str(text);
                }
            }
        }
        let final_reply = if !parsed_say.is_empty() {
            parsed_say
        } else {
            strip_jamo_laugh_cry_tail(&self.emitted)
        };
        (memo, final_reply, tail_emit)
    }
}

pub fn sanitize_foreground_chat_reply(reply: &str, is_polite: bool) -> String {
    let trimmed = reply.trim();
    let upper = trimmed.to_ascii_uppercase();
    let is_silent_leak = trimmed.is_empty()
        || upper == "[SILENT]"
        || upper == "SILENT"
        || upper.starts_with("[SILENT");
    if is_silent_leak {
        if is_polite {
            "지금 잡힌 화면·소리 정보만으로는 그 부분이 정확히 안 보여요. 어떤 장면인지 한 번만 짚어주실래요?".into()
        } else {
            "지금 잡힌 화면·소리 정보만으로는 그 부분이 정확히 안 잡히네. 어떤 장면인지 한 번만 짚어줄래?".into()
        }
    } else {
        trimmed.to_string()
    }
}

pub fn parse_silent_or_speak_reply(raw: &str) -> ProactiveReply {
    let (scene_note, say) = parse_two_line_output(raw);
    let trimmed = say.trim();
    let upper = trimmed.to_ascii_uppercase();
    if trimmed.is_empty()
        || upper == "SILENT"
        || upper == "[SILENT]"
        || upper.starts_with("[SILENT")
        || upper.contains("[SILENT]")
        || trimmed == "침묵"
        || trimmed == "없음"
        || is_vague_proactive_filler(trimmed)
    {
        return ProactiveReply {
            action: "stay_silent".into(),
            message: String::new(),
            scene_note,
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
    }
    let cleaned = trimmed
        .strip_prefix("AIRI:")
        .or_else(|| trimmed.strip_prefix("AIRI :"))
        .unwrap_or(trimmed)
        .trim()
        .chars()
        .take(130)
        .collect::<String>();
    if cleaned.is_empty() {
        ProactiveReply {
            action: "stay_silent".into(),
            message: String::new(),
            scene_note,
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
            message: cleaned,
            scene_note,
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

/// Returns pure ordered image URLs with NO bracketed metadata labels (`[3/3 · 00:49:12]` / `Frame 1`)
/// so a 4B model NEVER leaks internal timestamps or frame counters into conversation!
fn build_chronological_frame_entries(frames: &[StoredKeyframe]) -> Vec<(String, String)> {
    frames
        .iter()
        .filter_map(|f| f.data_url.as_ref().map(|url| (String::new(), url.clone())))
        .collect()
}

/// Attaches chronological `(label, image_url)` evidence + optional native `input_audio` WAV to a message.
pub fn attach_evidence_to_message(
    msg: &mut ChatMessage,
    frame_entries: &[(String, String)],
    audio_wav_b64: Option<&str>,
    evidence_header: Option<&str>,
) -> (usize, bool) {
    if frame_entries.is_empty() && audio_wav_b64.is_none() {
        return (0, false);
    }
    let mut parts: Vec<Value> = Vec::new();
    if let Some(header) = evidence_header.filter(|s| !s.is_empty()) {
        parts.push(json!({ "type": "text", "text": header }));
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

    // Gemma 4 native multimodal order: media FIRST (`[Frame 1..N + images, input_audio WAV]`),
    // followed by the user question / `[Notice]` instruction LAST so instructions stay crisp at generation time!
    match &mut msg.content {
        Value::String(text) => {
            let owned = std::mem::take(text);
            parts.push(json!({ "type": "text", "text": owned }));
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
            if let Some(first_text) = parts
                .iter_mut()
                .find(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .and_then(|p| p.get_mut("text"))
            {
                if let Some(existing) = first_text.as_str() {
                    *first_text = json!(format!("{clean}\n\n{existing}"));
                    return;
                }
            }
            parts.push(json!({ "type": "text", "text": clean }));
        }
        _ => {}
    }
}

/// OpenJarvis `BaseAgent._build_messages()` folding rule + KV-cache prefix stabilization:
/// keeps `messages[0]` (`role: "system"`) 100% frozen across turns so `llama-server` hits KV cache,
/// folds volatile `dynamic_context` (`Session Context`, `Earlier Beats`, `Previous State`) into
/// the final `user` turn right before the prompt, and conditionally re-hydrates prior media.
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
                    attach_evidence_to_message(&mut msg, &frames, audio.as_deref(), None);
                }
            }
        }
        body_msgs.push(msg);
    }

    if let Some(dyn_ctx) = dynamic_context.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(last_user) = body_msgs.iter_mut().rev().find(|m| m.role == "user") {
            prepend_context_to_message(last_user, dyn_ctx);
        }
    }

    let mut full = Vec::with_capacity(body_msgs.len() + 1);
    if !system_parts.is_empty() {
        full.push(ChatMessage {
            role: "system".into(),
            content: json!(system_parts.join("\n\n")),
        });
    }
    full.extend(body_msgs);
    full
}

fn extract_last_user_text(messages: &[ChatMessage]) -> String {
    let Some(last) = messages.iter().rev().find(|m| m.role == "user") else {
        return String::new();
    };
    match &last.content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                (p.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| p.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

#[tauri::command]
pub async fn v2_chat_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    brain: State<'_, BrainSlot>,
    visual: State<'_, VisualSensingState>,
    audio: State<'_, AppAudio>,
    request_id: String,
    messages: Vec<BrainInputMessage>,
    dynamic_system_suffix: Option<String>,
    attach_frame: bool,
    since_frame_ms: Option<u64>,
    attach_pair: Option<bool>,
    hd_detail: Option<bool>,
    extra_image_url: Option<String>,
    audio_token: Option<String>,
    attach_audio: Option<bool>,
    since_audio_ms: Option<u64>,
    media_turn_id: Option<String>,
) -> Result<String, String> {
    let _ = since_frame_ms;
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Foreground) else {
        return Err("이전 답변을 중단하는 중입니다.".into());
    };
    let settings = state.settings.read().unwrap().clone();
    let frozen_prompt = build_frozen_prefix(&settings);
    let will_attach_fresh_media = extra_image_url
        .as_deref()
        .is_some_and(|s| s.starts_with("data:image/"))
        || attach_frame
        || attach_audio.unwrap_or(false);
    // Re-hydrate prior turn media ONLY on text-only follow-up/rebuttal turns (saves ~900-1200 multimodal tokens!).
    let mut full = assemble_folded_messages(
        frozen_prompt,
        dynamic_system_suffix.as_deref(),
        messages,
        &brain,
        !will_attach_fresh_media,
    );

    let user_query = extract_last_user_text(&full);
    let (frame_entries, newest_frame_ms) =
        if let Some(url) = extra_image_url.filter(|s| s.starts_with("data:image/")) {
            (vec![("사용자가 첨부한 이미지".into(), url)], 0u64)
        } else if attach_frame {
            // Crisp 1280px chronological 2-frame window (or matched past frame + latest on "30초 전 / 초반")
            let want = if attach_pair.unwrap_or(true) { 2 } else { 1 };
            let mut frames = visual.select_evidence(&user_query, want);
            if hd_detail.unwrap_or(false) {
                if let Some(hd) = visual.latest_hd_keyframe_1280() {
                    if let Some(last) = frames.last_mut() {
                        *last = hd;
                    } else {
                        frames.push(hd);
                    }
                }
            }
            let newest = frames.last().map(|f| f.at_ms).unwrap_or(0);
            (build_chronological_frame_entries(&frames), newest)
        } else {
            (Vec::new(), 0u64)
        };

    let audio_clip = if attach_audio.unwrap_or(false) {
        audio_token.as_deref().and_then(|tok| {
            audio.pull_native_wav(tok, 8_000, since_audio_ms.unwrap_or(0), 15_000)
        })
    } else {
        None
    };
    let audio_duration_ms = audio_clip.as_ref().map(|c| c.duration_ms).unwrap_or(0);
    let newest_audio_ms = audio_clip.as_ref().map(|c| c.end_ms).unwrap_or(0);
    let audio_b64 = audio_clip.map(|c| c.wav_base64);

    let evidence_header = None;
    let (attached_count, attached_audio) =
        if let Some(last) = full.last_mut().filter(|m| m.role == "user") {
            attach_evidence_to_message(last, &frame_entries, audio_b64.as_deref(), evidence_header)
        } else {
            (0, false)
        };
    let attached_image = attached_count > 0;

    let stored_media_id = if attached_image || attached_audio {
        let mid = media_turn_id.unwrap_or_else(|| request_id.clone());
        brain.store_media(mid.clone(), frame_entries, audio_b64);
        Some(mid)
    } else {
        None
    };

    let url = format!("{}/chat/completions", normalize_base_url(&settings.base_url));
    let body = build_kv_chat_body(&settings.model, &full, true);
    let trace_path = state.turn_trace_path();
    let started = Instant::now();

    let work = async {
        let resp = state
            .client
            .post(&url)
            .json(&body)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| format!("로컬 모델 요청 실패: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            return Err(format!("로컬 모델 응답 오류 ({status}): {err_txt}"));
        }
        let mut stream = resp.bytes_stream();
        let mut pending = Vec::<u8>::new();
        let mut timings = TurnTimings::default();
        let mut raw_full = String::new();
        let mut filter = TwoLineStreamFilter::new(attached_image || attached_audio);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("스트림 중단: {e}"))?;
            pending.extend_from_slice(&chunk);
            for raw_delta in drain_sse_bytes_with_timings(&mut pending, &mut timings) {
                raw_full.push_str(&raw_delta);
                let visible = filter.push(&raw_delta);
                if visible.is_empty() {
                    continue;
                }
                let _ = app.emit(
                    "chat-delta",
                    ChatDelta {
                        request_id: request_id.clone(),
                        content: visible,
                    },
                );
            }
        }
        if !pending.is_empty() {
            let tail = String::from_utf8_lossy(&pending);
            if let Some(raw_delta) = parse_sse_line(&tail, Some(&mut timings)) {
                raw_full.push_str(&raw_delta);
                let visible = filter.push(&raw_delta);
                if !visible.is_empty() {
                    let _ = app.emit(
                        "chat-delta",
                        ChatDelta {
                            request_id: request_id.clone(),
                            content: visible,
                        },
                    );
                }
            }
        }
        let (scene_note, raw_generated, tail_emit) = filter.finish();
        let is_polite = settings.companion_tone.eq_ignore_ascii_case("polite");
        let generated = sanitize_foreground_chat_reply(&raw_generated, is_polite);
        let tail_is_silent = tail_emit.trim().to_ascii_uppercase().starts_with("[SILENT");
        if !tail_emit.is_empty() && !tail_is_silent {
            let _ = app.emit(
                "chat-delta",
                ChatDelta {
                    request_id: request_id.clone(),
                    content: tail_emit,
                },
            );
        }
        append_turn_trace(
            &trace_path,
            json!({
                "tsMs": crate::app_audio::current_unix_ms(),
                "mode": "chat",
                "frames": attached_count,
                "audioMs": audio_duration_ms,
                "promptTokens": timings.prompt_tokens,
                "cachedTokens": timings.cached_tokens,
                "promptMs": timings.prompt_ms,
                "evalTokens": timings.eval_tokens,
                "evalMs": timings.eval_ms,
                "wallMs": started.elapsed().as_millis() as u64,
                "decision": "reply",
                "sceneNote": scene_note,
                "rawOutput": raw_full.chars().take(280).collect::<String>(),
                "finalReply": generated.chars().take(220).collect::<String>(),
            }),
        );
        let _ = app.emit(
            "chat-finished",
            ChatFinished {
                request_id: request_id.clone(),
                error: None,
                attached_image,
                attached_count,
                attached_audio,
                audio_duration_ms,
                newest_frame_ms,
                newest_audio_ms,
                media_id: stored_media_id.clone(),
                scene_note,
                prompt_cached_tokens: timings.cached_tokens,
                prompt_ms: timings.prompt_ms,
                eval_ms: timings.eval_ms,
                eval_tokens: timings.eval_tokens,
            },
        );
        Ok(generated)
    };

    Abortable::new(work, reg)
        .await
        .unwrap_or_else(|_| Err("__ABORTED__".into()))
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
    let _ = since_frame_ms;
    let Some((_lease, reg)) = brain.acquire(&request_id, BrainTask::Proactive) else {
        return Ok(None);
    };
    let settings = state.settings.read().unwrap().clone();
    let frozen_prompt = build_frozen_prefix(&settings);
    // Keep system[0] frozen and never re-hydrate older multi-frame turns inside background proactive checks.
    let mut full = assemble_folded_messages(
        frozen_prompt,
        dynamic_system_suffix.as_deref(),
        messages,
        &brain,
        false,
    );

    let frames = if attach_frame {
        visual.recent_chronological_frames(2)
    } else {
        Vec::new()
    };
    let newest_frame_ms = frames.last().map(|f| f.at_ms).unwrap_or(0);
    let frame_entries = build_chronological_frame_entries(&frames);

    let audio_clip = if attach_audio.unwrap_or(true) {
        audio_token.as_deref().and_then(|tok| {
            audio.pull_native_wav(tok, 6_000, since_audio_ms.unwrap_or(0), 7_500)
        })
    } else {
        None
    };
    let audio_duration_ms = audio_clip.as_ref().map(|c| c.duration_ms).unwrap_or(0);
    let newest_audio_ms = audio_clip.as_ref().map(|c| c.end_ms).unwrap_or(0);
    let audio_b64 = audio_clip.map(|c| c.wav_base64);

    let (attached_count, attached_audio) =
        if let Some(last) = full.last_mut().filter(|m| m.role == "user") {
            attach_evidence_to_message(last, &frame_entries, audio_b64.as_deref(), None)
        } else {
            (0, false)
        };
    if attached_count == 0 && !attached_audio {
        return Ok(None);
    }

    let url = format!("{}/chat/completions", normalize_base_url(&settings.base_url));
    let mut body = build_kv_chat_body(&settings.model, &full, false);
    body["temperature"] = json!(0.45);
    body["repeat_penalty"] = json!(1.12);
    body["max_tokens"] = json!(64);
    body["stop"] = json!(["[SILENT]", "\n"]);

    let trace_path = state.turn_trace_path();
    let started = Instant::now();
    let mid_candidate = media_turn_id.unwrap_or_else(|| request_id.clone());
    let work = async {
        let resp = state
            .client
            .post(&url)
            .json(&body)
            .timeout(Duration::from_secs(25))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            return Err(format!(
                "HTTP {status}: {}",
                err_txt.chars().take(160).collect::<String>()
            ));
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let mut timings = TurnTimings::default();
        extract_timings_from_value(&val, &mut timings);
        let raw = val
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut parsed = parse_silent_or_speak_reply(raw);
        parsed.attached_count = attached_count;
        parsed.attached_audio = attached_audio;
        parsed.audio_duration_ms = audio_duration_ms;
        parsed.newest_frame_ms = newest_frame_ms;
        parsed.newest_audio_ms = newest_audio_ms;
        parsed.prompt_cached_tokens = timings.cached_tokens;
        parsed.prompt_ms = timings.prompt_ms;
        parsed.eval_ms = timings.eval_ms;
        append_turn_trace(
            &trace_path,
            json!({
                "tsMs": crate::app_audio::current_unix_ms(),
                "mode": "proactive",
                "frames": attached_count,
                "audioMs": audio_duration_ms,
                "promptTokens": timings.prompt_tokens,
                "cachedTokens": timings.cached_tokens,
                "promptMs": timings.prompt_ms,
                "evalTokens": timings.eval_tokens,
                "evalMs": timings.eval_ms,
                "wallMs": started.elapsed().as_millis() as u64,
                "decision": parsed.action,
                "sceneNote": parsed.scene_note,
                "rawOutput": raw.chars().take(240).collect::<String>(),
                "finalReply": parsed.message.chars().take(180).collect::<String>(),
            }),
        );
        if parsed.action == "speak" {
            brain.store_media(mid_candidate.clone(), frame_entries, audio_b64);
            parsed.media_id = Some(mid_candidate);
        }
        Ok(Some(parsed))
    };

    Abortable::new(work, reg).await.unwrap_or(Ok(None))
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

    #[test]
    fn openjarvis_system_prompt_keeps_frozen_prefix_stable_and_folds_single_system_message() {
        let settings = AppSettings::default();
        let frozen = build_frozen_prefix(&settings);

        let slot = BrainSlot::default();
        let assembled = assemble_folded_messages(
            frozen.clone(),
            Some("## Previous State\n\n- user: earlier"),
            vec![
                BrainInputMessage {
                    role: "system".into(),
                    content: json!("Extra system note"),
                    media_id: None,
                },
                BrainInputMessage {
                    role: "user".into(),
                    content: json!("지금 누가 먼저 공격한 거야?"),
                    media_id: None,
                },
            ],
            &slot,
            true,
        );
        // OpenJarvis BaseAgent._build_messages: strictly ONE leading system message!
        assert_eq!(assembled.iter().filter(|m| m.role == "system").count(), 1);
        assert_eq!(assembled[0].role, "system");
        assert!(assembled[0].content.as_str().unwrap().starts_with(&frozen));
        assert!(assembled[0].content.as_str().unwrap().contains("Extra system note"));
        // Dynamic context lives in the final user turn so system[0] remains KV-cache frozen!
        assert!(!assembled[0].content.as_str().unwrap().contains("## Previous State"));
        let last_user_text = assembled[1].content.as_str().unwrap();
        assert!(last_user_text.contains("## Previous State"));
        assert!(last_user_text.contains("지금 누가 먼저 공격한 거야?"));
    }

    #[test]
    fn airi_chronological_evidence_orders_text_timestamps_images_and_audio() {
        let slot = BrainSlot::default();
        slot.store_media(
            "turn-1".into(),
            vec![
                ("Frame 1/2 (12:00:01, +0.0s)".into(), "data:image/jpeg;base64,AAA".into()),
                ("Frame 2/2 (12:00:03, +2.0s)".into(), "data:image/jpeg;base64,BBB".into()),
            ],
            Some("UklGRg==".into()),
        );
        let assembled = assemble_folded_messages(
            "sys".into(),
            None,
            vec![
                BrainInputMessage {
                    role: "user".into(),
                    content: json!("이 장면 어때?"),
                    media_id: Some("turn-1".into()),
                },
                BrainInputMessage {
                    role: "assistant".into(),
                    content: json!("연출 진짜 힘 줬네."),
                    media_id: None,
                },
            ],
            &slot,
            true,
        );
        let parts = assembled[1].content.as_array().unwrap();
        // Gemma 4 native order: chronological frames -> input_audio WAV -> user text LAST!
        assert_eq!(parts[0]["text"], "Frame 1/2 (12:00:01, +0.0s)");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[2]["text"], "Frame 2/2 (12:00:03, +2.0s)");
        assert_eq!(parts[3]["type"], "image_url");
        assert_eq!(parts[4]["type"], "input_audio");
        assert_eq!(parts[4]["input_audio"]["format"], "wav");
        assert_eq!(parts[5]["type"], "text");
        assert_eq!(parts[5]["text"], "이 장면 어때?");

        // Conditional rehydration = false skips redundant prior media when fresh media is attached
        let skipped = assemble_folded_messages(
            "sys".into(),
            None,
            vec![BrainInputMessage {
                role: "user".into(),
                content: json!("이 장면 어때?"),
                media_id: Some("turn-1".into()),
            }],
            &slot,
            false,
        );
        assert_eq!(skipped[1].content, json!("이 장면 어때?"));
    }

    #[tokio::test]
    async fn priority_hierarchy_preempts_proactive_and_foreground_barge_in() {
        let slot = BrainSlot::default();
        let (_pro_lease, pro_reg) = slot.acquire("pro-1", BrainTask::Proactive).unwrap();
        let (_fg1_lease, fg1_reg) = slot.acquire("chat-1", BrainTask::Foreground).unwrap();
        assert!(Abortable::new(std::future::ready(()), pro_reg).await.is_err());

        let (_fg2_lease, _fg2_reg) = slot.acquire("chat-2", BrainTask::Foreground).unwrap();
        assert!(Abortable::new(std::future::ready(()), fg1_reg).await.is_err());
    }

    #[test]
    fn filters_silent_token_meta_filler_phrases_and_emojis() {
        assert_eq!(parse_silent_or_speak_reply("").action, "stay_silent");
        assert_eq!(parse_silent_or_speak_reply("[SILENT]").action, "stay_silent");
        assert_eq!(
            parse_silent_or_speak_reply("방금 출연자들이 엄청 진지하게 이야기하는 것 같아.").action,
            "stay_silent"
        );
        assert_eq!(
            parse_silent_or_speak_reply("와 저 사람 표정 진짜 심각한데 무슨 일이 벌어지는 건지 모르겠네.").action,
            "stay_silent"
        );
        assert_eq!(
            parse_silent_or_speak_reply("새로운 장면이 나왔네 뭔가 새로운 주제가 시작되는 것 같아.").action,
            "stay_silent"
        );
        let spoken = parse_silent_or_speak_reply("유지로가 먼저 막고 바로 반격했구나! 😅✨");
        assert_eq!(spoken.action, "speak");
        assert_eq!(spoken.message, "유지로가 먼저 막고 바로 반격했구나!");

        // 2-line grounded output (`메모:` -> `말:`)
        let two_line = parse_silent_or_speak_reply(
            "메모: 방송에서 플러컨한테 먹히라고 안내함\n말: 아니 탈출하랬더니 고양이한테 먹히라니 황당하네ㅠㅠㅠ",
        );
        assert_eq!(two_line.action, "speak");
        assert_eq!(
            two_line.scene_note.as_deref(),
            Some("방송에서 플러컨한테 먹히라고 안내함")
        );
        assert_eq!(
            two_line.message,
            "아니 탈출하랬더니 고양이한테 먹히라니 황당하네"
        );

        let silent_two = parse_silent_or_speak_reply(
            "메모: 별다른 새 대사나 사건 없이 정적 화면만 유지됨\n말: [SILENT]",
        );
        assert_eq!(silent_two.action, "stay_silent");
        assert_eq!(silent_two.scene_note, None);
    }

    #[test]
    fn two_line_stream_filter_hides_memo_and_streams_spoken_reply_only() {
        let mut f = TwoLineStreamFilter::new(true);
        let mut visible = String::new();
        for chunk in [
            "메모",
            ": 삼키는 줄 알았더니 품어서 구해준 거였네요\n",
            "말: ",
            "와 진짜 ",
            "구해준 거였구나!",
        ] {
            visible.push_str(&f.push(chunk));
        }
        let (note, final_reply, tail) = f.finish();
        visible.push_str(&tail);
        assert_eq!(
            note.as_deref(),
            Some("삼키는 줄 알았더니 품어서 구해준 거였네요")
        );
        assert_eq!(visible, "와 진짜 구해준 거였구나!");
        assert_eq!(final_reply, "와 진짜 구해준 거였구나!");

        // Plain fallback when model omits `메모:` prefix
        let mut plain = TwoLineStreamFilter::new(true);
        let mut pv = String::new();
        for chunk in ["그냥 ", "반전 ", "대박이네."] {
            pv.push_str(&plain.push(chunk));
        }
        let (pn, pf, pt) = plain.finish();
        pv.push_str(&pt);
        assert_eq!(pn, None);
        assert_eq!(pv, "그냥 반전 대박이네.");
        assert_eq!(pf, "그냥 반전 대박이네.");
    }

    #[test]
    fn decodes_korean_utf8_split_across_sse_chunks() {
        let line = "data: {\"choices\":[{\"delta\":{\"content\":\"안녕\"}}]}\n";
        let bytes = line.as_bytes();
        let mut pending = Vec::new();
        pending.extend_from_slice(&bytes[..bytes.len() - 4]);
        assert!(drain_sse_bytes(&mut pending).is_empty());
        pending.extend_from_slice(&bytes[bytes.len() - 4..]);
        assert_eq!(drain_sse_bytes(&mut pending), vec!["안녕"]);
    }

    #[test]
    fn parses_sse_timings_cache_n_and_structural_vague_fillers() {
        let mut pending = Vec::new();
        let mut timings = TurnTimings::default();
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"반전이네!\"}}]}\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1420,\"completion_tokens\":18,\"prompt_tokens_details\":{\"cached_tokens\":612}},\"timings\":{\"cache_n\":612,\"prompt_n\":808,\"prompt_ms\":412.4,\"predicted_n\":18,\"predicted_ms\":380.2}}\n",
            "data: [DONE]\n"
        );
        pending.extend_from_slice(sse.as_bytes());
        let deltas = drain_sse_bytes_with_timings(&mut pending, &mut timings);
        assert_eq!(deltas, vec!["반전이네!"]);
        assert_eq!(timings.cached_tokens, Some(612));
        assert_eq!(timings.prompt_tokens, Some(1420));
        assert_eq!(timings.prompt_ms, Some(412.4));
        assert_eq!(timings.eval_tokens, Some(18));
        assert_eq!(timings.eval_ms, Some(380.2));

        assert_eq!(
            parse_silent_or_speak_reply("표정이 복잡해 보이네, 뭔가 고민하는 것 같아.").action,
            "stay_silent"
        );
        assert_eq!(
            parse_silent_or_speak_reply("지금 무슨 상황인지 알려줄 수 있어?").action,
            "stay_silent"
        );
        // Foreground chat MUST never leak `[SILENT]` into user Q&A bubble
        assert!(!sanitize_foreground_chat_reply("[SILENT]", false).contains("[SILENT]"));
        assert!(!sanitize_foreground_chat_reply("SILENT", true).contains("SILENT"));
        assert_eq!(sanitize_foreground_chat_reply("바키가 이겼네.", false), "바키가 이겼네.");
    }
}
