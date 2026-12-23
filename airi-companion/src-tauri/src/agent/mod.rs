//! One session, two independent jobs. No text-based intent router or automatic VOD screenshots.
mod dialogue;
mod observer;
mod ocr;
mod providers;
pub use dialogue::*;
pub use observer::*;

use crate::{
    app_audio::{current_unix_ms, AppAudio},
    companion::{self, Runtime, Scope},
    desktop_observer::DesktopObserverState,
    local_model_supports_dual_slot,
    memory_store::MemoryStore,
    model_adapter::{
        build_chat_request_body_for_persona_slot, resolve_capabilities, PromptMode, Provider,
    },
    normalize_base_url,
    persona::load_persona,
    visual_sensing::{StoredKeyframe, VisualSensingState},
    ws_ingest::WsIngestState,
    AppSettings, AppState,
};
use futures_util::future::{AbortHandle, Abortable};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{Emitter, State};

#[derive(Default)]
pub struct Lanes(Mutex<BTreeMap<u8, (String, AbortHandle)>>);

// Passive observation of the production bridge. No synthetic media source, URL
// navigation or model bypass. Only enabled with an explicit command-line flag.
#[tauri::command]
pub fn watch_study(state: State<'_, AppState>, data: Option<Value>) -> bool {
    let enabled =
        std::env::args_os().any(|s| s == "--watch-study") && !cfg!(feature = "runtime-benchmark");
    if enabled {
        if let Some(info) = data {
            trace(&state, json!({"kind":"watch_study","data":info}));
        }
    }
    enabled
}

impl Lanes {
    fn cancel(&self, slot: u8, id: Option<&str>) {
        let mut jobs = self.0.lock().unwrap();
        if jobs
            .get(&slot)
            .is_some_and(|(key, _)| id.is_none_or(|wanted| key == wanted))
        {
            if let Some((_, abort)) = jobs.remove(&slot) {
                abort.abort()
            }
        }
    }
    async fn run<F>(&self, slot: u8, id: &str, parallel: bool, work: F) -> Result<Value, String>
    where
        F: std::future::Future<Output = Result<Value, String>>,
    {
        let (handle, reg) = AbortHandle::new_pair();
        {
            let mut jobs = self.0.lock().unwrap();
            if slot == 1 && (jobs.contains_key(&1) || (!parallel && jobs.contains_key(&0))) {
                return Err("__ABORTED__".into());
            }
            if slot == 0 && !parallel {
                if let Some((_, h)) = jobs.remove(&1) {
                    h.abort()
                }
            }
            if let Some((_, h)) = jobs.insert(slot, (id.into(), handle)) {
                h.abort()
            }
        }
        let response =
            tokio::time::timeout(Duration::from_secs(45), Abortable::new(work, reg)).await;
        let mut jobs = self.0.lock().unwrap();
        if jobs.get(&slot).is_none_or(|(key, _)| key != id) {
            return Err("__ABORTED__".into());
        }
        jobs.remove(&slot);
        response
            .map_err(|_| "추론 제한 시간 초과".to_string())?
            .map_err(|_| "__ABORTED__".to_string())?
    }
}

#[tauri::command]
pub fn agent_cancel(
    lanes: State<'_, Lanes>,
    runtime: State<'_, Runtime>,
    request_id: Option<String>,
    reset: bool,
) {
    if reset || request_id.is_none() {
        lanes.cancel(1, None)
    }
    if reset || request_id.is_some() {
        lanes.cancel(0, request_id.as_deref())
    }
    if reset {
        runtime.clear()
    }
}

fn body(
    settings: &AppSettings,
    mode: PromptMode,
    slot: u8,
    messages: &[Value],
    tools: &[Value],
) -> Value {
    let caps = resolve_capabilities(settings);
    let mut request = build_chat_request_body_for_persona_slot(
        &caps,
        &[],
        mode,
        false,
        None,
        (!tools.is_empty()).then_some(tools),
        Some("auto"),
        local_model_supports_dual_slot(settings).then_some(slot),
    );
    request["messages"] = json!(messages);
    if !caps.is_remote_api {
        request["temperature"] = json!(0.0)
    }
    request
}

async fn complete(
    state: &AppState,
    settings: &AppSettings,
    request: Value,
) -> Result<Value, String> {
    let mut req = state
        .client
        .post(format!(
            "{}/chat/completions",
            normalize_base_url(&settings.base_url)
        ))
        .json(&request);
    if !settings.api_key.trim().is_empty() {
        req = req.bearer_auth(settings.api_key.trim())
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!(
            "모델 응답 오류 {status} · {}",
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(160)
                .collect::<String>()
        ));
    }
    if !v["choices"][0]["message"].is_object() {
        return Err("모델 메시지가 없습니다.".into());
    }
    Ok(v)
}

fn stats(v: &Value) -> (u64, u64) {
    (
        v["usage"]["prompt_tokens"].as_u64().unwrap_or_default(),
        v["timings"]["cache_n"]
            .as_u64()
            .or_else(|| v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64())
            .unwrap_or_default(),
    )
}

// Product logs contain timings and identifiers, never JPEGs, page content or credentials.
fn trace(state: &AppState, mut row: Value) {
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let Ok(_writer) = WRITE_LOCK.lock() else {
        return;
    };
    row["at"] = json!(current_unix_ms());
    let dir = state.logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("agent-metrics.jsonl");
    if path.metadata().is_ok_and(|m| m.len() > 4 * 1024 * 1024) {
        let _ = std::fs::rename(&path, dir.join("agent-metrics.previous.jsonl"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
    {
        let _ = f.write_all(format!("{row}\n").as_bytes());
    }
}

async fn current_image(
    scope: &Scope,
    ws: &WsIngestState,
    visual: &VisualSensingState,
    cutoff: u64,
) -> Option<StoredKeyframe> {
    if scope.media_key.is_empty() {
        return None;
    }
    let status = ws.status();
    if scope.live {
        if (status.connected && (!status.is_live || !status.watchable || status.is_ad))
            || (!status.connected && !visual.window_live_active())
        {
            return None;
        }
        return visual
            .current_at_question(cutoff)
            .filter(|f| cutoff.saturating_sub(f.at_ms) < 8500);
    }
    if status.connected {
        return ws.request_frame(&scope.media_key).await;
    }
    visual.demand_window_frame()
}
fn image_part(url: &str) -> Value {
    json!({"type":"image_url","image_url":{"url":url}})
}
