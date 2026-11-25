use serde_json::Value;
use std::{fs, io::Write, sync::Mutex};
use tauri::{AppHandle, Manager};

static FILE_LOCK: Mutex<()> = Mutex::new(());
const LIMIT: u64 = 1024 * 1024;

// Only small decision metadata is accepted. Never write frames, sound or prompts here.
#[tauri::command]
pub fn append_proactive_trace(app: AppHandle, entry: Value) -> Result<(), String> {
    let fields = entry.as_object().ok_or("Invalid trace entry")?;
    for (key, value) in fields {
        let valid = match key.as_str() {
            "at"
            | "capturedAt"
            | "readyAt"
            | "beforeAt"
            | "priorCount"
            | "inputFrames"
            | "requestStartedAt"
            | "latestVisualAt"
            | "firstTextAt"
            | "questionCaptureAt"
            | "questionObservationAt" => value.is_u64(),
            "enabled" | "settingOn" | "nominated" | "rawCandidate" | "samePixels" | "cropped" => {
                value.is_boolean()
            }
            "shareId" | "eventId" | "stage" | "reason" | "action" | "change" | "messageId"
            | "shareMode" | "beforeFrame" | "afterFrame" | "inputKind" | "scopeId" => value
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 128),
            "detail" | "delta" | "draft" => {
                value.as_str().is_some_and(|s| s.chars().count() <= 180)
            }
            "recordKeys" => value.as_array().is_some_and(|items| {
                items.len() <= 32
                    && items
                        .iter()
                        .all(|key| key.as_str().is_some_and(|s| s.len() <= 252))
            }),
            _ => false,
        };
        if !valid {
            return Err("Invalid decision trace field".into());
        }
    }
    if !["at", "shareId", "eventId", "stage", "reason"]
        .iter()
        .all(|k| fields.contains_key(*k))
    {
        return Err("Incomplete decision trace".into());
    }
    let dir = app.path().app_log_dir().map_err(|e| e.to_string())?;
    let _guard = FILE_LOCK.lock().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("proactive.jsonl");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= LIMIT) {
        let old = dir.join("proactive.previous.jsonl");
        if old.exists() {
            fs::remove_file(&old).map_err(|e| e.to_string())?;
        }
        fs::rename(&path, old).map_err(|e| e.to_string())?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    writeln!(file, "{entry}").map_err(|e| e.to_string())
}
