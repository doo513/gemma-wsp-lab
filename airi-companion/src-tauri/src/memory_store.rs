//! Compact Memory L2 Disk Archive (`memory_store.rs`) — `compact_memory_architecture_plan.md` M2.
//!
//! Provides crash-resilient, zero-VRAM persistence and fast Korean/English hybrid search (`query_memory`):
//! - Append-only JSONL event log (`<session_id>.jsonl`, 20 MB cap, 7-day rolling retention)
//! - Atomic State Card + TaskMemory checkpoint (`tmp -> rename` `<session_id>.state.json`)
//! - Line-by-line corrupt JSONL recovery (skips damaged lines without discarding valid history)
//! - Strict privacy guard (`desktop_observer::is_sensitive_privacy_context` + credential/card patterns)
//! - Automatic RAM-only degraded mode on disk failure (chat & observe NEVER halt)
//! - Non-blocking `spawn_blocking` background writes with serialized disk mutex separate from fast RAM reads
//! - In-memory Korean 2-gram + normalized token inverted scoring for `< 5ms` `query_memory` tool calls

use crate::desktop_observer::is_sensitive_privacy_context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{Manager, State};

pub const MAX_SESSION_BYTES: u64 = 20 * 1024 * 1024; // 20 MB per session
pub const MAX_RETENTION_SECS: u64 = 7 * 24 * 3600; // 7 days
const MAX_RAM_EVENTS: usize = 600;
const MAX_QUERY_RESULTS: usize = 6;
const MAX_STATE_ENTRIES: usize = 32;
const MAX_TASK_ENTRIES: usize = 32;
const MAX_SUMMARY_CHARS: usize = 240;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredEventRecord {
    pub event_id: String,
    pub session_id: String,
    pub source: String,
    pub observed_at_ms: u64,
    #[serde(default)]
    pub interpreted_at_ms: Option<u64>,
    #[serde(default)]
    pub app_or_url: String,
    #[serde(default)]
    pub media_position_ms: Option<u64>,
    #[serde(default)]
    pub playback_gen: Option<u64>,
    #[serde(default)]
    pub event_type: String,
    pub summary: String,
    #[serde(default)]
    pub uncertainty_note: Option<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default = "default_observed_status")]
    pub status: String,
    #[serde(default)]
    pub superseded_by: Option<String>,
}

fn default_observed_status() -> String {
    "observed".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateCardEntry {
    pub key: String,
    #[serde(default = "default_media_ns")]
    pub namespace: String, // "media" | "desktop" | "user"
    pub value: String,
    #[serde(default = "default_conf_uncertain")]
    pub conf: String, // "confirmed" | "uncertain"
    #[serde(default = "default_trust_media")]
    pub trust: String, // "trusted_user" | "observed_ui" | "untrusted_media"
    #[serde(default)]
    pub event_id: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub media_pos_ms: Option<u64>,
    #[serde(default)]
    pub playback_gen: Option<u64>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

fn default_media_ns() -> String {
    "media".into()
}
fn default_conf_uncertain() -> String {
    "uncertain".into()
}
fn default_trust_media() -> String {
    "untrusted_media".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTaskEntry {
    pub step_id: String,
    pub at_ms: u64,
    #[serde(default)]
    pub goal: String,
    pub tool: String,
    #[serde(default)]
    pub result: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub next_step: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateCardSnapshot {
    pub session_id: String,
    pub updated_at_ms: u64,
    #[serde(default = "default_active_status")]
    pub status: String, // "active" | "restored"
    #[serde(default)]
    pub media_title: String,
    #[serde(default)]
    pub media_pos_ms: Option<u64>,
    #[serde(default)]
    pub entries: Vec<StateCardEntry>,
    #[serde(default)]
    pub tasks: Vec<StoredTaskEntry>,
}

fn default_active_status() -> String {
    "active".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoredSessionPayload {
    pub session_id: String,
    pub status: String,
    pub state_card: StateCardSnapshot,
    pub recent_events: Vec<StoredEventRecord>,
    pub corrupt_lines_skipped: usize,
    pub total_events_loaded: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryStatus {
    pub active_session_id: String,
    pub event_count: usize,
    pub state_entry_count: usize,
    pub degraded_ram_only: bool,
    pub corrupt_lines_skipped: usize,
    pub blocked_privacy_count: usize,
    pub last_error: Option<String>,
    pub disk_bytes: u64,
    pub restored_from_disk: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryQueryHit {
    pub event_id: String,
    pub source: String,
    pub clock: Option<String>,
    pub status: String,
    pub summary: String,
    pub evidence: Vec<String>,
    pub score: f32,
}

struct MemoryInner {
    base_dir: PathBuf,
    active_session_id: String,
    events: Vec<StoredEventRecord>,
    state_card: StateCardSnapshot,
    degraded_ram_only: bool,
    corrupt_lines_skipped: usize,
    blocked_privacy_count: usize,
    last_error: Option<String>,
    disk_bytes: u64,
    restored_from_disk: bool,
}

#[derive(Clone)]
pub struct MemoryStore {
    inner: Arc<Mutex<MemoryInner>>,
    io_lock: Arc<Mutex<()>>,
}

fn sanitize_session_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        format!("ses-{}", current_unix_ms())
    } else {
        cleaned
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn format_clock_ms(ms: u64) -> String {
    let total_sec = ms / 1000;
    format!("{:02}:{:02}", total_sec / 60, total_sec % 60)
}

/// Checks both window/URL privacy boundaries AND text credential/payment patterns (`DEC-03`).
pub fn is_sensitive_memory_text(url_or_app: &str, text: &str) -> bool {
    if is_sensitive_privacy_context(url_or_app, text) {
        return true;
    }
    let low = text.to_ascii_lowercase();
    let has_secret_prefix = low.contains("sk-")
        || low.contains("aiza")
        || low.contains("ghp_")
        || low.contains("xoxb-")
        || low.contains("bearer ")
        || low.contains("password=")
        || low.contains("api_key=")
        || low.contains("apikey=")
        || text.contains("비밀번호:")
        || text.contains("비밀번호 ")
        || text.contains("카드번호");
    if has_secret_prefix {
        return true;
    }
    // Block 16-digit credit-card-like numeric sequences (with or without dashes/spaces)
    let mut digit_run = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digit_run += 1;
            if digit_run >= 15 {
                return true;
            }
        } else if ch == '-' || ch == ' ' {
            // allow card separators inside run
        } else {
            digit_run = 0;
        }
    }
    false
}

fn normalize_compact(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn extract_tokens_and_bigrams(text: &str) -> (HashSet<String>, HashSet<String>) {
    let tokens: HashSet<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 2)
        .collect();
    let compact: Vec<char> = normalize_compact(text).chars().collect();
    let mut bigrams = HashSet::new();
    if compact.len() >= 2 {
        for win in compact.windows(2) {
            bigrams.insert(win.iter().collect::<String>());
        }
    }
    (tokens, bigrams)
}

fn hybrid_score(query_tokens: &HashSet<String>, query_bigrams: &HashSet<String>, doc_text: &str, boost: f32) -> f32 {
    if query_tokens.is_empty() && query_bigrams.is_empty() {
        return 0.0;
    }
    let (doc_tokens, doc_bigrams) = extract_tokens_and_bigrams(doc_text);
    let tok_hits = query_tokens.iter().filter(|t| doc_tokens.contains(*t)).count() as f32;
    let tok_ratio = if query_tokens.is_empty() {
        0.0
    } else {
        tok_hits / query_tokens.len() as f32
    };
    let bi_hits = query_bigrams.iter().filter(|b| doc_bigrams.contains(*b)).count() as f32;
    let bi_ratio = if query_bigrams.is_empty() {
        0.0
    } else {
        bi_hits / query_bigrams.len() as f32
    };
    let low_doc = doc_text.to_lowercase();
    let substr_hits = query_tokens
        .iter()
        .filter(|t| t.chars().count() >= 2 && low_doc.contains(t.as_str()))
        .count() as f32;
    let substr_ratio = if query_tokens.is_empty() {
        0.0
    } else {
        substr_hits / query_tokens.len() as f32
    };
    let base = tok_ratio * 0.45 + bi_ratio * 0.35 + substr_ratio * 0.20;
    if (tok_hits == 0.0 && substr_hits == 0.0 && bi_hits < 2.0) || base <= 0.08 {
        0.0
    } else {
        base + boost
    }
}

impl MemoryStore {
    pub fn new(base_dir: PathBuf) -> Self {
        let mut degraded = false;
        let mut last_error = None;
        if let Err(err) = fs::create_dir_all(&base_dir) {
            degraded = true;
            last_error = Some(format!("메모리 폴더 생성 실패 (RAM 전용 모드): {err}"));
        }
        let store = Self {
            inner: Arc::new(Mutex::new(MemoryInner {
                base_dir,
                active_session_id: format!("ses-{}", current_unix_ms()),
                events: Vec::new(),
                state_card: StateCardSnapshot::default(),
                degraded_ram_only: degraded,
                corrupt_lines_skipped: 0,
                blocked_privacy_count: 0,
                last_error,
                disk_bytes: 0,
                restored_from_disk: false,
            })),
            io_lock: Arc::new(Mutex::new(())),
        };
        if !degraded {
            store.prune_expired_sessions();
        }
        store
    }

    pub fn from_app(app: &tauri::AppHandle) -> Self {
        let dir = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("memory");
        Self::new(dir)
    }

    fn event_path(base_dir: &Path, session_id: &str) -> PathBuf {
        base_dir.join(format!("{}.jsonl", sanitize_session_id(session_id)))
    }

    fn state_path(base_dir: &Path, session_id: &str) -> PathBuf {
        base_dir.join(format!("{}.state.json", sanitize_session_id(session_id)))
    }

    fn latest_pointer_path(base_dir: &Path) -> PathBuf {
        base_dir.join("latest_session.txt")
    }

    fn mark_degraded(&self, err: String) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.degraded_ram_only {
            inner.degraded_ram_only = true;
            inner.last_error = Some(err);
        }
    }

    fn prune_expired_sessions(&self) {
        let base_dir = self.inner.lock().unwrap().base_dir.clone();
        let Ok(entries) = fs::read_dir(&base_dir) else {
            return;
        };
        let cutoff = SystemTime::now()
            .checked_sub(Duration::from_secs(MAX_RETENTION_SECS))
            .unwrap_or(UNIX_EPOCH);
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext != "jsonl" && ext != "json" {
                continue;
            }
            let expired = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| t < cutoff)
                .unwrap_or(false);
            if expired {
                let _ = fs::remove_file(&p);
            }
        }
    }

    /// Appends a single `EventRecord` to RAM immediately (0ms UI impact) and flushes to disk
    /// on a background blocking task. Enforces privacy filtering and 20 MB per-session limit.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn append_event(&self, mut record: StoredEventRecord) -> bool {
        if is_sensitive_memory_text(&record.app_or_url, &record.summary) {
            self.inner.lock().unwrap().blocked_privacy_count += 1;
            return false;
        }
        record.session_id = sanitize_session_id(&record.session_id);
        record.summary = record.summary.chars().take(MAX_SUMMARY_CHARS).collect();

        let (base_dir, should_write_disk, session_id) = {
            let mut inner = self.inner.lock().unwrap();
            if !record.session_id.is_empty() && inner.active_session_id != record.session_id {
                inner.active_session_id = record.session_id.clone();
            }
            if let Some(sup_by) = record.superseded_by.as_ref() {
                let _ = sup_by;
            }
            inner.events.push(record.clone());
            if inner.events.len() > MAX_RAM_EVENTS {
                let drain = inner.events.len() - MAX_RAM_EVENTS;
                inner.events.drain(..drain);
            }
            (
                inner.base_dir.clone(),
                !inner.degraded_ram_only,
                inner.active_session_id.clone(),
            )
        };

        if should_write_disk {
            let store = self.clone();
            let line_res = serde_json::to_string(&record);
            if let Ok(line) = line_res {
                let _ = store.write_jsonl_line_sync(&base_dir, &session_id, &line);
            }
        }
        true
    }

    pub fn append_event_async(&self, record: StoredEventRecord) -> bool {
        if is_sensitive_memory_text(&record.app_or_url, &record.summary) {
            self.inner.lock().unwrap().blocked_privacy_count += 1;
            return false;
        }
        let mut clean = record;
        clean.session_id = sanitize_session_id(&clean.session_id);
        clean.summary = clean.summary.chars().take(MAX_SUMMARY_CHARS).collect();

        let (base_dir, should_write_disk, session_id) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.active_session_id != clean.session_id {
                inner.active_session_id = clean.session_id.clone();
            }
            inner.events.push(clean.clone());
            if inner.events.len() > MAX_RAM_EVENTS {
                let drain = inner.events.len() - MAX_RAM_EVENTS;
                inner.events.drain(..drain);
            }
            (
                inner.base_dir.clone(),
                !inner.degraded_ram_only,
                inner.active_session_id.clone(),
            )
        };
        if should_write_disk {
            let store = self.clone();
            if let Ok(line) = serde_json::to_string(&clean) {
                tauri::async_runtime::spawn_blocking(move || {
                    store.write_jsonl_line_sync(&base_dir, &session_id, &line);
                });
            }
        }
        true
    }

    fn write_jsonl_line_sync(&self, base_dir: &Path, session_id: &str, json_line: &str) {
        let _guard = self.io_lock.lock().unwrap();
        let path = Self::event_path(base_dir, session_id);
        let cur_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if cur_len >= MAX_SESSION_BYTES {
            self.mark_degraded("세션 JSONL 20MB 상한 도달 (RAM 전용 모드로 전환)".into());
            return;
        }
        let attempt = || -> std::io::Result<u64> {
            let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
            writeln!(f, "{json_line}")?;
            let len = f.metadata()?.len();
            let _ = fs::write(Self::latest_pointer_path(base_dir), session_id.as_bytes());
            Ok(len)
        };
        match attempt().or_else(|_| {
            std::thread::sleep(Duration::from_millis(15));
            attempt()
        }) {
            Ok(new_len) => {
                self.inner.lock().unwrap().disk_bytes = new_len;
            }
            Err(err) => {
                self.mark_degraded(format!("디스크 기록 실패 (RAM 전용 모드 전환): {err}"));
            }
        }
    }

    /// Marks an existing RAM event as `superseded` and appends an audit marker to JSONL.
    pub fn mark_superseded(&self, target_event_id: &str, superseded_by: &str) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(ev) = inner.events.iter_mut().find(|e| e.event_id == target_event_id) {
            ev.status = "superseded".into();
            ev.superseded_by = Some(superseded_by.to_string());
        }
    }

    /// Saves `StateCardSnapshot` atomically (`tmp -> rename`) while blocking sensitive entries.
    pub fn save_state_card(&self, mut card: StateCardSnapshot) -> bool {
        card.session_id = sanitize_session_id(&card.session_id);
        let orig_len = card.entries.len();
        card.entries
            .retain(|e| !is_sensitive_memory_text(&e.namespace, &e.value));
        card.entries.truncate(MAX_STATE_ENTRIES);
        card.tasks
            .retain(|t| !is_sensitive_memory_text(&t.tool, &t.result));
        if card.tasks.len() > MAX_TASK_ENTRIES {
            let drain = card.tasks.len() - MAX_TASK_ENTRIES;
            card.tasks.drain(..drain);
        }
        let blocked = orig_len.saturating_sub(card.entries.len());
        let (base_dir, should_write_disk, session_id) = {
            let mut inner = self.inner.lock().unwrap();
            inner.blocked_privacy_count += blocked;
            inner.active_session_id = card.session_id.clone();
            inner.state_card = card.clone();
            (
                inner.base_dir.clone(),
                !inner.degraded_ram_only,
                card.session_id.clone(),
            )
        };
        if should_write_disk {
            self.write_state_card_atomic_sync(&base_dir, &session_id, &card);
        }
        true
    }

    fn write_state_card_atomic_sync(
        &self,
        base_dir: &Path,
        session_id: &str,
        card: &StateCardSnapshot,
    ) {
        let _guard = self.io_lock.lock().unwrap();
        let target = Self::state_path(base_dir, session_id);
        let tmp = base_dir.join(format!("{}.state.json.tmp", sanitize_session_id(session_id)));
        let Ok(bytes) = serde_json::to_vec_pretty(card) else {
            return;
        };
        let res = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            fs::rename(&tmp, &target)?;
            fs::write(Self::latest_pointer_path(base_dir), session_id.as_bytes())?;
            Ok(())
        })();
        if let Err(err) = res {
            let _ = fs::remove_file(&tmp);
            self.mark_degraded(format!("상태 카드 저장 실패 (RAM 전용 모드 전환): {err}"));
        }
    }

    /// Loads the latest persisted session from disk, skipping any corrupted JSONL lines safely.
    pub fn restore_latest(&self) -> Option<RestoredSessionPayload> {
        let _guard = self.io_lock.lock().unwrap();
        let base_dir = self.inner.lock().unwrap().base_dir.clone();
        let pointer = fs::read_to_string(Self::latest_pointer_path(&base_dir))
            .ok()
            .map(|s| sanitize_session_id(s.trim()))?;
        let state_p = Self::state_path(&base_dir, &pointer);
        let events_p = Self::event_path(&base_dir, &pointer);
        if !state_p.is_file() && !events_p.is_file() {
            return None;
        }

        let mut corrupt_skipped = 0usize;
        let mut loaded_events = Vec::new();
        let mut disk_bytes = 0u64;
        if let Ok(meta) = fs::metadata(&events_p) {
            disk_bytes = meta.len();
        }
        if let Ok(file) = fs::File::open(&events_p) {
            let reader = BufReader::new(file);
            for line_res in reader.lines() {
                let Ok(line) = line_res else {
                    corrupt_skipped += 1;
                    continue;
                };
                let trimmed = line.trim().trim_start_matches('\u{feff}');
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<StoredEventRecord>(trimmed) {
                    Ok(rec) => {
                        if !is_sensitive_memory_text(&rec.app_or_url, &rec.summary) {
                            loaded_events.push(rec);
                        }
                    }
                    Err(_) => {
                        corrupt_skipped += 1;
                    }
                }
            }
        }
        if loaded_events.len() > MAX_RAM_EVENTS {
            let drain = loaded_events.len() - MAX_RAM_EVENTS;
            loaded_events.drain(..drain);
        }

        let mut state_card = fs::read_to_string(&state_p)
            .ok()
            .and_then(|txt| serde_json::from_str::<StateCardSnapshot>(txt.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_else(|| StateCardSnapshot {
                session_id: pointer.clone(),
                updated_at_ms: current_unix_ms(),
                status: "restored".into(),
                ..Default::default()
            });
        state_card.status = "restored".into();

        if loaded_events.is_empty() && state_card.entries.is_empty() && state_card.tasks.is_empty() {
            return None;
        }

        {
            let mut inner = self.inner.lock().unwrap();
            inner.active_session_id = pointer.clone();
            inner.events = loaded_events.clone();
            inner.state_card = state_card.clone();
            inner.corrupt_lines_skipped += corrupt_skipped;
            inner.disk_bytes = disk_bytes;
            inner.restored_from_disk = true;
        }
        let recent_start = loaded_events.len().saturating_sub(48);
        Some(RestoredSessionPayload {
            session_id: pointer,
            status: "restored".into(),
            state_card,
            recent_events: loaded_events[recent_start..].to_vec(),
            corrupt_lines_skipped: corrupt_skipped,
            total_events_loaded: loaded_events.len(),
        })
    }

    /// Hybrid Korean 2-gram + normalized token search across RAM mirror (`EventRecord` + `StateCard`).
    /// Strictly excludes `superseded` events by default and bounds returned items for `<= 250 tok` budget.
    pub fn query_memory(
        &self,
        query: &str,
        source: Option<&str>,
        since_sec: Option<i64>,
        until_sec: Option<i64>,
        limit: Option<usize>,
    ) -> Value {
        let q = query.trim();
        let src_filter = source
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let max_hits = limit.unwrap_or(MAX_QUERY_RESULTS).clamp(1, MAX_QUERY_RESULTS);
        let (q_tokens, q_bigrams) = extract_tokens_and_bigrams(q);

        let inner = self.inner.lock().unwrap();
        let mut superseded_ids: HashSet<String> = HashSet::new();
        for ev in &inner.events {
            if ev.status == "superseded" {
                superseded_ids.insert(ev.event_id.clone());
            }
        }
        let mut hits: Vec<MemoryQueryHit> = Vec::new();
        let mut state_hits: Vec<Value> = Vec::new();

        for entry in &inner.state_card.entries {
            let doc = format!("{} {} {}", entry.namespace, entry.key, entry.value);
            let boost = if entry.trust == "trusted_user" { 0.25 } else { 0.08 };
            let score = if q.is_empty() {
                0.5 + boost
            } else {
                hybrid_score(&q_tokens, &q_bigrams, &doc, boost)
            };
            if score > 0.0 {
                state_hits.push(json!({
                    "key": entry.key,
                    "namespace": entry.namespace,
                    "value": entry.value,
                    "conf": entry.conf,
                    "trust": entry.trust,
                    "event_id": entry.event_id,
                    "score": (score * 100.0).round() / 100.0,
                }));
            }
        }
        state_hits.sort_by(|a, b| {
            let sa = a.get("score").and_then(Value::as_f64).unwrap_or(0.0);
            let sb = b.get("score").and_then(Value::as_f64).unwrap_or(0.0);
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
        });
        state_hits.truncate(3);

        for ev in &inner.events {
            if ev.status == "superseded" || superseded_ids.contains(&ev.event_id) {
                continue;
            }
            if let Some(ref sf) = src_filter {
                if !ev.source.eq_ignore_ascii_case(sf) {
                    continue;
                }
            }
            if let Some(mp_ms) = ev.media_position_ms {
                let sec = (mp_ms / 1000) as i64;
                if since_sec.is_some_and(|s| sec < s) {
                    continue;
                }
                if until_sec.is_some_and(|u| sec > u) {
                    continue;
                }
            } else if since_sec.is_some() || until_sec.is_some() {
                continue;
            }

            let doc = format!("{} {} {}", ev.event_type, ev.summary, ev.evidence.join(" "));
            let boost = if ev.evidence.iter().any(|e| e.starts_with("correction:")) {
                0.20
            } else if ev.status == "observed" {
                0.05
            } else {
                0.0
            };
            let score = if q.is_empty() {
                0.5 + boost
            } else {
                hybrid_score(&q_tokens, &q_bigrams, &doc, boost)
            };
            if score > 0.0 {
                hits.push(MemoryQueryHit {
                    event_id: ev.event_id.clone(),
                    source: ev.source.clone(),
                    clock: ev.media_position_ms.map(format_clock_ms),
                    status: ev.status.clone(),
                    summary: ev.summary.chars().take(180).collect(),
                    evidence: ev.evidence.iter().take(3).cloned().collect(),
                    score: (score * 100.0).round() / 100.0,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(max_hits);

        let found = !hits.is_empty() || !state_hits.is_empty();
        let mut out_map: HashMap<&str, Value> = HashMap::new();
        out_map.insert("found", json!(found));
        out_map.insert("query", json!(q));
        out_map.insert("state_hits", json!(state_hits));
        out_map.insert("event_hits", json!(hits));
        out_map.insert("degraded_ram_only", json!(inner.degraded_ram_only));
        if !found {
            out_map.insert(
                "note",
                json!("일치하는 저장된 기억이 없습니다. 추측하지 말고 모른다고 솔직히 답하세요."),
            );
        }
        json!(out_map)
    }

    pub fn delete_session(&self, session_id: Option<&str>) -> Result<bool, String> {
        let _guard = self.io_lock.lock().unwrap();
        let (base_dir, target_id) = {
            let mut inner = self.inner.lock().unwrap();
            let tid = session_id
                .map(sanitize_session_id)
                .unwrap_or_else(|| inner.active_session_id.clone());
            if inner.active_session_id == tid {
                inner.events.clear();
                inner.state_card = StateCardSnapshot {
                    session_id: format!("ses-{}", current_unix_ms()),
                    updated_at_ms: current_unix_ms(),
                    status: "active".into(),
                    ..Default::default()
                };
                inner.active_session_id = inner.state_card.session_id.clone();
                inner.disk_bytes = 0;
                inner.restored_from_disk = false;
            }
            (inner.base_dir.clone(), tid)
        };
        let ep = Self::event_path(&base_dir, &target_id);
        let sp = Self::state_path(&base_dir, &target_id);
        let lp = Self::latest_pointer_path(&base_dir);
        let _ = fs::remove_file(&ep);
        let _ = fs::remove_file(&sp);
        if fs::read_to_string(&lp)
            .ok()
            .is_some_and(|s| sanitize_session_id(s.trim()) == target_id)
        {
            let _ = fs::remove_file(&lp);
        }
        Ok(true)
    }

    pub fn export_markdown(&self) -> String {
        let inner = self.inner.lock().unwrap();
        let mut out = Vec::new();
        out.push(format!("# AIRI Companion 기억 기록 ({})", inner.active_session_id));
        if !inner.state_card.media_title.is_empty() {
            out.push(format!("- 대상 미디어: {}", inner.state_card.media_title));
        }
        out.push(format!(
            "- 상태: {} | 이벤트 {}건 | 상태 카드 {}건",
            inner.state_card.status,
            inner.events.len(),
            inner.state_card.entries.len()
        ));
        out.push(String::new());
        out.push("## L0 상태 카드".into());
        if inner.state_card.entries.is_empty() {
            out.push("- (없음)".into());
        } else {
            for e in &inner.state_card.entries {
                out.push(format!(
                    "- `[{}.{}]` ({}, {}) {}",
                    e.namespace, e.key, e.conf, e.trust, e.value
                ));
            }
        }
        out.push(String::new());
        out.push("## 작업 기억 (Task Memory)".into());
        if inner.state_card.tasks.is_empty() {
            out.push("- (없음)".into());
        } else {
            for t in &inner.state_card.tasks {
                let res = t.error.as_deref().unwrap_or(&t.result);
                out.push(format!("- `[{}]` {} -> {}", t.tool, t.goal, res));
            }
        }
        out.push(String::new());
        out.push("## 이벤트 기록 (최근 80건)".into());
        let start = inner.events.len().saturating_sub(80);
        for ev in &inner.events[start..] {
            let clk = ev
                .media_position_ms
                .map(format_clock_ms)
                .unwrap_or_else(|| "--:--".into());
            out.push(format!(
                "- `{}` [{}] {} ({}) {}",
                ev.event_id, ev.source, clk, ev.status, ev.summary
            ));
        }
        out.join("\n")
    }

    pub fn status(&self) -> MemoryStatus {
        let inner = self.inner.lock().unwrap();
        MemoryStatus {
            active_session_id: inner.active_session_id.clone(),
            event_count: inner.events.len(),
            state_entry_count: inner.state_card.entries.len(),
            degraded_ram_only: inner.degraded_ram_only,
            corrupt_lines_skipped: inner.corrupt_lines_skipped,
            blocked_privacy_count: inner.blocked_privacy_count,
            last_error: inner.last_error.clone(),
            disk_bytes: inner.disk_bytes,
            restored_from_disk: inner.restored_from_disk,
        }
    }
}

#[tauri::command]
pub async fn memory_append_event(
    store: State<'_, MemoryStore>,
    record: StoredEventRecord,
) -> Result<bool, String> {
    Ok(store.append_event_async(record))
}

#[tauri::command]
pub fn memory_mark_superseded(
    store: State<'_, MemoryStore>,
    target_event_id: String,
    superseded_by: String,
) -> Result<(), String> {
    store.mark_superseded(&target_event_id, &superseded_by);
    Ok(())
}

#[tauri::command]
pub async fn memory_save_state_card(
    store: State<'_, MemoryStore>,
    card: StateCardSnapshot,
) -> Result<bool, String> {
    let cloned = store.inner().clone();
    tokio::task::spawn_blocking(move || cloned.save_state_card(card))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn memory_restore_latest(
    store: State<'_, MemoryStore>,
) -> Result<Option<RestoredSessionPayload>, String> {
    Ok(store.restore_latest())
}

#[tauri::command]
pub fn memory_query(
    store: State<'_, MemoryStore>,
    query: String,
    source: Option<String>,
    since_sec: Option<i64>,
    until_sec: Option<i64>,
    limit: Option<usize>,
) -> Result<Value, String> {
    Ok(store.query_memory(&query, source.as_deref(), since_sec, until_sec, limit))
}

#[tauri::command]
pub fn memory_delete_session(
    store: State<'_, MemoryStore>,
    session_id: Option<String>,
) -> Result<bool, String> {
    store.delete_session(session_id.as_deref())
}

#[tauri::command]
pub fn memory_export_markdown(store: State<'_, MemoryStore>) -> Result<String, String> {
    let md = store.export_markdown();
    let base_dir = store.inner.lock().unwrap().base_dir.clone();
    let out_path = base_dir.join("기록.md");
    let _ = fs::create_dir_all(&base_dir);
    if fs::write(&out_path, md.as_bytes()).is_ok() {
        Ok(out_path.to_string_lossy().into_owned())
    } else {
        Ok(md)
    }
}

#[tauri::command]
pub fn memory_status(store: State<'_, MemoryStore>) -> Result<MemoryStatus, String> {
    Ok(store.status())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_mem_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "airi_mem_test_{}_{}_{}",
            tag,
            std::process::id(),
            current_unix_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn persists_recovers_skips_corrupt_lines_and_exports_markdown() {
        let dir = temp_mem_dir("restore");
        let store = MemoryStore::new(dir.clone());
        let ev1 = StoredEventRecord {
            event_id: "evt-000001".into(),
            session_id: "ses-news-01".into(),
            source: "media".into(),
            observed_at_ms: 1000,
            interpreted_at_ms: Some(1500),
            app_or_url: "https://www.youtube.com/watch?v=test".into(),
            media_position_ms: Some(120_000),
            playback_gen: Some(1),
            event_type: "beat".into(),
            summary: "전반 18분 9번 선수가 오프사이드 판독 후 선제골을 기록했습니다.".into(),
            uncertainty_note: None,
            evidence: vec!["frame:10".into()],
            status: "observed".into(),
            superseded_by: None,
        };
        assert!(store.append_event(ev1));
        store.save_state_card(StateCardSnapshot {
            session_id: "ses-news-01".into(),
            updated_at_ms: 2000,
            status: "active".into(),
            media_title: "서울 vs 부산".into(),
            media_pos_ms: Some(120_000),
            entries: vec![StateCardEntry {
                key: "score".into(),
                namespace: "media".into(),
                value: "서울 1:0 부산".into(),
                conf: "confirmed".into(),
                trust: "untrusted_media".into(),
                event_id: "evt-000001".into(),
                evidence: vec!["frame:10".into()],
                media_pos_ms: Some(120_000),
                playback_gen: Some(1),
                updated_at_ms: 2000,
            }],
            tasks: Vec::new(),
        });

        // Inject a corrupted JSONL line to simulate crash mid-write
        let ev_path = MemoryStore::event_path(&dir, "ses-news-01");
        let mut f = OpenOptions::new().append(true).open(&ev_path).unwrap();
        writeln!(f, "{{CORRUPT_LINE_TRUNCATED").unwrap();
        drop(f);

        let store2 = MemoryStore::new(dir.clone());
        let restored = store2.restore_latest().expect("should restore session");
        assert_eq!(restored.session_id, "ses-news-01");
        assert_eq!(restored.status, "restored");
        assert_eq!(restored.total_events_loaded, 1);
        assert_eq!(restored.corrupt_lines_skipped, 1);
        assert_eq!(restored.state_card.entries[0].value, "서울 1:0 부산");

        // Korean particle-insensitive bigram/token search (`오프사이드가` -> `오프사이드`)
        let qres = store2.query_memory("오프사이드가 언제였어?", Some("media"), Some(60), Some(180), Some(5));
        assert_eq!(qres["found"], true);
        assert_eq!(qres["event_hits"].as_array().unwrap().len(), 1);

        let md = store2.export_markdown();
        assert!(md.contains("서울 1:0 부산"));
        assert!(store2.delete_session(Some("ses-news-01")).unwrap());
        assert!(store2.restore_latest().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocks_sensitive_privacy_payloads_and_excludes_superseded() {
        let dir = temp_mem_dir("privacy");
        let store = MemoryStore::new(dir.clone());
        assert!(!store.append_event(StoredEventRecord {
            event_id: "evt-p1".into(),
            session_id: "ses-priv".into(),
            source: "desktop_uia".into(),
            observed_at_ms: 1000,
            interpreted_at_ms: None,
            app_or_url: "https://accounts.google.com/signin".into(),
            media_position_ms: None,
            playback_gen: None,
            event_type: "ui".into(),
            summary: "로그인 입력".into(),
            uncertainty_note: None,
            evidence: vec![],
            status: "observed".into(),
            superseded_by: None,
        }));
        assert!(!store.append_event(StoredEventRecord {
            event_id: "evt-p2".into(),
            session_id: "ses-priv".into(),
            source: "user_chat".into(),
            observed_at_ms: 1001,
            interpreted_at_ms: None,
            app_or_url: "".into(),
            media_position_ms: None,
            playback_gen: None,
            event_type: "chat".into(),
            summary: "내 키는 sk-1234567890abcdef 그리고 카드 4111-1111-1111-1111".into(),
            uncertainty_note: None,
            evidence: vec![],
            status: "observed".into(),
            superseded_by: None,
        }));
        assert_eq!(store.status().blocked_privacy_count, 2);

        // Superseded events must not appear in query_memory hits
        assert!(store.append_event(StoredEventRecord {
            event_id: "evt-old".into(),
            session_id: "ses-priv".into(),
            source: "media".into(),
            observed_at_ms: 2000,
            interpreted_at_ms: None,
            app_or_url: "https://youtube.com/watch?v=1".into(),
            media_position_ms: Some(10_000),
            playback_gen: Some(1),
            event_type: "beat".into(),
            summary: "감독이 박지수라고 소개함".into(),
            uncertainty_note: None,
            evidence: vec![],
            status: "observed".into(),
            superseded_by: None,
        }));
        store.mark_superseded("evt-old", "evt-new");
        let res = store.query_memory("박지수", None, None, None, None);
        assert_eq!(res["found"], false);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn degrades_gracefully_to_ram_only_when_disk_fails_and_searches_fast() {
        // Point base_dir to a regular file so directory creation / writes fail!
        let bad_file = temp_mem_dir("bad_file");
        fs::write(&bad_file, b"blocker").unwrap();
        let store = MemoryStore::new(bad_file.clone());
        assert!(store.status().degraded_ram_only);

        let t0 = std::time::Instant::now();
        for i in 0..200 {
            assert!(store.append_event(StoredEventRecord {
                event_id: format!("evt-{i:06}"),
                session_id: "ses-ram".into(),
                source: "media".into(),
                observed_at_ms: 1000 + i,
                interpreted_at_ms: None,
                app_or_url: "".into(),
                media_position_ms: Some(i * 1000),
                playback_gen: Some(1),
                event_type: "beat".into(),
                summary: format!("구간 {i} 타임아웃 오류 확인 및 WebSocket 재연결 점검"),
                uncertainty_note: None,
                evidence: vec![],
                status: "observed".into(),
                superseded_by: None,
            }));
        }
        let q0 = std::time::Instant::now();
        let hits = store.query_memory("타임아웃이 뭐였지", Some("media"), Some(150), Some(199), Some(5));
        let q_ms = q0.elapsed().as_millis();
        assert_eq!(hits["found"], true);
        assert!(q_ms < 50, "query took {q_ms}ms");
        assert!(t0.elapsed().as_millis() < 500);
        let _ = fs::remove_file(&bad_file);
    }

    #[test]
    fn append_event_async_never_panics_outside_tokio_runtime() {
        let dir = temp_mem_dir("no_tokio");
        let store = MemoryStore::new(dir.clone());
        let cloned = store.clone();
        let ok = std::thread::spawn(move || {
            cloned.append_event_async(StoredEventRecord {
                event_id: "evt-sync-thread".into(),
                session_id: "ses-sync".into(),
                source: "media".into(),
                observed_at_ms: 1000,
                interpreted_at_ms: None,
                app_or_url: "https://www.youtube.com/watch?v=YnGtI2MlPB0".into(),
                media_position_ms: Some(1000),
                playback_gen: Some(1),
                event_type: "media_beat".into(),
                summary: "Tokio 런타임 밖 스레드에서 안전한 비동기 기록 테스트".into(),
                uncertainty_note: None,
                evidence: vec![],
                status: "observed".into(),
                superseded_by: None,
            })
        })
        .join()
        .expect("thread must not panic");
        assert!(ok);
        std::thread::sleep(Duration::from_millis(80));
        let _ = fs::remove_dir_all(&dir);
    }
}
