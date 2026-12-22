//! Module 7 — Permission-Gated Action Controller & Mandatory Post-Action Verification:
//!
//! Security invariants enforced in Rust (NEVER relying solely on LLM prompt compliance):
//! 1. Background loops / model outputs CANNOT self-authorize mutating actions.
//! 2. Every mutating action requires BOTH:
//!    (a) target HWND strictly inside `DesktopObserverState.permitted_targets` (never the video HWND), AND
//!    (b) a single-use `approval_token` minted explicitly when the user clicks Approve in the UI.
//! 3. `UiaInvokeControl` ONLY invokes a `control_id` previously enumerated by `DesktopObserver`
//!    on that exact permitted Desktop HWND — physically impossible to click pixels inside a video.
//! 4. Every executed action runs a mandatory `before -> execute -> wait -> after` DesktopSnapshot
//!    verification diff so the agent reports verified reality.

use crate::desktop_observer::{
    capture_permitted_desktop_frame_1280, make_control_id, DesktopObserverState, DesktopSnapshot,
    UiaControlRef,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::Duration,
};
use tauri::State;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    InspectWorkWindow,
    FocusWindow,
    BrowserReload,
    UiaInvokeControl,
    CopyToClipboard,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub approval_token: String,
    pub kind: ActionKind,
    pub target_hwnd: usize,
    pub control_id: Option<String>,
    pub text_arg: Option<String>,
    pub created_at_ms: u64,
    /// Exact-Call + Observation-Bound Preflight metadata captured at approval time.
    #[serde(default)]
    pub snapshot_hash: String,
    #[serde(default)]
    pub expected_url: String,
    #[serde(default)]
    pub expected_title: String,
    #[serde(default)]
    pub expected_control_bounds: Option<(i32, i32, i32, i32)>,
}

const PREFLIGHT_MAX_CONTROL_DRIFT_PX: i32 = 40;

/// NOCA / Amadeus Observation-Bound Preflight verification:
/// compares the live pre-execution `DesktopSnapshot` against the exact observation state bound
/// into `PendingApproval` when the user clicked Approve. Rejects execution if the page navigated,
/// the window title changed, or the target UIA control disappeared / shifted >40px!
pub fn verify_observation_bound_preflight(
    pending: &PendingApproval,
    live_before: &DesktopSnapshot,
) -> Result<(), String> {
    if matches!(
        pending.kind,
        ActionKind::CopyToClipboard | ActionKind::InspectWorkWindow | ActionKind::FocusWindow
    ) {
        return Ok(());
    }
    if let Some(active) = live_before.active_target.as_ref() {
        if active.hwnd != pending.target_hwnd {
            return Err("승인된 작업 창 대상이 바뀌어 안전을 위해 실행을 취소했습니다. 다시 확인해 주세요.".into());
        }
    }
    if !pending.expected_url.is_empty()
        && !live_before.url.is_empty()
        && live_before.url.trim() != pending.expected_url.trim()
    {
        return Err(format!(
            "승인 후 작업 창 URL이 변경되어({}) 안전을 위해 실행을 취소했습니다. 최신 화면을 다시 확인해 주세요.",
            live_before.url.chars().take(80).collect::<String>()
        ));
    }
    if !pending.expected_title.is_empty()
        && !live_before.document_title.is_empty()
        && live_before.document_title.trim() != pending.expected_title.trim()
    {
        return Err(format!(
            "승인 후 작업 창 화면 제목이 변경되어('{}') 안전을 위해 실행을 취소했습니다. 다시 확인해 주세요.",
            live_before.document_title.chars().take(60).collect::<String>()
        ));
    }
    if pending.kind == ActionKind::UiaInvokeControl {
        let Some(cid) = pending.control_id.as_deref() else {
            return Err("승인된 UIA 컨트롤 ID가 없습니다.".into());
        };
        let Some(live_ctrl) = live_before
            .interactive_controls
            .iter()
            .find(|c| c.control_id == cid)
        else {
            return Err("승인한 UIA 버튼이 현재 화면에서 사라져 실행을 취소했습니다. 다시 확인해 주세요.".into());
        };
        if let Some((ex0, ey0, ex1, ey1)) = pending.expected_control_bounds {
            let (lx0, ly0, lx1, ly1) = live_ctrl.bounds;
            let expected_cx = (ex0 + ex1) / 2;
            let expected_cy = (ey0 + ey1) / 2;
            let live_cx = (lx0 + lx1) / 2;
            let live_cy = (ly0 + ly1) / 2;
            let dx = (live_cx - expected_cx).abs();
            let dy = (live_cy - expected_cy).abs();
            if dx > PREFLIGHT_MAX_CONTROL_DRIFT_PX || dy > PREFLIGHT_MAX_CONTROL_DRIFT_PX {
                return Err(format!(
                    "승인한 UIA 컨트롤 위치가 이동해(Δx={dx}px, Δy={dy}px) 안전을 위해 실행을 취소했습니다."
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionVerificationResult {
    pub executed: bool,
    pub action_kind: ActionKind,
    pub target_hwnd: usize,
    pub detail: String,
    pub before_url: String,
    pub after_url: String,
    pub before_errors: Vec<String>,
    pub after_errors: Vec<String>,
    pub resolved_errors: Vec<String>,
    pub remaining_errors: Vec<String>,
    pub error_resolved: bool,
    pub after_frame_data_url: Option<String>,
}

#[derive(Default)]
struct ActionControllerInner {
    approvals: HashMap<String, PendingApproval>,
    next_seq: u64,
    total_executed: u64,
}

#[derive(Default)]
pub struct ActionControllerState(Mutex<ActionControllerInner>);

impl ActionControllerState {
    pub fn issue_approval(
        &self,
        desktop: &DesktopObserverState,
        kind: ActionKind,
        target_hwnd: usize,
        control_id: Option<String>,
        text_arg: Option<String>,
    ) -> Result<PendingApproval, String> {
        if kind != ActionKind::CopyToClipboard && !desktop.is_permitted_hwnd(target_hwnd) {
            return Err("허용된 작업 창이 아닌 대상에는 실행 승인을 발급할 수 없습니다.".into());
        }
        let mut expected_control_bounds = None;
        if kind == ActionKind::UiaInvokeControl {
            let cid = control_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or("조작할 UIA 컨트롤 ID가 필요합니다.")?;
            let verified = desktop
                .find_verified_control(target_hwnd, cid)
                .ok_or("허용된 작업 창의 검증된 UIA 컨트롤만 실행할 수 있습니다.")?;
            expected_control_bounds = Some(verified.bounds);
        }
        let bound_snap = desktop
            .last_snapshot()
            .filter(|s| s.active_target.as_ref().map(|t| t.hwnd) == Some(target_hwnd));
        let snapshot_hash = bound_snap
            .as_ref()
            .map(DesktopSnapshot::compute_snapshot_hash)
            .unwrap_or_default();
        let expected_url = bound_snap.as_ref().map(|s| s.url.clone()).unwrap_or_default();
        let expected_title = bound_snap
            .as_ref()
            .map(|s| s.document_title.clone())
            .unwrap_or_default();

        let now = crate::app_audio::current_unix_ms();
        let mut inner = self.0.lock().unwrap();
        inner.next_seq += 1;
        let token = format!("apr-{now}-{}", inner.next_seq);
        let pending = PendingApproval {
            approval_token: token.clone(),
            kind,
            target_hwnd,
            control_id,
            text_arg,
            created_at_ms: now,
            snapshot_hash,
            expected_url,
            expected_title,
            expected_control_bounds,
        };
        // Evict stale tokens (>5 min)
        inner
            .approvals
            .retain(|_, v| now.saturating_sub(v.created_at_ms) <= 300_000);
        inner.approvals.insert(token, pending.clone());
        Ok(pending)
    }

    pub fn consume_approval(
        &self,
        token: &str,
        expected_kind: &ActionKind,
        expected_hwnd: usize,
    ) -> Result<PendingApproval, String> {
        let now = crate::app_audio::current_unix_ms();
        let mut inner = self.0.lock().unwrap();
        let pending = inner
            .approvals
            .remove(token)
            .ok_or("유효한 사용자 실행 승인 토큰이 없습니다. (사전 승인 필수)")?;
        if now.saturating_sub(pending.created_at_ms) > 300_000 {
            return Err("실행 승인 토큰이 만료되었습니다. 다시 승인해 주세요.".into());
        }
        if &pending.kind != expected_kind || pending.target_hwnd != expected_hwnd {
            return Err("승인된 작업 대상 또는 종류가 요청과 일치하지 않습니다.".into());
        }
        Ok(pending)
    }

    pub fn record_execution(&self) {
        self.0.lock().unwrap().total_executed += 1;
    }

    #[allow(dead_code)]
    pub fn total_executed(&self) -> u64 {
        self.0.lock().unwrap().total_executed
    }
}

pub fn compute_verification_diff(
    action_kind: ActionKind,
    target_hwnd: usize,
    detail: String,
    before: &DesktopSnapshot,
    after: &DesktopSnapshot,
    after_frame_data_url: Option<String>,
) -> ActionVerificationResult {
    let before_fps: HashSet<&str> = before
        .errors
        .iter()
        .map(|e| e.fingerprint.as_str())
        .collect();
    let after_fps: HashSet<&str> = after
        .errors
        .iter()
        .map(|e| e.fingerprint.as_str())
        .collect();

    let resolved_errors: Vec<String> = before
        .errors
        .iter()
        .filter(|e| !after_fps.contains(e.fingerprint.as_str()))
        .map(|e| e.summary.clone())
        .collect();
    let remaining_errors: Vec<String> = after.errors.iter().map(|e| e.summary.clone()).collect();
    let error_resolved = !before_fps.is_empty() && remaining_errors.is_empty();

    ActionVerificationResult {
        executed: true,
        action_kind,
        target_hwnd,
        detail,
        before_url: before.url.clone(),
        after_url: after.url.clone(),
        before_errors: before.errors.iter().map(|e| e.summary.clone()).collect(),
        after_errors: remaining_errors.clone(),
        resolved_errors,
        remaining_errors,
        error_resolved,
        after_frame_data_url,
    }
}

#[cfg(windows)]
fn focus_window_win32(hwnd_val: usize) -> Result<(), String> {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
        },
    };
    let hwnd = hwnd_val as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
    }
    Ok(())
}

#[cfg(windows)]
fn send_f5_reload_win32(hwnd_val: usize) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_F5,
    };
    focus_window_win32(hwnd_val)?;
    std::thread::sleep(Duration::from_millis(120));
    unsafe {
        let mut inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_F5,
                        wScan: 0,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_F5,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let sent = SendInput(
            inputs.len() as u32,
            inputs.as_mut_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        if sent == 0 {
            return Err("새로고침 키 입력 전송에 실패했습니다.".into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn invoke_verified_uia_control_win32(
    hwnd_val: usize,
    target_ctrl: &UiaControlRef,
) -> Result<String, String> {
    use windows::Win32::{
        Foundation::HWND,
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
            Variant::VARIANT,
        },
        UI::Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, TreeScope_Descendants,
            UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_HyperlinkControlTypeId,
            UIA_InvokePatternId,
        },
    };
    let _ = focus_window_win32(hwnd_val);
    std::thread::sleep(Duration::from_millis(80));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL)
            .map_err(|e| format!("UIA 초기화 실패: {e}"))?;
        let root = uia
            .ElementFromHandle(HWND(hwnd_val as *mut _))
            .map_err(|e| format!("대상 작업 창 UIA 핸들 획득 실패: {e}"))?;
        let ct_id = if target_ctrl.control_type.eq_ignore_ascii_case("Hyperlink") {
            UIA_HyperlinkControlTypeId.0
        } else {
            UIA_ButtonControlTypeId.0
        };
        let cond = uia
            .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ct_id))
            .map_err(|e| format!("UIA 조건 생성 실패: {e}"))?;
        let nodes = root
            .FindAll(TreeScope_Descendants, &cond)
            .map_err(|e| format!("UIA 요소 탐색 실패: {e}"))?;
        let len = nodes.Length().unwrap_or(0).min(120);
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
            let auto_id = el
                .CurrentAutomationId()
                .map(|s| s.to_string().trim().to_string())
                .unwrap_or_default();
            let cid = make_control_id(&target_ctrl.control_type, &auto_id, &name);
            if cid == target_ctrl.control_id || name == target_ctrl.name {
                let pat = el
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .map_err(|_| format!("'{}' 요소가 UIA Invoke를 지원하지 않습니다.", name))?;
                pat.Invoke()
                    .map_err(|e| format!("UIA 버튼 실행 실패: {e}"))?;
                return Ok(format!("UIA 컨트롤 [{}] 실행 완료", name));
            }
        }
    }
    Err(format!(
        "검증된 UIA 컨트롤 [{}]을 현재 작업 창에서 찾지 못했습니다.",
        target_ctrl.name
    ))
}

#[cfg(windows)]
fn copy_text_to_clipboard_win32(text: &str) -> Result<(), String> {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
    };
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err("클립보드를 열지 못했습니다.".into());
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes_len);
        if hmem.is_null() {
            CloseClipboard();
            return Err("클립보드 메모리 할당 실패".into());
        }
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            CloseClipboard();
            return Err("클립보드 메모리 잠금 실패".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT, hmem);
        CloseClipboard();
    }
    Ok(())
}

#[tauri::command]
pub fn action_request_approval(
    kind: ActionKind,
    target_hwnd: usize,
    control_id: Option<String>,
    text_arg: Option<String>,
    desktop: State<'_, DesktopObserverState>,
    actions: State<'_, ActionControllerState>,
) -> Result<PendingApproval, String> {
    actions.issue_approval(&desktop, kind, target_hwnd, control_id, text_arg)
}

/// Executes a strictly user-approved action on a permitted Desktop target and performs
/// mandatory `before -> execute -> after` verification!
#[tauri::command]
pub async fn action_execute_approved(
    approval_token: String,
    kind: ActionKind,
    target_hwnd: usize,
    desktop: State<'_, DesktopObserverState>,
    actions: State<'_, ActionControllerState>,
) -> Result<ActionVerificationResult, String> {
    let pending = actions.consume_approval(&approval_token, &kind, target_hwnd)?;
    if kind != ActionKind::CopyToClipboard && !desktop.is_permitted_hwnd(target_hwnd) {
        return Err("허용 목록에 없는 창에서는 작업을 실행할 수 없습니다.".into());
    }
    let verified_control = if kind == ActionKind::UiaInvokeControl {
        let cid = pending
            .control_id
            .as_deref()
            .ok_or("UIA 컨트롤 ID가 누락되었습니다.")?;
        Some(
            desktop
                .find_verified_control(target_hwnd, cid)
                .ok_or("검증된 UIA 컨트롤 목록에 없는 요소입니다.")?,
        )
    } else {
        None
    };

    let before = desktop.poll_target_sync(Some(target_hwnd));
    verify_observation_bound_preflight(&pending, &before)?;
    let exec_kind = kind.clone();
    let text_arg = pending.text_arg.clone();

    let detail = tokio::task::spawn_blocking(move || -> Result<String, String> {
        #[cfg(windows)]
        match exec_kind {
            ActionKind::InspectWorkWindow => Ok("허용된 작업 창 상태 점검 완료".into()),
            ActionKind::FocusWindow => {
                focus_window_win32(target_hwnd)?;
                Ok("작업 창을 앞으로 가져왔습니다.".into())
            }
            ActionKind::BrowserReload => {
                send_f5_reload_win32(target_hwnd)?;
                Ok("허용된 브라우저 페이지를 새로고침(F5)했습니다.".into())
            }
            ActionKind::UiaInvokeControl => {
                let ctrl = verified_control.as_ref().ok_or("검증된 UIA 컨트롤 없음")?;
                invoke_verified_uia_control_win32(target_hwnd, ctrl)
            }
            ActionKind::CopyToClipboard => {
                let txt = text_arg.as_deref().unwrap_or("");
                copy_text_to_clipboard_win32(txt)?;
                Ok("제안된 내용을 클립보드에 복사했습니다.".into())
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (exec_kind, verified_control, text_arg);
            Err("Windows 환경에서만 실행할 수 있습니다.".into())
        }
    })
    .await
    .map_err(|e| e.to_string())??;

    actions.record_execution();
    // Wait briefly for browser/app UI to settle, then verify actual post-action Desktop state!
    tokio::time::sleep(Duration::from_millis(750)).await;
    let after = desktop.poll_target_sync(Some(target_hwnd));
    let after_frame = if kind != ActionKind::CopyToClipboard {
        capture_permitted_desktop_frame_1280(&desktop, target_hwnd).ok()
    } else {
        None
    };
    Ok(compute_verification_diff(
        kind,
        target_hwnd,
        detail,
        &before,
        &after,
        after_frame,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_observer::{DetectedErrorSignal, PermittedTarget};

    #[test]
    fn enforces_permission_and_single_use_approval_tokens() {
        let desktop = DesktopObserverState::default();
        let actions = ActionControllerState::default();
        desktop.set_video_hwnd(Some(100));
        desktop.set_permitted_targets(vec![PermittedTarget {
            hwnd: 200,
            pid: 55,
            exe: "chrome".into(),
            title: "Work Page".into(),
            kind: "browser".into(),
        }]);

        // 1) Refuses video window or unpermitted window
        assert!(actions
            .issue_approval(&desktop, ActionKind::BrowserReload, 100, None, None)
            .is_err());
        assert!(actions
            .issue_approval(&desktop, ActionKind::BrowserReload, 999, None, None)
            .is_err());

        // 2) Refuses unverified UIA control_id (blocks clicking fake video buttons!)
        assert!(actions
            .issue_approval(
                &desktop,
                ActionKind::UiaInvokeControl,
                200,
                Some("button:fake_video_btn".into()),
                None
            )
            .is_err());

        // 3) Allows verified UIA control from DesktopObserver snapshot, and token is strictly single-use
        desktop.store_snapshot(DesktopSnapshot {
            observed_at_ms: 1000,
            foreground_hwnd: 200,
            active_target: Some(PermittedTarget {
                hwnd: 200,
                pid: 55,
                exe: "chrome".into(),
                title: "Work Page".into(),
                kind: "browser".into(),
            }),
            url: "http://127.0.0.1:4190/test".into(),
            document_title: "Work Page".into(),
            is_media_playback_url: false,
            errors: vec![],
            interactive_controls: vec![UiaControlRef {
                control_id: "button:verified123".into(),
                control_type: "Button".into(),
                automation_id: "retry-btn".into(),
                name: "다시 시도".into(),
                bounds: (10, 10, 100, 40),
            }],
        });

        let pending = actions
            .issue_approval(
                &desktop,
                ActionKind::UiaInvokeControl,
                200,
                Some("button:verified123".into()),
                None,
            )
            .expect("verified UIA control approval");
        // Mismatched kind/hwnd rejected
        assert!(actions
            .consume_approval(&pending.approval_token, &ActionKind::BrowserReload, 200)
            .is_err());
        // Already consumed or removed on mismatch -> cannot replay token!
        assert!(actions
            .consume_approval(&pending.approval_token, &ActionKind::UiaInvokeControl, 200)
            .is_err());

        // Fresh token succeeds exactly once
        let pending2 = actions
            .issue_approval(&desktop, ActionKind::BrowserReload, 200, None, None)
            .unwrap();
        assert!(actions
            .consume_approval(&pending2.approval_token, &ActionKind::BrowserReload, 200)
            .is_ok());
        assert!(actions
            .consume_approval(&pending2.approval_token, &ActionKind::BrowserReload, 200)
            .is_err());
    }

    #[test]
    fn verification_diff_detects_resolved_vs_remaining_errors() {
        let err = DetectedErrorSignal {
            fingerprint: "fp1".into(),
            category: "http_network".into(),
            summary: "503 Service Unavailable".into(),
            source_hwnd: 200,
            source_url: "http://127.0.0.1:4190".into(),
        };
        let before = DesktopSnapshot {
            url: "http://127.0.0.1:4190".into(),
            errors: vec![err.clone()],
            ..DesktopSnapshot::default()
        };
        let after_ok = DesktopSnapshot {
            url: "http://127.0.0.1:4190".into(),
            errors: vec![],
            ..DesktopSnapshot::default()
        };
        let diff_ok = compute_verification_diff(
            ActionKind::UiaInvokeControl,
            200,
            "clicked retry".into(),
            &before,
            &after_ok,
            None,
        );
        assert!(diff_ok.error_resolved);
        assert_eq!(diff_ok.resolved_errors, vec!["503 Service Unavailable"]);
        assert!(diff_ok.remaining_errors.is_empty());

        let after_still_broken = DesktopSnapshot {
            url: "http://127.0.0.1:4190".into(),
            errors: vec![err],
            ..DesktopSnapshot::default()
        };
        let diff_bad = compute_verification_diff(
            ActionKind::UiaInvokeControl,
            200,
            "clicked retry".into(),
            &before,
            &after_still_broken,
            None,
        );
        assert!(!diff_bad.error_resolved);
        assert_eq!(diff_bad.remaining_errors, vec!["503 Service Unavailable"]);
    }

    #[test]
    fn observation_bound_preflight_blocks_url_title_and_control_drift_after_approval() {
        let desktop = DesktopObserverState::default();
        let actions = ActionControllerState::default();
        desktop.set_permitted_targets(vec![PermittedTarget {
            hwnd: 200,
            pid: 55,
            exe: "chrome".into(),
            title: "Dashboard".into(),
            kind: "browser".into(),
        }]);
        let base_snap = DesktopSnapshot {
            observed_at_ms: 1_000,
            foreground_hwnd: 200,
            active_target: Some(PermittedTarget {
                hwnd: 200,
                pid: 55,
                exe: "chrome".into(),
                title: "Dashboard".into(),
                kind: "browser".into(),
            }),
            url: "https://app.example.com/billing".into(),
            document_title: "Billing Error 503".into(),
            is_media_playback_url: false,
            errors: vec![],
            interactive_controls: vec![UiaControlRef {
                control_id: "button:retry".into(),
                control_type: "Button".into(),
                automation_id: "retry".into(),
                name: "다시 시도".into(),
                bounds: (100, 200, 220, 240),
            }],
        };
        desktop.store_snapshot(base_snap.clone());

        let approved = actions
            .issue_approval(
                &desktop,
                ActionKind::UiaInvokeControl,
                200,
                Some("button:retry".into()),
                None,
            )
            .unwrap();
        assert!(!approved.snapshot_hash.is_empty());
        assert_eq!(approved.expected_url, "https://app.example.com/billing");
        assert_eq!(approved.expected_control_bounds, Some((100, 200, 220, 240)));

        assert!(verify_observation_bound_preflight(&approved, &base_snap).is_ok());

        // 1) Page navigated to another URL -> BLOCKED!
        let mut nav_snap = base_snap.clone();
        nav_snap.url = "https://bank.example.com/transfer".into();
        assert!(verify_observation_bound_preflight(&approved, &nav_snap).is_err());

        // 2) Document title changed -> BLOCKED!
        let mut title_snap = base_snap.clone();
        title_snap.document_title = "Confirm Delete Account".into();
        assert!(verify_observation_bound_preflight(&approved, &title_snap).is_err());

        // 3) Target UIA button disappeared -> BLOCKED!
        let mut gone_snap = base_snap.clone();
        gone_snap.interactive_controls.clear();
        assert!(verify_observation_bound_preflight(&approved, &gone_snap).is_err());

        // 4) Target UIA button shifted >40px -> BLOCKED!
        let mut shifted_snap = base_snap.clone();
        shifted_snap.interactive_controls[0].bounds = (260, 200, 380, 240);
        assert!(verify_observation_bound_preflight(&approved, &shifted_snap).is_err());

        // Small <=40px layout jitter still allowed
        let mut jitter_snap = base_snap;
        jitter_snap.interactive_controls[0].bounds = (112, 205, 232, 245);
        assert!(verify_observation_bound_preflight(&approved, &jitter_snap).is_ok());
    }
}
