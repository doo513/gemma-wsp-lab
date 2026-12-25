//! Compact Memory L2 Disk Archive (`memory_store.rs`) — `compact_memory_architecture_plan.md` M2.
//!
//! Provides crash-resilient, zero-VRAM persistence and fast Korean/English hybrid search (`query_memory`):
//! - SQLite event log with read-only import of legacy JSONL (`<session_id>.jsonl`, 20 MB cap, 7-day rolling retention)
//! - Atomic State Card + TaskMemory checkpoint (`tmp -> rename` `<session_id>.state.json`)
//! - Line-by-line corrupt JSONL recovery (skips damaged lines without discarding valid history)
//! - Strict privacy guard (`desktop_observer::is_sensitive_privacy_context` + credential/card patterns)
//! - Automatic RAM-only degraded mode on disk failure (chat & observe NEVER halt)
//! - Non-blocking `spawn_blocking` background writes with serialized disk mutex separate from fast RAM reads
//! - In-memory Korean 2-gram + normalized token inverted scoring for `< 5ms` `query_memory` tool calls

mod archive;
pub(crate) mod moments;
pub(crate) mod records;
#[cfg(test)]
pub(crate) mod record_tests;
use crate::desktop_observer::is_sensitive_privacy_context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::State;
#[cfg(not(feature="runtime-benchmark"))]
use tauri::Manager;

pub const MAX_SESSION_BYTES: u64 = 20 * 1024 * 1024; // 20 MB per session
pub const MAX_RETENTION_SECS: u64 = 7 * 24 * 3600; // 7 days
// Two half-hour videos can generate over 2,400 events at the fastest admissible
// observation cadence. Only small records go here; original images remain bounded separately.
const MAX_RAM_EVENTS: usize = 4096;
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
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<String>,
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
    pub media_key: String,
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
    pub score: f64,
}

// Serialize the two-decimal score as f64. Converting an already rounded f32 into
// a JSON Value expands e.g. 0.89 to a card-like 16 digit fractional part.
fn public_score(value:f32)->f64 {
    (f64::from(value) * 100.0).round() / 100.0
}

#[derive(Clone)]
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

type CachedDb = Mutex<Option<(PathBuf,rusqlite::Connection)>>;
// Re-opened stores in the same process must release the same Windows file handle on deletion.
fn connections(dir:&Path)->Arc<CachedDb>{
    use std::sync::{LazyLock, Weak};
    static POOL:LazyLock<Mutex<HashMap<PathBuf,Weak<CachedDb>>>>=LazyLock::new(Default::default);
    let mut pool=POOL.lock().unwrap();
    pool.retain(|_,v|v.strong_count()!=0);
    if let Some(shared)=pool.get(dir).and_then(Weak::upgrade){return shared}
    let shared=Arc::new(CachedDb::new(None));
    pool.insert(dir.to_owned(),Arc::downgrade(&shared));
    shared
}

#[derive(Clone)]
pub struct MemoryStore {
    inner: Arc<Mutex<MemoryInner>>,
    io_lock: Arc<Mutex<()>>,
    disk: Arc<CachedDb>,
    bound: Option<archive::Bound>,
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

/// Checks whether `text` contains a standalone API key token (avoiding false positives on normal words
/// like `task-123`, `disk-0`, `desk-setup`, `ask-me`, `mask-off`).
fn has_api_key_pattern(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    if [
        "sk-proj-",
        "sk-ant-",
        "sk-live-",
        "sk-test-",
        "aizasy",
        "ghp_",
        "gho_",
        "xoxb-",
        "xoxp-",
        "bearer ",
        "password=",
        "api_key=",
        "apikey=",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        return true;
    }
    // Generic `sk-<alnum>=12+` strictly at a non-alphanumeric left boundary
    let bytes = low.as_bytes();
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 3] == b"sk-" {
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if left_ok {
                let tail_len = bytes[i + 3..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
                    .count();
                if tail_len >= 12 {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Checks both window/URL privacy boundaries AND text credential/payment patterns (`DEC-03`).
pub fn is_sensitive_memory_text(url_or_app: &str, text: &str) -> bool {
    if is_sensitive_privacy_context(url_or_app, text) {
        return true;
    }
    let has_secret_prefix = has_api_key_pattern(text)
        || text.contains("비밀번호:")
        || text.contains("비밀번호 ")
        || text.contains("카드번호");
    if has_secret_prefix {
        return true;
    }
    // Block 16-digit credit-card-like numeric sequences (`4111-1111-1111-1111` or `4111 1111 1111 1111`),
    // avoiding false positives on embedded log IDs/timestamps bounded by letters or underscores.
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let left_ok = i == 0 || (!chars[i - 1].is_ascii_alphanumeric() && chars[i - 1] != '_');
            let mut j = i;
            let mut digits = 0usize;
            let mut seps = 0usize;
            while j < chars.len() {
                let c = chars[j];
                if c.is_ascii_digit() {
                    digits += 1;
                } else if (c == '-' || c == ' ') && digits > 0 {
                    seps += 1;
                } else {
                    break;
                }
                j += 1;
            }
            let right_ok = j >= chars.len() || (!chars[j].is_ascii_alphanumeric() && chars[j] != '_');
            if left_ok && right_ok && (15..=19).contains(&digits) && (seps >= 2 || digits == 16) {
                return true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

// Only validated, host-created identifiers are structural. Never exempt
// arbitrary text (including UUID-looking text in OCR, user notes or captions).
pub(crate) fn host_id(s:&str)->bool {
    ["frame-","obs-","evt-","page-","page-obs-","step-evt-"].iter().any(|prefix|
        s.strip_prefix(prefix).is_some_and(|raw|matches!(raw.len(),32|36)&&uuid::Uuid::parse_str(raw).is_ok()))
}

fn clean_provenance(v:&Value)->Value {
    let mut result=v.clone();
    if let Some(attrs)=result["attributes"].as_array_mut(){
        attrs.retain(|a| ["key","field","entity","value","previous"].iter().all(|k|!is_sensitive_memory_text("",&a[k].to_string())));
    }
    let mut probe=result.clone();
    if let Some(ids)=probe["cueIds"].as_array_mut(){ids.retain(|x|!x.as_str().is_some_and(host_id));}
    if let Some(attrs)=probe["attributes"].as_array_mut(){
        for item in attrs{
            for k in ["previousId","inputId"]{
                if item[k].as_str().is_some_and(host_id){item[k]=Value::Null}
            }
        }
    }
    if is_sensitive_memory_text("",&probe.to_string()){Value::Null}else{result}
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
        let disk=connections(&base_dir);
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
            disk,bound:None,
        };
        if !degraded {
            store.prune_expired_sessions();
        }
        store
    }

    #[cfg(not(feature="runtime-benchmark"))]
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
            if ext != "jsonl" && ext != "json" && ext != "sqlite3" {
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

    fn duplicate(&self, event:&StoredEventRecord)->Option<bool>{
        use rusqlite::OptionalExtension;
        let same=|old:&StoredEventRecord| old.app_or_url==event.app_or_url && old.playback_gen==event.playback_gen
            && old.event_type==event.event_type && old.source==event.source && old.summary==event.summary
            && old.media_position_ms==event.media_position_ms && old.evidence==event.evidence
            && old.observed_at_ms==event.observed_at_ms;
        let path={
            let inner=self.inner.lock().unwrap();
            if let Some(old)=inner.events.iter().rev().find(|e|e.event_id==event.event_id&&e.session_id==event.session_id){
                return Some(same(old))
            }
            Self::database_path(&inner.base_dir,&event.session_id)
        };
        let disk=self.disk.lock().unwrap();
        let (_,db)=disk.as_ref().filter(|(p,_)|*p==path)?;
        let line:String=db.query_row("SELECT e.body FROM timeline t JOIN events e ON t.seq=e.seq WHERE t.id=? LIMIT 1",
              [&event.event_id],|r|r.get(0)).optional().ok()??;
        serde_json::from_str(&line).ok().map(|old|same(&old))
    }

    #[cfg(test)]
    pub fn append_event(&self, record: StoredEventRecord) -> bool {
        self.append_captured(record,Value::Null)
    }

    #[cfg(test)]
    pub(crate) fn replay_captured(&self,record:StoredEventRecord,capture:Value)->bool {
        self.append_captured(record,capture)
    }

    fn append_captured(&self,mut record:StoredEventRecord,capture:Value)->bool {
        if record.event_id.is_empty() || is_sensitive_memory_text(&record.app_or_url,&record.summary)
            || record.evidence.iter().any(|s|!host_id(s)&&is_sensitive_memory_text("",s)) {
            self.inner.lock().unwrap().blocked_privacy_count+=1;
            return false
        }
        record.session_id=sanitize_session_id(&record.session_id);
        record.summary=record.summary.chars().take(MAX_SUMMARY_CHARS).collect();
        let _guard=self.io_lock.lock().unwrap();
        if let Some(same)=self.duplicate(&record){return same}
        let sid=&record.session_id;
        let (base,write,card)={
            let mut inner=self.inner.lock().unwrap();
            if inner.active_session_id!=*sid && inner.active_session_id.starts_with("chat-"){return false}
            if let Some(old)=capture["replaces"].as_str(){
                let Some(orig)=inner.events.iter_mut().find(|e|e.event_id==old && e.session_id==*sid
                    && e.app_or_url==record.app_or_url && e.playback_gen==record.playback_gen
                    && e.event_type==record.event_type && e.status!="superseded") else{return false};
                orig.status="superseded".into();
                orig.superseded_by=Some(record.event_id.clone());
                // RAM-only mode and subsequent checkpoint writes must obey the
                // same correction boundary as the persistent evidence graph.
                let mut invalid=HashSet::from([old.to_owned()]);
                for ev in &mut inner.events{
                    if ev.session_id==*sid && matches!(ev.event_type.as_str(),"observation"|"visual_interpretation")
                        && ev.evidence.iter().any(|id|invalid.contains(id)){
                        invalid.insert(ev.event_id.clone());
                        ev.status="superseded".into();
                        ev.superseded_by=Some(record.event_id.clone());
                    }
                }
                inner.state_card.entries.retain(|x|!invalid.contains(&x.event_id));
            }
            inner.active_session_id=sid.clone();
            inner.events.push(record.clone());
            if inner.events.len()>MAX_RAM_EVENTS{inner.events.remove(0);}
            let card=capture["replaces"].as_str().and_then(|_|serde_json::to_string(&inner.state_card).ok());
            (inner.base_dir.clone(),!inner.degraded_ram_only,card)
        };
        if write{
            let mut v=json!(record);
            if let Some(input)=capture.as_object(){
                let mut meta=json!({"receivedAtMs":current_unix_ms()});
                for k in ["axis","basis","endMs","final","replaces","tool","turnId","taskId","callId","outcome","reason","channel"]{
                    if let Some(x)=input.get(k).filter(|s|s.is_u64() || s.is_boolean() || s.as_str().is_some_and(|z|records::valid(z)&&(host_id(z)||!is_sensitive_memory_text("",z)||matches!(k,"turnId"|"taskId"|"callId") && uuid::Uuid::parse_str(z.split('.').next().unwrap_or("")).is_ok()))) {
                        meta[k]=x.clone()
                    }
                }
                v["capture"]=meta;
            }
            self.persist_locked(&base,sid,Some(&v.to_string()),card.as_deref());
        }
        true
    }

    /// Only metadata for an actual selected image crosses the persistence boundary.
    pub(crate) fn remember_frame(&self,scope:&crate::companion::Scope,frame:&crate::visual_sensing::StoredKeyframe)->Option<String>{
        if !records::valid(&scope.session)||frame.at_ms<scope.started_ms ||
            (scope.generation>0 && frame.playback_gen!=scope.generation) ||
            (scope.media_key.starts_with("video:") && scope.media_key.strip_prefix("video:")!=Some(&frame.episode_id)
                && !(scope.scene_connection==0 && frame.episode_id==scope.episode && scope.episode.starts_with("run-"))) {return None}
        self.remember_input(scope,records::frame_record(scope,frame))
    }

    pub(crate) fn remember_page(&self,scope:&crate::companion::Scope,at:u64,page:&Value)->Option<String>{
        if !records::valid(&scope.session) || !page.is_object() || is_sensitive_memory_text("",&page.to_string()){return None}
        let id=format!("page-{}",uuid::Uuid::new_v4().simple());
        let scoped=records::scope(&scope.session,&scope.storage_key(),Some(scope.generation));
        let mut input=records::build(&id,"input","capture",&scoped,Some(at),json!({"channel":"page","text":page.to_string()}),vec![]);
        records::position(&mut input,if scope.live{"watch"}else{"media"},scope.position_ms,None,"estimated");
        self.remember_input(scope,input)
    }

    fn remember_input(&self,scope:&crate::companion::Scope,input:Value)->Option<String>{
        let id=input["id"].as_str()?.to_owned();
        let _guard=self.io_lock.lock().unwrap();
        let path={
            let inner=self.inner.lock().unwrap();
            if inner.active_session_id!=scope.session||inner.degraded_ram_only{return None}
            Self::database_path(&inner.base_dir,&scope.session)
        };
        let mut disk=self.disk.lock().unwrap();
        if disk.as_ref().is_none_or(|(p,_)|*p!=path) {
            if self.bound.is_some(){return None}
            *disk=Some((path.clone(),archive::open(&path).ok()?))
        }
        let db=&mut disk.as_mut()?.1;
        let tx=db.transaction().ok()?;
        records::put(&tx,None,input).ok()?;
        let size:u64=tx.query_row("SELECT page_count*page_size FROM pragma_page_count(),pragma_page_size()",[],|r|r.get(0)).ok()?;
        if size>MAX_SESSION_BYTES{return None}
        tx.commit().ok()?;
        Some(id)
    }

    pub(crate) fn export_jsonl(&self,sid:&str,section:&str,rows:&[Value])->Result<Value,String>{
        use std::io::Write;
        let root={
            let inner=self.inner.lock().unwrap();
            if sid!=inner.active_session_id{return Err("대화가 변경되었습니다.".into())}
            inner.base_dir.join("exports")
        };
        if rows.is_empty(){return Err("내보낼 수 있는 기록이 없습니다.".into())}
        if !matches!(section,"session"|"messages"|"notes"){return Err("알 수 없는 내보내기 범위입니다.".into())}
        fs::create_dir_all(&root).map_err(|e|e.to_string())?;
        let path=root.join(format!("{section}-{}.jsonl",uuid::Uuid::new_v4().simple()));
        let file=fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e|e.to_string())?;
        let write=||->std::io::Result<()>{
            let mut buffer=std::io::BufWriter::new(file);
            for item in rows {serde_json::to_writer(&mut buffer,item)?;buffer.write_all(b"\n")?;}
            buffer.flush()
        };
        if let Err(e)=write(){let _=fs::remove_file(&path);return Err(e.to_string())}
        Ok(json!({"path":path,"count":rows.len()}))
    }

    pub fn export_records(&self,sid:&str)->Result<Vec<Value>,String>{
        let _guard=self.io_lock.lock().unwrap();
        let path={let i=self.inner.lock().unwrap();
            if sid!=i.active_session_id{return Err("대화가 변경되었습니다.".into())}
            if i.degraded_ram_only{return Err("임시 메모리 상태에서 내보낼 수 없습니다.".into())}
            Self::database_path(&i.base_dir,sid)};
        let disk=self.disk.lock().unwrap();
        if let Some((_,db))=disk.as_ref().filter(|(p,_)|*p==path){
            return records::collection(db,sid).map_err(|e|e.to_string())
        }
        Ok(Vec::new())
    }

    #[cfg(test)]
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
                    store.write_event_line(&base_dir, &session_id, &line);
                });
            }
        }
        true
    }

    fn database_path(base: &Path, session: &str) -> PathBuf {
        base.join(format!("{}.sqlite3",sanitize_session_id(session)))
    }

    /// The observation lane is the only writer of its event and its state changes.
    /// Store both in one transaction; WebView only receives a projection for display.
    #[cfg(test)]
    pub fn record_observation(&self, event:StoredEventRecord, changes:BTreeMap<String,String>, title:String) -> bool {
        self.record_with_evidence(event,changes,title,Value::Null)
    }

    pub fn record_with_evidence(
        &self, event: StoredEventRecord, changes: BTreeMap<String,String>, title: String, mut provenance:Value,
    ) -> bool {
        let sid = sanitize_session_id(&event.session_id);
        if sid!=event.session_id || is_sensitive_memory_text(&event.app_or_url,&event.summary)
            || is_sensitive_memory_text("",&title) {
            self.inner.lock().unwrap().blocked_privacy_count+=1;
            return false;
        }
        let _guard = self.io_lock.lock().unwrap();
        if let Some(same)=self.duplicate(&event){return same}
        if !event.evidence.is_empty(){
            let path={let inner=self.inner.lock().unwrap();Self::database_path(&inner.base_dir,&sid)};
            if let Some((_,db))=self.disk.lock().unwrap().as_ref().filter(|(p,_)|*p==path){
                if event.evidence.iter().any(|id|db.query_row("SELECT EXISTS(SELECT 1 FROM corrections WHERE id=?)",[id],|r|r.get::<_,bool>(0)).unwrap_or(true)){
                    return false
                }
            }
        }
        let (base,card,degraded)={
            let mut inner=self.inner.lock().unwrap();
            if inner.active_session_id!=sid && inner.active_session_id.starts_with("chat-"){return false}
            if inner.active_session_id!=sid{
                inner.active_session_id=sid.clone();
                inner.events.clear();
            }
            let card=&mut inner.state_card;
            if card.session_id!=sid {
                *card=StateCardSnapshot{session_id:sid.clone(),..Default::default()};
            }
            if let Some(attributes)=provenance["attributes"].as_array_mut() {
                for item in attributes.iter_mut() {
                    if let Some(prev)=card.entries.iter().find(|prev|prev.namespace=="media"
                        && card.media_key==event.app_or_url && prev.playback_gen==event.playback_gen
                        && prev.media_pos_ms<=event.media_position_ms && item["key"]==prev.key) {
                        item["previous"]=json!(prev.value);
                        item["previousId"]=json!(prev.event_id);
                        item["changed"]=json!(item["value"]!=prev.value);
                    }
                }
            }
            let same=card.media_key==event.app_or_url;
            let generation=card.entries.iter().filter(|x|x.namespace=="media").filter_map(|x|x.playback_gen).max();
            if same && matches!((generation,event.playback_gen),(Some(a),Some(b)) if b<a){return false}
            let reset=!same || generation.is_some() && generation!=event.playback_gen;
            if reset {card.entries.retain(|e|e.namespace!="media");}
            card.media_key=event.app_or_url.clone();
            card.media_title=title.chars().take(240).collect();
            card.media_pos_ms=if reset{event.media_position_ms}else{card.media_pos_ms.max(event.media_position_ms)};
            card.updated_at_ms=event.interpreted_at_ms.unwrap_or(event.observed_at_ms);
            card.status="active".into();
            for (key,value) in changes {
                if is_sensitive_memory_text(&key,&value) || card.entries.iter().any(|e|e.key==key && e.namespace=="user"){continue}
                if card.entries.iter().any(|x|x.namespace=="media" && x.key==key && x.playback_gen==event.playback_gen && x.media_pos_ms>event.media_position_ms){continue}
                card.entries.retain(|e|e.namespace!="media"||e.key!=key);
                if card.entries.len()>=MAX_STATE_ENTRIES{
                    if let Some(i)=card.entries.iter().position(|e|e.namespace=="media"){card.entries.remove(i);}else{continue}
                }
                card.entries.push(StateCardEntry{key,value,namespace:"media".into(),conf:"uncertain".into(),
                    trust:"untrusted_media".into(),event_id:event.event_id.clone(),evidence:event.evidence.clone(),
                    media_pos_ms:event.media_position_ms,playback_gen:event.playback_gen,updated_at_ms:card.updated_at_ms});
            }
            let checkpoint=serde_json::to_string(card).ok();
            inner.events.push(event.clone());
            if inner.events.len()>MAX_RAM_EVENTS {inner.events.remove(0);}
            (inner.base_dir.clone(),checkpoint,inner.degraded_ram_only)
        };
        if !degraded {
            let mut stored=json!(event);
            stored["capture"]=json!({"axis":provenance["axis"],"page":provenance["page"],
                "channel":match provenance["channel"].as_str(){Some("speech_summary")=>"speech_summary",Some("page")=>"page",_=>"visual"}});
            if provenance["channel"]=="speech_summary" {
                stored["capture"]["extract"]=json!(provenance["extract"]==true);
                if let Some(end)=provenance["cueEndMs"].as_u64().filter(|v|*v<=i64::MAX as u64 && Some(*v)>event.media_position_ms) {
                    stored["capture"]["endMs"]=json!(end);
                }
            }
            // Older observations used comparison frames, whose earlier times
            // do not identify the event. Only a grouped journal has points.
            if provenance["language"]=="en" && provenance["kind"]=="interpretation" {
                if let Some(points)=provenance["frameTimesMs"].as_array().filter(|v|v.len()>1 &&
                    v.len()<=4 && v.len()==event.evidence.len() && v[0].as_u64()==event.media_position_ms &&
                    v.iter().all(|ms|ms.as_u64().is_some_and(|n|n<=i64::MAX as u64))) {
                    stored["capture"]["sampleTimesMs"]=json!(points);
                }
            }
            if !provenance.is_null(){
                let safe=clean_provenance(&provenance);
                if !safe.is_null(){stored["provenance"]=safe;}
            }
            let line=stored.to_string();
            self.persist_locked(&base,&sid,Some(&line),card.as_deref());
        }
        true
    }

    // One ordered writer. Existing JSONL/state files are read in place, never overwritten.
    fn persist(&self, base:&Path, sid:&str, event:Option<&str>, card:Option<&str>) {
        let _guard=self.io_lock.lock().unwrap();
        self.persist_locked(base,sid,event,card);
    }
    fn persist_locked(&self, base:&Path, sid:&str, event:Option<&str>, card:Option<&str>) {
        let path=Self::database_path(base,sid);
        let write=|| -> Result<u64,String> {
            let mut disk=self.disk.lock().unwrap();
            let changed=disk.as_ref().is_none_or(|(p,_)|p!=&path);
            if changed{
                *disk=Some((path.clone(),archive::open(&path).map_err(|e|e.to_string())?))
            }
            let db=&mut disk.as_mut().unwrap().1;
            let tx=db.transaction().map_err(|e|e.to_string())?;
            if let Some(line)=event {
                tx.execute("INSERT INTO events(body) VALUES(?1)",[line]).map_err(|e|e.to_string())?;
                let seq=tx.last_insert_rowid();
                archive::index(&tx,seq,line).map_err(|e|e.to_string())?;
                records::index(&tx,seq,line).map_err(|e|e.to_string())?;
            }
            if let Some(body)=card {
                tx.execute("INSERT OR REPLACE INTO checkpoint(id,body) VALUES(1,?1)",[body]).map_err(|e|e.to_string())?;
            }
            let bytes:u64=tx.query_row("SELECT page_count*page_size FROM pragma_page_count(), pragma_page_size()",[],|row|row.get(0)).map_err(|e|e.to_string())?;
            if bytes>MAX_SESSION_BYTES { return Err("세션 메모리 상한 초과".into()); }
            tx.commit().map_err(|e|e.to_string())?;
            if changed || !Self::latest_pointer_path(base).exists(){
                fs::write(Self::latest_pointer_path(base),sid).map_err(|e|e.to_string())?;
            }
            Ok(bytes)
        };
        match write(){
            Ok(bytes)=>self.inner.lock().unwrap().disk_bytes=bytes,
            Err(e)=>self.mark_degraded(format!("기억 저장 실패 (RAM 전용 모드): {e}")),
        }
    }

    fn write_event_line(&self,base:&Path,sid:&str,line:&str) {
        self.persist(base,sid,Some(line),None);
    }

    /// Marks an existing RAM event as `superseded` AND appends a persistent tombstone marker
    /// to the session JSONL so user corrections survive crash/restart (`BUG-3`).
    pub fn mark_superseded(&self, target_event_id: &str, superseded_by: &str) {
        let (base_dir, should_write_disk, session_id) = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(ev) = inner.events.iter_mut().find(|e| e.event_id == target_event_id) {
                ev.status = "superseded".into();
                ev.superseded_by = Some(superseded_by.to_string());
            }
            (
                inner.base_dir.clone(),
                !inner.degraded_ram_only,
                inner.active_session_id.clone(),
            )
        };
        if should_write_disk && !target_event_id.trim().is_empty() {
            let marker = json!({
                "kind": "supersede",
                "targetEventId": target_event_id,
                "supersededBy": superseded_by,
                "tsMs": current_unix_ms(),
            });
            if let Ok(line) = serde_json::to_string(&marker) {
                self.write_event_line(&base_dir, &session_id, &line);
            }
        }
    }

    /// Transactional SQLite checkpoint after privacy filtering.
    pub fn save_state_card(&self, mut card: StateCardSnapshot) -> bool {
        card.session_id = sanitize_session_id(&card.session_id);
        let orig_len = card.entries.len();
        card.entries
            .retain(|e| !is_sensitive_memory_text(&e.namespace, &e.value));
        card.entries.truncate(MAX_STATE_ENTRIES);
        card.tasks
            .retain(|t| !is_sensitive_memory_text(&t.tool, &format!("{} {} {} {} {} {:?} {:?}", t.goal,t.result,t.args,t.reason,t.next_step,t.error,t.evidence)));
        if card.tasks.len() > MAX_TASK_ENTRIES {
            let drain = card.tasks.len() - MAX_TASK_ENTRIES;
            card.tasks.drain(..drain);
        }
        let blocked = orig_len.saturating_sub(card.entries.len());
        let (base_dir, should_write_disk, session_id) = {
            let mut inner = self.inner.lock().unwrap();
            inner.blocked_privacy_count += blocked;
            if inner.active_session_id.starts_with("chat-") && inner.active_session_id!=card.session_id{return false}
            inner.active_session_id = card.session_id.clone();
            card.entries.retain(|entry|!inner.events.iter().any(|old|old.event_id==entry.event_id && old.status=="superseded"));
            if inner.state_card.media_key==card.media_key && !card.media_key.is_empty(){
                let gen=card.entries.iter().filter(|v|v.namespace=="media").filter_map(|v|v.playback_gen).max();
                let old=inner.state_card.entries.iter().filter(|v|v.namespace=="media").filter_map(|v|v.playback_gen).max();
                if gen.is_none() || gen==old {
                    card.media_pos_ms=card.media_pos_ms.max(inner.state_card.media_pos_ms);
                    for e in &mut card.entries {
                        if let Some(prev)=inner.state_card.entries.iter().find(|p|p.namespace=="media"&&e.namespace==p.namespace
                            &&p.key==e.key && p.playback_gen==e.playback_gen && p.media_pos_ms>e.media_pos_ms){
                            *e=prev.clone()
                        }
                    }
                }
            }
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

    fn write_state_card_atomic_sync(&self,base:&Path,sid:&str,card:&StateCardSnapshot) {
        if let Ok(body)=serde_json::to_string(card) { self.persist(base,sid,None,Some(&body)); }
    }

    fn load_sqlite(&self,path:&Path)->rusqlite::Result<(Vec<String>,Option<String>)> {
        use rusqlite::OptionalExtension;
        let mut disk=self.disk.lock().unwrap();
        if disk.as_ref().is_none_or(|(p,_)|p!=path){*disk=Some((path.to_path_buf(),archive::open(path)?))}
        let db=&disk.as_ref().unwrap().1;
        let mut stmt=db.prepare("SELECT body FROM (SELECT seq,body FROM events ORDER BY seq DESC LIMIT ?1) ORDER BY seq")?;
        let keep=if path.file_stem().and_then(|v|v.to_str()).is_some_and(|s|s.starts_with("chat-")){256}else{MAX_RAM_EVENTS};
        let lines=stmt.query_map([keep],|row|row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let card=db.query_row("SELECT body FROM checkpoint WHERE id=1",[],|row|row.get(0)).optional()?;
        Ok((lines,card))
    }

    /// Loads the latest persisted session from disk, skipping any corrupted JSONL lines safely.
    pub fn visible_log(&self)->Vec<StoredEventRecord>{
        let inner=self.inner.lock().unwrap();
        inner.events.iter().rev().take(MAX_RAM_EVENTS).cloned().collect()
    }

    pub fn log_page(&self,before:i64,run:&str)->Result<Value,String>{
        let _guard=self.io_lock.lock().unwrap();
        let leaf={let inner=self.inner.lock().unwrap();Self::database_path(&inner.base_dir,&inner.active_session_id)};
        if let Some((_,db))=self.disk.lock().unwrap().as_ref().filter(|(p,_)|p==&leaf){
            return archive::page(db,before,run).map_err(|e|e.to_string())
        }
        Ok(json!({"events":self.visible_log().into_iter().filter(|e|run.is_empty()||e.app_or_url==run).take(80).collect::<Vec<_>>(),"runs":[],"next":null}))
    }

    pub fn activate(&self,sid:&str)->Result<Option<RestoredSessionPayload>,String>{
        if sanitize_session_id(sid)!=sid{return Err("잘못된 대화 ID".into())}
        let _guard=self.io_lock.lock().unwrap();
        let base={
            let mut inner=self.inner.lock().unwrap();
            inner.events.clear();
            inner.active_session_id=sid.to_string();
            inner.state_card=StateCardSnapshot{session_id:sid.to_owned(),..Default::default()};
            inner.disk_bytes=0;
            inner.restored_from_disk=false;
            inner.base_dir.clone()
        };
        Ok(self.restore_from(base,sid.to_string()))
    }

    pub fn restore_latest(&self) -> Option<RestoredSessionPayload> {
        let _guard = self.io_lock.lock().unwrap();
        let base_dir = self.inner.lock().unwrap().base_dir.clone();
        let pointer = fs::read_to_string(Self::latest_pointer_path(&base_dir))
            .ok()
            .map(|s| sanitize_session_id(s.trim()))?;
        self.restore_from(base_dir,pointer)
    }

    fn restore_from(&self,base_dir:PathBuf,pointer:String)->Option<RestoredSessionPayload>{
        let state_p = Self::state_path(&base_dir, &pointer);
        let events_p = Self::event_path(&base_dir, &pointer);
        let db_path=Self::database_path(&base_dir,&pointer);
        let (lines,checkpoint)=if db_path.is_file(){
            self.load_sqlite(&db_path).unwrap_or_else(|e| {
                self.mark_degraded(format!("기억 읽기 실패: {e}"));
                (Vec::new(),None)
            })
        }else{(Vec::new(),None)};
        if !db_path.is_file() && !state_p.is_file() && !events_p.is_file() {
            return None;
        }

        let mut corrupt_skipped = 0usize;
        let mut loaded_events = Vec::new();
        let mut tombstones: HashMap<String, String> = HashMap::new();
        let mut disk_bytes = 0u64;
        if let Ok(meta) = fs::metadata(&events_p) {
            disk_bytes = meta.len();
        }
        disk_bytes+=fs::metadata(&db_path).map(|m|m.len()).unwrap_or(0);
        {
            let legacy=fs::File::open(&events_p).ok().into_iter().flat_map(|f| BufReader::new(f).lines());
            for line_res in legacy.chain(lines.into_iter().map(Ok)) {
                let Ok(line) = line_res else {
                    corrupt_skipped += 1;
                    continue;
                };
                let trimmed = line.trim().trim_start_matches('\u{feff}');
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(raw_val) = serde_json::from_str::<Value>(trimmed) {
                    if raw_val.get("kind").and_then(Value::as_str) == Some("supersede") {
                        if let (Some(tid), Some(by)) = (
                            raw_val.get("targetEventId").and_then(Value::as_str),
                            raw_val.get("supersededBy").and_then(Value::as_str),
                        ) {
                            tombstones.insert(tid.to_string(), by.to_string());
                        }
                        continue;
                    }
                    if let (Some(old),Some(new))=(raw_val["capture"]["replaces"].as_str(),raw_val["eventId"].as_str()){
                        tombstones.insert(old.to_owned(),new.to_owned());
                    }
                    if let Ok(rec) = serde_json::from_value::<StoredEventRecord>(raw_val) {
                        if !is_sensitive_memory_text(&rec.app_or_url, &rec.summary) {
                            loaded_events.push(rec);
                        }
                        continue;
                    }
                }
                corrupt_skipped += 1;
            }
        }
        if let Some((_,db))=self.disk.lock().unwrap().as_ref().filter(|(p,_)|*p==db_path){
            if let Ok(mut q)=db.prepare("SELECT id,by_id FROM corrections"){
                if let Ok(rows)=q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))){
                    tombstones.extend(rows.flatten())
                }
            }
        }
        if !tombstones.is_empty() {
            for ev in &mut loaded_events {
                if let Some(by) = tombstones.get(&ev.event_id) {
                    ev.status = "superseded".into();
                    ev.superseded_by = Some(by.clone());
                }
            }
        }
        if loaded_events.len() > MAX_RAM_EVENTS {
            let drain = loaded_events.len() - MAX_RAM_EVENTS;
            loaded_events.drain(..drain);
        }

        let mut state_card = checkpoint.or_else(||fs::read_to_string(&state_p).ok())
            .and_then(|txt| serde_json::from_str::<StateCardSnapshot>(txt.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_else(|| StateCardSnapshot {
                session_id: pointer.clone(),
                updated_at_ms: current_unix_ms(),
                status: "restored".into(),
                ..Default::default()
            });
        state_card.entries.retain(|entry|!tombstones.contains_key(&entry.event_id));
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

    // Render bounded, scoped facts. Never turn a prior tool receipt into an instruction.
    pub fn context_for_turn(&self,include_recent:bool)->String {
        let inner=self.inner.lock().unwrap();
        let facts:Vec<_>=inner.state_card.entries.iter().rev().take(8)
            .map(|e|json!({"key":e.key,"value":e.value,"confidence":e.conf,"at":e.media_pos_ms.map(format_clock_ms)})).collect();
        let recent:Vec<_>=inner.events.iter().rev().filter(|e|include_recent && e.status!="superseded"
            && matches!(e.source.as_str(),"media"|"browser_dom"|"desktop_uia"))
            .take(4).map(|e|json!({"at":e.media_position_ms.map(format_clock_ms),"summary":e.summary})).collect();

        let observed:Vec<_>=inner.events.iter().filter(|e|e.event_type=="observation" &&
            e.status=="observed" && matches!(e.source.as_str(),"media"|"browser_dom")).collect();
        let anchors:Vec<_>=if self.bound.is_some(){
            self.retrieve("observation","",None,5)["evidence"].as_array().into_iter().flatten().skip(1).take(3)
              .map(|r|json!({"at":r["at"],"summary":r["text"].as_str().unwrap_or("").chars().take(100).collect::<String>()})).collect()
        }else if observed.len()>=12{
            let end=observed.last().and_then(|e|e.media_position_ms).unwrap_or(0);
            [1,2,3].into_iter().filter_map(|part|observed.iter()
                .min_by_key(|e|e.media_position_ms.unwrap_or(0).abs_diff(end*part/4)))
                .map(|e|json!({"at":e.media_position_ms.map(format_clock_ms),"summary":e.summary.chars().take(100).collect::<String>()})).collect()
        }else{Vec::new()};
        if facts.is_empty() && recent.is_empty() && anchors.is_empty(){return String::new()}
        json!({"state":facts,"prior_records":recent,"timeline_anchors":anchors}).to_string()
    }

    /// Immutable search view captured at question admission. No future events or other episodes.
    pub fn read_view(&self, scope:&crate::companion::Scope) -> Self {
        let _guard=self.io_lock.lock().unwrap();
        let bound=if scope.episode.starts_with("run-") && !scope.media_key.is_empty() && scope.generation>0 {
            let disk=self.disk.lock().unwrap();
            disk.as_ref().and_then(|(path,db)|{
                let inner=self.inner.lock().unwrap();
                if inner.active_session_id!=scope.session || inner.degraded_ram_only ||
                   path!=&Self::database_path(&inner.base_dir,&scope.session){return None}
                let seq=db.query_row("SELECT coalesce(max(seq),0) FROM events",[],|r|r.get(0)).ok()?;
                Some(archive::Bound{key:scope.storage_key(),session:scope.session.clone(),generation:scope.generation,
                    position:scope.position_ms.unwrap_or(i64::MAX as u64),seq})
            })
        }else{None};
        let mut copy = {
            let inner=self.inner.lock().unwrap();
            if bound.is_some(){
                MemoryInner{events:inner.events.iter().rev().filter(|e|e.event_type=="observation").take(12).cloned().collect::<Vec<_>>().into_iter().rev().collect(),
                    base_dir:inner.base_dir.clone(),active_session_id:inner.active_session_id.clone(),
                    state_card:inner.state_card.clone(),degraded_ram_only:false,corrupt_lines_skipped:0,
                    blocked_privacy_count:0,last_error:None,disk_bytes:inner.disk_bytes,restored_from_disk:inner.restored_from_disk}
            }else{inner.clone()}
        };
        let visible=|pos:Option<u64>| !matches!((scope.position_ms,pos),(Some(now),Some(at)) if at>now);
        let key=scope.storage_key();
        let generation=|g:Option<u64>|scope.generation==0 || g==Some(scope.generation);
        copy.events.retain(|e|{
            if !scope.session.is_empty() && e.session_id!=scope.session {return false}
            if !matches!(e.source.as_str(),"media"|"browser_dom") {return scope.media_key.is_empty()&&e.source=="desktop_uia"}
            !key.is_empty() && e.app_or_url==key && generation(e.playback_gen) && visible(e.media_position_ms)
        });
        if !scope.session.is_empty() && copy.state_card.session_id != scope.session {
            copy.state_card=StateCardSnapshot::default();
        }
        let same= !key.is_empty() && copy.state_card.media_key==key;
        copy.state_card.tasks.clear();
        copy.state_card.entries.retain(|e|if e.namespace=="media" {same && generation(e.playback_gen) && visible(e.media_pos_ms)} else {e.namespace=="user"});
        Self {inner:Arc::new(Mutex::new(copy)),io_lock:self.io_lock.clone(),disk:self.disk.clone(),bound}
    }

    pub fn explore(&self, q:&str, range:Option<(u64,u64)>, before:Option<u64>, entities:bool)->Value {
        if let Some(b)=&self.bound {
            let disk=self.disk.lock().unwrap();
            if let Some((_,db))=disk.as_ref().filter(|(p,_)|p.file_stem().and_then(|s|s.to_str())==Some(b.session.as_str())) {
                return archive::explore(db,b,q,range,before,entities)
                    .unwrap_or_else(|_|json!({"found":false,"error":"기록 탐색 실패"}))
            }
            return json!({"found":false,"status":"session_changed"})
        }
        self.retrieve("observation",q,range,8)
    }

    pub fn window_evidence(&self,range:(u64,u64))->Value{
        json!({"requestedRangeMs":range,"speech":self.retrieve("speech","",Some(range),8),
            "screenSummaries":self.retrieve("observation","",Some(range),4)})
    }

    // Both interval and term constrain hits. Empty terms request time samples.
    pub fn retrieve(&self,kind:&str,q:&str,range:Option<(u64,u64)>,limit:usize)->Value{
        if let Some(b)=&self.bound{
            let disk=self.disk.lock().unwrap();
            if let Some((path,db))=disk.as_ref().filter(|(p,_)|p.file_stem().and_then(|p|p.to_str())==Some(b.session.as_str())){
                let _=path;
                return archive::read(db,b,kind,q,range,limit).unwrap_or_else(|_|json!({"found":false,"error":"기억 인덱스 조회 실패"}))
            }
            return json!({"found":false,"status":"session_changed"})
        }
        let inner=self.inner.lock().unwrap();
        let (tokens,bigrams)=extract_tokens_and_bigrams(q);
        let eligible=|e:&&StoredEventRecord|{
            let speech=matches!(e.event_type.as_str(),"asr"|"caption");
            let ok=match kind {"speech"=>speech,"observation"=>e.event_type=="observation",_=>speech||matches!(e.event_type.as_str(),"observation"|"visual_interpretation")};
            ok&&e.status!="superseded"&&e.media_position_ms.is_some()
        };
        let records:Vec<_>=inner.events.iter().filter(eligible).collect();
        let mut candidates:Vec<_>=records.iter().copied().filter(|e|range.is_none_or(|(a,b)|e.media_position_ms.is_some_and(|t|t>=a&&t<=b))).collect();
        // Rolling captions repeat increasingly complete versions of one line.
        // Preserve originals in the log but avoid crowding a time window with prefixes.
        if kind=="speech" && range.is_some() {
            let mut lines:Vec<&StoredEventRecord>=Vec::new();
            for e in candidates {
                if lines.last().is_some_and(|p|p.event_type=="caption" && e.event_type=="caption" &&
                    p.media_position_ms.unwrap().abs_diff(e.media_position_ms.unwrap())<=3500 &&
                    e.summary.len()>p.summary.len() && e.summary.starts_with(&p.summary)){
                    lines.pop();
                }
                lines.push(e)
            }
            candidates=lines;
        }
        let available=candidates.len();
        if !q.trim().is_empty(){
            let mut scored:Vec<_>=candidates.iter().enumerate().map(|(i,e)|(i,hybrid_score(&tokens,&bigrams,&e.summary,0.0))).filter(|v|v.1>0.).collect();
            scored.sort_by(|a,b|b.1.total_cmp(&a.1));
            let mut idx:Vec<_>=scored.iter().take(limit).map(|v|v.0).collect();
            // Neighbours belong to a separate timeline lookup.
            idx.truncate(limit);idx.sort_unstable();idx.dedup();
            candidates=idx.into_iter().filter_map(|i|candidates.get(i).copied()).collect();
        }else if candidates.len()>limit{
            let last=candidates.len()-1;
            candidates=(0..limit).map(|n|candidates[n*last/(limit-1).max(1)]).collect()
        }
        candidates.sort_by_key(|e|e.media_position_ms);
        let rows:Vec<_>=candidates.into_iter().map(|e|json!({"id":e.event_id,"at":format_clock_ms(e.media_position_ms.unwrap()),"kind":e.event_type,"text":e.summary})).collect();
        json!({"found":!rows.is_empty(),"status":if !rows.is_empty(){"ok"}else if records.is_empty(){"not_captured"}else if available==0{"empty_range"}else{"no_match"},"rangeMs":range,"evidence":rows})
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
        let mut nearby = Vec::new();

        for entry in &inner.state_card.entries {
            if superseded_ids.contains(&entry.event_id) {continue}
            if src_filter.as_ref().is_some_and(|s| s!=&entry.namespace) {continue}
            if let Some(ms)=entry.media_pos_ms {
                let sec=(ms/1000) as i64;
                if since_sec.is_some_and(|n|sec<n) || until_sec.is_some_and(|n|sec>n){continue}
            } else if since_sec.is_some() || until_sec.is_some() {continue}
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
                    "score": public_score(score),
                }));
            }
        }
        state_hits.sort_by(|a, b| {
            let sa = a.get("score").and_then(Value::as_f64).unwrap_or(0.0);
            let sb = b.get("score").and_then(Value::as_f64).unwrap_or(0.0);
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
        });
        state_hits.truncate(3);

        // Newest first also provides deterministic recency for a keyword-free call.
        for ev in inner.events.iter().rev() {
            if ev.status == "superseded" || superseded_ids.contains(&ev.event_id) {
                continue;
            }
            if let Some(ref sf) = src_filter {
                if !ev.source.eq_ignore_ascii_case(sf) && !(sf=="media" && ev.source=="browser_dom") {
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

            // Time-scoped fallback for different languages and spellings, not a keyword hit.
            if matches!(ev.source.as_str(), "media"|"browser_dom") && ev.status != "gap" && nearby.len()<3 {
                nearby.push(json!({"id":ev.event_id, "clock":ev.media_position_ms.map(format_clock_ms),
                    "summary":ev.summary,"evidence":ev.evidence}));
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
                    score: public_score(score),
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
        if !found && !nearby.is_empty() {
            out_map.insert("recent_in_scope", json!(nearby));
            out_map.insert("match_type",json!("recent_in_scope"));
            out_map.insert("note",json!("같은 영상의 최신 기록을 시간순으로 불러왔습니다. 키워드가 정확히 일치하지 않으므로 질문에 관련된 원문만 근거로 쓰세요."));
        } else if !found {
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
        {
            let mut disk=self.disk.lock().unwrap();
            if disk.as_ref().is_some_and(|(p,_)|p==&Self::database_path(&base_dir,&target_id)){*disk=None;}
        }
        let ep = Self::event_path(&base_dir, &target_id);
        let sp = Self::state_path(&base_dir, &target_id);
        let lp = Self::latest_pointer_path(&base_dir);
        for path in [ep,sp,Self::database_path(&base_dir,&target_id)] {
            if let Err(e)=fs::remove_file(&path) {
                if e.kind()!=std::io::ErrorKind::NotFound {return Err(e.to_string())}
            }
        }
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
    capture: Option<Value>,
) -> Result<bool, String> {
    let db = store.inner().clone();
    tokio::task::spawn_blocking(move || db.append_captured(record,capture.unwrap_or(Value::Null))).await.map_err(|e|e.to_string())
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
    fn generated_ids_are_not_private_text() {
        let cue = "evt-2fa41e27-ee46-4f57-be95-678890d9bf46";
        assert!(is_sensitive_memory_text("",cue));
        let v=json!({"cueIds":[cue],"ocr":"xyz","attributes":[{"key":"clock","previousId":cue}]});
        assert_eq!(clean_provenance(&v),v);
        for txt in [cue,"2FA","4111 1111 1111 1111","비밀번호 입력"]{
            assert!(clean_provenance(&json!({"cueIds":[cue],"ocr":txt})).is_null());
        }
    }

    #[test]
    fn generated_score_stays_short_without_weakening_payment_protection() {
        let original = json!({"score":0.89_f32}).to_string();
        assert!(original.contains("0.8899999856948853"));
        assert!(is_sensitive_memory_text("query_memory",&original));
        let fixed = json!({"score":public_score(0.89_f32)}).to_string();
        assert_eq!(fixed,r#"{"score":0.89}"#);
        assert!(!is_sensitive_memory_text("query_memory",&fixed));
        for card in ["4111111111111111","4111 1111 1111 1111","4111-1111-1111-1111"] {
            assert!(is_sensitive_memory_text("query_memory",&format!("{fixed} {card}")));
        }
    }

    #[test]
    fn native_observation_persists_once_together_with_state_and_restores() {
        let dir=temp_mem_dir("native-obs");
        let store=MemoryStore::new(dir.clone());
        let event:StoredEventRecord=serde_json::from_value(json!({
            "eventId":"obs-id","sessionId":"ses-test","source":"media","observedAtMs":10,
            "eventType":"observation","appOrUrl":"video:a","mediaPositionMs":1200,
            "summary":"서울 대 부산 경기 점수는 2-0이다.","evidence":["frame-4"]
        })).unwrap();
        for _ in 0..2 {
            assert!(store.record_observation(event.clone(),
                BTreeMap::from([("score".into(),"2-0".into())]),"경기".into()));
        }
        let restored=MemoryStore::new(dir.clone());
        let result=restored.restore_latest().unwrap();
        assert_eq!(result.total_events_loaded,1);
        assert_eq!(result.state_card.entries[0].event_id,"obs-id");
        let json=restored.query_memory("서울 대 부산 경기 점수",None,None,None,None);
        assert_eq!(json["found"],true);
        assert!(!is_sensitive_memory_text("query_memory",&json.to_string()));
        assert_eq!(restored.status().blocked_privacy_count,0);
        let _=fs::remove_dir_all(dir);
    }

    #[test]
    fn scoped_sqlite_restore_separates_time_source_and_superseded_events() {
        let dir = temp_mem_dir("scope");
        let store = MemoryStore::new(dir.clone());
        for (id, key, position) in [("1","video:a",1000),("2","video:a",2000),("3","video:b",1000)] {
            let ev:StoredEventRecord=serde_json::from_value(json!({
                "eventId":id,"sessionId":"test-scope","source":"media","observedAtMs":position,
                "appOrUrl":key,"mediaPositionMs":position,"eventType":"beat","summary":"ALPHA OMEGA"
            })).unwrap();
            assert!(store.append_event(ev));
        }
        let db=MemoryStore::new(dir.clone());
        assert_eq!(db.restore_latest().unwrap().total_events_loaded,3);
        let scope=crate::companion::Scope{session:"test-scope".into(),media_key:"video:a".into(),
            position_ms:Some(1500),..Default::default()};
        let previous=db.read_view(&scope);
        db.mark_superseded("1","2");
        let exact=previous.query_memory("ALPHA",None,None,None,None);
        assert_eq!(exact["event_hits"].as_array().unwrap().len(),1);
        let fallback=previous.query_memory("알파",None,None,None,None);
        assert_eq!(fallback["found"],false);
        assert_eq!(fallback["recent_in_scope"][0]["id"],"1");
        let current=db.read_view(&scope).query_memory("ALPHA",None,None,None,None);
        assert_eq!(current["found"],false);
        assert!(current.get("recent_in_scope").is_none());
        db.delete_session(None).unwrap();
        assert!(!MemoryStore::database_path(&dir,"test-scope").exists());
        let _=fs::remove_dir_all(dir);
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
            media_key: "test".into(),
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
        assert!(MemoryStore::database_path(&dir,"ses-news-01").is_file());
        fs::write(&ev_path, "{CORRUPT_LINE_TRUNCATED\n").unwrap();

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

        // BUG-3 regression: superseded tombstone MUST survive disk restart (`restore_latest`)!
        let store_restarted = MemoryStore::new(dir.clone());
        let restored = store_restarted.restore_latest().expect("should restore session");
        assert_eq!(restored.corrupt_lines_skipped, 0);
        let res_after_restart = store_restarted.query_memory("박지수", None, None, None, None);
        assert_eq!(res_after_restart["found"], false);

        // BUG-4 regression: normal words containing `sk-` (`task-123`, `disk-0`, `desk-setup`, `ask-me`) MUST NOT be blocked!
        assert!(!is_sensitive_memory_text("", "task-123 및 disk-0 상태 점검, desk-setup 확인"));
        assert!(!is_sensitive_memory_text("", "ask-me 테스트 및 mask-off 방송"));
        assert!(is_sensitive_memory_text("", "키 sk-proj-abc1234567890xyz 노출"));
        assert!(is_sensitive_memory_text("", "sk-1234567890abcdef"));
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
