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
    pub content_format: String,
}

#[derive(Default)]
pub struct OsSensingState {
    /// Last URL seen per HWND with timestamp so UIA refreshes every 1.5s for instant episode-switch detection.
    url_cache: Mutex<HashMap<usize, (u64, String)>>,
}

impl OsSensingState {
    pub fn clear_cursors(&self) {
        self.url_cache.lock().unwrap().clear();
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

/// Extrapolate Windows SMTC timeline position using `LastUpdatedTime` (100ns ticks since 1601-01-01)
/// because Chromium browsers only push SMTC timeline updates on play/pause/seek.
pub fn extrapolate_smtc_position_ms(
    raw_pos_ms: u64,
    duration_ms: u64,
    last_updated_100ns: i64,
    now_unix_ms: u64,
    is_playing: bool,
) -> u64 {
    if !is_playing || last_updated_100ns <= 0 {
        return raw_pos_ms;
    }
    let now_100ns = (now_unix_ms.saturating_add(11_644_473_600_000) as i64).saturating_mul(10_000);
    let elapsed_ms = (now_100ns.saturating_sub(last_updated_100ns).max(0) / 10_000) as u64;
    // Guard against stale/uninitialized SMTC timestamps
    let bounded_elapsed = elapsed_ms.min(6 * 3600 * 1000);
    let extrapolated = raw_pos_ms.saturating_add(bounded_elapsed);
    if duration_ms > 0 {
        extrapolated.min(duration_ms)
    } else {
        extrapolated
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
fn read_windows_smtc_blocking(now_unix_ms: u64) -> SmtcRaw {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    };

    let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
        return SmtcRaw::default();
    };
    let Ok(manager) = op.join() else {
        return SmtcRaw::default();
    };
    let session = manager.GetCurrentSession().ok().or_else(|| {
        let list = manager.GetSessions().ok()?;
        let count = list.Size().ok()?;
        for i in 0..count {
            if let Ok(s) = list.GetAt(i) {
                return Some(s);
            }
        }
        None
    });
    let Some(session) = session else {
        return SmtcRaw::default();
    };
    let app_id = session
        .SourceAppUserModelId()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let playback_status = session
        .GetPlaybackInfo()
        .ok()
        .and_then(|info| info.PlaybackStatus().ok())
        .map(|st| match st {
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => "playing",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => "paused",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped => "stopped",
            _ => "unknown",
        })
        .unwrap_or("unknown")
        .to_string();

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
            let pos = extrapolate_smtc_position_ms(
                raw_pos,
                end,
                updated_100ns,
                now_unix_ms,
                is_playing,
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
    let (cached_url, cache_stale) = {
        let map = os_state.url_cache.lock().unwrap();
        match map.get(&window) {
            Some((ts, u)) => (Some(u.clone()), now_ms.saturating_sub(*ts) >= 1_500),
            None => (None, true),
        }
    };
    let need_uia = window != 0 && cache_stale;
    let (smtc, fetched_url) = tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        let smtc = read_windows_smtc_blocking(now_ms);
        #[cfg(not(windows))]
        let smtc = SmtcRaw::default();

        #[cfg(windows)]
        let u = if need_uia {
            read_browser_url_uia_blocking(window)
        } else {
            None
        };
        #[cfg(not(windows))]
        let u: Option<String> = None;

        (smtc, u)
    })
    .await
    .map_err(|e| e.to_string())?;

    let url = if let Some(u) = fetched_url {
        let mut map = os_state.url_cache.lock().unwrap();
        if map.len() > 24 {
            map.clear();
        }
        map.insert(window, (now_ms, u.clone()));
        u
    } else {
        if need_uia {
            let mut map = os_state.url_cache.lock().unwrap();
            if let Some(prev) = cached_url.clone() {
                map.insert(window, (now_ms, prev));
            }
        }
        cached_url.unwrap_or_default()
    };

    let (video_id, _) = parse_youtube_url(&url).unwrap_or_default();
    let effective_title = if !smtc.title.is_empty() {
        smtc.title.clone()
    } else {
        window_title.clone()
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
}
