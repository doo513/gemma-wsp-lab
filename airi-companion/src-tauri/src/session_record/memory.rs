use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryHit {
    id: String,
    record_id: String,
    conversation_id: Option<String>,
    scene_id: Option<String>,
    event_id: Option<String>,
    frame_id: Option<String>,
    revision: u64,
    source: String,
    source_kind: String,
    at: String,
    observed_at: u64,
    text: String,
    image: Option<String>,
    image_at: Option<String>,
    image_at_ms: Option<u64>,
}

fn terms(text: &str) -> Vec<String> {
    const PARTICLES: &[&str] = &[
        "에서는",
        "으로는",
        "에서",
        "에게",
        "으로",
        "에는",
        "까지",
        "부터",
        "처럼",
        "하고",
        "은",
        "는",
        "이",
        "가",
        "을",
        "를",
        "와",
        "과",
        "에",
        "의",
        "도",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| {
            if word.chars().all(char::is_numeric) {
                return None;
            }
            let word = word.to_lowercase();
            let stem = PARTICLES
                .iter()
                .find_map(|suffix| word.strip_suffix(suffix).filter(|s| s.chars().count() >= 2))
                .unwrap_or(&word);
            if stem.chars().count() < 2
                || matches!(
                    stem,
                    "어제"
                        | "오늘"
                        | "함께"
                        | "같이"
                        | "아까"
                        | "장면"
                        | "화면"
                        | "기록"
                        | "수정"
                        | "정정"
                        | "고친"
                        | "부분"
                        | "다시"
                        | "찾아줘"
                        | "보여줘"
                        | "알려줘"
                        | "내가"
                )
            {
                return None;
            }
            Some(stem.to_owned())
        })
        .take(64)
        .collect()
}

pub(super) fn requested_time(query: &str) -> Option<u64> {
    query
        .split(|c: char| !c.is_ascii_digit() && c != ':')
        .find_map(|part| {
            let units = part
                .split(':')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            match units.as_slice() {
                [m, s] if *s < 60 => Some((u64::from(*m) * 60 + u64::from(*s)) * 1000),
                [h, m, s] if *m < 60 && *s < 60 => {
                    Some((u64::from(*h) * 3600 + u64::from(*m) * 60 + u64::from(*s)) * 1000)
                }
                _ => None,
            }
        })
}

fn frame_image(path: &Path, frame: &Frame) -> Option<String> {
    if checked_id(&frame.id).is_err() || frame.file != format!("{}-{}.jpg", frame.at, frame.id) {
        return None;
    }
    let bytes = fs::read(path.join("frames").join(&frame.file)).ok()?;
    (bytes.len() <= 2 * 1024 * 1024)
        .then(|| format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)))
}

fn correction<'a>(record: &'a SavedRecord, scene: &Scene) -> Option<&'a str> {
    record
        .corrections
        .iter()
        .rev()
        .find(|c| c.scene_id == scene.id)
        .map(|c| c.text.as_str())
}

fn scene_at(record: &SavedRecord, at: u64) -> Option<&Scene> {
    record
        .snapshot
        .scenes
        .iter()
        .filter(|s| s.start <= at && at <= s.end)
        .max_by_key(|s| s.start)
}

fn hit(
    record: &SavedRecord,
    scene: Option<&Scene>,
    evidence: Option<&Evidence>,
    kind: &str,
    text: &str,
    at: u64,
    frame_hint: Option<&str>,
) -> MemoryHit {
    let frame = record
        .frames
        .iter()
        .find(|f| Some(f.id.as_str()) == frame_hint)
        .or_else(|| {
            record
                .frames
                .iter()
                .filter(|f| {
                    f.at.abs_diff(at) <= 3000
                        && scene.is_none_or(|s| f.at >= s.start && f.at <= s.end)
                })
                .min_by_key(|f| f.at.abs_diff(at))
        });
    MemoryHit {
        id: record.meta.id.clone(),
        record_id: record.meta.id.clone(),
        conversation_id: record.meta.conversation_id.clone(),
        scene_id: scene.map(|s| s.id.clone()),
        event_id: evidence.and_then(|e| e.id.clone()),
        frame_id: frame.map(|f| f.id.clone()),
        revision: scene.map_or(0, |s| s.revision),
        source: record.meta.source.clone(),
        source_kind: kind.into(),
        at: elapsed(record.meta.started_at, at),
        observed_at: at,
        text: text.chars().take(500).collect(),
        image: None,
        image_at: frame.map(|f| elapsed(record.meta.started_at, f.at)),
        image_at_ms: frame.map(|f| f.at),
    }
}

fn record_hits(record: &SavedRecord, frames: bool) -> Vec<MemoryHit> {
    let mut hits = Vec::new();
    for scene in &record.snapshot.scenes {
        if let Some(text) = correction(record, scene) {
            let last = scene.observations.last();
            hits.push(hit(
                record,
                Some(scene),
                last,
                "correction",
                text,
                last.map_or(scene.start, |e| e.end),
                last.and_then(|e| e.frame_id.as_deref()),
            ));
            continue;
        }
        if !scene.note.is_empty() {
            hits.push(hit(
                record,
                Some(scene),
                None,
                "scene-note",
                &scene.note,
                scene.start,
                None,
            ));
        }
        for e in scene.observations.iter().chain(&scene.dialogue) {
            let at = if e.source == "screen-observation" {
                e.end
            } else {
                e.start
            };
            hits.push(hit(
                record,
                Some(scene),
                Some(e),
                &e.source,
                &e.text,
                at,
                e.frame_id.as_deref(),
            ));
        }
    }
    for e in &record.transcript {
        let scene = scene_at(record, e.start);
        if scene.is_some_and(|s| correction(record, s).is_some()) {
            continue;
        }
        hits.push(hit(
            record,
            scene,
            Some(e),
            "transcript",
            &e.text,
            e.start,
            e.frame_id.as_deref(),
        ));
    }
    if frames {
        for frame in &record.frames {
            let scene = scene_at(record, frame.at);
            if scene.is_some_and(|s| correction(record, s).is_some()) {
                continue;
            }
            hits.push(hit(
                record,
                scene,
                None,
                "frame",
                "보관한 대표 화면",
                frame.at,
                Some(&frame.id),
            ));
        }
    }
    hits
}

fn best_memory(
    base: &Path,
    query: &str,
    selected: Option<&str>,
    from: Option<u64>,
    until: Option<u64>,
    corrected: bool,
) -> Result<Vec<MemoryHit>, String> {
    let query_terms = terms(query);
    let identifiers: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '_'))
        .map(|w| w.trim_matches('.').to_lowercase())
        .filter(|w| {
            w.split_once('.').is_some_and(|(name, extension)| {
                !name.is_empty()
                    && extension.chars().all(|c| c.is_ascii_alphanumeric())
                    && !extension.is_empty()
            })
        })
        .collect();
    let target_time = requested_time(query);
    if query_terms.is_empty() && target_time.is_none() && !corrected && from.is_none() {
        return Ok(vec![]);
    }
    let saved = base.join("saved");
    let paths = match selected {
        Some(id) => vec![saved.join(checked_id(id)?)],
        None => directories(&saved),
    };
    let mut candidates = Vec::new();
    for path in paths {
        let Ok(record) = read_json::<SavedRecord>(&path.join("record.json")) else {
            continue;
        };
        for item in record_hits(&record, target_time.is_some()) {
            if from.is_some_and(|t| item.observed_at < t)
                || until.is_some_and(|t| item.observed_at >= t)
                || (corrected && item.source_kind != "correction")
            {
                continue;
            }
            let content = item.text.to_lowercase();
            if !identifiers.is_empty() && !identifiers.iter().any(|name| content.contains(name)) {
                continue;
            }
            let words = terms(&item.text);
            let score = query_terms.iter().filter(|q| words.contains(q)).count();
            if !query_terms.is_empty() && score == 0 {
                continue;
            }
            let distance = target_time.map(|t| {
                item.observed_at
                    .saturating_sub(record.meta.started_at)
                    .abs_diff(t)
            });
            if distance.is_some_and(|d| d > 3000) {
                continue;
            }
            let frame = record
                .frames
                .iter()
                .find(|f| Some(&f.id) == item.frame_id.as_ref())
                .cloned();
            candidates.push((
                (
                    score,
                    std::cmp::Reverse(distance.unwrap_or(0)),
                    item.source_kind != "frame",
                    item.observed_at,
                ),
                item,
                path.clone(),
                frame,
            ));
        }
    }
    candidates.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
    let mut seen = HashSet::new();
    Ok(candidates
        .into_iter()
        .filter(|(_, h, ..)| seen.insert((h.id.clone(), h.observed_at, h.text.clone())))
        .take(3)
        .map(|(_, mut h, path, frame)| {
            h.image = frame.and_then(|f| frame_image(&path, &f));
            h
        })
        .collect())
}

#[tauri::command]
pub async fn search_session_memory(
    app: AppHandle,
    query: String,
    selected: Option<String>,
    from: Option<u64>,
    until: Option<u64>,
    corrected: Option<bool>,
) -> Result<Vec<MemoryHit>, String> {
    let base = root(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        best_memory(
            &base,
            &query,
            selected.as_deref(),
            from,
            until,
            corrected.unwrap_or(false),
        )
    })
    .await
    .map_err(io_error)?
}

fn resolve(
    base: &Path,
    id: &str,
    scene_id: Option<&str>,
    event_id: Option<&str>,
    frame_id: Option<&str>,
    at: u64,
) -> Result<MemoryHit, String> {
    let path = base.join("saved").join(checked_id(id)?);
    let record: SavedRecord = read_json(&path.join("record.json"))
        .map_err(|_| "저장된 기록을 열 수 없습니다. 삭제 또는 정리 상태를 확인하세요.")?;
    let hits = record_hits(&record, true);
    let scene = scene_id
        .and_then(|id| record.snapshot.scenes.iter().find(|s| s.id == id))
        .or_else(|| scene_at(&record, at));
    let matches_scene =
        |h: &&MemoryHit| scene.is_none_or(|s| h.scene_id.as_deref() == Some(s.id.as_str()));
    let mut item = hits
        .iter()
        .filter(matches_scene)
        .find(|h| scene.is_some() && h.source_kind == "correction")
        .or_else(|| {
            hits.iter()
                .filter(matches_scene)
                .find(|h| event_id.is_some() && h.event_id.as_deref() == event_id)
        })
        .or_else(|| {
            hits.iter()
                .filter(matches_scene)
                .find(|h| h.observed_at == at)
        })
        .or_else(|| {
            hits.iter()
                .filter(matches_scene)
                .find(|h| frame_id.is_some() && h.frame_id.as_deref() == frame_id)
        })
        .ok_or("이 근거는 더 이상 기록에 없습니다.")?
        .clone();
    if let Some(frame) = record
        .frames
        .iter()
        .find(|f| Some(&f.id) == item.frame_id.as_ref())
    {
        item.image = frame_image(&path, frame);
    }
    Ok(item)
}

#[tauri::command]
pub fn open_memory_source(
    app: AppHandle,
    id: String,
    scene_id: Option<String>,
    event_id: Option<String>,
    frame_id: Option<String>,
    at: u64,
) -> Result<MemoryHit, String> {
    resolve(
        &root(&app)?,
        &id,
        scene_id.as_deref(),
        event_id.as_deref(),
        frame_id.as_deref(),
        at,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_scope_requires_relevance_and_sources_follow_corrections() {
        let start = 100_000;
        let base = std::env::temp_dir().join(format!(
            "airi-recall-{}-{}",
            std::process::id(),
            crate::app_audio::current_unix_ms()
        ));
        let path = base.join("saved/doc");
        fs::create_dir_all(path.join("frames")).unwrap();
        let mut record = SavedRecord {
            meta: Metadata {
                id: "doc".into(),
                source: "그래프".into(),
                started_at: start,
                conversation_id: Some("old".into()),
            },
            snapshot: Snapshot {
                scenes: vec![Scene {
                    id: "scene-1".into(),
                    start,
                    end: start + 5000,
                    revision: 1,
                    observations: vec![Evidence {
                        id: Some("event-1".into()),
                        source: "screen-observation".into(),
                        start: start + 1500,
                        end: start + 1500,
                        text: "기울기가 증가했다".into(),
                        frame_id: Some("shot".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
            frames: vec![Frame {
                id: "shot".into(),
                at: start + 1000,
                file: format!("{}-shot.jpg", start + 1000),
            }],
            transcript: vec![],
            summary: String::new(),
            corrections: vec![],
        };
        fs::write(path.join("frames").join(&record.frames[0].file), [1, 2, 3]).unwrap();
        write_json(&path.join("record.json"), &record).unwrap();
        let search = |q, selected| best_memory(&base, q, selected, None, None, false).unwrap();
        assert!(search("삼엽충", Some("doc")).is_empty());
        let h = search("기울기는?", None).pop().unwrap();
        assert_eq!(h.conversation_id.as_deref(), Some("old"));
        assert_ne!(h.observed_at, h.image_at_ms.unwrap());
        assert!(h.image.is_some());
        assert!(!search("0:01", Some("doc")).is_empty());
        record.snapshot.scenes[0].revision += 1;
        record.corrections.push(Correction {
            scene_id: "scene-1".into(),
            text: "수평선".into(),
        });
        write_json(&path.join("record.json"), &record).unwrap();
        assert!(search("기울기는?", None).is_empty());
        let current = resolve(
            &base,
            "doc",
            h.scene_id.as_deref(),
            h.event_id.as_deref(),
            None,
            h.observed_at,
        )
        .unwrap();
        assert_eq!((current.revision, current.text.as_str()), (2, "수평선"));
        assert!(
            best_memory(&base, "정정", None, Some(0), Some(start + 4000), true)
                .unwrap()
                .len()
                == 1
        );
        fs::remove_dir_all(&base).unwrap();
        assert!(resolve(&base, "doc", None, None, None, start).is_err());
        assert!(search("수평선", None).is_empty());
    }
}
