use crate::AppState;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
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

#[derive(Deserialize)]
pub struct Surface {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    radius: i32,
}

// The WebView occupies one native window. Restrict the window itself to the
// visible panels so desktop clicks in the large empty area reach the app below.
#[tauri::command]
pub fn set_companion_surfaces(window: tauri::Window, surfaces: Vec<Surface>) -> Result<(), String> {
    if window.label() != "main" || surfaces.len() > 12 {
        return Err("잘못된 창 영역입니다.".into());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{POINT, RECT},
            Graphics::Gdi::{
                ClientToScreen, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject,
                SetWindowRgn, RGN_ERROR, RGN_OR,
            },
            UI::WindowsAndMessaging::GetWindowRect,
        };
        let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as _;
        unsafe {
            if surfaces.is_empty() {
                return if SetWindowRgn(hwnd, std::ptr::null_mut(), 1) != 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error().to_string())
                };
            }
            let mut origin = POINT { x: 0, y: 0 };
            let mut window_rect: RECT = std::mem::zeroed();
            if ClientToScreen(hwnd, &mut origin) == 0 || GetWindowRect(hwnd, &mut window_rect) == 0
            {
                return Err("창 좌표를 가져올 수 없습니다.".into());
            }
            let dx = origin.x - window_rect.left;
            let dy = origin.y - window_rect.top;
            let union = CreateRectRgn(0, 0, 0, 0);
            if union.is_null() {
                return Err("창 영역을 생성하지 못했습니다.".into());
            }
            let mut applied = false;
            for r in &surfaces {
                if r.width <= 0 || r.height <= 0 {
                    continue;
                }
                let x = r.x.clamp(-32000, 32000) + dx;
                let y = r.y.clamp(-32000, 32000) + dy;
                let radius = r.radius.clamp(0, 120) * 2;
                let region = CreateRoundRectRgn(
                    x,
                    y,
                    x + r.width.min(32000) + 1,
                    y + r.height.min(32000) + 1,
                    radius,
                    radius,
                );
                if region.is_null() {
                    DeleteObject(union);
                    return Err("창 영역을 생성하지 못했습니다.".into());
                }
                let combined = CombineRgn(union, union, region, RGN_OR);
                DeleteObject(region);
                if combined == RGN_ERROR {
                    DeleteObject(union);
                    return Err("창 영역을 합치지 못했습니다.".into());
                }
                applied = true;
            }
            if !applied || SetWindowRgn(hwnd, union, 1) == 0 {
                DeleteObject(union);
                return Err("창 영역을 적용하지 못했습니다.".into());
            }
            // Windows owns the region after a successful SetWindowRgn.
        }
    }
    Ok(())
}
