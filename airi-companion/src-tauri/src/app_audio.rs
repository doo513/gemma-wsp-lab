use crate::{
    session_record::{capture_for_audio, CaptureRecord, SessionRecords},
    transcription::{Language, Snapshot, Transcriber},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, State};
use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, RECT},
    Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetWindowDC,
        ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
    },
    Storage::Xps::PrintWindow,
    System::{
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        SystemInformation::GetTickCount,
        Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::{
        Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        WindowsAndMessaging::{
            EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        },
    },
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Source {
    pub window: usize,
    pub pid: u32,
    pub title: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopActivitySnapshot {
    pub window: usize,
    pub pid: u32,
    pub app_name: String,
    pub title: String,
    pub is_self: bool,
    pub private: bool,
    pub idle_ms: u64,
    pub captured_at: u64,
}

fn pid_for(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
    }
    pid
}

fn window_title(window: HWND) -> String {
    let mut title = [0u16; 512];
    let len = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&title[..len as usize])
        .trim()
        .to_string()
}

fn process_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(handle);
        if !ok || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    }
}

pub fn sanitize_window_title(app_name: &str, raw_title: &str) -> (String, bool) {
    let app_lower = app_name.trim().to_lowercase();
    let title_trimmed = raw_title.trim();
    let title_lower = title_trimmed.to_lowercase();

    let private_apps = [
        "1password",
        "bitwarden",
        "keepass",
        "dashlane",
        "lastpass",
        "enpass",
        "nordpass",
        "credentialuibroker",
    ];
    let private_title_markers = [
        "incognito",
        "inprivate",
        "private browsing",
        "시크릿 모드",
        "시크릿 창",
        "inprivate 브라우징",
        "비밀번호",
        "password manager",
        "1password",
        "bitwarden",
        "keepass",
    ];
    let is_private = private_apps.iter().any(|p| app_lower.contains(p))
        || private_title_markers
            .iter()
            .any(|m| title_lower.contains(m));

    if is_private {
        (String::new(), true)
    } else {
        (title_trimmed.chars().take(180).collect(), false)
    }
}

fn os_idle_ms() -> u64 {
    unsafe {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut info) == 0 {
            return 0;
        }
        GetTickCount().wrapping_sub(info.dwTime) as u64
    }
}

pub(super) fn current_unix_ms() -> u64 {
    static CLOCK: OnceLock<(Instant, u64)> = OnceLock::new();
    let (start, epoch) = CLOCK.get_or_init(|| {
        (
            Instant::now(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        )
    });
    epoch + start.elapsed().as_millis() as u64
}

// WASAPI dates the first sample of each packet in 100 ns QPC units. Map it
// to the same epoch as screen and question timestamps, independent of IPC delay.
struct AudioClock {
    unix_ms: u64,
    qpc_100ns: i128,
}

impl AudioClock {
    fn anchor() -> Option<Self> {
        let (mut ticks, mut frequency) = (0i64, 0i64);
        if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0
            || frequency <= 0
            || unsafe { QueryPerformanceCounter(&mut ticks) } == 0
        {
            return None;
        }
        Some(Self {
            unix_ms: current_unix_ms(),
            qpc_100ns: i128::from(ticks) * 10_000_000 / i128::from(frequency),
        })
    }

    fn packet_start(&self, timestamp: u64) -> u64 {
        (i128::from(self.unix_ms) + (i128::from(timestamp) - self.qpc_100ns) / 10_000)
            .clamp(0, i128::from(u64::MAX)) as u64
    }
}

#[tauri::command]
pub fn desktop_activity_snapshot() -> DesktopActivitySnapshot {
    let captured_at = current_unix_ms();
    let idle_ms = os_idle_ms();
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return DesktopActivitySnapshot {
            window: 0,
            pid: 0,
            app_name: String::new(),
            title: String::new(),
            is_self: false,
            private: false,
            idle_ms,
            captured_at,
        };
    }
    let pid = pid_for(hwnd);
    let is_self = pid != 0 && pid == std::process::id();
    let app_name = process_name_for_pid(pid);
    let raw_title = window_title(hwnd);
    let (title, private) = sanitize_window_title(&app_name, &raw_title);
    DesktopActivitySnapshot {
        window: hwnd as usize,
        pid,
        app_name: if private { String::new() } else { app_name },
        title,
        is_self,
        private,
        idle_ms,
        captured_at,
    }
}

unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> i32 {
    let pid = pid_for(window);
    if pid != 0 && pid != std::process::id() && IsWindowVisible(window) != 0 {
        let mut title = [0u16; 512];
        let len = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
        if len > 0 {
            let text = String::from_utf16_lossy(&title[..len as usize]);
            if text.trim() != "Program Manager" {
                (*(data as *mut Vec<Source>)).push(Source {
                    window: window as usize,
                    pid,
                    title: text,
                });
            }
        }
    }
    1
}

#[tauri::command]
pub fn audio_sources() -> Vec<Source> {
    let mut items = Vec::new();
    unsafe {
        EnumWindows(Some(collect), &mut items as *mut _ as LPARAM);
    }
    items
}

pub(crate) fn window_list_index(query: &str) -> Option<usize> {
    let query = query.trim().trim_end_matches(['.', '!']).trim_end();
    let digits = query.strip_suffix('번').unwrap_or(query).trim_end();
    if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
        return digits.parse::<usize>().ok()?.checked_sub(1);
    }
    match query {
        "첫 번째" | "첫번째" => Some(0),
        "두 번째" | "두번째" => Some(1),
        _ => None,
    }
}

pub fn find_window_by_query(query: &str, sources: &[Source]) -> Option<Source> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }

    // A fully named window precedes an app alias. Multiple matches require a choice.
    let mut named = sources.iter().filter(|source| {
        let title = source.title.trim().to_lowercase();
        !title.is_empty() && query.contains(&title)
    });
    if let Some(one) = named.next() {
        return named.next().is_none().then(|| one.clone());
    }

    let tokens = query
        .split(|c: char| !c.is_ascii_alphanumeric())
        .collect::<Vec<_>>();
    let aliases = [
        ("크롬", "chrome"),
        ("엣지", "edge"),
        ("파이어폭스", "firefox"),
        ("비스코드", "visual studio code"),
        ("메모장", "notepad"),
        ("터미널", "terminal"),
        ("파워셸", "powershell"),
        ("탐색기", "explorer"),
        ("디스코드", "discord"),
        ("유튜브", "youtube"),
        ("슬랙", "slack"),
        ("노션", "notion"),
        ("카톡", "카카오톡"),
    ];
    let mut candidates = sources.iter().filter(|source| {
        let title = source.title.to_lowercase();
        aliases.iter().any(|(ko, en)| {
            (query.contains(ko) || tokens.contains(en))
                && (title.contains(ko) || title.contains(en))
        }) || (tokens.contains(&"vscode") && title.contains("visual studio code"))
    });
    let matched = candidates.next()?;
    candidates.next().is_none().then(|| matched.clone())
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedWindowFrame {
    pub hash: String,
    pub image: String,
    pub title: String,
    pub captured_at: u64,
}

#[derive(Deserialize)]
pub struct CaptureRegion {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl CaptureRegion {
    fn pixels(
        &self,
        w: usize,
        h: usize,
    ) -> Result<(usize, usize, usize, usize), WindowCaptureError> {
        if ![self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| v.is_finite())
            || self.x < 0.0
            || self.y < 0.0
            || self.w < 0.06
            || self.h < 0.06
            || self.x + self.w > 1.000001
            || self.y + self.h > 1.000001
        {
            return Err("영상 영역이 선택한 창의 범위를 벗어났습니다.".into());
        }
        let left = ((self.x * w as f64).floor() as usize).min(w - 1);
        let top = ((self.y * h as f64).floor() as usize).min(h - 1);
        let right = (((self.x + self.w) * w as f64).ceil() as usize).clamp(left + 1, w);
        let bottom = (((self.y + self.h) * h as f64).ceil() as usize).clamp(top + 1, h);
        Ok((left, top, right - left, bottom - top))
    }
}

#[derive(Debug, Serialize)]
pub struct WindowCaptureError {
    code: &'static str,
    message: &'static str,
}

impl WindowCaptureError {
    fn closed() -> Self {
        Self {
            code: "closed",
            message: "공유 대상 창이 닫혔습니다.",
        }
    }
}

impl From<&'static str> for WindowCaptureError {
    fn from(message: &'static str) -> Self {
        Self {
            code: "unavailable",
            message,
        }
    }
}

#[tauri::command]
pub async fn capture_window_frame(
    window: usize,
    pid: u32,
    last_hash: Option<String>,
    region: Option<CaptureRegion>,
) -> Result<Option<CapturedWindowFrame>, WindowCaptureError> {
    tauri::async_runtime::spawn_blocking(move || read_window_frame(window, pid, last_hash, region))
        .await
        .map_err(|_| WindowCaptureError::from("창 캡처 작업을 완료하지 못했습니다."))?
}

fn read_window_frame(
    window: usize,
    pid: u32,
    last_hash: Option<String>,
    region: Option<CaptureRegion>,
) -> Result<Option<CapturedWindowFrame>, WindowCaptureError> {
    let hwnd = window as HWND;
    if pid == 0 || pid_for(hwnd) != pid {
        return Err(WindowCaptureError::closed());
    }
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return Err("공유 대상 창이 숨겨져 있습니다. 창을 표시해 주세요.".into());
    }
    if unsafe { IsIconic(hwnd) } != 0 {
        return Err("공유 대상 창이 최소화되어 있습니다. 창을 복원해 주세요.".into());
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Err("공유 대상 창의 영역을 읽지 못했습니다.".into());
    }
    let src_w = (rect.right - rect.left).max(0);
    let src_h = (rect.bottom - rect.top).max(0);
    if src_w < 16 || src_h < 16 {
        return Err("공유 대상 창 크기가 너무 작습니다.".into());
    }
    let (left, top, crop_w, crop_h) = match region {
        Some(region) => region.pixels(src_w as usize, src_h as usize)?,
        None => (0, 0, src_w as usize, src_h as usize),
    };
    unsafe {
        let hdc_screen = GetDC(std::ptr::null_mut());
        if hdc_screen.is_null() {
            return Err("화면 DC를 열지 못했습니다.".into());
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem.is_null() {
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return Err("메모리 DC를 생성하지 못했습니다.".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: src_w,
                biHeight: -src_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(
            hdc_screen,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return Err("창 캡처 버퍼를 할당하지 못했습니다.".into());
        }
        let old = SelectObject(hdc_mem, hbmp);
        let mut ok = PrintWindow(hwnd, hdc_mem, 2) != 0;
        if !ok {
            let hdc_win = GetWindowDC(hwnd);
            if !hdc_win.is_null() {
                ok = BitBlt(hdc_mem, 0, 0, src_w, src_h, hdc_win, 0, 0, SRCCOPY) != 0;
                ReleaseDC(hwnd, hdc_win);
            }
        }
        if !ok || pid_for(hwnd) != pid {
            SelectObject(hdc_mem, old);
            DeleteObject(hbmp);
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return if pid_for(hwnd) != pid {
                Err(WindowCaptureError::closed())
            } else {
                Err("선택한 창 화면을 캡처하지 못했습니다.".into())
            };
        }
        let captured_at = current_unix_ms();
        let src_bytes =
            std::slice::from_raw_parts(bits as *const u8, (src_w as usize) * (src_h as usize) * 4);

        // Fast 96x54 FNV-1a hash check in Rust to avoid encoding & transferring unchanged frames.
        let mut hash: u32 = 0x811c9dc5;
        for gy in 0..54usize {
            let sy = top + gy * crop_h / 54;
            let row = sy * (src_w as usize) * 4;
            for gx in 0..96usize {
                let sx = left + gx * crop_w / 96;
                let idx = row + sx * 4;
                // Quantize low 3 bits to ignore sub-pixel noise while detecting real changes.
                let px = ((src_bytes[idx] & 0xf8) as u32)
                    | (((src_bytes[idx + 1] & 0xf8) as u32) << 8)
                    | (((src_bytes[idx + 2] & 0xf8) as u32) << 16);
                hash ^= px;
                hash = hash.wrapping_mul(0x01000193);
            }
        }
        let hash_hex = format!("{hash:08x}");
        if ok && last_hash.as_deref() == Some(hash_hex.as_str()) {
            SelectObject(hdc_mem, old);
            DeleteObject(hbmp);
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return Ok(None);
        }

        let scale = (1024.0 / crop_w as f64).min(576.0 / crop_h as f64).min(1.0);
        let dst_w = ((crop_w as f64 * scale).round() as usize).max(1);
        let dst_h = ((crop_h as f64 * scale).round() as usize).max(1);
        let row_stride = (dst_w * 3 + 3) & !3;
        let pixel_bytes = row_stride * dst_h;
        let file_size = 54 + pixel_bytes;
        let mut bmp = vec![0u8; file_size];
        bmp[0] = b'B';
        bmp[1] = b'M';
        bmp[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&(dst_w as i32).to_le_bytes());
        bmp[22..26].copy_from_slice(&(-(dst_h as i32)).to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[34..38].copy_from_slice(&(pixel_bytes as u32).to_le_bytes());

        for y in 0..dst_h {
            let sy = top + y * crop_h / dst_h;
            let dst_row = 54 + y * row_stride;
            let src_row = sy * (src_w as usize) * 4;
            for x in 0..dst_w {
                let sx = left + x * crop_w / dst_w;
                let s = src_row + sx * 4;
                let d = dst_row + x * 3;
                bmp[d] = src_bytes[s];
                bmp[d + 1] = src_bytes[s + 1];
                bmp[d + 2] = src_bytes[s + 2];
            }
        }

        SelectObject(hdc_mem, old);
        DeleteObject(hbmp);
        DeleteDC(hdc_mem);
        ReleaseDC(std::ptr::null_mut(), hdc_screen);

        let pid = pid_for(hwnd);
        let app_name = process_name_for_pid(pid);
        let (title, _) = sanitize_window_title(&app_name, &window_title(hwnd));
        Ok(Some(CapturedWindowFrame {
            captured_at,
            hash: hash_hex,
            image: format!("data:image/bmp;base64,{}", encode_base64(&bmp)),
            title,
        }))
    }
}

const LIVE_RATE: usize = 16000;
const LIVE_SAMPLES_PER_MS: usize = LIVE_RATE / 1000;
const LIVE_MAX_SAMPLES: usize = LIVE_RATE * 12;
const LIVE_CLIP_MAX_SAMPLES: usize = LIVE_RATE * 5;
const LIVE_MIN_SAMPLES: usize = LIVE_RATE * 2 / 5;
const LIVE_PREROLL_MS: u64 = 180;
const LIVE_MIN_VOICED_FRAMES: u32 = 15;
const LIVE_PAUSE_FRAMES: u32 = 15;
const LIVE_MAX_TURN_MS: u64 = 3600;
const LIVE_STALE_MS: u64 = 8000;
const LIVE_AUDIBLE_RMS_THRESHOLD: u32 = 110;
const LIVE_MAX_FEATURES: usize = 600;

fn encode_wav_16k_mono_pcm(pcm: &[i16]) -> Vec<u8> {
    let data_bytes = (pcm.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let mut wav = Vec::with_capacity(44 + pcm.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&(LIVE_RATE as u32).to_le_bytes());
    wav.extend_from_slice(&((LIVE_RATE * 2) as u32).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in pcm {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveAudioClip {
    pub seq: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
    pub voiced_ms: u64,
    pub wav_base64: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveAudioStatus {
    pub active: bool,
    pub receiving_audio: bool,
    pub voiced_now: bool,
    pub kind: String,
    pub last_rms: u32,
    pub total_clips: u64,
    pub last_signal_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulledAudio {
    pub kind: String,
    pub hint: String,
    pub clip: Option<LiveAudioClip>,
}

#[derive(Clone, Copy, Debug)]
struct FrameFeature {
    end_ms: u64,
    rms: u32,
    voiced: bool,
    spike: bool,
}

#[derive(Clone, Debug)]
struct ReadyLiveClip {
    seq: u64,
    start_ms: u64,
    end_ms: u64,
    voiced_ms: u64,
    pcm: Vec<i16>,
}

#[derive(Default)]
pub struct LiveAudioBuffer {
    ring: VecDeque<i16>,
    features: VecDeque<FrameFeature>,
    ring_end_ms: u64,
    turn_start_ms: u64,
    last_voiced_ms: u64,
    last_audible_ms: u64,
    last_packet_ms: u64,
    last_rms: u32,
    ema_rms: f64,
    voiced_now: bool,
    voiced_frames: u32,
    vad_frames_in_turn: u32,
    spike_frames_in_turn: u32,
    quiet_frames: u32,
    seq: u64,
    last_music_sent_ms: u64,
    last_music_rms: u32,
    last_scene_cut_ms: u64,
    ready: Option<ReadyLiveClip>,
}

impl LiveAudioBuffer {
    pub fn push(&mut self, frame: &[i16], frame_end: u64, voiced: bool) {
        if self.ring_end_ms > 0
            && (frame_end <= self.ring_end_ms || frame_end - self.ring_end_ms > 60)
        {
            if self.voiced_frames >= LIVE_MIN_VOICED_FRAMES {
                self.emit_ready_clip(self.ring_end_ms);
            } else {
                self.reset_turn();
            }
            self.ring.clear();
            self.features.clear();
        }
        self.ring.extend(frame.iter().copied());
        while self.ring.len() > LIVE_MAX_SAMPLES {
            self.ring.pop_front();
        }
        self.ring_end_ms = frame_end;
        self.last_packet_ms = frame_end;

        let energy = if frame.is_empty() {
            0.0
        } else {
            frame.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / frame.len() as f64
        };
        let rms = energy.sqrt() as u32;
        let spike = rms >= 420 && (rms as f64) >= (self.ema_rms.max(60.0) * 2.3);
        self.ema_rms = if self.ema_rms == 0.0 {
            rms as f64
        } else {
            self.ema_rms * 0.92 + (rms as f64) * 0.08
        };
        self.features.push_back(FrameFeature {
            end_ms: frame_end,
            rms,
            voiced,
            spike,
        });
        while self.features.len() > LIVE_MAX_FEATURES {
            self.features.pop_front();
        }

        self.last_rms = rms;
        let audible = voiced || rms >= LIVE_AUDIBLE_RMS_THRESHOLD;
        self.voiced_now = voiced || spike;

        if voiced {
            self.last_voiced_ms = frame_end;
        }
        if audible {
            self.last_audible_ms = frame_end;
        }
        // Only treat speech, sudden spikes, or clearly dynamic narration as push-enrichment activity.
        let active_signal = voiced || spike || rms >= 220;
        if active_signal {
            if self.turn_start_ms == 0 {
                self.turn_start_ms = frame_end.saturating_sub(20 + LIVE_PREROLL_MS);
            }
            self.voiced_frames += 1;
            if voiced {
                self.vad_frames_in_turn += 1;
            }
            if spike {
                self.spike_frames_in_turn += 1;
            }
            self.quiet_frames = 0;
        } else if self.turn_start_ms > 0 {
            self.quiet_frames += 1;
        }

        if self.turn_start_ms > 0 {
            let pause_done = self.voiced_frames >= LIVE_MIN_VOICED_FRAMES
                && self.quiet_frames >= LIVE_PAUSE_FRAMES;
            let chunk_done = self.voiced_frames >= 45
                && frame_end.saturating_sub(self.turn_start_ms) >= LIVE_MAX_TURN_MS;
            if pause_done || chunk_done {
                self.emit_ready_clip(frame_end);
            }
        }
    }

    pub fn idle(&mut self, now: u64) {
        if now.saturating_sub(self.last_packet_ms) > 350 {
            self.voiced_now = false;
            self.last_rms = 0;
        }
        if self.turn_start_ms > 0 && now.saturating_sub(self.ring_end_ms) > 400 {
            if self.voiced_frames >= LIVE_MIN_VOICED_FRAMES {
                self.emit_ready_clip(self.ring_end_ms);
            } else {
                self.reset_turn();
            }
        }
    }

    fn classify_window(&self, start_ms: u64, end_ms: u64) -> (&'static str, f64, u32) {
        let mut total = 0usize;
        let mut voiced_cnt = 0usize;
        let mut audible_cnt = 0usize;
        let mut sum_rms = 0.0f64;
        let mut max_rms = 0u32;
        let mut has_spike = false;
        let mut rms_values = Vec::new();
        for f in &self.features {
            if f.end_ms < start_ms || f.end_ms > end_ms {
                continue;
            }
            total += 1;
            if f.voiced {
                voiced_cnt += 1;
            }
            if f.rms >= LIVE_AUDIBLE_RMS_THRESHOLD || f.voiced {
                audible_cnt += 1;
            }
            sum_rms += f.rms as f64;
            if f.rms > max_rms {
                max_rms = f.rms;
            }
            if f.spike {
                has_spike = true;
            }
            rms_values.push(f.rms as f64);
        }
        if total == 0 {
            return ("silent", 0.0, 0);
        }
        let mean_rms = sum_rms / total as f64;
        let var = rms_values
            .iter()
            .map(|v| {
                let d = *v - mean_rms;
                d * d
            })
            .sum::<f64>()
            / total as f64;
        let cv = if mean_rms > 1.0 {
            var.sqrt() / mean_rms
        } else {
            0.0
        };
        let speech_ratio = voiced_cnt as f64 / total as f64;
        let audible_ratio = audible_cnt as f64 / total as f64;
        let spike_burst =
            has_spike || (max_rms >= 420 && (max_rms as f64) >= mean_rms.max(60.0) * 2.4);

        let kind = if audible_ratio < 0.08 {
            "silent"
        } else if spike_burst && speech_ratio < 0.22 && audible_ratio < 0.65 {
            "sfx"
        } else if speech_ratio >= 0.20 {
            "speech"
        } else if audible_ratio >= 0.55 && mean_rms >= 150.0 {
            "music"
        } else {
            "ambient"
        };
        (kind, cv, mean_rms as u32)
    }

    pub fn status(&self, now: u64) -> LiveAudioStatus {
        let last_signal_ms = self.last_voiced_ms.max(self.last_audible_ms);
        let receiving = now.saturating_sub(self.last_packet_ms) <= 1500;
        let kind = if !receiving {
            "silent"
        } else {
            self.classify_window(self.ring_end_ms.saturating_sub(2500), self.ring_end_ms)
                .0
        };
        LiveAudioStatus {
            active: true,
            receiving_audio: receiving,
            voiced_now: matches!(kind, "speech" | "sfx")
                && now.saturating_sub(self.last_packet_ms) <= 800,
            kind: kind.to_string(),
            last_rms: self.last_rms,
            total_clips: self.seq,
            last_signal_ms,
        }
    }

    fn reset_turn(&mut self) {
        self.turn_start_ms = 0;
        self.voiced_frames = 0;
        self.vad_frames_in_turn = 0;
        self.spike_frames_in_turn = 0;
        self.quiet_frames = 0;
    }

    fn emit_ready_clip(&mut self, end_ms: u64) {
        if self.ring.len() < LIVE_MIN_SAMPLES {
            self.reset_turn();
            return;
        }
        // Suppress push triggers on flat, steady ambient noise/calm BGM (those are pulled on demand).
        let (kind, cv, mean_rms) = self.classify_window(self.turn_start_ms, end_ms);
        let worth_push = self.vad_frames_in_turn >= 8
            || self.spike_frames_in_turn >= 2
            || matches!(kind, "speech" | "sfx")
            || (mean_rms >= 220 && cv >= 0.25);
        if !worth_push {
            self.reset_turn();
            return;
        }
        let ring_len_ms = (self.ring.len() / LIVE_SAMPLES_PER_MS) as u64;
        let ring_start_ms = self.ring_end_ms.saturating_sub(ring_len_ms);
        let clip_start_ms = self.turn_start_ms.max(ring_start_ms);
        let skip_ms = clip_start_ms.saturating_sub(ring_start_ms);
        let skip_samples = ((skip_ms as usize) * LIVE_SAMPLES_PER_MS).min(self.ring.len());
        let mut pcm: Vec<i16> = self.ring.iter().skip(skip_samples).copied().collect();
        if pcm.len() > LIVE_CLIP_MAX_SAMPLES {
            let trim = pcm.len() - LIVE_CLIP_MAX_SAMPLES;
            pcm.drain(..trim);
        }
        if pcm.len() < LIVE_MIN_SAMPLES {
            let keep = LIVE_MIN_SAMPLES.min(self.ring.len());
            pcm = self
                .ring
                .iter()
                .skip(self.ring.len() - keep)
                .copied()
                .collect();
        }
        if pcm.len() >= LIVE_MIN_SAMPLES {
            let actual_duration_ms = (pcm.len() / LIVE_SAMPLES_PER_MS) as u64;
            let actual_start_ms = end_ms.saturating_sub(actual_duration_ms);
            self.seq += 1;
            self.ready = Some(ReadyLiveClip {
                seq: self.seq,
                start_ms: actual_start_ms,
                end_ms,
                voiced_ms: (self.voiced_frames as u64) * 20,
                pcm,
            });
        }
        self.reset_turn();
    }

    pub fn pull(
        &mut self,
        max_ms: u32,
        since_ms: u64,
        scene_cut_ms: u64,
        force_music: bool,
        now: u64,
        until_ms: Option<u64>,
    ) -> PulledAudio {
        if scene_cut_ms > self.last_scene_cut_ms {
            self.last_scene_cut_ms = scene_cut_ms;
            self.last_music_sent_ms = 0;
            self.last_music_rms = 0;
        }
        let floor_ms = since_ms.max(scene_cut_ms);
        let end_ms = self.ring_end_ms.min(until_ms.unwrap_or(now));
        if self.ring.len() < LIVE_MIN_SAMPLES
            || end_ms <= floor_ms.saturating_add(350)
            || now.saturating_sub(self.ring_end_ms) > 4000
        {
            return PulledAudio {
                kind: "silent".into(),
                hint: String::new(),
                clip: None,
            };
        }
        let inspect_window = max_ms.clamp(800, 8000) as u64;
        let ring_len_ms = (self.ring.len() / LIVE_SAMPLES_PER_MS) as u64;
        let ring_start_ms = self.ring_end_ms.saturating_sub(ring_len_ms);
        let inspect_start = end_ms
            .saturating_sub(inspect_window)
            .max(floor_ms)
            .max(ring_start_ms);
        let (kind, cv, mean_rms) = self.classify_window(inspect_start, end_ms);

        match kind {
            "silent" => PulledAudio {
                kind: "silent".into(),
                hint: String::new(),
                clip: None,
            },
            "ambient" => PulledAudio {
                kind: "ambient".into(),
                hint: "잔잔한 배경음·환경음이 이어지고 있음".into(),
                clip: if force_music && until_ms.is_some() {
                    self.slice_clip(inspect_window, floor_ms, end_ms)
                } else {
                    None
                },
            },
            "music" => {
                let steady_repeat = !force_music
                    && self.last_music_sent_ms > scene_cut_ms
                    && now.saturating_sub(self.last_music_sent_ms) < 20_000
                    && cv < 0.32
                    && mean_rms.abs_diff(self.last_music_rms) < (self.last_music_rms / 3).max(80);
                if steady_repeat {
                    return PulledAudio {
                        kind: "ambient".into(),
                        hint: "동일한 배경 음악이 계속 재생 중".into(),
                        clip: None,
                    };
                }
                let clip = self.slice_clip(max_ms.clamp(1500, 6000) as u64, floor_ms, end_ms);
                if clip.is_some() {
                    self.last_music_sent_ms = now;
                    self.last_music_rms = mean_rms;
                }
                PulledAudio {
                    kind: "music".into(),
                    hint: "음악·멜로디 구간 오디오 첨부됨".into(),
                    clip,
                }
            }
            "sfx" => {
                let clip = self.slice_clip(max_ms.clamp(800, 3500) as u64, floor_ms, end_ms);
                PulledAudio {
                    kind: "sfx".into(),
                    hint: "갑작스런 효과음·알림음 감지됨".into(),
                    clip,
                }
            }
            _ => {
                // "speech" — allow up to 8s dynamic window so zero audio is skipped between perception turns
                let clip = self.slice_clip(max_ms.clamp(1000, 8000) as u64, floor_ms, end_ms);
                PulledAudio {
                    kind: "speech".into(),
                    hint: "말소리·대사 구간 오디오 첨부됨".into(),
                    clip,
                }
            }
        }
    }

    fn slice_clip(&self, window_ms: u64, floor_ms: u64, end_ms: u64) -> Option<LiveAudioClip> {
        if self.ring.len() < LIVE_MIN_SAMPLES {
            return None;
        }
        let ring_len_ms = (self.ring.len() / LIVE_SAMPLES_PER_MS) as u64;
        let ring_start_ms = self.ring_end_ms.saturating_sub(ring_len_ms);
        if end_ms <= ring_start_ms {
            return None;
        }
        let desired_start_ms = end_ms
            .saturating_sub(window_ms)
            .max(floor_ms)
            .max(ring_start_ms);
        let skip_ms = desired_start_ms.saturating_sub(ring_start_ms);
        let skip_samples = ((skip_ms as usize) * LIVE_SAMPLES_PER_MS).min(self.ring.len());
        let end_samples =
            ((end_ms - ring_start_ms) as usize * LIVE_SAMPLES_PER_MS).min(self.ring.len());
        let pcm: Vec<i16> = self
            .ring
            .iter()
            .skip(skip_samples)
            .take(end_samples.saturating_sub(skip_samples))
            .copied()
            .collect();
        if pcm.len() < LIVE_MIN_SAMPLES {
            return None;
        }
        let duration_ms = (pcm.len() / LIVE_SAMPLES_PER_MS) as u64;
        let start_ms = end_ms.saturating_sub(duration_ms);
        let wav = encode_wav_16k_mono_pcm(&pcm);
        Some(LiveAudioClip {
            seq: self.seq,
            start_ms,
            end_ms,
            duration_ms,
            voiced_ms: duration_ms,
            wav_base64: encode_base64(&wav),
        })
    }

    pub fn take_ready(&mut self, since_seq: u64, now: u64) -> Option<LiveAudioClip> {
        let clip = self.ready.as_ref()?;
        if clip.seq <= since_seq {
            return None;
        }
        if now.saturating_sub(clip.end_ms) > LIVE_STALE_MS {
            self.ready = None;
            return None;
        }
        let clip = self.ready.take()?;
        let duration_ms = (clip.pcm.len() / LIVE_SAMPLES_PER_MS) as u64;
        let wav = encode_wav_16k_mono_pcm(&clip.pcm);
        Some(LiveAudioClip {
            seq: clip.seq,
            start_ms: clip.start_ms,
            end_ms: clip.end_ms,
            duration_ms,
            voiced_ms: clip.voiced_ms,
            wav_base64: encode_base64(&wav),
        })
    }

    pub fn recent_snapshot(&self, max_ms: u32, since_ms: u64, now: u64) -> Option<LiveAudioClip> {
        let min_new_ms = if since_ms > 0 { 300 } else { 1 };
        let latest_signal_ms = self.last_voiced_ms.max(self.last_audible_ms);
        if self.ring.len() < LIVE_MIN_SAMPLES
            || latest_signal_ms.saturating_sub(since_ms) < min_new_ms
            || now.saturating_sub(latest_signal_ms) > 6500
        {
            return None;
        }
        let window_ms = max_ms.clamp(800, 6000) as u64;
        let ring_len_ms = (self.ring.len() / LIVE_SAMPLES_PER_MS) as u64;
        let ring_start_ms = self.ring_end_ms.saturating_sub(ring_len_ms);
        let desired_start_ms = self
            .ring_end_ms
            .saturating_sub(window_ms)
            .max(since_ms.saturating_sub(120))
            .max(ring_start_ms);
        let skip_ms = desired_start_ms.saturating_sub(ring_start_ms);
        let skip_samples = ((skip_ms as usize) * LIVE_SAMPLES_PER_MS).min(self.ring.len());
        let pcm: Vec<i16> = self.ring.iter().skip(skip_samples).copied().collect();
        if pcm.len() < LIVE_MIN_SAMPLES {
            return None;
        }
        let audible_frames = pcm
            .chunks(320)
            .filter(|chunk| {
                if chunk.is_empty() {
                    return false;
                }
                let energy =
                    chunk.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / chunk.len() as f64;
                energy > 36.0 * 36.0
            })
            .count();
        if audible_frames < 10 {
            return None;
        }
        let duration_ms = (pcm.len() / LIVE_SAMPLES_PER_MS) as u64;
        let start_ms = self.ring_end_ms.saturating_sub(duration_ms);
        let wav = encode_wav_16k_mono_pcm(&pcm);
        Some(LiveAudioClip {
            seq: self.seq,
            start_ms,
            end_ms: self.ring_end_ms,
            duration_ms,
            voiced_ms: (audible_frames as u64) * 20,
            wav_base64: encode_base64(&wav),
        })
    }
}

#[derive(Default, Serialize)]
pub struct Samples {
    at: u64,
    pcm: Vec<i16>,
    error: Option<String>,
    #[serde(skip)]
    pending: VecDeque<(u64, Vec<i16>)>,
}

type TranscriptionSlot = Mutex<Option<Arc<Mutex<Transcriber>>>>;
type RecordSlot = Mutex<Option<Arc<CaptureRecord>>>;

struct Session {
    token: String,
    running: Arc<AtomicBool>,
    latest: Arc<Mutex<Samples>>,
    live: Arc<Mutex<LiveAudioBuffer>>,
    speech: Arc<TranscriptionSlot>,
    record: Arc<RecordSlot>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub struct AppAudio(Mutex<Option<Session>>);

impl AppAudio {
    pub(super) fn attach_record(&self, token: &str, record: Arc<CaptureRecord>) {
        let active = self.0.lock().unwrap();
        if let Some(session) = active.as_ref().filter(|session| session.token == token) {
            *session.record.lock().unwrap() = Some(record);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioScope {
    App,
    System,
}

fn audio_transcriber(
    app: &AppHandle,
    running: Arc<AtomicBool>,
    language: Language,
) -> Result<Arc<Mutex<Transcriber>>, String> {
    let model = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join("models/ggml-small-q5_1.bin");
    let mut transcriber = Transcriber::new(model, running)?;
    transcriber.set_language(language);
    Ok(Arc::new(Mutex::new(transcriber)))
}

#[tauri::command]
pub fn start_app_audio(
    app: AppHandle,
    state: State<AppAudio>,
    records: State<SessionRecords>,
    token: String,
    window: usize,
    pid: u32,
    scope: AudioScope,
    language: Option<Language>,
    enable_whisper: Option<bool>,
    record_id: Option<String>,
) -> Result<(), String> {
    match scope {
        AudioScope::System if window == 0 && pid == 0 => {}
        AudioScope::App
            if window != 0
                && pid != 0
                && pid != std::process::id()
                && pid_for(window as HWND) == pid => {}
        AudioScope::App => return Err("선택한 오디오 대상 창이 종료됐거나 바뀌었습니다.".into()),
        AudioScope::System => {
            return Err("PC 전체 소리와 대상 창을 동시에 지정할 수 없습니다.".into())
        }
    }
    let mut active = state.0.lock().unwrap();
    if active.is_some() {
        return Err("이전 소리 공유를 먼저 종료해 주세요.".into());
    }
    let running = Arc::new(AtomicBool::new(true));
    let latest = Arc::new(Mutex::new(Samples::default()));
    let live = Arc::new(Mutex::new(LiveAudioBuffer::default()));
    let initial_speech = if enable_whisper.unwrap_or(false) {
        Some(audio_transcriber(
            &app,
            running.clone(),
            language.unwrap_or_default(),
        )?)
    } else {
        None
    };
    let speech = Arc::new(Mutex::new(initial_speech));
    let record = Arc::new(Mutex::new(capture_for_audio(
        &records,
        record_id.as_deref(),
    )));
    let worker_running = running.clone();
    let worker_latest = latest.clone();
    let worker_live = live.clone();
    let worker_speech = speech.clone();
    let worker_record = record.clone();
    let worker = std::thread::Builder::new()
        .name("app-audio".into())
        .spawn(move || {
            if let Err(e) = capture(
                window,
                pid,
                &worker_running,
                &worker_latest,
                Some(&worker_live),
                &worker_speech,
                &worker_record,
            ) {
                worker_running.store(false, Ordering::Release);
                worker_latest.lock().unwrap().error = Some(e.to_string());
            }
        })
        .map_err(|e| e.to_string())?;
    let session = Session {
        token,
        running,
        latest,
        live,
        speech,
        record,
        worker: Some(worker),
    };
    *active = Some(session);
    Ok(())
}

#[tauri::command]
pub fn enable_audio_transcription(
    app: AppHandle,
    state: State<AppAudio>,
    token: String,
    language: Language,
) -> Result<(), String> {
    let active = state.0.lock().unwrap();
    let session = active
        .as_ref()
        .filter(|s| s.token == token && s.running.load(Ordering::Acquire))
        .ok_or("소리 공유가 종료됐습니다.")?;
    let mut speech = session.speech.lock().unwrap();
    if speech.is_none() {
        *speech = Some(audio_transcriber(&app, session.running.clone(), language)?);
    }
    Ok(())
}

fn capture(
    window: usize,
    pid: u32,
    running: &AtomicBool,
    latest: &Mutex<Samples>,
    live: Option<&Mutex<LiveAudioBuffer>>,
    speech_slot: &TranscriptionSlot,
    record_slot: &RecordSlot,
) -> Result<(), Box<dyn std::error::Error>> {
    wasapi::initialize_mta().ok()?;
    let system_mode = window == 0 && pid == 0;
    // System mode excludes AIRI's own process tree (so our TTS never echoes back) while capturing all PC audio.
    let mut client = if system_mode {
        AudioClient::new_application_loopback_client(std::process::id(), false)?
    } else {
        AudioClient::new_application_loopback_client(pid, true)?
    };
    let format = WaveFormat::new(16, 16, SampleType::Int, 16000, 1, None);
    client.initialize_client(
        &format,
        Direction::Capture,
        StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 0,
        },
        None,
    )?;
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    let mut queue = VecDeque::new();
    let mut vad = webrtc_vad::Vad::new_with_rate_and_mode(
        webrtc_vad::SampleRate::Rate16kHz,
        webrtc_vad::VadMode::Quality,
    );
    let mut partial = VecDeque::new();
    let mut frame_end = 0u64;
    let mut previous_record = None;
    let clock = AudioClock::anchor();
    client.start_stream()?;
    while running.load(Ordering::Acquire) {
        if !system_mode && pid_for(window as HWND) != pid {
            return Err("소리 공유 대상이 종료됐습니다.".into());
        }
        let _ = event.wait_for_event(150);
        let speech = speech_slot.lock().unwrap().clone();
        let record = record_slot.lock().unwrap().clone();
        previous_record = record.clone();
        let now = current_unix_ms();
        while running.load(Ordering::Acquire) && capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            let old_len = queue.len();
            let packet = capture.read_from_device_to_deque(&mut queue)?;
            if live.is_some() || speech.is_some() || record.is_some() {
                let bytes = queue.len() - old_len;
                let packet_start = clock
                    .as_ref()
                    .filter(|_| !packet.flags.timestamp_error && packet.timestamp != 0)
                    .map(|clock| clock.packet_start(packet.timestamp))
                    .filter(|&start| {
                        start <= now.saturating_add(20) && now.saturating_sub(start) < 60_000
                    });
                if let Some(start) = packet_start {
                    if packet.flags.data_discontinuity
                        || (frame_end + partial.len() as u64 / 32).abs_diff(start) > 40
                    {
                        if let Some(record) = record
                            .as_ref()
                            .filter(|_| packet.flags.data_discontinuity && frame_end != 0)
                        {
                            record.audio_gap(start.saturating_sub(frame_end).max(20));
                        }
                        partial.clear();
                    }
                    frame_end = start.saturating_sub(partial.len() as u64 / 32);
                } else if frame_end == 0
                    || packet.flags.data_discontinuity
                    || now.saturating_sub(frame_end) > 180
                {
                    partial.clear();
                    frame_end = now.saturating_sub(bytes as u64 / 32);
                }
                partial.extend(queue.range(old_len..).copied());
                while partial.len() >= 640 {
                    let bytes: Vec<_> = partial.drain(..640).collect();
                    let frame: Vec<_> = bytes
                        .chunks_exact(2)
                        .map(|b| i16::from_le_bytes([b[0], b[1]]))
                        .collect();
                    frame_end += 20;
                    if let Some(record) = &record {
                        record.audio(frame_end.saturating_sub(20), pid, &frame);
                    }
                    let energy =
                        frame.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / frame.len() as f64;
                    // Reject digital silence and near-silent device startup noise even during VAD hangover.
                    let voiced =
                        vad.is_voice_segment(&frame).unwrap_or(false) && energy > 36.0 * 36.0;
                    if let Some(l) = live {
                        l.lock().unwrap().push(&frame, frame_end, voiced);
                    }
                    if let Some(s) = &speech {
                        s.lock().unwrap().push(&frame, frame_end, voiced);
                    }
                }
            }
            while queue.len() >= 32000 {
                let pcm: Vec<i16> = queue
                    .drain(..32000)
                    .collect::<Vec<_>>()
                    .chunks_exact(2)
                    .map(|s| i16::from_le_bytes([s[0], s[1]]))
                    .collect();
                let at = current_unix_ms();
                let mut guard = latest.lock().unwrap();
                guard.at = at;
                guard.pcm = pcm.clone();
                guard.error = None;
                guard.pending.push_back((at, pcm));
                while guard.pending.len() > 4 {
                    guard.pending.pop_front();
                }
            }
        }
        let drained_at = current_unix_ms();
        if let Some(l) = live {
            l.lock().unwrap().idle(drained_at);
        }
        if let Some(s) = &speech {
            s.lock().unwrap().idle(drained_at);
        }
    }
    if let Some(record) = previous_record {
        let bytes: Vec<_> = partial.drain(..).collect();
        let tail: Vec<_> = bytes
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        record.audio(frame_end, pid, &tail);
    }
    client.stop_stream()?;
    Ok(())
}

#[tauri::command]
pub fn take_live_audio(
    state: State<AppAudio>,
    token: String,
    since_seq: u64,
) -> Option<LiveAudioClip> {
    let live = {
        let active = state.0.lock().unwrap();
        active.as_ref().filter(|s| s.token == token)?.live.clone()
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    let clip = live.lock().unwrap().take_ready(since_seq, now);
    clip
}

#[tauri::command]
pub fn recent_live_audio(
    state: State<AppAudio>,
    token: String,
    max_ms: Option<u32>,
    since_ms: Option<u64>,
) -> Option<LiveAudioClip> {
    let live = {
        let active = state.0.lock().unwrap();
        active.as_ref().filter(|s| s.token == token)?.live.clone()
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    let clip =
        live.lock()
            .unwrap()
            .recent_snapshot(max_ms.unwrap_or(3800), since_ms.unwrap_or(0), now);
    clip
}

#[tauri::command]
pub fn pull_live_audio(
    state: State<AppAudio>,
    token: String,
    max_ms: Option<u32>,
    since_ms: Option<u64>,
    scene_cut_ms: Option<u64>,
    force_music: Option<bool>,
    until_ms: Option<u64>,
) -> Option<PulledAudio> {
    let live = {
        let active = state.0.lock().unwrap();
        active.as_ref().filter(|s| s.token == token)?.live.clone()
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    let pulled = live.lock().unwrap().pull(
        max_ms.unwrap_or(4500),
        since_ms.unwrap_or(0),
        scene_cut_ms.unwrap_or(0),
        force_music.unwrap_or(false),
        now,
        until_ms,
    );
    Some(pulled)
}

#[tauri::command]
pub fn live_audio_status(state: State<AppAudio>, token: String) -> Option<LiveAudioStatus> {
    let (live, running) = {
        let active = state.0.lock().unwrap();
        let session = active.as_ref().filter(|s| s.token == token)?;
        (session.live.clone(), session.running.clone())
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    let mut st = live.lock().unwrap().status(now);
    st.active = running.load(Ordering::Acquire);
    Some(st)
}

#[tauri::command]
pub fn set_transcript_language(
    state: State<AppAudio>,
    token: String,
    language: Language,
) -> Result<(), String> {
    let active = state.0.lock().unwrap();
    let session = active
        .as_ref()
        .filter(|s| s.token == token)
        .ok_or("소리 공유가 종료됐습니다.")?;
    let speech = session.speech.lock().unwrap();
    let speech = speech.as_ref().ok_or("Whisper 전사를 먼저 켜 주세요.")?;
    speech.lock().unwrap().set_language(language);
    Ok(())
}

#[tauri::command]
pub async fn app_transcript(
    state: State<'_, AppAudio>,
    token: String,
    at: u64,
    flush: bool,
    since: Option<u64>,
) -> Result<Snapshot, String> {
    let speech = {
        let active = state.0.lock().unwrap();
        let session = active
            .as_ref()
            .filter(|s| s.token == token)
            .ok_or("소리 공유가 종료됐습니다.")?;
        let speech = session.speech.lock().unwrap().clone();
        speech
    };
    let Some(speech) = speech else {
        return Ok(Snapshot {
            status: "라이브 네이티브 오디오 직결".into(),
            pending: false,
            ..Default::default()
        });
    };
    let seq = if flush {
        speech.lock().unwrap().question(at)
    } else {
        0
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    loop {
        let result = speech.lock().unwrap().snapshot_since(at, seq, since);
        if !result.pending || !flush || std::time::Instant::now() >= deadline {
            return Ok(result);
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tauri::command]
pub fn take_app_audio(state: State<AppAudio>, token: String) -> Option<Samples> {
    let active = state.0.lock().unwrap();
    let session = active.as_ref().filter(|s| s.token == token)?;
    let mut sample = session.latest.lock().unwrap();
    if let Some(error) = sample.error.take() {
        return Some(Samples {
            at: sample.at,
            pcm: Vec::new(),
            error: Some(error),
            pending: VecDeque::new(),
        });
    }
    if let Some((at, pcm)) = sample.pending.pop_front() {
        sample.at = 0;
        sample.pcm.clear();
        return Some(Samples {
            at,
            pcm,
            error: None,
            pending: VecDeque::new(),
        });
    }
    if sample.at == 0 {
        return None;
    }
    Some(std::mem::take(&mut *sample))
}

#[tauri::command]
pub fn stop_app_audio(state: State<AppAudio>, token: String) {
    let mut active = state.0.lock().unwrap();
    if active.as_ref().is_some_and(|s| s.token == token) {
        active.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn invalid_window_handle_is_terminal_for_the_selected_process() {
        let result = read_window_frame(0, 123, None, None);
        assert!(matches!(
            result,
            Err(WindowCaptureError { code: "closed", .. })
        ));
    }

    #[test]
    fn question_audio_cannot_include_samples_after_submission() {
        let mut audio = LiveAudioBuffer::default();
        let voiced = vec![1200i16; 320];
        for i in 1..=100 {
            let fragment = if i > 70 {
                vec![8000i16; 320]
            } else {
                voiced.clone()
            };
            audio.push(&fragment, 10_000 + i * 20, true);
        }
        let clip = audio
            .pull(4800, 0, 0, true, 12_100, Some(11_400))
            .clip
            .unwrap();
        assert!(clip.start_ms < clip.end_ms);
        assert_eq!(clip.end_ms, 11_400);
        assert_eq!(clip.duration_ms, clip.end_ms - clip.start_ms);
        let expected = vec![1200i16; (clip.duration_ms * 16) as usize];
        assert_eq!(
            clip.wav_base64,
            encode_base64(&encode_wav_16k_mono_pcm(&expected))
        );
    }

    #[test]
    fn capture_clock_maps_delayed_audio_and_pulls_mid_utterance() {
        let clock = AudioClock {
            unix_ms: 12_000,
            qpc_100ns: 60_000_000,
        };
        assert_eq!(clock.packet_start(40_000_000), 10_000);
        assert_eq!(clock.packet_start(61_000_000), 12_100);
        let mut audio = LiveAudioBuffer::default();
        for i in 1..=90 {
            audio.push(&[1200; 320], 10_000 + i * 20, true);
        }
        assert!(audio.take_ready(0, 11_800).is_none());
        let clip = audio
            .pull(2400, 0, 0, true, 11_900, Some(11_800))
            .clip
            .unwrap();
        assert_eq!((clip.start_ms, clip.end_ms), (10_000, 11_800));
    }

    #[test]
    fn encodes_valid_16k_mono_wav_header() {
        let pcm = vec![0i16, 1000, -1000, 32767];
        let wav = encode_wav_16k_mono_pcm(&pcm);
        assert_eq!(wav.len(), 44 + pcm.len() * 2);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16000
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 8);
    }

    #[test]
    fn live_audio_buffer_emits_on_pause_and_continuous_speech_without_stale_backlog() {
        let mut buf = LiveAudioBuffer::default();
        let voiced_frame = vec![600i16; 320];
        let quiet_frame = vec![0i16; 320];
        let mut t = 10_000u64;

        // 1) Short voiced phrase (600ms = 30 frames) followed by 360ms (18 frames) silence
        for _ in 0..30 {
            t += 20;
            buf.push(&voiced_frame, t, true);
        }
        assert!(buf.take_ready(0, t).is_none());
        for _ in 0..18 {
            t += 20;
            buf.push(&quiet_frame, t, false);
        }
        let clip = buf
            .take_ready(0, t + 100)
            .expect("pause should emit live clip");
        assert_eq!(clip.seq, 1);
        assert!(clip.duration_ms >= 400 && clip.duration_ms <= 4000);
        assert!(!clip.wav_base64.is_empty());
        // Already consumed -> None
        assert!(buf.take_ready(clip.seq, t + 120).is_none());

        // 2) Continuous speech >= 3.6s triggers mid-stream without waiting for silence
        for _ in 0..180 {
            t += 20;
            buf.push(&voiced_frame, t, true);
        }
        let mid_clip = buf
            .take_ready(clip.seq, t + 50)
            .expect("continuous speech >= 3.6s should emit clip");
        assert_eq!(mid_clip.seq, 2);
        assert!(mid_clip.duration_ms >= 3200 && mid_clip.duration_ms <= 5000);

        // 3) recent_snapshot deduplicates via since_ms (requires >= 300ms of new voice after since_ms)
        assert!(buf.recent_snapshot(3000, mid_clip.end_ms, t + 50).is_none());
        assert!(buf.recent_snapshot(3000, t, t + 50).is_none());
        for _ in 0..25 {
            t += 20;
            buf.push(&voiced_frame, t, true);
        }
        let snap = buf
            .recent_snapshot(3000, mid_clip.end_ms, t + 20)
            .expect("new voiced frames after since_ms should produce snapshot");
        assert!(snap.end_ms > mid_clip.end_ms);
        assert!(snap.duration_ms >= 400);
    }

    #[test]
    fn live_audio_buffer_ignores_silence_and_drops_stale_clips() {
        let mut buf = LiveAudioBuffer::default();
        let quiet_frame = vec![5i16; 320];
        let mut t = 5_000u64;
        for _ in 0..100 {
            t += 20;
            buf.push(&quiet_frame, t, false);
        }
        assert!(buf.take_ready(0, t).is_none());
        assert!(buf.recent_snapshot(3000, 0, t).is_none());

        // Emit a real clip then wait past LIVE_STALE_MS (5s) -> dropped automatically
        let voiced_frame = vec![800i16; 320];
        for _ in 0..30 {
            t += 20;
            buf.push(&voiced_frame, t, true);
        }
        for _ in 0..18 {
            t += 20;
            buf.push(&quiet_frame, t, false);
        }
        assert!(buf.take_ready(0, t + LIVE_STALE_MS + 100).is_none());

        // Dynamic narration (varying loudness) still emits push clip, whereas flat calm BGM is suppressed
        let mut quiet_bgm_buf = LiveAudioBuffer::default();
        let flat_bgm = vec![180i16; 320];
        let mut bt = 20_000u64;
        for _ in 0..120 {
            bt += 20;
            quiet_bgm_buf.push(&flat_bgm, bt, false);
        }
        // Flat BGM must NOT spam push clips, and pull() captures music ONCE then suppresses steady repeats
        assert!(quiet_bgm_buf.take_ready(0, bt + 50).is_none());
        let first_music = quiet_bgm_buf.pull(4500, 0, 0, false, bt + 50, None);
        assert_eq!(first_music.kind, "music");
        assert!(first_music.clip.is_some());
        let repeat_music = quiet_bgm_buf.pull(4500, 0, 0, false, bt + 1000, None);
        assert_eq!(repeat_music.kind, "ambient");
        assert!(repeat_music.clip.is_none());

        // Scene cut (e.g. Reel swipe) cuts off previous audio completely until new audio arrives
        let cut_at = bt;
        let after_cut = quiet_bgm_buf.pull(4500, 0, cut_at, false, bt + 200, None);
        assert_eq!(after_cut.kind, "silent");
        assert!(after_cut.clip.is_none());

        // Sudden SFX spike produces kind="sfx" with a compact clip
        let mut sfx_buf = LiveAudioBuffer::default();
        let mut st = 30_000u64;
        for _ in 0..40 {
            st += 20;
            sfx_buf.push(&quiet_frame, st, false);
        }
        let boom = vec![1800i16; 320];
        for _ in 0..6 {
            st += 20;
            sfx_buf.push(&boom, st, false);
        }
        for _ in 0..15 {
            st += 20;
            sfx_buf.push(&quiet_frame, st, false);
        }
        let pulled_sfx = sfx_buf.pull(4500, 0, 0, false, st + 50, None);
        assert_eq!(pulled_sfx.kind, "sfx");
        assert!(pulled_sfx.clip.is_some());

        // Dynamic up-to-8s speech pull covers long gaps without truncating to 4.5s
        let mut long_buf = LiveAudioBuffer::default();
        let mut lt = 50_000u64;
        for _ in 0..360 {
            // 360 * 20ms = 7200ms continuous speech
            lt += 20;
            long_buf.push(&voiced_frame, lt, true);
        }
        let pulled_long = long_buf.pull(8000, 50_000, 0, false, lt + 50, None);
        assert_eq!(pulled_long.kind, "speech");
        let clip_long = pulled_long.clip.expect("long speech clip");
        assert!(
            clip_long.duration_ms >= 7000,
            "expected >=7000ms, got {}",
            clip_long.duration_ms
        );
    }

    #[test]
    fn masks_private_windows_and_preserves_normal_titles() {
        let (title, priv1) =
            super::sanitize_window_title("1Password.exe", "Personal Vault - 1Password");
        assert!(priv1);
        assert!(title.is_empty());

        let (title2, priv2) =
            super::sanitize_window_title("chrome.exe", "은행 로그인 - 시크릿 모드 - Chrome");
        assert!(priv2);
        assert!(title2.is_empty());

        let (title3, priv3) =
            super::sanitize_window_title("msedge.exe", "Private Tab - InPrivate - Microsoft Edge");
        assert!(priv3);
        assert!(title3.is_empty());

        let (title4, priv4) = super::sanitize_window_title(
            "Code.exe",
            "app.js - airi-companion - Visual Studio Code",
        );
        assert!(!priv4);
        assert_eq!(title4, "app.js - airi-companion - Visual Studio Code");
    }

    // Optional Windows integration check. Plays a quiet tone from a dedicated test process.
    #[test]
    #[ignore = "requires Python with Tk and a Windows audio output"]
    fn receives_tone_from_owned_test_process() {
        check_player(false);
    }

    #[test]
    #[ignore = "plays AIRI_KOREAN_WAV_FIXTURE from a dedicated process and runs Whisper"]
    fn transcribes_korean_from_selected_player() {
        assert!(std::env::var_os("AIRI_KOREAN_WAV_FIXTURE").is_some());
        check_player(true);
    }

    fn check_player(with_speech: bool) {
        const PLAYER: &str = r#"
import io, math, struct, wave, winsound, tkinter as tk
root = tk.Tk()
root.title('AIRI audio capture check')
root.update()
buf = io.BytesIO()
with wave.open(buf, 'wb') as f:
    f.setparams((1, 2, 16000, 0, 'NONE', ''))
    f.writeframes(b''.join(struct.pack('<h', int(300*math.sin(i*2*math.pi*440/16000))) for i in range(16000*12)))
import os
print(os.getpid(), flush=True)
if os.environ.get("AIRI_CHECK_SPEECH") == "yes":
    import time
    time.sleep(1.5)
    winsound.PlaySound(os.environ["AIRI_KOREAN_WAV_FIXTURE"], winsound.SND_FILENAME)
    time.sleep(90)
else:
    winsound.PlaySound(buf.getvalue(), winsound.SND_MEMORY)
"#;
        let mut child = Command::new("python")
            .args(["-c", PLAYER])
            .env("AIRI_CHECK_SPEECH", if with_speech { "yes" } else { "no" })
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pid = line.trim().parse::<u32>().unwrap();
        let window = audio_sources()
            .into_iter()
            .find(|item| item.pid == pid && item.title == "AIRI audio capture check")
            .unwrap()
            .window;
        let running = Arc::new(AtomicBool::new(true));
        let latest = Arc::new(Mutex::new(Samples::default()));

        let speech = with_speech.then(|| {
            Arc::new(Mutex::new(
                Transcriber::new(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("models/ggml-small-q5_1.bin"),
                    running.clone(),
                )
                .unwrap(),
            ))
        });
        let handle = {
            let speech = speech.clone();
            let running = running.clone();
            let latest = latest.clone();
            std::thread::spawn(move || {
                capture(
                    window,
                    pid,
                    &running,
                    &latest,
                    None,
                    &Mutex::new(speech),
                    &Mutex::new(None),
                )
                .map_err(|e| e.to_string())
            })
        };
        let start = Instant::now();
        let mut heard = false;
        while start.elapsed() < Duration::from_secs(if with_speech { 60 } else { 8 })
            && !handle.is_finished()
        {
            std::thread::sleep(Duration::from_millis(100));
            heard = latest
                .lock()
                .unwrap()
                .pcm
                .iter()
                .any(|v| v.unsigned_abs() > 4);
            if let Some(s) = &speech {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                let records = s.lock().unwrap().snapshot(now, 0).records;
                let encoded = serde_json::to_string(&records).unwrap();
                heard = encoded.contains("우산") && encoded.contains("비");
                if heard {
                    eprintln!("selected app transcript: {encoded}");
                }
            }
            if heard {
                break;
            }
        }
        running.store(false, Ordering::Release);
        let result = handle.join().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        result.unwrap();
        assert!(
            heard,
            "expected a non-silent PCM block from the test player"
        );
    }
}
