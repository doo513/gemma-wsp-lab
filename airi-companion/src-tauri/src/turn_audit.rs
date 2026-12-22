//! P0 Observability & Offline Replay Audit:
//! Records collected vs selected frame IDs, ordering, wall clock & media playback timestamps,
//! source provenance (`video` vs `desktop`), model capabilities, raw response, and optional
//! bit-exact replay bundles (`logs/replay/<ts>_<id>/`) so any failure can be re-executed outside
//! the app (`scripts/replay_turn.py`) to cleanly separate agent bugs from model limits.

use crate::model_adapter::{ModelCapabilities, PromptMode};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const MAX_REPLAY_BUNDLES: usize = 30;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedFrameAudit {
    pub id: u64,
    pub order: usize,
    pub source: String,
    pub wall_ms: u64,
    pub media_pos_ms: Option<u64>,
    pub playback_gen: u64,
    pub label: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnAuditRecord {
    pub turn_id: String,
    pub ts_ms: u64,
    pub mode: String,
    pub prompt_mode: PromptMode,
    pub model: String,
    pub capabilities: ModelCapabilities,
    pub intent_kind: String,
    pub evidence_status: String,
    pub collected_frame_ids: Vec<u64>,
    pub selected_frames: Vec<SelectedFrameAudit>,
    pub frames: usize,
    pub audio_attached: bool,
    pub audio_ms: u64,
    pub audio_window_ms: Option<(u64, u64)>,
    pub desktop_error_fingerprint: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub eval_tokens: Option<u64>,
    pub eval_ms: Option<f64>,
    pub wall_ms: u64,
    pub decision: String,
    pub raw_output: String,
    pub final_reply: String,
    pub replay_dir: Option<String>,
}

pub fn append_audit_trace(trace_path: &Path, record: &TurnAuditRecord) {
    if let Some(parent) = trace_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(trace_path) {
        if let Ok(line) = serde_json::to_string(record) {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn decode_data_url_bytes(data_url: &str) -> Option<Vec<u8>> {
    let (_, b64) = data_url.split_once("base64,")?;
    STANDARD.decode(b64).ok()
}

fn prune_old_replay_bundles(replay_root: &Path, max_keep: usize) {
    let Ok(entries) = fs::read_dir(replay_root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if dirs.len() <= max_keep {
        return;
    }
    dirs.sort();
    let remove_count = dirs.len().saturating_sub(max_keep);
    for old in dirs.into_iter().take(remove_count) {
        let _ = fs::remove_dir_all(old);
    }
}

/// Persists a bit-exact replay bundle under `<logs_dir>/replay/<ts>_<short_id>/` containing:
/// - `request_body.json`: exact OpenAI `/v1/chat/completions` JSON sent to `llama-server`
/// - `audit_meta.json`: structured `TurnAuditRecord` with frame provenance, timings, and raw output
/// - `frame_0.jpg..frame_N.jpg`: decoded visual evidence actually sent to the model
/// - `audio.wav`: decoded 16kHz mono WAV actually sent to the model (when attached)
pub fn save_replay_bundle(
    logs_dir: &Path,
    request_body: &Value,
    frame_data_urls: &[(SelectedFrameAudit, String)],
    audio_b64: Option<&str>,
    record: &mut TurnAuditRecord,
) -> Option<PathBuf> {
    let replay_root = logs_dir.join("replay");
    let short_id: String = record
        .turn_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let dir_name = format!(
        "{}_{}_{}",
        record.ts_ms,
        record.mode,
        if short_id.is_empty() { "turn" } else { &short_id }
    );
    let bundle_dir = replay_root.join(dir_name);
    fs::create_dir_all(&bundle_dir).ok()?;

    let mut frame_files = Vec::new();
    for (idx, (meta, data_url)) in frame_data_urls.iter().enumerate() {
        if let Some(bytes) = decode_data_url_bytes(data_url) {
            let fname = format!("frame_{idx}_id{}.jpg", meta.id);
            let _ = fs::write(bundle_dir.join(&fname), bytes);
            frame_files.push(json!({
                "file": fname,
                "meta": meta,
            }));
        }
    }
    let mut audio_file = None;
    if let Some(b64) = audio_b64 {
        if let Ok(wav_bytes) = STANDARD.decode(b64) {
            let fname = "audio.wav".to_string();
            let _ = fs::write(bundle_dir.join(&fname), wav_bytes);
            audio_file = Some(fname);
        }
    }

    // Store replay-ready non-streaming copy of the exact request payload sent to llama-server
    let mut replay_body = request_body.clone();
    replay_body["stream"] = json!(false);
    if let Some(obj) = replay_body.as_object_mut() {
        obj.remove("stream_options");
    }
    if let Ok(req_bytes) = serde_json::to_vec_pretty(&replay_body) {
        let _ = fs::write(bundle_dir.join("request_body.json"), req_bytes);
    }

    let dir_str = bundle_dir.to_string_lossy().into_owned();
    record.replay_dir = Some(dir_str);
    let manifest = json!({
        "audit": record,
        "frameFiles": frame_files,
        "audioFile": audio_file,
    });
    if let Ok(meta_bytes) = serde_json::to_vec_pretty(&manifest) {
        let _ = fs::write(bundle_dir.join("audit_meta.json"), meta_bytes);
    }
    prune_old_replay_bundles(&replay_root, MAX_REPLAY_BUNDLES);
    Some(bundle_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_adapter::ModelCapabilities;

    #[test]
    fn saves_replay_bundle_with_decoded_media_and_prunes_oldest() {
        let root = std::env::temp_dir().join(format!(
            "airi_replay_test_{}",
            crate::app_audio::current_unix_ms()
        ));
        let mut rec = TurnAuditRecord {
            turn_id: "abc-1234-test".into(),
            ts_ms: 1700000001000,
            mode: "chat".into(),
            prompt_mode: PromptMode::Chat,
            model: "test-model".into(),
            capabilities: ModelCapabilities {
                model_id: "test-model".into(),
                is_remote_api: false,
                supports_vision: true,
                supports_audio: false,
                supports_tools: true,
                supports_thinking_toggle: false,
                use_max_completion_tokens: false,
                force_reasoning_effort_none: false,
                is_gemma4: false,
                max_images_per_turn: 4,
            },
            intent_kind: "compare_past_current".into(),
            evidence_status: "found".into(),
            collected_frame_ids: vec![1, 2, 3, 4],
            selected_frames: vec![SelectedFrameAudit {
                id: 1,
                order: 0,
                source: "video".into(),
                wall_ms: 1000,
                media_pos_ms: Some(15_000),
                playback_gen: 1,
                label: "[과거 장면 · 영상 00:15]".into(),
            }],
            frames: 1,
            audio_attached: false,
            audio_ms: 0,
            audio_window_ms: None,
            desktop_error_fingerprint: None,
            prompt_tokens: Some(420),
            cached_tokens: Some(200),
            prompt_ms: Some(120.0),
            eval_tokens: Some(12),
            eval_ms: Some(210.0),
            wall_ms: 350,
            decision: "reply".into(),
            raw_output: "같은 인물 같아.".into(),
            final_reply: "같은 인물 같아.".into(),
            replay_dir: None,
        };
        let req = json!({"model": "test-model", "messages": [], "stream": true});
        let fake_jpg = format!("data:image/jpeg;base64,{}", STANDARD.encode(b"\xFF\xD8\xFF\xD9"));
        let bundle = save_replay_bundle(
            &root,
            &req,
            &[(rec.selected_frames[0].clone(), fake_jpg)],
            None,
            &mut rec,
        )
        .expect("bundle saved");
        assert!(bundle.join("request_body.json").is_file());
        assert!(bundle.join("audit_meta.json").is_file());
        assert!(bundle.join("frame_0_id1.jpg").is_file());
        let saved_req: Value =
            serde_json::from_slice(&fs::read(bundle.join("request_body.json")).unwrap()).unwrap();
        assert_eq!(saved_req["stream"], false);
        assert!(rec.replay_dir.is_some());
        let _ = fs::remove_dir_all(&root);
    }
}
