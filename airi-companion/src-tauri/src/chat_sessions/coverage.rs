use super::{directory, path, read, write_json, AppState};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::Path,
    sync::{Arc, Mutex},
};
use tauri::State;

const MINUTE: u64 = 60_000;
const SLOTS: usize = 240;

#[derive(Default)]
pub struct CoverageFiles(Arc<Mutex<()>>);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CoverageBlock {
    scope_id: String,
    share_id: String,
    source: String,
    start: u64,
    minute: u64,
    through: u64,
    closed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_capture_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_observation_at: Option<u64>,
    slots: Vec<u8>,
}

fn check_id(id: &str) -> Result<(), String> {
    if super::events::valid_id(id) {
        Ok(())
    } else {
        Err("잘못된 공유 범위 ID입니다.".into())
    }
}

impl CoverageBlock {
    fn validate(&self) -> Result<(), String> {
        check_id(&self.scope_id)?;
        check_id(&self.share_id)?;
        if self.slots.len() != SLOTS
            || self.slots.iter().any(|b| *b > 63)
            || self.minute % MINUTE != 0
            || self.through < self.start
            || self.through < self.minute
            || self.through - self.minute >= MINUTE
            || [self.last_capture_at, self.last_observation_at]
                .into_iter()
                .flatten()
                .any(|at| at < self.start || at > self.through)
            || self.source.chars().count() > 180
        {
            return Err("잘못된 관찰 범위 기록입니다.".into());
        }
        Ok(())
    }

    fn merge(&mut self, other: &Self) -> Result<(), String> {
        if self.start != other.start
            || self.source != other.source
            || self.scope_id != other.scope_id
            || self.share_id != other.share_id
            || self.minute != other.minute
        {
            return Err("관찰 범위가 달라졌습니다.".into());
        }
        self.through = self.through.max(other.through);
        self.closed |= other.closed;
        self.last_capture_at = self.last_capture_at.max(other.last_capture_at);
        self.last_observation_at = self.last_observation_at.max(other.last_observation_at);
        for (ours, theirs) in self.slots.iter_mut().zip(&other.slots) {
            *ours |= theirs;
        }
        Ok(())
    }
}

fn store(root: &Path, session: &str, updates: Vec<CoverageBlock>) -> Result<(), String> {
    if !path(root, session)?.is_file() {
        return Err("대화 세션을 찾을 수 없습니다.".into());
    }
    if updates.len() > 8 {
        return Err("관찰 범위 저장 단위가 너무 큽니다.".into());
    }
    for block in &updates {
        block.validate()?;
    }
    for mut block in updates {
        let dir = root
            .join(format!("coverage-{session}"))
            .join(format!("share-{}", block.share_id));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let file = dir.join(format!("{}-{}.json", block.scope_id, block.minute));
        if let Some(old) = read::<CoverageBlock>(&file)? {
            old.validate()?;
            block.merge(&old)?;
        }
        write_json(&file, &block)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn save_observation_coverage(
    state: State<'_, AppState>,
    files: State<'_, CoverageFiles>,
    session_id: String,
    updates: Vec<CoverageBlock>,
) -> Result<(), String> {
    let root = directory(&state);
    let lock = files.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock.lock().map_err(|e| e.to_string())?;
        store(&root, &session_id, updates)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn load_observation_coverage(
    state: State<'_, AppState>,
    files: State<'_, CoverageFiles>,
    session_id: String,
    share_id: Option<String>,
    recent_only: Option<bool>,
) -> Result<Vec<CoverageBlock>, String> {
    let root = directory(&state);
    let lock = files.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock.lock().map_err(|e| e.to_string())?;
        if !path(&root, &session_id)?.is_file() {
            return Err("대화 세션을 찾을 수 없습니다.".into());
        }
        let dir = root.join(format!("coverage-{session_id}"));
        let directories = if let Some(id) = share_id {
            check_id(&id)?;
            vec![dir.join(format!("share-{id}"))]
        } else {
            match fs::read_dir(dir) {
                Ok(entries) => entries
                    .map(|e| e.map(|v| v.path()))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e.to_string()),
            }
        };
        let mut paths = Vec::new();
        for directory in directories {
            let entries = match fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
            };
            for entry in entries {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.extension().and_then(|v| v.to_str()) != Some("json") {
                    continue;
                }
                if let Some(at) = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .and_then(|v| v.rsplit_once('-'))
                    .and_then(|(_, n)| n.parse::<u64>().ok())
                {
                    paths.push((at, path));
                }
            }
        }
        let latest = paths.iter().map(|(at, _)| *at).max().unwrap_or(0);
        let mut result = Vec::new();
        for (at, path) in paths {
            if recent_only.unwrap_or(false) && at < latest.saturating_sub(2 * MINUTE) {
                continue;
            }
            if let Some(block) = read::<CoverageBlock>(&path)? {
                block.validate()?;
                result.push(block);
            }
        }
        result.sort_by_key(|b| (b.start, b.minute));
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> CoverageBlock {
        CoverageBlock {
            scope_id: "crop-1".into(),
            share_id: "share-1".into(),
            source: "Chrome".into(),
            start: 120000,
            minute: 120000,
            through: 121000,
            closed: false,
            last_capture_at: Some(120900),
            last_observation_at: None,
            slots: vec![0; SLOTS],
        }
    }

    #[test]
    fn a_retried_checkpoint_keeps_newer_samples_and_the_closed_boundary() {
        let mut old = block();
        old.slots[0] = 1;
        let mut new = block();
        new.through = 123000;
        new.closed = true;
        new.last_observation_at = Some(122000);
        new.slots[0] = 2;
        new.slots[8] = 1;
        old.merge(&new).unwrap();
        old.merge(&new).unwrap();
        assert_eq!((old.slots[0], old.slots[8]), (3, 1));
        assert_eq!(old.last_observation_at, Some(122000));
        assert!(old.closed && old.through == 123000);
        new.source = "other".into();
        assert!(old.merge(&new).is_err());
    }

    #[test]
    fn invalid_ids_bounds_and_unknown_bits_are_rejected() {
        let mut v = block();
        assert!(v.validate().is_ok());
        v.scope_id = "../escape".into();
        assert!(v.validate().is_err());
        v = block();
        v.slots[2] = 64;
        assert!(v.validate().is_err());
        v = block();
        v.last_capture_at = Some(v.through + 1);
        assert!(v.validate().is_err());
    }
}
