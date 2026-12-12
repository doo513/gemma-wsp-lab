//! Zero-VRAM OS & Media Sensing Core (Windows SMTC + UI Automation + YouTube TimedText Captions).
//!
//! Replaces pixel-level VLM title/subtitle guessing with deterministic OS metadata and
//! playback-synchronized official/auto captions (strictly spoiler-free: clamped to position_ms).

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Mutex, time::Duration};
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
    /// "youtube_shorts" | "youtube_long" | "lecture" | "general"
    pub content_format: String,
    pub caption_available: bool,
    pub new_captions: Vec<CaptionCue>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptionCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Default)]
pub struct OsSensingState {
    /// Cached caption tracks keyed by YouTube video_id. `None` value = already attempted, unavailable.
    captions: Mutex<HashMap<String, Option<Vec<CaptionCue>>>>,
    /// Last URL seen per HWND with timestamp so UIA refreshes every 1.5s even when tab title stays identical (Instagram Reels / TikTok!).
    url_cache: Mutex<HashMap<usize, (u64, String)>>,
    /// Watermark of last delivered caption end_ms per video_id.
    caption_cursor: Mutex<HashMap<String, u64>>,
}

impl OsSensingState {
    pub fn reset_cursor(&self, video_id: &str) {
        self.caption_cursor.lock().unwrap().remove(video_id);
    }

    pub fn clear_cursors(&self) {
        self.caption_cursor.lock().unwrap().clear();
    }
}

/// Extract 11-char YouTube video ID and whether it is a Shorts URL.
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

/// Extract platform video ID for YouTube Watch/Shorts, Instagram Reels/Posts, and TikTok videos.
/// Returns `(video_id, is_short_form, is_youtube)`.
pub fn parse_platform_media_url(raw: &str) -> Option<(String, bool, bool)> {
    if let Some((yt_id, is_shorts)) = parse_youtube_url(raw) {
        return Some((yt_id, is_shorts, true));
    }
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
    let path = parsed.path();

    if host == "instagram.com" || host.ends_with(".instagram.com") {
        for prefix in ["/reels/", "/reel/", "/p/"] {
            if let Some(rest) = path.strip_prefix(prefix) {
                let id = rest.split(['/', '?', '#']).next().unwrap_or("");
                if id.len() >= 5
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Some((format!("ig:{id}"), true, false));
                }
            }
        }
        if path.starts_with("/reels") {
            return Some(("ig:reels-feed".into(), true, false));
        }
    }

    if host == "tiktok.com" || host.ends_with(".tiktok.com") {
        if let Some(pos) = path.find("/video/") {
            let rest = &path[pos + 7..];
            let id = rest.split(['/', '?', '#']).next().unwrap_or("");
            if id.len() >= 6 && id.chars().all(|c| c.is_ascii_digit()) {
                return Some((format!("tt:{id}"), true, false));
            }
        }
    }
    None
}

pub fn classify_content_format(
    url: &str,
    title: &str,
    duration_ms: u64,
    is_shorts_url: bool,
) -> String {
    let lower_title = title.to_ascii_lowercase();
    let lower_url = url.to_ascii_lowercase();
    if is_shorts_url
        || lower_url.contains("/shorts/")
        || lower_url.contains("instagram.com/reel")
        || lower_url.contains("tiktok.com/")
        || lower_title.contains("reels")
        || lower_title.contains("릴스")
        || lower_title.contains("instagram")
        || (duration_ms > 0 && duration_ms <= 68_000)
    {
        return "short_form".to_string();
    }
    if lower_title.contains("강의")
        || lower_title.contains("강좌")
        || lower_title.contains("lecture")
        || lower_title.contains("보안")
        || lower_title.contains("알고리즘")
        || lower_title.contains("tutorial")
        || duration_ms >= 20 * 60_000
    {
        return "lecture".to_string();
    }
    if url.contains("youtube.com") || url.contains("youtu.be") || lower_title.contains("youtube") {
        return "youtube_long".to_string();
    }
    "general".to_string()
}

pub fn decode_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("\n", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse YouTube timedtext XML (`<transcript><text start="1.23" dur="2.5">...</text></transcript>`).
pub fn parse_timedtext_xml(xml: &str) -> Vec<CaptionCue> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    let mut cues = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("text")) {
        let start_s: f64 = node
            .attribute("start")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        let dur_s: f64 = node
            .attribute("dur")
            .and_then(|s| s.parse().ok())
            .unwrap_or(2.0);
        let raw = node.text().unwrap_or("");
        let text = decode_html_entities(raw);
        if text.is_empty() {
            continue;
        }
        let start_ms = (start_s.max(0.0) * 1000.0).round() as u64;
        let end_ms = ((start_s + dur_s.max(0.4)).max(0.0) * 1000.0).round() as u64;
        cues.push(CaptionCue {
            start_ms,
            end_ms,
            text,
        });
    }
    cues
}

/// Extract preferred Korean (or English) caption track `baseUrl` from a YouTube watch page HTML.
pub fn extract_preferred_caption_url(html: &str) -> Option<String> {
    let marker = "\"captionTracks\":";
    let start = html.find(marker)? + marker.len();
    let rest = &html[start..];
    if !rest.starts_with('[') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    let mut end_idx = None;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_str {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_str = !in_str;
            continue;
        }
        if !in_str {
            if ch == '[' {
                depth += 1;
            } else if ch == ']' {
                depth -= 1;
                if depth == 0 {
                    end_idx = Some(idx + 1);
                    break;
                }
            }
        }
    }
    let slice = &rest[..end_idx?];
    let tracks: Vec<serde_json::Value> = serde_json::from_str(slice).ok()?;
    let pick = |lang: &str, manual_only: bool| -> Option<String> {
        tracks.iter().find_map(|t| {
            let code = t["languageCode"].as_str()?;
            let is_asr = t["kind"].as_str() == Some("asr");
            if code.eq_ignore_ascii_case(lang) && (!manual_only || !is_asr) {
                t["baseUrl"].as_str().map(str::to_string)
            } else {
                None
            }
        })
    };
    pick("ko", true)
        .or_else(|| pick("ko", false))
        .or_else(|| pick("en", true))
        .or_else(|| pick("en", false))
        .or_else(|| {
            tracks
                .first()
                .and_then(|t| t["baseUrl"].as_str().map(str::to_string))
        })
}

async fn fetch_youtube_captions(client: &Client, video_id: &str) -> Option<Vec<CaptionCue>> {
    let watch_url = format!("https://www.youtube.com/watch?v={video_id}&hl=ko");
    let html = client
        .get(&watch_url)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "ko-KR,ko;q=0.9,en-US;q=0.8")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    let base_url = extract_preferred_caption_url(&html)?;
    let xml = client
        .get(&base_url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    let cues = parse_timedtext_xml(&xml);
    if cues.is_empty() {
        None
    } else {
        Some(cues)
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
fn read_windows_smtc_blocking() -> SmtcRaw {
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

    let (position_ms, duration_ms) = session
        .GetTimelineProperties()
        .ok()
        .map(|tl| {
            let pos = tl
                .Position()
                .map(|d| (d.Duration.max(0) / 10_000) as u64)
                .unwrap_or(0);
            let end = tl
                .EndTime()
                .map(|d| (d.Duration.max(0) / 10_000) as u64)
                .unwrap_or(0);
            (pos, end)
        })
        .unwrap_or((0, 0));

    SmtcRaw {
        active: !title.is_empty() || playback_status == "playing",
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
    app_state: State<'_, crate::AppState>,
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
        let smtc = read_windows_smtc_blocking();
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

    let (video_id, is_short_form, is_youtube) =
        parse_platform_media_url(&url).unwrap_or((String::new(), false, false));
    let effective_title = if !smtc.title.is_empty() {
        smtc.title.clone()
    } else {
        window_title.clone()
    };
    let content_format =
        classify_content_format(&url, &effective_title, smtc.duration_ms, is_short_form);

    let mut caption_available = false;
    let mut new_captions = Vec::new();
    if is_youtube && !video_id.is_empty() {
        let cached_track = {
            let map = os_state.captions.lock().unwrap();
            map.get(&video_id).cloned()
        };
        let track = match cached_track {
            Some(existing) => existing,
            None => {
                let fetched = fetch_youtube_captions(&app_state.client, &video_id).await;
                let mut map = os_state.captions.lock().unwrap();
                if map.len() > 16 {
                    map.clear();
                }
                map.insert(video_id.clone(), fetched.clone());
                fetched
            }
        };
        if let Some(cues) = track {
            caption_available = true;
            if smtc.position_ms > 0 || smtc.playback_status == "playing" {
                // Strictly spoiler-free: only release captions up to playback position + 500ms!
                let ceiling = smtc.position_ms.saturating_add(500);
                let mut cursors = os_state.caption_cursor.lock().unwrap();
                let last_ms = cursors.get(&video_id).copied().unwrap_or(0);
                // If user seeked backwards by >5s, reset cursor smoothly
                let effective_last = if smtc.position_ms + 5000 < last_ms {
                    0
                } else {
                    last_ms
                };
                let mut max_end = effective_last;
                for cue in &cues {
                    if cue.start_ms <= ceiling && cue.end_ms > effective_last {
                        new_captions.push(cue.clone());
                        if cue.end_ms > max_end {
                            max_end = cue.end_ms;
                        }
                    }
                }
                if max_end > effective_last {
                    cursors.insert(video_id.clone(), max_end);
                }
            }
        }
    }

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
        caption_available,
        new_captions,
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
    fn extracts_korean_caption_track_and_parses_timedtext_xml() {
        let html = r#"<html><script>var x={"captionTracks":[{"baseUrl":"https://www.youtube.com/api/timedtext?v=abc&lang=en","languageCode":"en"},{"baseUrl":"https://www.youtube.com/api/timedtext?v=abc&lang=ko&kind=asr","languageCode":"ko","kind":"asr"},{"baseUrl":"https://www.youtube.com/api/timedtext?v=abc&lang=ko","languageCode":"ko"}]};</script></html>"#;
        let url = extract_preferred_caption_url(html).unwrap();
        assert!(url.contains("lang=ko"));
        assert!(!url.contains("kind=asr"));

        let xml = r#"<transcript><text start="1.5" dur="2.2">마키아벨리는 &quot;군주론&quot;을 썼습니다.</text><text start="4.0" dur="3.0">메디치 가문에 바쳤죠.</text></transcript>"#;
        let cues = parse_timedtext_xml(xml);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1500);
        assert_eq!(cues[0].end_ms, 3700);
        assert_eq!(cues[0].text, "마키아벨리는 \"군주론\"을 썼습니다.");
    }

    #[test]
    fn classifies_shorts_lecture_and_long_video_formats() {
        assert_eq!(
            classify_content_format("youtube.com/shorts/12345678901", "재밌는 쇼츠", 45_000, true),
            "short_form"
        );
        assert_eq!(
            parse_platform_media_url("https://www.instagram.com/reels/C8AbCdEf123/"),
            Some(("ig:C8AbCdEf123".into(), true, false))
        );
        assert_eq!(
            parse_platform_media_url("https://www.tiktok.com/@user/video/7345678901234567890"),
            Some(("tt:7345678901234567890".into(), true, false))
        );
        assert_eq!(
            classify_content_format("youtube.com/watch?v=12345678901", "시스템 보안 12강", 3_600_000, false),
            "lecture"
        );
        assert_eq!(
            classify_content_format("youtube.com/watch?v=12345678901", "[군주론] 악마의 책", 480_000, false),
            "youtube_long"
        );
    }
}
