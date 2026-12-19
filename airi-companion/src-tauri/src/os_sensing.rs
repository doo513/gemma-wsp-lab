//! Zero-VRAM OS & Media Sensing Core (Windows SMTC + UI Automation Media-Switch Detection).
//!
//! Pure platform-agnostic metadata only (zero YouTube HTML/timedtext scraping):
//! detects active playback title, artist, play/pause state, real-time extrapolated position,
//! and URL/video switches so media changes immediately trigger Barge-in abort & episode boundaries.

use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Mutex};
use tauri::State;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MediaSnapshot {
    pub active: bool,
    pub title: String,
    pub artist: String,
    pub app_id: String,
    /// "playing" | "paused" | "stopped" | "unknown"
    pub playback_status: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub url: String,
    pub video_id: String,
    #[serde(default)]
    pub is_shorts: bool,
    pub content_format: String,
}

#[derive(Default)]
pub struct OsSensingState {
    /// Last (timestamp, URL, window_title, smtc_title) seen per HWND;
    /// refreshes UIA on window/SMTC title change or every 8s.
    url_cache: Mutex<HashMap<usize, (u64, String, String, String)>>,
    /// Cached executable stem per HWND so `OpenProcess`/`QueryFullProcessImageNameW` runs once per window.
    exe_cache: Mutex<HashMap<usize, String>>,
}

impl OsSensingState {
    pub fn clear_cursors(&self) {
        self.url_cache.lock().unwrap().clear();
        self.exe_cache.lock().unwrap().clear();
    }
}

/// Extract 11-char YouTube video ID strictly for media-switch detection (NO HTML/caption scraping).
pub fn parse_youtube_url(raw: &str) -> Option<(String, bool)> {
    let url = raw.trim();
    if url.is_empty() {
        return None;
    }
    let normalized = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    let parsed = reqwest::Url::parse(&normalized).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let is_yt = host == "youtu.be"
        || host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com";
    if !is_yt {
        return None;
    }
    if host == "youtu.be" {
        let id = parsed.path().trim_matches('/').split('/').next()?;
        return valid_yt_id(id).then(|| (id.to_string(), false));
    }
    let path = parsed.path();
    if let Some(rest) = path.strip_prefix("/shorts/") {
        let id = rest.split(['/', '?', '#']).next()?;
        return valid_yt_id(id).then(|| (id.to_string(), true));
    }
    if path.starts_with("/watch") {
        for (k, v) in parsed.query_pairs() {
            if k == "v" && valid_yt_id(&v) {
                return Some((v.into_owned(), false));
            }
        }
    }
    if let Some(rest) = path.strip_prefix("/live/") {
        let id = rest.split(['/', '?', '#']).next()?;
        return valid_yt_id(id).then(|| (id.to_string(), false));
    }
    None
}

fn valid_yt_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Neutral content classification: universal screen/media companion without platform hardcoding.
pub fn classify_content_format(_url: &str, _title: &str, _duration_ms: u64) -> String {
    "general".to_string()
}

pub fn extrapolate_smtc_position_ms_with_rate(
    raw_pos_ms: u64,
    duration_ms: u64,
    last_updated_100ns: i64,
    now_unix_ms: u64,
    is_playing: bool,
    playback_rate: f64,
) -> u64 {
    if !is_playing || last_updated_100ns <= 0 {
        return raw_pos_ms;
    }
    let now_100ns = (now_unix_ms.saturating_add(11_644_473_600_000) as i64).saturating_mul(10_000);
    let elapsed_ms = (now_100ns.saturating_sub(last_updated_100ns).max(0) / 10_000) as u64;
    let rate = if playback_rate.is_finite() {
        playback_rate.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let scaled_elapsed = ((elapsed_ms.min(6 * 3600 * 1000) as f64) * rate).round() as u64;
    let extrapolated = raw_pos_ms.saturating_add(scaled_elapsed);
    if duration_ms > 0 {
        extrapolated.min(duration_ms)
    } else {
        extrapolated
    }
}

/// Extrapolate Windows SMTC timeline position using `LastUpdatedTime` (100ns ticks since 1601-01-01)
/// because Chromium browsers only push SMTC timeline updates on play/pause/seek.
#[cfg(test)]
pub fn extrapolate_smtc_position_ms(
    raw_pos_ms: u64,
    duration_ms: u64,
    last_updated_100ns: i64,
    now_unix_ms: u64,
    is_playing: bool,
) -> u64 {
    extrapolate_smtc_position_ms_with_rate(
        raw_pos_ms,
        duration_ms,
        last_updated_100ns,
        now_unix_ms,
        is_playing,
        1.0,
    )
}

/// Matches a Windows SMTC `SourceAppUserModelId` against the shared window's lowercase `.exe` stem
/// so background music players (e.g. Spotify) never hijack non-media or other-browser episodes.
pub fn smtc_app_matches_exe(app_id: &str, exe_stem: &str) -> bool {
    let a = app_id.trim().to_ascii_lowercase();
    let e = exe_stem.trim().to_ascii_lowercase();
    if a.is_empty() || e.is_empty() {
        return false;
    }
    let a_norm = a.strip_suffix(".exe").unwrap_or(&a);
    let e_norm = e.strip_suffix(".exe").unwrap_or(&e);
    if a_norm == e_norm || (e_norm.len() >= 3 && a_norm.contains(e_norm)) {
        return true;
    }
    match e_norm {
        "chrome" => a.contains("chrome"),
        "msedge" => a.contains("msedge") || a.contains("microsoftedge"),
        "brave" => a.contains("brave"),
        "firefox" => a.contains("firefox") || a.contains("308046b0af4a39cb"),
        "whale" => a.contains("whale"),
        "opera" => a.contains("opera"),
        "vivaldi" => a.contains("vivaldi"),
        "vlc" => a.contains("vlc"),
        s if s.starts_with("potplayer") => a.contains("potplayer"),
        _ => false,
    }
}

#[cfg(windows)]
fn read_window_title_blocking(window: usize) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::GetWindowTextW,
    };
    if window == 0 {
        return None;
    }
    let hwnd = window as HWND;
    unsafe {
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let t = String::from_utf16_lossy(&buf[..len as usize])
                .trim()
                .to_string();
            (!t.is_empty()).then_some(t)
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn read_window_exe_blocking(window: usize) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND},
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    };
    if window == 0 {
        return None;
    }
    let hwnd = window as HWND;
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            None
        } else {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                None
            } else {
                let mut path_buf = [0u16; 512];
                let mut size = path_buf.len() as u32;
                let ok = QueryFullProcessImageNameW(handle, 0, path_buf.as_mut_ptr(), &mut size);
                CloseHandle(handle);
                if ok != 0 && size > 0 {
                    let full = String::from_utf16_lossy(&path_buf[..size as usize]);
                    std::path::Path::new(&full)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(windows)]
#[derive(Default)]
struct SmtcRaw {
    active: bool,
    title: String,
    artist: String,
    app_id: String,
    playback_status: String,
    position_ms: u64,
    duration_ms: u64,
}

#[cfg(windows)]
fn read_windows_smtc_blocking(
    now_unix_ms: u64,
    target_exe: Option<&str>,
    window_title_hint: &str,
) -> SmtcRaw {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    };

    let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
        return SmtcRaw {
            playback_status: "unknown".into(),
            ..SmtcRaw::default()
        };
    };
    let Ok(manager) = op.join() else {
        return SmtcRaw {
            playback_status: "unknown".into(),
            ..SmtcRaw::default()
        };
    };
    let hint_low = window_title_hint.trim().to_ascii_lowercase();
    let mut chosen_session = None;
    let mut best_score = 0u8;
    if let Ok(list) = manager.GetSessions() {
        if let Ok(count) = list.Size() {
            for i in 0..count {
                if let Ok(s) = list.GetAt(i) {
                    if let Some(exe) = target_exe {
                        let sid = s
                            .SourceAppUserModelId()
                            .map(|id| id.to_string_lossy())
                            .unwrap_or_default();
                        if !smtc_app_matches_exe(&sid, exe) {
                            continue;
                        }
                    }
                    let is_playing = s
                        .GetPlaybackInfo()
                        .ok()
                        .and_then(|info| info.PlaybackStatus().ok())
                        .is_some_and(|st| {
                            st == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                        });
                    let title_matches = if !hint_low.is_empty() {
                        s.TryGetMediaPropertiesAsync()
                            .ok()
                            .and_then(|op| op.join().ok())
                            .and_then(|p| p.Title().ok())
                            .map(|t| {
                                let tl = t.to_string_lossy().trim().to_ascii_lowercase();
                                !tl.is_empty() && (hint_low.contains(&tl) || tl.contains(&hint_low))
                            })
                            .unwrap_or(false)
                    } else {
                        false
                    };
                    // Score priority: title+playing (4) > title+paused (3) > other playing (2) > other paused (1)
                    let score = match (title_matches, is_playing) {
                        (true, true) => 4,
                        (true, false) => 3,
                        (false, true) => 2,
                        (false, false) => 1,
                    };
                    if score > best_score {
                        best_score = score;
                        chosen_session = Some(s);
                        if score == 4 {
                            break;
                        }
                    }
                }
            }
        }
    }
    // Only fall back to global CurrentSession when no target HWND/process was identified.
    let session = if target_exe.is_some() {
        chosen_session
    } else {
        chosen_session.or_else(|| manager.GetCurrentSession().ok())
    };
    let Some(session) = session else {
        return SmtcRaw {
            playback_status: "unknown".into(),
            ..SmtcRaw::default()
        };
    };
    let app_id = session
        .SourceAppUserModelId()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let playback_info = session.GetPlaybackInfo().ok();
    let playback_status = playback_info
        .as_ref()
        .and_then(|info| info.PlaybackStatus().ok())
        .map(|st| match st {
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => "playing",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => "paused",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped => "stopped",
            _ => "unknown",
        })
        .unwrap_or("unknown")
        .to_string();
    let playback_rate = playback_info
        .as_ref()
        .and_then(|info| info.PlaybackRate().ok())
        .and_then(|r| r.Value().ok())
        .unwrap_or(1.0);

    let (title, artist) = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.join().ok())
        .map(|props| {
            let t = props
                .Title()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let a = props
                .Artist()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            (t.trim().to_string(), a.trim().to_string())
        })
        .unwrap_or_default();

    let is_playing = playback_status == "playing";
    let (position_ms, duration_ms) = session
        .GetTimelineProperties()
        .ok()
        .map(|tl| {
            let raw_pos = tl
                .Position()
                .map(|d| (d.Duration.max(0) / 10_000) as u64)
                .unwrap_or(0);
            let end = tl
                .EndTime()
                .map(|d| (d.Duration.max(0) / 10_000) as u64)
                .unwrap_or(0);
            let updated_100ns = tl
                .LastUpdatedTime()
                .map(|dt| dt.UniversalTime)
                .unwrap_or(0);
            let pos = extrapolate_smtc_position_ms_with_rate(
                raw_pos,
                end,
                updated_100ns,
                now_unix_ms,
                is_playing,
                playback_rate,
            );
            (pos, end)
        })
        .unwrap_or((0, 0));

    SmtcRaw {
        active: !title.is_empty() || is_playing,
        title,
        artist,
        app_id,
        playback_status,
        position_ms,
        duration_ms,
    }
}

#[cfg(windows)]
fn read_browser_url_uia_blocking(window: usize) -> Option<String> {
    use windows::Win32::{
        Foundation::HWND,
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
            Variant::VARIANT,
        },
        UI::Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationValuePattern, TreeScope_Descendants,
            UIA_ControlTypePropertyId, UIA_EditControlTypeId, UIA_ValuePatternId,
        },
    };

    if window == 0 {
        return None;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()?;
        let root = uia.ElementFromHandle(HWND(window as *mut _)).ok()?;
        let cond = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )
            .ok()?;
        let elems = root.FindAll(TreeScope_Descendants, &cond).ok()?;
        let len = elems.Length().ok()?.min(16);
        for i in 0..len {
            let Ok(el) = elems.GetElement(i) else {
                continue;
            };
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            else {
                continue;
            };
            let Ok(val) = pat.CurrentValue() else {
                continue;
            };
            let s = val.to_string().trim().to_string();
            if s.contains("youtube.com/")
                || s.contains("youtu.be/")
                || s.starts_with("http://")
                || s.starts_with("https://")
                || s.contains(".com/")
                || s.contains(".kr/")
            {
                return Some(s);
            }
        }
    }
    None
}

#[tauri::command]
pub async fn poll_os_media_state(
    window: usize,
    window_title: String,
    os_state: State<'_, OsSensingState>,
) -> Result<MediaSnapshot, String> {
    let now_ms = crate::app_audio::current_unix_ms();
    let cached_entry = {
        let map = os_state.url_cache.lock().unwrap();
        map.get(&window).cloned()
    };
    let cached_exe = {
        let map = os_state.exe_cache.lock().unwrap();
        map.get(&window).cloned()
    };
    let fallback_title = window_title.clone();
    let (smtc, live_title, fetched_url, fetched_exe, need_uia, title_changed) = tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        let hwnd_title = read_window_title_blocking(window);
        #[cfg(not(windows))]
        let hwnd_title: Option<String> = None;

        #[cfg(windows)]
        let (exe_stem, new_exe) = match cached_exe {
            Some(exe) => (Some(exe), None),
            None => {
                let resolved = read_window_exe_blocking(window);
                (resolved.clone(), resolved)
            }
        };
        #[cfg(not(windows))]
        let (exe_stem, new_exe): (Option<String>, Option<String>) = (None, None);

        let live_title = hwnd_title.unwrap_or(fallback_title);

        #[cfg(windows)]
        let smtc = read_windows_smtc_blocking(now_ms, exe_stem.as_deref(), &live_title);
        #[cfg(not(windows))]
        let smtc = SmtcRaw::default();

        let (title_changed, cache_stale) = match &cached_entry {
            Some((ts, _, prev_win, prev_smtc)) => {
                let win_changed = prev_win != &live_title;
                let smtc_changed = !smtc.title.is_empty() && prev_smtc != &smtc.title;
                let t_changed = win_changed || smtc_changed;
                (t_changed, t_changed || now_ms.saturating_sub(*ts) >= 8_000)
            }
            None => (false, true),
        };
        let need_uia = window != 0 && cache_stale;

        #[cfg(windows)]
        let u = if need_uia {
            read_browser_url_uia_blocking(window)
        } else {
            None
        };
        #[cfg(not(windows))]
        let u: Option<String> = None;

        (smtc, live_title, u, new_exe, need_uia, title_changed)
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(exe) = fetched_exe {
        let mut map = os_state.exe_cache.lock().unwrap();
        if map.len() > 24 {
            map.clear();
        }
        map.insert(window, exe);
    }

    let url = if let Some(u) = fetched_url {
        let mut map = os_state.url_cache.lock().unwrap();
        if map.len() > 24 {
            map.clear();
        }
        map.insert(window, (now_ms, u.clone(), live_title.clone(), smtc.title.clone()));
        u
    } else if need_uia {
        let mut map = os_state.url_cache.lock().unwrap();
        if title_changed {
            // Never permanently re-cache an old URL under a new window/SMTC title!
            map.remove(&window);
            String::new()
        } else if let Some((_, prev, _, _)) = map.get(&window).cloned() {
            // Same title (e.g. fullscreen F11 hiding omnibox on the same video): keep prev URL.
            map.insert(window, (now_ms, prev.clone(), live_title.clone(), smtc.title.clone()));
            prev
        } else {
            // Cache negative UIA lookup with current timestamp so non-browser/fullscreen apps
            // respect the 8s throttle instead of scanning the full UIA tree every 1.35s!
            map.insert(window, (now_ms, String::new(), live_title.clone(), smtc.title.clone()));
            String::new()
        }
    } else {
        os_state
            .url_cache
            .lock()
            .unwrap()
            .get(&window)
            .map(|(_, u, _, _)| u.clone())
            .unwrap_or_default()
    };

    let (video_id, is_shorts) = parse_youtube_url(&url).unwrap_or_default();
    let effective_title = if !smtc.title.is_empty() {
        smtc.title.clone()
    } else {
        live_title
    };
    let content_format = classify_content_format(&url, &effective_title, smtc.duration_ms);

    Ok(MediaSnapshot {
        active: smtc.active || !video_id.is_empty(),
        title: effective_title,
        artist: smtc.artist,
        app_id: smtc.app_id,
        playback_status: smtc.playback_status,
        position_ms: smtc.position_ms,
        duration_ms: smtc.duration_ms,
        url,
        video_id,
        is_shorts,
        content_format,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_watch_shorts_and_shortlinks() {
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/watch?v=vZERauitL0M&t=12s"),
            Some(("vZERauitL0M".into(), false))
        );
        assert_eq!(
            parse_youtube_url("youtube.com/shorts/AbC123_-XyZ?feature=share"),
            Some(("AbC123_-XyZ".into(), true))
        );
        assert_eq!(
            parse_youtube_url("https://youtu.be/vZERauitL0M"),
            Some(("vZERauitL0M".into(), false))
        );
        assert_eq!(parse_youtube_url("https://example.com/article"), None);
    }

    #[test]
    fn extrapolates_smtc_playback_position_while_playing() {
        let now_unix_ms = 1_750_000_025_000u64;
        let updated_unix_ms = 1_750_000_000_000u64;
        let updated_100ns = (updated_unix_ms + 11_644_473_600_000) as i64 * 10_000;
        assert_eq!(
            extrapolate_smtc_position_ms(10_000, 120_000, updated_100ns, now_unix_ms, true),
            35_000
        );
        assert_eq!(
            extrapolate_smtc_position_ms(10_000, 120_000, updated_100ns, now_unix_ms, false),
            10_000
        );
    }

    #[test]
    fn uses_universal_general_format_without_platform_hardcoding() {
        assert_eq!(
            classify_content_format("youtube.com/shorts/12345678901", "재밌는 영상", 45_000),
            "general"
        );
        assert_eq!(
            classify_content_format("https://www.instagram.com/reels/C8AbCdEf123/", "Instagram", 0),
            "general"
        );
        assert_eq!(
            classify_content_format("youtube.com/watch?v=12345678901", "애니메이션 1화", 1_440_000),
            "general"
        );
    }

    #[test]
    fn scopes_smtc_sessions_to_shared_process_executable() {
        assert!(smtc_app_matches_exe("chrome.exe", "chrome"));
        assert!(smtc_app_matches_exe("MSEdge", "msedge"));
        assert!(smtc_app_matches_exe("308046B0AF4A39CB", "firefox"));
        assert!(smtc_app_matches_exe("PotPlayerMini64.exe", "potplayermini64"));
        assert!(!smtc_app_matches_exe("Spotify.exe", "chrome"));
        assert!(!smtc_app_matches_exe("Spotify.exe", "code"));
        assert!(!smtc_app_matches_exe("Spotify.exe", "discord"));
    }
}
