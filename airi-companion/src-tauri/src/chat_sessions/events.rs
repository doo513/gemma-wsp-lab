use super::{directory, path, read, write_json, AppState};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::State;

const MAX_EVENTS: usize = 2048;
const MAX_UPDATE: usize = 32;

#[derive(Default)]
pub struct ConversationEventFiles(Arc<Mutex<()>>);

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationEvent {
    id: String,
    share_id: String,
    source: String,
    at: u64,
    committed_at: u64,
    revision: u32,
    topic: String,
    state: EventState,
    important: bool,
    #[serde(default)]
    comment_candidate: bool,
    visual: Option<VisualEvidence>,
    audio: Vec<AudioEvidence>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EventState {
    #[default]
    Observed,
    Proposal,
    Confirmed,
    Correction,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VisualEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed_through: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activity: Option<String>,
    frame_id: String,
    at: u64,
    text: String,
    #[serde(default)]
    state: EventState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coverage: Option<FrameCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    video: Option<VideoSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quote: Option<FrameQuote>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrameReference {
    frame_id: String,
    at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FrameCoverage {
    frames: Vec<FrameReference>,
    skipped: u32,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VideoSpan {
    start: u64,
    end: u64,
    frames: u32,
    segments: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cropped: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrameQuote {
    frame_id: String,
    at: u64,
    text: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AudioEvidence {
    id: String,
    start: u64,
    end: u64,
    committed_at: u64,
    source: AudioSource,
    complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hypothesis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript_candidate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sentence_status: Option<String>,
    text: String,
    #[serde(default)]
    state: EventState,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum AudioSource {
    AudioObservation,
    Transcript,
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn valid_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= limit
}

fn validate(event: &ConversationEvent) -> Result<(), String> {
    if !valid_id(&event.id)
        || !valid_id(&event.share_id)
        || event.committed_at < event.at
        || event.revision == 0
        || event.source.chars().count() > 180
        || event.topic.chars().count() > 64
        || (event.visual.is_none() && event.audio.is_empty())
        || event.audio.len() > 4
    {
        return Err("대화 사건 기록 범위를 확인해 주세요.".into());
    }
    if event.visual.as_ref().is_some_and(|view| {
        view.at != event.at
            || view.scope_id.as_ref().is_some_and(|s| !valid_id(s))
            || view
                .confirmed_through
                .is_some_and(|through| through < view.at)
            || view.video.as_ref().is_some_and(|v| {
                v.start >= v.end
                    || v.end != view.at
                    || v.end - v.start > 10_000
                    || !(1..=256).contains(&v.frames)
                    || !(1..=4).contains(&v.segments)
            })
            || view.activity.as_ref().is_some_and(|s| !valid_text(s, 32))
            || view
                .change_from
                .as_ref()
                .is_some_and(|s| !valid_text(s, 80))
            || !valid_id(&view.frame_id)
            || (view.text.trim().is_empty() && view.progress_percent.is_none())
            || view.text.chars().count() > 160
            || view
                .progress_percent
                .is_some_and(|progress| !(0.0..=100.0).contains(&progress))
            || view.coverage.as_ref().is_some_and(|coverage| {
                !(1..=3).contains(&coverage.frames.len())
                    || coverage.skipped > 60
                    || coverage
                        .frames
                        .last()
                        .is_none_or(|frame| frame.at != view.at || frame.frame_id != view.frame_id)
                    || coverage.frames.iter().any(|frame| {
                        !valid_id(&frame.frame_id) || view.at.saturating_sub(frame.at) > 6000
                    })
                    || coverage
                        .frames
                        .windows(2)
                        .any(|pair| pair[0].at >= pair[1].at)
            })
            || view.quote.as_ref().is_some_and(|quote| {
                !valid_text(&quote.text, 80)
                    || view.coverage.as_ref().is_none_or(|coverage| {
                        !coverage
                            .frames
                            .iter()
                            .any(|frame| frame.frame_id == quote.frame_id && frame.at == quote.at)
                    })
            })
    }) || event.audio.iter().any(|line| {
        !valid_id(&line.id)
            || line.end <= line.start
            || line.committed_at < line.end
            || !valid_text(&line.text, 160)
            || line
                .hypothesis
                .as_ref()
                .is_some_and(|text| !valid_text(text, 100))
            || line
                .reference_event_id
                .as_ref()
                .is_some_and(|id| !valid_id(id))
            || line
                .transcript_candidate
                .as_ref()
                .is_some_and(|s| s.chars().count() > 240)
            || line
                .sentence_status
                .as_deref()
                .is_some_and(|s| !matches!(s, "partial" | "complete" | "unclear"))
    }) {
        return Err("대화 사건 근거의 시각이나 형식이 올바르지 않습니다.".into());
    }
    Ok(())
}

fn event_path(root: &Path, session_id: &str) -> Result<PathBuf, String> {
    if !path(root, session_id)?.is_file() {
        return Err("대화 세션을 찾을 수 없습니다.".into());
    }
    Ok(root.join(format!("events-{session_id}.json")))
}

fn merge(
    existing: Vec<ConversationEvent>,
    updates: Vec<ConversationEvent>,
) -> Vec<ConversationEvent> {
    let mut events: HashMap<_, _> = existing
        .into_iter()
        .map(|event| (event.id.clone(), event))
        .collect();
    for event in updates {
        if events.get(&event.id).is_none_or(|old| {
            old.share_id == event.share_id && old.at == event.at && old.revision < event.revision
        }) {
            events.insert(event.id.clone(), event);
        }
    }
    let mut result: Vec<_> = events.into_values().collect();
    if result.len() > MAX_EVENTS {
        result.sort_by_key(|event| {
            (
                std::cmp::Reverse(event.important),
                std::cmp::Reverse(event.at),
            )
        });
        result.truncate(MAX_EVENTS);
    }
    result.sort_by_key(|event| event.at);
    result
}

#[tauri::command]
pub async fn load_conversation_events(
    state: State<'_, AppState>,
    archive: State<'_, ConversationEventFiles>,
    session_id: String,
) -> Result<Vec<ConversationEvent>, String> {
    let root = directory(&state);
    let guard = archive.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = guard.lock().unwrap();
        Ok(read(&event_path(&root, &session_id)?)?.unwrap_or_default())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn save_conversation_events(
    state: State<'_, AppState>,
    archive: State<'_, ConversationEventFiles>,
    session_id: String,
    updates: Vec<ConversationEvent>,
) -> Result<(), String> {
    if updates.len() > MAX_UPDATE {
        return Err("한 번에 저장할 대화 사건 수를 초과했습니다.".into());
    }
    for event in &updates {
        validate(event)?;
    }
    let root = directory(&state);
    let guard = archive.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = guard.lock().unwrap();
        let path = event_path(&root, &session_id)?;
        let events = merge(read(&path)?.unwrap_or_default(), updates);
        write_json(&path, &events)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn event() -> Value {
        json!({
            "id":"event-1","shareId":"share-1","source":"회의","at":1200,"committedAt":1300,
            "revision":1,"topic":"일정","state":"proposal","important":true,
            "visual":{"frameId":"frame-1","at":1200,"text":"일정 제안"},"audio":[]
        })
    }

    #[test]
    fn late_audio_upserts_the_original_event_and_a_stale_write_cannot_replace_it() {
        let old: ConversationEvent = serde_json::from_value(event()).unwrap();
        let mut new = event();
        new["revision"] = json!(2);
        new["audio"] = json!([{ "id":"audio-1","start":1210,"end":1400,"committedAt":1480,
            "source":"audio-observation","complete":false,"text":"금요일 제안" }]);
        let new: ConversationEvent = serde_json::from_value(new).unwrap();
        validate(&new).unwrap();
        let events = merge(merge(vec![], vec![old.clone(), new]), vec![old]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].revision, 2);
        assert_eq!(events[0].audio[0].start, 1210);
        assert_eq!(events[0].visual.as_ref().unwrap().frame_id, "frame-1");
    }

    #[test]
    fn the_event_archive_accepts_references_and_rejects_image_payloads() {
        let mut data = event();
        data["visual"]["image"] = json!("data:image/jpeg;base64,...");
        assert!(serde_json::from_value::<ConversationEvent>(data).is_err());
    }
}
