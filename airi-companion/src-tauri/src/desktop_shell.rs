use crate::AppState;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{fs, io::ErrorKind, sync::Mutex};

const MAX_AVATAR_BYTES: usize = 384 * 1024;
static AVATAR_FILE: Mutex<()> = Mutex::new(());

fn valid_avatar(png: &[u8]) -> bool {
    if png.len() < 45
        || png.len() > MAX_AVATAR_BYTES
        || !png.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
    {
        return false;
    }
    let dimension = |i| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
    (1..=256).contains(&dimension(16))
        && (1..=256).contains(&dimension(20))
        && png.ends_with(b"\x00\x00\x00\x00IEND\xaeB`\x82")
}

#[tauri::command]
pub fn get_responder_avatar(state: tauri::State<'_, AppState>) -> Result<Option<String>, String> {
    let _guard = AVATAR_FILE.lock().unwrap();
    let path = state.settings_path.with_file_name("responder-avatar.png");
    match fs::read(path) {
        Ok(bytes) if valid_avatar(&bytes) => Ok(Some(format!(
            "data:image/png;base64,{}",
            STANDARD.encode(bytes)
        ))),
        Ok(_) => Err("저장된 프로필 이미지를 읽을 수 없습니다.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
pub fn set_responder_avatar(
    state: tauri::State<'_, AppState>,
    image: Option<String>,
) -> Result<(), String> {
    let _guard = AVATAR_FILE.lock().unwrap();
    let path = state.settings_path.with_file_name("responder-avatar.png");
    if let Some(image) = image {
        let data = image
            .strip_prefix("data:image/png;base64,")
            .filter(|s| s.len() <= MAX_AVATAR_BYTES * 4 / 3 + 4)
            .ok_or("올바른 프로필 이미지가 필요합니다.")?;
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| "이미지를 읽을 수 없습니다.")?;
        if !valid_avatar(&bytes) {
            return Err("256픽셀 이하의 PNG 프로필 이미지가 필요합니다.".into());
        }
        fs::create_dir_all(path.parent().ok_or("설정 폴더가 없습니다.")?)
            .map_err(|e| e.to_string())?;
        fs::write(&path, &bytes).map_err(|e| e.to_string())
    } else {
        match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}
