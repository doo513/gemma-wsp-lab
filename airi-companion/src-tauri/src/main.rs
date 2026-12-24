#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! AIRI Companion. Two role-specific jobs share one device and a versioned local session.

mod action_controller;
mod companion;
mod agent;
#[cfg(feature = "runtime-benchmark")]
mod runtime_benchmark;
mod app_audio;
mod asr_router;
mod desktop_observer;
mod desktop_shell;
mod memory_store;
mod journal;
mod model_adapter;
mod os_sensing;
mod persona;
mod transcription;
mod turn_audit;
// Legacy diagnostic and approval adapters. The old inference commands are not exported.
#[allow(dead_code)]
mod v2_brain;
#[allow(dead_code)]
mod visual_sensing;
mod web_search;
mod ws_ingest;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, RwLock},
};
use tauri::{Manager, State};

pub(crate) const DEFAULT_BASE_URL: &str = "http://127.0.0.1:9931/v1";
pub(crate) const DEFAULT_MODEL: &str = "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M";

#[cfg(windows)]
struct ChildProcessJob(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for ChildProcessJob {}
#[cfg(windows)]
unsafe impl Sync for ChildProcessJob {}

#[cfg(windows)]
impl ChildProcessJob {
    fn new() -> Result<Self, String> {
        use std::{mem::size_of, ptr::null};
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::JobObjects::{
                CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
        };
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const std::ffi::c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error().to_string();
            unsafe { CloseHandle(handle) };
            return Err(err);
        }
        Ok(Self(handle))
    }

    fn assign(&self, child: &Child) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for ChildProcessJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub mmproj_path: String,
    #[serde(default = "default_server_executable")]
    pub server_executable: String,
    #[serde(default)]
    pub lora_path: String,
    #[serde(default)]
    pub user_profile: Vec<String>,
    #[serde(default)]
    pub voice_enabled: bool,
    #[serde(default = "default_persona_id")]
    pub persona_id: String,
    #[serde(default = "default_companion_tone")]
    pub companion_tone: String,
    #[serde(default = "default_true")]
    pub proactive_enabled: bool,
    /// Continuous Append-Only BeatLog observer (captures 1-line factual visual+speech beats every ~10s).
    #[serde(default = "default_true")]
    pub beat_observer_enabled: bool,
    /// Opt-in video co-watching chatter (OFF by default per silence-by-default agent spec).
    #[serde(default)]
    pub video_chatter_enabled: bool,
    /// P0 observability: writes replayable per-turn media+request bundles under `logs/replay/`.
    #[serde(default = "default_true")]
    pub audit_replay_enabled: bool,
    /// Lazy ASR fallback mode for captionless live streams via browser extension: "cloud" | "local_lazy" | "off".
    #[serde(default = "default_asr_fallback_mode")]
    pub asr_fallback_mode: String,
    #[serde(default)]
    pub always_on_top: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModelPreset {
    pub id: String,
    pub label: String,
    pub base_url: String,
    pub is_remote: bool,
    pub model_path: String,
    pub mmproj_path: String,
    pub lora_path: String,
    pub supports_vision: bool,
    pub supports_audio: bool,
    pub kv_cache_verified: bool,
    pub vram_mib: u32,
    pub recommended: bool,
    pub note: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemDiagnostics {
    pub server_running: bool,
    pub active_model: String,
    pub mmproj_resolved: String,
    pub gpu_name: String,
    pub vram_used_mib: Option<u32>,
    pub vram_total_mib: Option<u32>,
    pub whisper_ready: bool,
}

fn default_base_url() -> String {
    DEFAULT_BASE_URL.into()
}
fn default_model() -> String {
    DEFAULT_MODEL.into()
}
fn default_server_executable() -> String {
    "llama-server.exe".into()
}
fn default_persona_id() -> String {
    persona::DEFAULT_PERSONA_ID.into()
}
fn default_companion_tone() -> String {
    "casual".into()
}
fn default_true() -> bool {
    true
}
fn default_asr_fallback_mode() -> String {
    "local_lazy".into()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            api_key: String::new(),
            model: default_model(),
            mmproj_path: String::new(),
            server_executable: default_server_executable(),
            lora_path: String::new(),
            user_profile: Vec::new(),
            voice_enabled: false,
            persona_id: default_persona_id(),
            companion_tone: default_companion_tone(),
            proactive_enabled: true,
            beat_observer_enabled: true,
            video_chatter_enabled: false,
            audit_replay_enabled: true,
            asr_fallback_mode: default_asr_fallback_mode(),
            always_on_top: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: Value,
}

pub struct AppState {
    pub settings: Arc<RwLock<AppSettings>>,
    pub client: Client,
    pub settings_path: PathBuf,
    pub history_path: PathBuf,
    pub personas_dir: PathBuf,
    server_child: Mutex<Option<Child>>,
    server_log_path: PathBuf,
    #[cfg(windows)]
    child_job: ChildProcessJob,
}

impl AppState {
    pub(crate) fn logs_dir(&self) -> PathBuf {
        self.server_log_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub(crate) fn turn_trace_path(&self) -> PathBuf {
        self.server_log_path.with_file_name("turn_trace.jsonl")
    }

    fn adopt_child(&self, mut child: Child) -> Result<Child, String> {
        #[cfg(windows)]
        if let Err(error) = self.child_job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("로컬 모델 프로세스 연결 실패: {error}"));
        }
        Ok(child)
    }
}

pub(crate) fn normalize_base_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

pub(crate) fn is_remote_endpoint(url: &str) -> bool {
    reqwest::Url::parse(&normalize_base_url(url))
        .ok()
        .is_some_and(|p| p.scheme() == "https")
}

/// Validates either a local loopback endpoint (`http://127.0.0.1:PORT/...` or `http://localhost:PORT/...`)
/// OR a secure HTTPS OpenAI-compatible frontier API endpoint (`https://generativelanguage.googleapis.com/v1beta/openai`,
/// `https://api.openai.com/v1`, `https://openrouter.ai/api/v1`, etc.).
pub(crate) fn validate_endpoint_url(url: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(&normalize_base_url(url))
        .map_err(|e| format!("서버 주소 형식이 올바르지 않습니다: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL 안에 아이디/비밀번호를 직접 넣을 수 없습니다. API 키 입력란을 사용해 주세요.".into());
    }
    let local_host = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"));
    if parsed.scheme() == "https" && parsed.host_str().is_some() {
        return Ok(parsed.to_string().trim_end_matches('/').to_string());
    }
    if parsed.scheme() == "http" && local_host && parsed.port().is_some() {
        return Ok(parsed.to_string().trim_end_matches('/').to_string());
    }
    Err("로컬(http://127.0.0.1:포트) 또는 HTTPS 프론티어 API(https://...) 주소만 허용합니다.".into())
}

fn find_cuda_llama_server() -> Option<String> {
    let mut roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            roots.push(p.to_path_buf());
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        roots.push(
            PathBuf::from(home)
                .join("OneDrive")
                .join("문서")
                .join("ChatGPT")
                .join("personal_mento"),
        );
    }
    for root in roots {
        let mut dir = root.as_path();
        for _ in 0..8 {
            let cand = dir
                .join("screen-vision-benchmark")
                .join("artifacts")
                .join("runtime")
                .join("cuda")
                .join("llama-server.exe");
            if cand.is_file() {
                return Some(cand.to_string_lossy().into_owned());
            }
            let Some(parent) = dir.parent() else {
                break;
            };
            dir = parent;
        }
    }
    None
}

fn normalize_migrated_model(model: &str, base_url: &str) -> String {
    let trimmed = model.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty() {
        return DEFAULT_MODEL.into();
    }
    // Preserve frontier cloud models cleanly when using an HTTPS API endpoint!
    if is_remote_endpoint(base_url) {
        return trimmed.into();
    }
    // Only migrate legacy TTS-only or deprecated 2B local defaults when on local loopback
    if lower.starts_with("models/gemini") && lower.contains("tts") || lower.contains("gemma-4-e2b") {
        DEFAULT_MODEL.into()
    } else {
        trimmed.into()
    }
}

fn read_settings(path: &Path) -> AppSettings {
    let existed = path.is_file();
    let raw_text = fs::read_to_string(path)
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}').to_string());
    let had_persona_id = raw_text
        .as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.get("personaId").cloned())
        .is_some();
    let mut settings = raw_text
        .as_deref()
        .and_then(|text| serde_json::from_str::<AppSettings>(text).ok())
        .unwrap_or_default();

    let mut migrated = false;
    if !had_persona_id && settings.companion_tone.eq_ignore_ascii_case("polite") {
        settings.persona_id = "analyst-polite".into();
        migrated = true;
    } else if persona::sanitize_persona_id(&settings.persona_id).is_none() {
        settings.persona_id = persona::DEFAULT_PERSONA_ID.into();
        migrated = true;
    }
    if validate_endpoint_url(&settings.base_url).is_err() {
        settings.base_url = DEFAULT_BASE_URL.into();
        migrated = true;
    }
    let normalized_model = normalize_migrated_model(&settings.model, &settings.base_url);
    if normalized_model != settings.model {
        settings.model = normalized_model;
        migrated = true;
    }
    let exe_ok = !settings.server_executable.trim().is_empty()
        && Path::new(settings.server_executable.trim()).is_file();
    if !exe_ok {
        if let Some(found) = find_cuda_llama_server() {
            settings.server_executable = found;
            migrated = true;
        }
    }
    if existed && migrated {
        if let Ok(json) = serde_json::to_vec_pretty(&settings) {
            let _ = fs::write(path, json);
        }
    }
    settings
}

fn find_first_matching_file(dir: &Path, needle_lower: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name.ends_with(".gguf") && name.contains(needle_lower) {
                return Some(p);
            }
        } else if p.is_dir() {
            if let Some(found) = find_first_matching_file(&p, needle_lower) {
                return Some(found);
            }
        }
    }
    None
}

fn find_hf_cached_gguf(repo_dir: &str, needle_lower: &str) -> Option<String> {
    let home = std::env::var("USERPROFILE").ok()?;
    let snapshots = PathBuf::from(home)
        .join(".cache")
        .join("huggingface")
        .join("hub")
        .join(repo_dir)
        .join("snapshots");
    find_first_matching_file(&snapshots, needle_lower).map(|p| p.to_string_lossy().into_owned())
}

pub(crate) fn resolve_mmproj_for_model(settings: &AppSettings) -> Option<String> {
    let explicit = settings.mmproj_path.trim();
    if !explicit.is_empty() && Path::new(explicit).is_file() {
        return Some(explicit.to_string());
    }
    let model = settings.model.trim();
    let model_path = Path::new(model);
    if !model_path.is_file() {
        return None; // `-hf` handles mmproj automatically
    }
    if let Some(parent) = model_path.parent() {
        if let Ok(entries) = fs::read_dir(parent) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let name = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if name.starts_with("mmproj") && name.ends_with(".gguf") {
                        return Some(p.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    let lower = model.to_ascii_lowercase();
    if lower.contains("gemma4") || lower.contains("gemma-4") {
        if lower.contains("e2b") {
            return find_hf_cached_gguf("models--unsloth--gemma-4-E2B-it-GGUF", "mmproj");
        }
        return find_hf_cached_gguf("models--unsloth--gemma-4-E4B-it-GGUF", "mmproj");
    }
    None
}

pub(crate) fn local_model_supports_dual_slot(settings: &AppSettings) -> bool {
    if is_remote_endpoint(&settings.base_url) {
        return false;
    }
    let lower = settings.model.trim().to_ascii_lowercase();
    lower.contains("gemma-4")
        || lower.contains("gemma4")
        || lower.contains("qwen3")
        || lower.contains("qwen-3")
}

pub(crate) fn build_v2_local_server_args(
    settings: &AppSettings,
    host: &str,
    port_text: &str,
) -> Vec<String> {
    let mut args = Vec::new();
    let model = settings.model.trim();
    let lower = model.to_ascii_lowercase();
    let is_gemma4 = lower.contains("gemma-4") || lower.contains("gemma4");
    let is_qwen3 = lower.contains("qwen3") || lower.contains("qwen-3");
    let dual_slot = is_gemma4 || is_qwen3;

    if Path::new(model).is_file() {
        args.push("-m".into());
        args.push(model.into());
        if let Some(mmproj) = resolve_mmproj_for_model(settings) {
            args.push("--mmproj".into());
            args.push(mmproj);
        }
    } else {
        args.push("-hf".into());
        args.push(model.into());
    }
    let (ctx_size, n_parallel, cache_ram_mib) = if dual_slot {
        // Both roles get 12k independently. Keep the smaller host prompt cache for Qwen.
        ("24576", "2", if is_gemma4 { "1536" } else { "1024" })
    } else {
        ("6144", "1", "1024")
    };
    args.extend([
        "--host".into(),
        host.into(),
        "--port".into(),
        port_text.into(),
        "--no-webui".into(),
        "-ngl".into(),
        "999".into(),
        "-c".into(),
        ctx_size.into(),
        "-np".into(),
        n_parallel.into(),
        "--cache-type-k".into(),
        "q8_0".into(),
        "--cache-type-v".into(),
        "q8_0".into(),
        "--flash-attn".into(),
        "on".into(),
        "--fit".into(),
        "on".into(),
        "--cache-ram".into(),
        cache_ram_mib.into(),
    ]);
    if dual_slot {
        args.push("-no-kvu".into());
        // Disable default thinking mode on BOTH Gemma 4 AND Qwen 3/3.5 so reasoning tokens never exhaust `max_tokens`.
        args.extend([
            "--reasoning".into(),
            "off".into(),
            "--reasoning-budget".into(),
            "0".into(),
        ]);
    }
    if is_gemma4 {
        args.extend([
            "--image-min-tokens".into(),
            "140".into(),
            "--image-max-tokens".into(),
            "560".into(),
        ]);
    }
    if !settings.lora_path.trim().is_empty() && Path::new(settings.lora_path.trim()).is_file() {
        args.push("--lora".into());
        args.push(settings.lora_path.trim().into());
    }
    args
}

#[derive(Deserialize)]
struct ModelList {
    data: Option<Vec<ModelEntry>>,
    models: Option<Vec<ModelEntry>>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: Option<String>,
    name: Option<String>,
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> AppSettings {
    state.settings.read().unwrap().clone()
}

#[tauri::command]
fn discover_local_models() -> Vec<LocalModelPreset> {
    let mut presets = Vec::new();
    let e4b_mmproj = find_hf_cached_gguf("models--unsloth--gemma-4-E4B-it-GGUF", "mmproj")
        .unwrap_or_default();
    let e2b_mmproj = find_hf_cached_gguf("models--unsloth--gemma-4-E2B-it-GGUF", "mmproj")
        .unwrap_or_default();

    let qwen35_model = find_hf_cached_gguf("models--unsloth--Qwen3.5-9B-GGUF", "qwen3.5-9b");
    let qwen35_mmproj = find_hf_cached_gguf("models--unsloth--Qwen3.5-9B-GGUF", "mmproj");

    presets.push(LocalModelPreset {
        id: "frontier-openai-gpt6-luna".into(),
        label: "GPT-6 Luna (OpenAI 프론티어 API · 권장)".into(),
        base_url: "https://api.openai.com/v1".into(),
        is_remote: true,
        model_path: "gpt-6-luna".into(),
        mmproj_path: String::new(),
        lora_path: String::new(),
        supports_vision: true,
        supports_audio: false,
        kv_cache_verified: true,
        vram_mib: 0,
        recommended: true,
        note: "고속 프론티어 비전·도구 호출(약 1.0~1.4초) · OpenAI API 키 입력 필요 (로컬 VRAM 0GB)".into(),
    });
    presets.push(LocalModelPreset {
        id: "frontier-gemini-3-flash".into(),
        label: "Gemini 3 Flash Preview (Google 프론티어 API)".into(),
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
        is_remote: true,
        model_path: "gemini-3-flash-preview".into(),
        mmproj_path: String::new(),
        lora_path: String::new(),
        supports_vision: true,
        supports_audio: false,
        kv_cache_verified: true,
        vram_mib: 0,
        recommended: false,
        note: "Google AI Studio 최신 Flash 비전·도구 API (로컬 VRAM 0GB)".into(),
    });
    presets.push(LocalModelPreset {
        id: "frontier-gemini-25-flash".into(),
        label: "Gemini 2.5 Flash (Google 프론티어 API)".into(),
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
        is_remote: true,
        model_path: "gemini-2.5-flash".into(),
        mmproj_path: String::new(),
        lora_path: String::new(),
        supports_vision: true,
        supports_audio: false,
        kv_cache_verified: true,
        vram_mib: 0,
        recommended: false,
        note: "프론티어 비전·도구·복선 추론 · Google AI Studio API 키 입력 필요 (로컬 VRAM 0GB)".into(),
    });
    presets.push(LocalModelPreset {
        id: "frontier-gemini-25-pro".into(),
        label: "Gemini 2.5 Pro (프론티어 API · 고정밀)".into(),
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
        is_remote: true,
        model_path: "gemini-2.5-pro".into(),
        mmproj_path: String::new(),
        lora_path: String::new(),
        supports_vision: true,
        supports_audio: false,
        kv_cache_verified: true,
        vram_mib: 0,
        recommended: false,
        note: "복잡한 서사·교차편집·코드/화면 정밀 추론용 프론티어 모델".into(),
    });
    presets.push(LocalModelPreset {
        id: "frontier-openai-gpt41".into(),
        label: "GPT-4.1 (OpenAI 프론티어 API)".into(),
        base_url: "https://api.openai.com/v1".into(),
        is_remote: true,
        model_path: "gpt-4.1".into(),
        mmproj_path: String::new(),
        lora_path: String::new(),
        supports_vision: true,
        supports_audio: false,
        kv_cache_verified: true,
        vram_mib: 0,
        recommended: false,
        note: "OpenAI 공식 비전·도구 호출 API · OpenAI API 키 입력 필요".into(),
    });
    if let (Some(qm), Some(qp)) = (qwen35_model, qwen35_mmproj) {
        presets.push(LocalModelPreset {
            id: "local-qwen35-9b".into(),
            label: "Qwen 3.5 9B (로컬 Q4_K_M · 8GB 최상위)".into(),
            base_url: DEFAULT_BASE_URL.into(),
            is_remote: false,
            model_path: qm,
            mmproj_path: qp,
            lora_path: String::new(),
            supports_vision: true,
            supports_audio: false,
            kv_cache_verified: true,
            vram_mib: 6150,
            recommended: false,
            note: "로컬 8GB 최고 비전·복선 이해 (30 tok/s, VRAM 6.1GB, Whisper 병행)".into(),
        });
    }
    presets.push(LocalModelPreset {
        id: "gemma4-e4b-base".into(),
        label: "Gemma 4 E4B (로컬 Q4_K_M · 고속)".into(),
        base_url: DEFAULT_BASE_URL.into(),
        is_remote: false,
        model_path: DEFAULT_MODEL.into(),
        mmproj_path: String::new(),
        lora_path: String::new(),
        supports_vision: true,
        supports_audio: true,
        kv_cache_verified: true,
        vram_mib: 4820,
        recommended: false,
        note: "로컬 고속·네이티브 원음·도구 7/7 통과 (55 tok/s, VRAM 4.8GB)".into(),
    });

    if let Ok(home) = std::env::var("USERPROFILE") {
        let dudu_root = PathBuf::from(home).join("duduairi-local").join("models");
        let dudu_v5 = dudu_root.join("DuduAIRI_Gemma4_E4B_v5_Q4_K_M.gguf");
        if dudu_v5.is_file() {
            presets.push(LocalModelPreset {
                id: "duduairi-gemma4-v5".into(),
                label: "DuduAIRI Gemma 4 E4B v5 (커스텀 병합)".into(),
                base_url: DEFAULT_BASE_URL.into(),
                is_remote: false,
                model_path: dudu_v5.to_string_lossy().into_owned(),
                mmproj_path: e4b_mmproj.clone(),
                lora_path: String::new(),
                supports_vision: !e4b_mmproj.is_empty(),
                supports_audio: !e4b_mmproj.is_empty(),
                kv_cache_verified: true,
                vram_mib: 4800,
                recommended: false,
                note: "커스텀 파인튜닝 v5 · 비전+KV캐시 검증 완료 (52 tok/s)".into(),
            });
        }
        if !e2b_mmproj.is_empty() {
            presets.push(LocalModelPreset {
                id: "gemma4-e2b".into(),
                label: "Gemma 4 E2B (Q4_K_M · 초경량 고속)".into(),
                base_url: DEFAULT_BASE_URL.into(),
                is_remote: false,
                model_path: "unsloth/gemma-4-E2B-it-GGUF:Q4_K_M".into(),
                mmproj_path: String::new(),
                lora_path: String::new(),
                supports_vision: true,
                supports_audio: true,
                kv_cache_verified: true,
                vram_mib: 3210,
                recommended: false,
                note: "초고속 74 tok/s · VRAM 3.2GB (GPU ASR 병행 시 유리)".into(),
            });
        }
        let mage_m = dudu_root
            .join("mage-vl-v008_3")
            .join("Mage-VL-V008_3-Q4_K_M.gguf");
        let mage_p = dudu_root
            .join("mage-vl-v008_3")
            .join("mmproj-Mage-VL-V008_3-Q8_0.gguf");
        if mage_m.is_file() && mage_p.is_file() {
            presets.push(LocalModelPreset {
                id: "mage-vl-008".into(),
                label: "Mage-VL V008_3 (008 · 비전 특화)".into(),
                base_url: DEFAULT_BASE_URL.into(),
                is_remote: false,
                model_path: mage_m.to_string_lossy().into_owned(),
                mmproj_path: mage_p.to_string_lossy().into_owned(),
                lora_path: String::new(),
                supports_vision: true,
                supports_audio: false,
                kv_cache_verified: true,
                vram_mib: 4270,
                recommended: false,
                note: "KV캐시 히트 35ms · VRAM 4.3GB (말투는 딱딱한 편)".into(),
            });
        }
        let lfm3_m = dudu_root
            .join("lfm3-omni-2b")
            .join("LFM3-Omni-2B-Q4_K_M.gguf");
        let lfm3_p = dudu_root
            .join("lfm3-omni-2b")
            .join("mmproj-LFM3-Omni-2B-Q8_0.gguf");
        if lfm3_m.is_file() && lfm3_p.is_file() {
            presets.push(LocalModelPreset {
                id: "lfm3-omni-007".into(),
                label: "LFM3-Omni 2B (007 · 참고용)".into(),
                base_url: DEFAULT_BASE_URL.into(),
                is_remote: false,
                model_path: lfm3_m.to_string_lossy().into_owned(),
                mmproj_path: lfm3_p.to_string_lossy().into_owned(),
                lora_path: String::new(),
                supports_vision: true,
                supports_audio: true,
                kv_cache_verified: false,
                vram_mib: 2780,
                recommended: false,
                note: "150 tok/s 초고속 · 단 KV 프리픽스 미지원/한국어 음성 약함".into(),
            });
        }
    }
    presets
}

#[tauri::command]
async fn get_system_diagnostics(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<SystemDiagnostics, String> {
    let settings = state.settings.read().unwrap().clone();
    let is_remote = is_remote_endpoint(&settings.base_url);
    let server_running = if is_remote {
        true
    } else {
        let mut owned = state.server_child.lock().unwrap();
        matches!(owned.as_mut().map(Child::try_wait), Some(Ok(None)))
    };
    let mmproj_resolved = if is_remote {
        "프론티어 클라우드 API".into()
    } else {
        resolve_mmproj_for_model(&settings)
            .unwrap_or_else(|| if Path::new(&settings.model).is_file() { "없음".into() } else { "HF 자동 포함".into() })
    };
    let whisper_ready = app
        .path()
        .resource_dir()
        .ok()
        .map(|d| d.join("models").join("ggml-small-q5_1.bin").is_file())
        .unwrap_or(false)
        || Path::new("models/ggml-small-q5_1.bin").is_file();

    let (gpu_name, vram_used_mib, vram_total_mib) = tokio::task::spawn_blocking(|| {
        let mut cmd = Command::new("nvidia-smi");
        cmd.args([
            "--query-gpu=name,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let Ok(out) = cmd.output() else {
            return (String::new(), None, None);
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(first) = text.lines().next() else {
            return (String::new(), None, None);
        };
        let cols: Vec<&str> = first.split(',').map(str::trim).collect();
        if cols.len() >= 3 {
            (
                cols[0].to_string(),
                cols[1].parse::<u32>().ok(),
                cols[2].parse::<u32>().ok(),
            )
        } else {
            (String::new(), None, None)
        }
    })
    .await
    .unwrap_or_default();

    Ok(SystemDiagnostics {
        server_running,
        active_model: settings.model,
        mmproj_resolved,
        gpu_name,
        vram_used_mib,
        vram_total_mib,
        whisper_ready,
    })
}

#[tauri::command]
fn list_personas(state: State<'_, AppState>) -> Vec<persona::PersonaSummary> {
    let _ = persona::ensure_default_personas(&state.personas_dir);
    persona::list_personas(&state.personas_dir)
}

#[tauri::command]
fn save_settings(settings: AppSettings, state: State<'_, AppState>) -> Result<AppSettings, String> {
    let persona_id = persona::sanitize_persona_id(&settings.persona_id)
        .unwrap_or_else(|| persona::DEFAULT_PERSONA_ID.into());
    let active_persona = persona::load_persona(Some(&state.personas_dir), &persona_id);
    let tone = active_persona.tone;
    let validated_url = validate_endpoint_url(&settings.base_url)?;
    let remote = is_remote_endpoint(&validated_url);
    let normalized = AppSettings {
        base_url: validated_url,
        api_key: settings.api_key.trim().to_string(),
        model: settings.model.trim().to_string(),
        mmproj_path: settings.mmproj_path.trim().to_string(),
        server_executable: settings.server_executable.trim().to_string(),
        lora_path: settings.lora_path.trim().to_string(),
        user_profile: settings
            .user_profile
            .into_iter()
            .map(|s| s.trim().chars().take(120).collect::<String>())
            .filter(|s| !s.is_empty())
            .take(5)
            .collect(),
        voice_enabled: settings.voice_enabled,
        persona_id,
        companion_tone: tone,
        proactive_enabled: settings.proactive_enabled,
        beat_observer_enabled: settings.beat_observer_enabled,
        video_chatter_enabled: settings.video_chatter_enabled,
        audit_replay_enabled: settings.audit_replay_enabled,
        asr_fallback_mode: asr_router::AsrFallbackMode::from_setting(&settings.asr_fallback_mode)
            .as_str()
            .into(),
        always_on_top: settings.always_on_top,
    };
    if normalized.model.is_empty() {
        return Err("모델 ID 또는 로컬 GGUF 경로를 입력해 주세요.".into());
    }
    if !remote && normalized.server_executable.is_empty() {
        return Err("로컬 모드에서는 llama-server.exe 경로를 입력해 주세요.".into());
    }
    if let Some(parent) = state.settings_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_vec_pretty(&normalized).map_err(|e| e.to_string())?;
    fs::write(&state.settings_path, json).map_err(|e| e.to_string())?;
    *state.settings.write().unwrap() = normalized.clone();
    Ok(normalized)
}

#[tauri::command]
fn load_chat_history(state: State<'_, AppState>) -> Vec<ChatMessage> {
    fs::read_to_string(&state.history_path)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<ChatMessage>>(&t).ok())
        .unwrap_or_default()
}

#[tauri::command]
fn save_chat_history(messages: Vec<ChatMessage>, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(parent) = state.history_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let trimmed: Vec<&ChatMessage> = messages.iter().rev().take(80).rev().collect();
    let bytes = serde_json::to_vec_pretty(&trimmed).map_err(|e| e.to_string())?;
    fs::write(&state.history_path, bytes).map_err(|e| e.to_string())
}

#[tauri::command]
fn server_status(state: State<'_, AppState>) -> bool {
    let mut owned = state.server_child.lock().unwrap();
    match owned.as_mut().map(Child::try_wait) {
        Some(Ok(None)) => true,
        Some(Ok(Some(_))) | Some(Err(_)) => {
            owned.take();
            false
        }
        None => false,
    }
}

#[tauri::command]
async fn start_local_server(state: State<'_, AppState>) -> Result<bool, String> {
    let settings = state.settings.read().unwrap().clone();
    if is_remote_endpoint(&settings.base_url) {
        return Ok(false);
    }
    let models_url = format!("{}/models", normalize_base_url(&settings.base_url));
    if let Ok(resp) = state
        .client
        .get(&models_url)
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
    {
        if resp.status().is_success() {
            return Ok(false);
        }
    }

    let mut owned = state.server_child.lock().unwrap();
    if matches!(owned.as_mut().map(Child::try_wait), Some(Ok(None))) {
        return Ok(true);
    }
    owned.take();

    let parsed = reqwest::Url::parse(&settings.base_url).map_err(|e| e.to_string())?;
    let port = parsed.port().ok_or("서버 포트가 필요합니다.")?;
    let host = parsed.host_str().ok_or("서버 호스트가 필요합니다.")?;
    if let Some(parent) = state.server_log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.server_log_path)
        .map_err(|e| format!("서버 로그 파일 열기 실패: {e}"))?;
    let stderr = log.try_clone().map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&settings.server_executable);
    let is_llama_server = Path::new(&settings.server_executable)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("llama-server"));
    if !is_llama_server {
        cmd.arg("serve");
    }
    let port_text = port.to_string();
    cmd.args(build_v2_local_server_args(&settings, host, &port_text));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|e| format!("llama-server 시작 실패: {e}"))?;
    let child = state.adopt_child(child)?;
    *owned = Some(child);
    Ok(true)
}

#[tauri::command]
fn stop_local_server(state: State<'_, AppState>) -> Result<bool, String> {
    let mut owned = state.server_child.lock().unwrap();
    let Some(mut child) = owned.take() else {
        return Ok(false);
    };
    let _ = child.kill();
    let _ = child.wait();
    Ok(true)
}

#[tauri::command]
async fn check_connection(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let settings = state.settings.read().unwrap().clone();
    let remote = is_remote_endpoint(&settings.base_url);
    if remote && settings.api_key.trim().is_empty() {
        return Err("프론티어 API 키가 비어 있습니다. 설정에서 API 키를 입력해 주세요.".into());
    }
    let url = format!("{}/models", normalize_base_url(&settings.base_url));
    let mut req = state.client.get(&url).timeout(std::time::Duration::from_secs(8));
    if !settings.api_key.trim().is_empty() {
        req = req.bearer_auth(settings.api_key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("모델 서버 연결 실패: {e}"))?;
    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(format!("API 인증 실패 ({status}): API 키를 확인해 주세요."));
    }
    if !status.is_success() {
        if remote && !settings.model.trim().is_empty() && (status.as_u16() == 404 || status.as_u16() == 405) {
            return Ok(vec![settings.model]);
        }
        return Err(format!("모델 목록 조회 실패 ({status})"));
    }
    let list: ModelList = resp.json().await.map_err(|e| e.to_string())?;
    let models: Vec<String> = list
        .data
        .or(list.models)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| m.id.or(m.name))
        .collect();
    if models.is_empty() {
        if remote && !settings.model.trim().is_empty() {
            return Ok(vec![settings.model]);
        }
        return Err("사용 가능한 모델을 찾지 못했습니다.".into());
    }
    Ok(models)
}

fn main() {
    tauri::Builder::default()
        .manage(app_audio::AppAudio::default())
        .manage(asr_router::AsrRouterState::default())
        .manage(ws_ingest::WsIngestState::default())
        .manage(os_sensing::OsSensingState::default())
        .manage(visual_sensing::VisualSensingState::default())
        .manage(desktop_observer::DesktopObserverState::default())
        .manage(action_controller::ActionControllerState::default())
        .manage(v2_brain::BrainSlot::default())
        .manage(companion::Runtime::default())
        .manage(agent::Lanes::default())
        .setup(|app| {
            app_audio::current_unix_ms();
            let config_dir = app.path().app_config_dir()?;
            #[cfg(feature = "runtime-benchmark")]
            let config_dir = config_dir.join(runtime_benchmark::profile(app.handle())?);
            app.manage(journal::Journal::open(&config_dir)?);
            let settings_path = config_dir.join("settings.json");
            let history_path = config_dir.join("chat-history-v2.json");
            let personas_dir = config_dir.join("personas");
            let _ = persona::ensure_default_personas(&personas_dir);
            let bridge_token_path = config_dir.join("bridge-token.txt");
            app.state::<ws_ingest::WsIngestState>()
                .init_token_file(&bridge_token_path);
            #[cfg(not(feature = "runtime-benchmark"))]
            let server_log_path = app.path().app_log_dir()?.join("llama-server.log");
            #[cfg(feature = "runtime-benchmark")]
            let server_log_path = config_dir.join("logs/llama-server.log");
            let settings = read_settings(&settings_path);
            if settings.always_on_top {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.set_always_on_top(true);
                }
            }
            #[cfg(windows)]
            let child_job = ChildProcessJob::new()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            #[cfg(not(feature = "runtime-benchmark"))]
            app.manage(memory_store::MemoryStore::from_app(app.handle()));
            #[cfg(feature = "runtime-benchmark")]
            app.manage(memory_store::MemoryStore::new(config_dir.join("memory")));
            app.manage(AppState {
                settings: Arc::new(RwLock::new(settings)),
                client: Client::builder()
                    .no_proxy()
                    .tcp_nodelay(true)
                    .pool_max_idle_per_host(4)
                    .pool_idle_timeout(std::time::Duration::from_secs(90))
                    .timeout(std::time::Duration::from_secs(120))
                    .build()?,
                settings_path,
                history_path,
                personas_dir,
                server_child: Mutex::new(None),
                server_log_path,
                #[cfg(windows)]
                child_job,
            });
            ws_ingest::spawn_ws_server(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            desktop_shell::get_responder_avatar,
            desktop_shell::set_responder_avatar,
            app_audio::audio_sources,
            app_audio::start_app_audio,
            app_audio::app_transcript,
            app_audio::stop_app_audio,
            app_audio::app_audio_mark_seek,
            app_audio::live_audio_status,
            os_sensing::poll_os_media_state,
            visual_sensing::v2_stop_visual_stream,
            visual_sensing::v2_poll_visual_summary,
            visual_sensing::v2_set_manual_crop,
            visual_sensing::v2_sync_playback_clock,
            visual_sensing::v2_reset_visual_sensing,
            desktop_observer::desktop_set_permitted_targets,
            desktop_observer::desktop_set_video_window,
            desktop_observer::desktop_poll_snapshot,
            action_controller::action_request_approval,
            action_controller::action_execute_approved,
            #[cfg(feature = "runtime-benchmark")]
            runtime_benchmark::benchmark_step,
            journal::library,
            agent::suggest_memory,
            agent::agent_reply,
            agent::watch_study,
            agent::agent_react,
            agent::agent_observe,
            agent::agent_cancel,
            visual_sensing::bind_window_source,
            visual_sensing::set_window_live,
            v2_brain::v2_desktop_propose_help,
            v2_brain::v2_action_verify_explain,
            v2_brain::v2_verify_image_pipeline,
            ws_ingest::ws_ingest_status,
            ws_ingest::revisit_video_frame,
            ws_ingest::get_bridge_token,
            ws_ingest::rotate_bridge_token,
            memory_store::memory_append_event,
            memory_store::memory_mark_superseded,
            memory_store::memory_save_state_card,
            memory_store::memory_restore_latest,
            memory_store::memory_delete_session,
            memory_store::memory_export_markdown,
            memory_store::memory_status,
            get_settings,
            list_personas,
            save_settings,
            discover_local_models,
            get_system_diagnostics,
            load_chat_history,
            save_chat_history,
            server_status,
            start_local_server,
            stop_local_server,
            check_connection,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AIRI Companion");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_defaults_to_dual_slot_4b_multimodal_with_continuous_kv_cache() {
        let s = AppSettings::default();
        assert_eq!(s.model, "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M");
        assert!(local_model_supports_dual_slot(&s));
        let args = build_v2_local_server_args(&s, "127.0.0.1", "9931");
        assert!(args.windows(2).any(|w| w == ["-np", "2"]));
        assert!(args.windows(2).any(|w| w == ["-c", "24576"]));
        assert!(args.iter().any(|a| a == "-no-kvu"));
        assert!(args.windows(2).any(|w| w == ["--cache-ram", "1536"]));
        assert!(args.windows(2).any(|w| w == ["--reasoning", "off"]));
        assert!(args.windows(2).any(|w| w == ["--reasoning-budget", "0"]));
        assert!(args.windows(2).any(|w| w == ["--image-max-tokens", "560"]));
        assert!(!args.iter().any(|a| a == "--no-mmproj"));
    }

    #[test]
    fn validates_local_and_https_frontier_urls_strictly() {
        assert_eq!(
            validate_endpoint_url("http://127.0.0.1:9931/v1/").unwrap(),
            "http://127.0.0.1:9931/v1"
        );
        assert_eq!(
            validate_endpoint_url("https://generativelanguage.googleapis.com/v1beta/openai/").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/openai"
        );
        assert_eq!(
            validate_endpoint_url("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1"
        );
        // Plain HTTP to remote host or URL-embedded credentials remain strictly blocked
        assert!(validate_endpoint_url("http://api.openai.com/v1").is_err());
        assert!(validate_endpoint_url("http://127.0.0.1/v1").is_err());
        assert!(validate_endpoint_url("https://user:pass@api.openai.com/v1").is_err());
    }

    #[test]
    fn preserves_frontier_models_on_https_and_migrates_legacy_2b_local() {
        assert_eq!(
            normalize_migrated_model(
                "gemini-2.5-flash",
                "https://generativelanguage.googleapis.com/v1beta/openai"
            ),
            "gemini-2.5-flash"
        );
        assert_eq!(
            normalize_migrated_model("gpt-4.1", "https://api.openai.com/v1"),
            "gpt-4.1"
        );
        assert_eq!(
            normalize_migrated_model("models/gemini-2.5-flash-preview-tts", DEFAULT_BASE_URL),
            DEFAULT_MODEL
        );
        assert_eq!(
            normalize_migrated_model("unsloth/gemma-4-E2B-it-GGUF:Q4_K_M", DEFAULT_BASE_URL),
            DEFAULT_MODEL
        );
        assert_eq!(
            normalize_migrated_model("unsloth/gemma-4-E4B-it-GGUF:Q4_K_M", DEFAULT_BASE_URL),
            "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M"
        );
    }

    #[test]
    fn qwen3_gets_dual_slot_and_reasoning_off_while_other_models_stay_single_slot() {
        let mut s = AppSettings::default();
        s.model = "Qwen/Qwen3-VL-8B-Instruct-GGUF:Q4_K_M".into();
        assert!(local_model_supports_dual_slot(&s));
        let args = build_v2_local_server_args(&s, "127.0.0.1", "9931");
        assert!(args.windows(2).any(|w| w == ["-np", "2"]));
        assert!(args.windows(2).any(|w| w == ["-c", "24576"]));
        assert!(args.windows(2).any(|w| w == ["--cache-ram", "1024"]));
        assert!(args.windows(2).any(|w| w == ["--reasoning", "off"]));
        assert!(args.windows(2).any(|w| w == ["--reasoning-budget", "0"]));
        assert!(args.iter().any(|a| a == "-no-kvu"));
        assert!(!args.iter().any(|a| a == "--image-max-tokens"));

        s.model = "C:\\models\\Mage-VL-V008_3-Q4_K_M.gguf".into();
        assert!(!local_model_supports_dual_slot(&s));
        let args_m = build_v2_local_server_args(&s, "127.0.0.1", "9931");
        assert!(args_m.windows(2).any(|w| w == ["-np", "1"]));
        assert!(args_m.windows(2).any(|w| w == ["-c", "6144"]));
        assert!(!args_m.iter().any(|a| a == "-kvu" || a == "-no-kvu"));
    }
}
