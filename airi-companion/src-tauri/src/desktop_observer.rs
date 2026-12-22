//! Module 3 — Desktop Observer (Zero-VRAM Windows UIA Observer strictly scoped to user-permitted windows):
//!
//! - Observes ONLY explicitly permitted work windows (`permitted_targets`), completely separate from
//!   `Video Observer` windows so errors or buttons inside a playing video NEVER masquerade as real PC errors.
//! - Extracts active window title, browser URL, visible UIA error/alert text, and verified interactive
//!   UIA controls (`UiaControlRef`) with deterministic fingerprints for repeat-free 1-time help proposals.
//! - Captures a crisp 1280px work-window frame strictly ON DEMAND (error detection or user request).

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::State;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PermittedTarget {
    pub hwnd: usize,
    pub pid: u32,
    pub exe: String,
    pub title: String,
    pub kind: String, // "browser" | "app"
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedErrorSignal {
    pub fingerprint: String,
    pub category: String, // "http_network" | "form_validation" | "dialog_alert" | "app_error"
    pub summary: String,
    pub source_hwnd: usize,
    pub source_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UiaControlRef {
    pub control_id: String,
    pub control_type: String, // "Button" | "Hyperlink" | "Edit"
    pub automation_id: String,
    pub name: String,
    pub bounds: (i32, i32, i32, i32),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSnapshot {
    pub observed_at_ms: u64,
    pub foreground_hwnd: usize,
    pub active_target: Option<PermittedTarget>,
    pub url: String,
    pub document_title: String,
    pub is_media_playback_url: bool,
    pub errors: Vec<DetectedErrorSignal>,
    pub interactive_controls: Vec<UiaControlRef>,
}

impl DesktopSnapshot {
    /// Deterministic FNV-1a 64-bit observation hash binding window HWND, URL, document title,
    /// active errors, and verified UIA control bounds for Observation-Bound Preflight safety.
    pub fn compute_snapshot_hash(&self) -> String {
        let mut h = 0xcbf29ce484222325u64;
        let mut feed = |bytes: &[u8]| {
            for &b in bytes {
                h ^= b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            h ^= 0xff;
            h = h.wrapping_mul(0x100000001b3);
        };
        let target_hwnd = self.active_target.as_ref().map(|t| t.hwnd).unwrap_or(0);
        feed(&target_hwnd.to_le_bytes());
        feed(self.url.trim().as_bytes());
        feed(self.document_title.trim().as_bytes());
        let mut err_fps: Vec<&str> = self.errors.iter().map(|e| e.fingerprint.as_str()).collect();
        err_fps.sort_unstable();
        for fp in err_fps {
            feed(fp.as_bytes());
        }
        let mut ctrls: Vec<(&str, (i32, i32, i32, i32))> = self
            .interactive_controls
            .iter()
            .map(|c| (c.control_id.as_str(), c.bounds))
            .collect();
        ctrls.sort_by(|a, b| a.0.cmp(b.0));
        for (cid, b) in ctrls {
            feed(cid.as_bytes());
            feed(&b.0.to_le_bytes());
            feed(&b.1.to_le_bytes());
            feed(&b.2.to_le_bytes());
            feed(&b.3.to_le_bytes());
        }
        format!("{h:016x}")
    }
}

#[derive(Default)]
struct DesktopObserverInner {
    permitted_targets: Vec<PermittedTarget>,
    video_hwnd: Option<usize>,
    last_snapshot: Option<DesktopSnapshot>,
}

#[derive(Default)]
pub struct DesktopObserverState(Mutex<DesktopObserverInner>);

impl DesktopObserverState {
    pub fn set_video_hwnd(&self, hwnd: Option<usize>) {
        self.0.lock().unwrap().video_hwnd = hwnd;
    }

    pub fn set_permitted_targets(&self, targets: Vec<PermittedTarget>) -> Vec<PermittedTarget> {
        let mut inner = self.0.lock().unwrap();
        let video_hwnd = inner.video_hwnd;
        let filtered: Vec<PermittedTarget> = targets
            .into_iter()
            .filter(|t| t.hwnd != 0 && t.pid != 0 && Some(t.hwnd) != video_hwnd)
            .collect();
        inner.permitted_targets = filtered.clone();
        if filtered.is_empty() {
            inner.last_snapshot = None;
        }
        filtered
    }

    pub fn permitted_targets(&self) -> Vec<PermittedTarget> {
        self.0.lock().unwrap().permitted_targets.clone()
    }

    pub fn is_permitted_hwnd(&self, hwnd: usize) -> bool {
        if hwnd == 0 {
            return false;
        }
        let inner = self.0.lock().unwrap();
        if inner.video_hwnd == Some(hwnd) {
            return false;
        }
        inner.permitted_targets.iter().any(|t| t.hwnd == hwnd)
    }

    #[allow(dead_code)]
    pub fn last_snapshot(&self) -> Option<DesktopSnapshot> {
        self.0.lock().unwrap().last_snapshot.clone()
    }

    pub fn find_verified_control(&self, hwnd: usize, control_id: &str) -> Option<UiaControlRef> {
        let inner = self.0.lock().unwrap();
        let snap = inner.last_snapshot.as_ref()?;
        if snap.active_target.as_ref().map(|t| t.hwnd) != Some(hwnd) {
            return None;
        }
        snap.interactive_controls
            .iter()
            .find(|c| c.control_id == control_id)
            .cloned()
    }

    pub fn store_snapshot(&self, snap: DesktopSnapshot) {
        // Privacy guard (REQ-OBS-06 / DEC-03): never persist sensitive login/password/payment snapshots.
        if is_sensitive_privacy_context(&snap.url, &snap.document_title) {
            self.0.lock().unwrap().last_snapshot = None;
            return;
        }
        self.0.lock().unwrap().last_snapshot = Some(snap);
    }

    pub fn poll_target_sync(&self, hwnd_override: Option<usize>) -> DesktopSnapshot {
        let (targets, video_hwnd) = {
            let inner = self.0.lock().unwrap();
            (inner.permitted_targets.clone(), inner.video_hwnd)
        };
        let snap = poll_desktop_blocking(&targets, video_hwnd, hwnd_override);
        self.store_snapshot(snap.clone());
        snap
    }
}

/// Conservative privacy exclusion guard (`REQ-OBS-06` / `DEC-03`):
/// blocks password/login/payment/banking/private-browsing pages and windows from capture & persistence,
/// while avoiding false positives on news/sports video titles that merely mention finance/payments.
pub fn is_sensitive_privacy_context(url: &str, title: &str) -> bool {
    let url_low = url.trim().to_ascii_lowercase();
    let title_low = title.trim().to_ascii_lowercase();
    let sensitive_url_patterns = [
        "accounts.google.com",
        "login.microsoftonline.com",
        "nid.naver.com/nidlogin",
        "kauth.kakao.com",
        "/checkout",
        "/payment",
        "/billing/pay",
        "/signin",
        "/sign-in",
        "/login",
        "/reset-password",
        "stripe.com/pay",
        "pay.naver.com",
        "toss.im/",
        "bank.",
    ];
    if !url_low.is_empty()
        && !is_passive_media_url(&url_low)
        && sensitive_url_patterns.iter().any(|p| url_low.contains(p))
    {
        return true;
    }
    let sensitive_title_patterns = [
        "inprivate",
        "incognito",
        "시크릿 모드",
        "비밀번호",
        "결제하기",
        "주문/결제",
        "카드번호",
        "인터넷뱅킹",
        "계좌이체",
        "공인인증",
        "간편결제",
        "otp 인증",
        "2fa",
        "password manager",
        "1password",
        "bitwarden",
    ];
    if sensitive_title_patterns.iter().any(|p| title_low.contains(p)) {
        // Only exempt explicit passive YouTube video titles from broad words like "결제" if URL is watchable
        if is_passive_media_url(&url_low)
            && !title_low.contains("incognito")
            && !title_low.contains("inprivate")
            && !title_low.contains("시크릿 모드")
        {
            return false;
        }
        return true;
    }
    false
}

/// Returns true when the URL is a passive video/streaming watch page so Desktop Observer
/// NEVER treats video subtitles, video titles, or video-embedded error graphics as PC errors.
pub fn is_passive_media_url(url: &str) -> bool {
    let low = url.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    [
        "youtube.com/watch",
        "youtube.com/shorts",
        "youtu.be/",
        "twitch.tv/",
        "netflix.com/watch",
        "chzzk.naver.com/live",
        "sooplive.co.kr/",
        "tiktok.com/",
    ]
    .iter()
    .any(|pat| low.contains(pat))
}

fn fnv1a_64_hex(input: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub fn normalize_error_fingerprint(exe: &str, url: &str, summary: &str) -> String {
    let host = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim())
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    // Strip volatile numeric timestamps/request IDs so the same persistent error keeps one stable fingerprint
    let norm_msg: String = summary
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_digit())
        .take(80)
        .collect();
    fnv1a_64_hex(&format!("{exe}|{host}|{norm_msg}"))
}

/// Pure deterministic detector classifying real UIA text / title lines into structured error signals.
/// Intentionally conservative so normal web copy never triggers false positives.
pub fn classify_error_text(text: &str) -> Option<&'static str> {
    let trimmed = text.trim();
    let len = trimmed.chars().count();
    if len < 4 || len > 240 {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();

    let http_net = [
        "err_connection_refused",
        "err_name_not_resolved",
        "err_timed_out",
        "err_internet_disconnected",
        "err_ssl_",
        "사이트에 연결할 수 없음",
        "연결할 수 없습니다",
        "페이지를 찾을 수 없",
        "404 not found",
        "500 internal server error",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
        "네트워크 오류",
        "서버 오류",
        "요청 실패",
        "failed to fetch",
    ];
    if http_net.iter().any(|p| low.contains(p)) {
        return Some("http_network");
    }

    let form_or_auth = [
        "로그인 실패",
        "인증 실패",
        "권한이 없습니다",
        "유효하지 않은",
        "올바르지 않은",
        "형식이 올바르지",
        "필수 입력",
        "저장 실패",
        "제출 실패",
        "전송 실패",
        "invalid token",
        "unauthorized",
        "forbidden",
        "validation error",
    ];
    if form_or_auth.iter().any(|p| low.contains(p)) {
        return Some("form_validation");
    }

    let app_or_dialog = [
        "오류가 발생",
        "오류:",
        "error:",
        "exception:",
        "uncaught ",
        "typeerror:",
        "syntaxerror:",
        "build failed",
        "컴파일 오류",
        "실행 실패",
        "응답 없음",
    ];
    if app_or_dialog.iter().any(|p| low.contains(p)) {
        return Some("app_error");
    }

    None
}

pub fn extract_errors_from_texts(
    exe: &str,
    hwnd: usize,
    url: &str,
    title: &str,
    uia_texts: &[String],
) -> Vec<DetectedErrorSignal> {
    if is_passive_media_url(url) {
        return Vec::new();
    }
    let mut out: Vec<DetectedErrorSignal> = Vec::new();
    let mut seen_fp = std::collections::HashSet::new();

    for candidate in std::iter::once(title.to_string()).chain(uia_texts.iter().cloned()) {
        let Some(cat) = classify_error_text(&candidate) else {
            continue;
        };
        let summary: String = candidate
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(160)
            .collect();
        let fp = normalize_error_fingerprint(exe, url, &summary);
        if seen_fp.insert(fp.clone()) {
            out.push(DetectedErrorSignal {
                fingerprint: fp,
                category: cat.into(),
                summary,
                source_hwnd: hwnd,
                source_url: url.to_string(),
            });
            if out.len() >= 4 {
                break;
            }
        }
    }
    out
}

pub fn make_control_id(control_type: &str, automation_id: &str, name: &str) -> String {
    format!(
        "{}:{}",
        control_type.to_ascii_lowercase(),
        fnv1a_64_hex(&format!("{control_type}|{automation_id}|{name}"))
    )
}

#[cfg(windows)]
fn foreground_hwnd() -> usize {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow() as usize }
}

#[cfg(not(windows))]
fn foreground_hwnd() -> usize {
    0
}

#[cfg(windows)]
fn read_window_title_and_valid(hwnd_val: usize, expected_pid: u32) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        },
    };
    let hwnd = hwnd_val as HWND;
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || (expected_pid != 0 && pid != expected_pid) {
            return None;
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            Some(String::new())
        } else {
            Some(
                String::from_utf16_lossy(&buf[..len as usize])
                    .trim()
                    .to_string(),
            )
        }
    }
}

#[cfg(windows)]
fn read_uia_desktop_details(hwnd_val: usize) -> (String, Vec<String>, Vec<UiaControlRef>) {
    use windows::Win32::{
        Foundation::HWND,
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
            Variant::VARIANT,
        },
        UI::Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationValuePattern, TreeScope_Descendants,
            UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
            UIA_HyperlinkControlTypeId, UIA_TextControlTypeId, UIA_ValuePatternId,
        },
    };

    let mut url = String::new();
    let mut texts = Vec::new();
    let mut controls = Vec::new();

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(uia) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_ALL) else {
            return (url, texts, controls);
        };
        let Ok(root) = uia.ElementFromHandle(HWND(hwnd_val as *mut _)) else {
            return (url, texts, controls);
        };

        // 1) Read browser address bar URL from Edit controls
        if let Ok(edit_cond) = uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_EditControlTypeId.0),
        ) {
            if let Ok(edits) = root.FindAll(TreeScope_Descendants, &edit_cond) {
                let len = edits.Length().unwrap_or(0).min(12);
                for i in 0..len {
                    let Ok(el) = edits.GetElement(i) else {
                        continue;
                    };
                    if let Ok(pat) =
                        el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    {
                        if let Ok(val) = pat.CurrentValue() {
                            let s = val.to_string().trim().to_string();
                            if s.starts_with("http://")
                                || s.starts_with("https://")
                                || s.starts_with("file://")
                                || s.contains("localhost")
                                || s.contains("127.0.0.1")
                                || s.contains(".com/")
                                || s.contains(".kr/")
                            {
                                url = s;
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 2) Scan visible Text elements for error/alert banners (bounded to 120 nodes for low latency)
        if let Ok(text_cond) = uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TextControlTypeId.0),
        ) {
            if let Ok(nodes) = root.FindAll(TreeScope_Descendants, &text_cond) {
                let len = nodes.Length().unwrap_or(0).min(120);
                for i in 0..len {
                    let Ok(el) = nodes.GetElement(i) else {
                        continue;
                    };
                    if let Ok(name) = el.CurrentName() {
                        let s = name.to_string().trim().to_string();
                        if !s.is_empty() {
                            texts.push(s);
                        }
                    }
                }
            }
        }

        // 3) Enumerate real interactive Buttons & Hyperlinks (strictly UIA elements on permitted Desktop HWND!)
        let btn_cond = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ButtonControlTypeId.0),
            )
            .ok();
        let link_cond = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_HyperlinkControlTypeId.0),
            )
            .ok();
        let combined = match (btn_cond, link_cond) {
            (Some(b), Some(l)) => uia.CreateOrCondition(&b, &l).ok(),
            (Some(b), None) => Some(b),
            _ => None,
        };
        if let Some(cond) = combined {
            if let Ok(nodes) = root.FindAll(TreeScope_Descendants, &cond) {
                let len = nodes.Length().unwrap_or(0).min(80);
                let mut seen = std::collections::HashSet::new();
                for i in 0..len {
                    let Ok(el) = nodes.GetElement(i) else {
                        continue;
                    };
                    if !el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(false) {
                        continue;
                    }
                    let name = el
                        .CurrentName()
                        .map(|s| s.to_string().trim().to_string())
                        .unwrap_or_default();
                    if name.is_empty() || name.chars().count() > 64 {
                        continue;
                    }
                    let ct = el
                        .CurrentControlType()
                        .map(|c| {
                            if c == UIA_HyperlinkControlTypeId {
                                "Hyperlink"
                            } else {
                                "Button"
                            }
                        })
                        .unwrap_or("Button");
                    let auto_id = el
                        .CurrentAutomationId()
                        .map(|s| s.to_string().trim().to_string())
                        .unwrap_or_default();
                    let rect = el.CurrentBoundingRectangle().ok();
                    let bounds = rect
                        .map(|r| (r.left, r.top, r.right, r.bottom))
                        .unwrap_or((0, 0, 0, 0));
                    if bounds.2 <= bounds.0 || bounds.3 <= bounds.1 {
                        continue;
                    }
                    let cid = make_control_id(ct, &auto_id, &name);
                    if seen.insert(cid.clone()) {
                        controls.push(UiaControlRef {
                            control_id: cid,
                            control_type: ct.into(),
                            automation_id: auto_id,
                            name,
                            bounds,
                        });
                        if controls.len() >= 24 {
                            break;
                        }
                    }
                }
            }
        }
    }

    (url, texts, controls)
}

#[cfg(not(windows))]
fn read_uia_desktop_details(_hwnd_val: usize) -> (String, Vec<String>, Vec<UiaControlRef>) {
    (String::new(), Vec::new(), Vec::new())
}

fn poll_desktop_blocking(
    targets: &[PermittedTarget],
    video_hwnd: Option<usize>,
    hwnd_override: Option<usize>,
) -> DesktopSnapshot {
    let now_ms = crate::app_audio::current_unix_ms();
    let fg = foreground_hwnd();
    let chosen = hwnd_override
        .and_then(|h| targets.iter().find(|t| t.hwnd == h))
        .or_else(|| targets.iter().find(|t| t.hwnd == fg))
        .or_else(|| targets.first())
        .cloned();

    let Some(mut target) = chosen.filter(|t| Some(t.hwnd) != video_hwnd) else {
        return DesktopSnapshot {
            observed_at_ms: now_ms,
            foreground_hwnd: fg,
            ..DesktopSnapshot::default()
        };
    };

    #[cfg(windows)]
    let live_title = match read_window_title_and_valid(target.hwnd, target.pid) {
        Some(t) => t,
        None => {
            return DesktopSnapshot {
                observed_at_ms: now_ms,
                foreground_hwnd: fg,
                ..DesktopSnapshot::default()
            };
        }
    };
    #[cfg(not(windows))]
    let live_title = target.title.clone();

    if !live_title.is_empty() {
        target.title = live_title.clone();
    }
    let (url, uia_texts, interactive_controls) = read_uia_desktop_details(target.hwnd);
    let is_media = is_passive_media_url(&url);
    let errors = extract_errors_from_texts(&target.exe, target.hwnd, &url, &target.title, &uia_texts);

    DesktopSnapshot {
        observed_at_ms: now_ms,
        foreground_hwnd: fg,
        active_target: Some(target.clone()),
        url,
        document_title: target.title,
        is_media_playback_url: is_media,
        errors,
        interactive_controls: if is_media {
            Vec::new()
        } else {
            interactive_controls
        },
    }
}

/// Captures a single crisp 1280px JPEG of a permitted work window on demand (ZERO continuous polling).
pub fn capture_permitted_desktop_frame_1280(
    desktop: &DesktopObserverState,
    hwnd: usize,
) -> Result<String, String> {
    let target = desktop
        .permitted_targets()
        .into_iter()
        .find(|t| t.hwnd == hwnd)
        .ok_or_else(|| "허용되지 않은 작업 창은 캡처할 수 없습니다.".to_string())?;
    #[cfg(windows)]
    {
        let mut surface = crate::app_audio::CaptureSurface::new();
        let frame = surface.capture_window(target.hwnd, target.pid)?;
        crate::visual_sensing::encode_bgra_1280_jpeg_public(frame.bgra, frame.width, frame.height)
            .ok_or_else(|| "작업 창 이미지 인코딩에 실패했습니다.".into())
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        Err("Windows 환경에서만 지원됩니다.".into())
    }
}

#[tauri::command]
pub fn desktop_set_permitted_targets(
    targets: Vec<PermittedTarget>,
    desktop: State<'_, DesktopObserverState>,
) -> Vec<PermittedTarget> {
    desktop.set_permitted_targets(targets)
}

#[tauri::command]
pub fn desktop_set_video_window(
    window: Option<usize>,
    desktop: State<'_, DesktopObserverState>,
) {
    desktop.set_video_hwnd(window);
}

#[tauri::command]
pub async fn desktop_poll_snapshot(
    hwnd: Option<usize>,
    desktop: State<'_, DesktopObserverState>,
) -> Result<DesktopSnapshot, String> {
    let (targets, video_hwnd) = {
        let inner = desktop.0.lock().unwrap();
        (inner.permitted_targets.clone(), inner.video_hwnd)
    };
    if targets.is_empty() {
        return Ok(DesktopSnapshot {
            observed_at_ms: crate::app_audio::current_unix_ms(),
            ..DesktopSnapshot::default()
        });
    }
    let snap = tokio::task::spawn_blocking(move || poll_desktop_blocking(&targets, video_hwnd, hwnd))
        .await
        .map_err(|e| e.to_string())?;
    if is_sensitive_privacy_context(&snap.url, &snap.document_title) {
        let sanitized = DesktopSnapshot {
            observed_at_ms: snap.observed_at_ms,
            foreground_hwnd: snap.foreground_hwnd,
            active_target: None,
            url: String::new(),
            document_title: String::new(),
            is_media_playback_url: false,
            errors: Vec::new(),
            interactive_controls: Vec::new(),
        };
        desktop.store_snapshot(sanitized.clone());
        return Ok(sanitized);
    }
    desktop.store_snapshot(snap.clone());
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_passive_video_urls_from_real_browser_work_errors() {
        // Error text appearing on a YouTube video page is IGNORED as passive media (P1-1!)
        let yt_errors = extract_errors_from_texts(
            "chrome",
            100,
            "https://www.youtube.com/watch?v=AxoeJf66vw0",
            "500 Internal Server Error 강의 영상",
            &["사이트에 연결할 수 없음".into(), "오류: 로그인 실패".into()],
        );
        assert!(yt_errors.is_empty());

        // Real local web app / dashboard error IS detected with a stable fingerprint!
        let app_errors_1 = extract_errors_from_texts(
            "chrome",
            200,
            "http://127.0.0.1:4190/p1_browser_error_fixture.html",
            "결제 테스트 콘솔",
            &["오류: API 요청 실패 (503 Service Unavailable) #1042".into()],
        );
        let app_errors_2 = extract_errors_from_texts(
            "chrome",
            200,
            "http://127.0.0.1:4190/p1_browser_error_fixture.html",
            "결제 테스트 콘솔",
            &["오류: API 요청 실패 (503 Service Unavailable) #1043".into()],
        );
        assert_eq!(app_errors_1.len(), 1);
        assert_eq!(app_errors_1[0].category, "http_network");
        // Volatile numeric request ID (#1042 vs #1043) produces the EXACT SAME fingerprint for dedup!
        assert_eq!(app_errors_1[0].fingerprint, app_errors_2[0].fingerprint);
    }

    #[test]
    fn permitted_targets_strictly_exclude_video_window() {
        let obs = DesktopObserverState::default();
        obs.set_video_hwnd(Some(1111));
        let accepted = obs.set_permitted_targets(vec![
            PermittedTarget {
                hwnd: 1111,
                pid: 42,
                exe: "chrome".into(),
                title: "YouTube".into(),
                kind: "browser".into(),
            },
            PermittedTarget {
                hwnd: 2222,
                pid: 43,
                exe: "chrome".into(),
                title: "Work Dashboard".into(),
                kind: "browser".into(),
            },
        ]);
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].hwnd, 2222);
        assert!(!obs.is_permitted_hwnd(1111));
        assert!(obs.is_permitted_hwnd(2222));
    }

    #[test]
    fn privacy_guard_blocks_login_payment_private_windows_without_news_false_positives() {
        assert!(is_sensitive_privacy_context(
            "https://accounts.google.com/signin/v2/identifier",
            "Google 로그인"
        ));
        assert!(is_sensitive_privacy_context(
            "https://shop.example.com/checkout/step2",
            "주문/결제"
        ));
        assert!(is_sensitive_privacy_context(
            "https://example.com/app",
            "비밀번호 관리 - Bitwarden"
        ));
        assert!(is_sensitive_privacy_context(
            "https://www.youtube.com/watch?v=abc123",
            "YouTube - InPrivate"
        ));
        // News/sports commentary mentioning finance/payment inside a normal YouTube video MUST pass!
        assert!(!is_sensitive_privacy_context(
            "https://www.youtube.com/watch?v=news001",
            "뉴스 해설: 간편결제 수수료 논란 정리"
        ));
        assert!(!is_sensitive_privacy_context(
            "http://127.0.0.1:4190/p1_browser_error_fixture.html",
            "브라우저 디버깅 콘솔"
        ));

        let obs = DesktopObserverState::default();
        obs.store_snapshot(DesktopSnapshot {
            observed_at_ms: 1000,
            url: "https://shop.example.com/payment".into(),
            document_title: "결제하기".into(),
            ..DesktopSnapshot::default()
        });
        assert!(obs.last_snapshot().is_none());
    }
}
