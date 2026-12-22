use crate::transcription::{Language, Snapshot, Transcriber};
use base64::{engine::general_purpose::STANDARD, Engine};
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
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Gdi::{
        BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DeleteDC,
        DeleteObject, GetDC, GetWindowDC, GetWindowRgn, OffsetRgn, ReleaseDC, SelectClipRgn,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, ERROR as GDI_ERROR,
        HRGN, NULLREGION, RGN_DIFF, SRCCOPY,
    },
    Storage::Xps::PrintWindow,
    System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    UI::WindowsAndMessaging::{
        EnumWindows, GetSystemMetrics, GetWindow, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, GW_HWNDPREV, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    },
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Source {
    pub window: usize,
    pub pid: u32,
    pub title: String,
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

/// Overlays unoccluded DWM-composited desktop pixels onto a `PrintWindow` buffer so Chrome/Edge
/// DirectComposition MPO hardware video overlays never freeze on a blank/stale frame, while any
/// regions covered by higher-Z-order windows are strictly clipped out to preserve privacy.
unsafe fn overlay_unoccluded_desktop_pixels_with_tmp(
    hwnd: HWND,
    win_rect: &RECT,
    src_w: i32,
    src_h: i32,
    hdc_screen: *mut core::ffi::c_void,
    hdc_dst: *mut core::ffi::c_void,
    hdc_tmp: *mut core::ffi::c_void,
    tmp_bits: *const u8,
) {
    if hdc_tmp.is_null() || tmp_bits.is_null() {
        return;
    }
    let vx0 = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let vy0 = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let vx1 = vx0 + GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let vy1 = vy0 + GetSystemMetrics(SM_CYVIRTUALSCREEN);
    let ix0 = win_rect.left.max(vx0);
    let iy0 = win_rect.top.max(vy0);
    let ix1 = win_rect.right.min(vx1);
    let iy1 = win_rect.bottom.min(vy1);
    if ix1 - ix0 < 16 || iy1 - iy0 < 16 {
        return;
    }

    let vis_rgn: HRGN = CreateRectRgn(
        ix0 - win_rect.left,
        iy0 - win_rect.top,
        ix1 - win_rect.left,
        iy1 - win_rect.top,
    );
    if vis_rgn.is_null() {
        return;
    }

    let mut fully_occluded = false;
    let mut cur = GetWindow(hwnd, GW_HWNDPREV);
    let mut visible_guard = 0usize;
    let mut total_walk = 0usize;
    while !cur.is_null() && visible_guard < 160 && total_walk < 2000 {
        total_walk += 1;
        if IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
            visible_guard += 1;
            let mut r = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(cur, &mut r) != 0
                && r.right > win_rect.left
                && r.left < win_rect.right
                && r.bottom > win_rect.top
                && r.top < win_rect.bottom
                && (r.right - r.left) > 0
                && (r.bottom - r.top) > 0
            {
                let shaped = CreateRectRgn(0, 0, 0, 0);
                let mut used_shaped = false;
                if !shaped.is_null() {
                    let kind = GetWindowRgn(cur, shaped);
                    if kind != GDI_ERROR && kind != NULLREGION {
                        OffsetRgn(shaped, r.left - win_rect.left, r.top - win_rect.top);
                        if CombineRgn(vis_rgn, vis_rgn, shaped, RGN_DIFF) == NULLREGION {
                            fully_occluded = true;
                        }
                        used_shaped = true;
                    }
                    DeleteObject(shaped);
                }
                if !used_shaped {
                    let box_rgn = CreateRectRgn(
                        r.left - win_rect.left,
                        r.top - win_rect.top,
                        r.right - win_rect.left,
                        r.bottom - win_rect.top,
                    );
                    if !box_rgn.is_null() {
                        if CombineRgn(vis_rgn, vis_rgn, box_rgn, RGN_DIFF) == NULLREGION {
                            fully_occluded = true;
                        }
                        DeleteObject(box_rgn);
                    }
                }
                if fully_occluded {
                    break;
                }
            }
        }
        cur = GetWindow(cur, GW_HWNDPREV);
    }

    if !fully_occluded {
        SelectClipRgn(hdc_tmp, vis_rgn);
        let blt_ok = BitBlt(
            hdc_tmp,
            0,
            0,
            src_w,
            src_h,
            hdc_screen,
            win_rect.left,
            win_rect.top,
            SRCCOPY,
        ) != 0;
        SelectClipRgn(hdc_tmp, std::ptr::null_mut());
        if blt_ok {
            let total_bytes = (src_w as usize) * (src_h as usize) * 4;
            let buf = std::slice::from_raw_parts(tmp_bits, total_bytes);
            let step = (total_bytes / 512).max(4) & !3;
            let has_signal = (0..total_bytes)
                .step_by(step.max(4))
                .any(|i| buf[i] != 0 || buf[i + 1] != 0 || buf[i + 2] != 0);
            if has_signal {
                SelectClipRgn(hdc_dst, vis_rgn);
                let _ = BitBlt(hdc_dst, 0, 0, src_w, src_h, hdc_tmp, 0, 0, SRCCOPY);
                SelectClipRgn(hdc_dst, std::ptr::null_mut());
            }
        }
    }
    DeleteObject(vis_rgn);
}

const LIVE_RATE: usize = 16000;
const LIVE_SAMPLES_PER_MS: usize = LIVE_RATE / 1000;
const LIVE_MAX_SAMPLES: usize = LIVE_RATE * 15;
const LIVE_MIN_SAMPLES: usize = LIVE_RATE * 2 / 5; // 400ms floor
const LIVE_AUDIBLE_RMS_THRESHOLD: u32 = 45; // Matches quiet 15-25% YouTube/mixer playback (~-57 dBFS)
const LIVE_MAX_FEATURES: usize = 600;
const WAV_TRIM_PAD_CHUNKS: usize = 10; // ±200ms preroll/postroll when trimming silence
const AUDIBLE_CHUNK_ENERGY: f64 = 32.0 * 32.0;

/// Normalizes quiet WASAPI capture (e.g. -20..-28 dBFS YouTube/browser mixer output)
/// toward ~-16 dBFS RMS (max +18 dB gain with soft peak ceiling) so native multimodal audio
/// encoding does not collapse on low playback volumes.
pub(crate) fn normalize_pcm_for_asr(pcm: &[i16]) -> Vec<i16> {
    if pcm.is_empty() {
        return Vec::new();
    }
    let sum_sq: f64 = pcm.iter().map(|&s| (s as f64).powi(2)).sum();
    let rms = (sum_sq / pcm.len() as f64).sqrt();
    // Skip near-silent floor or already-loud audio (>=-16 dBFS ≈ RMS 5200)
    if rms < 40.0 || rms >= 5200.0 {
        return pcm.to_vec();
    }
    let peak = pcm
        .iter()
        .map(|&s| (s as i32).abs())
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let rms_gain = (5200.0 / rms).min(8.0); // cap at +18 dB
    let peak_safe_gain = 29_500.0 / peak;
    let gain = rms_gain.min(peak_safe_gain).max(1.0);
    if (gain - 1.0).abs() < 0.05 {
        return pcm.to_vec();
    }
    pcm.iter()
        .map(|&s| ((s as f64) * gain).round().clamp(-30_000.0, 30_000.0) as i16)
        .collect()
}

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
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
    pub wav_base64: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveAudioStatus {
    pub active: bool,
    pub whisper_active: bool,
    pub receiving_audio: bool,
    pub voiced_now: bool,
    pub kind: String,
    pub last_rms: u32,
    pub last_signal_ms: u64,
    pub scope: String,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct FrameFeature {
    end_ms: u64,
    rms: u32,
    voiced: bool,
    spike: bool,
}

#[derive(Default)]
pub struct LiveAudioBuffer {
    ring: VecDeque<i16>,
    features: VecDeque<FrameFeature>,
    ring_end_ms: u64,
    seek_floor_ms: u64,
    last_voiced_ms: u64,
    last_audible_ms: u64,
    last_packet_ms: u64,
    last_rms: u32,
    ema_rms: f64,
    voiced_now: bool,
}

impl LiveAudioBuffer {
    /// Hard audio boundary on video rewind / seek / resume: flushes pre-seek PCM so old timeline
    /// audio NEVER mixes with newly rewound frames!
    pub fn mark_seek_boundary(&mut self, boundary_ms: u64) {
        self.seek_floor_ms = self.seek_floor_ms.max(boundary_ms);
        self.ring.clear();
        self.features.clear();
        self.ring_end_ms = 0;
        self.last_voiced_ms = 0;
        self.last_audible_ms = 0;
        self.voiced_now = false;
    }

    pub fn push(&mut self, frame: &[i16], mut frame_end: u64, voiced: bool) {
        if self.seek_floor_ms > 0 && frame_end <= self.seek_floor_ms {
            return;
        }
        if self.ring_end_ms > 0 {
            if frame_end <= self.ring_end_ms {
                if self.ring_end_ms - frame_end <= 60 {
                    // Minor QPC timestamp jitter: stay monotonic without wiping the 15s audio ring
                    frame_end = self.ring_end_ms + 20;
                } else {
                    self.ring.clear();
                    self.features.clear();
                }
            } else if frame_end - self.ring_end_ms > 350 {
                // Only clear ring on real audio discontinuity (>350ms), tolerating GPU/Bluetooth jitter
                self.ring.clear();
                self.features.clear();
            }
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
        self.voiced_now = voiced || spike;
        if voiced {
            self.last_voiced_ms = frame_end;
        }
        if voiced || rms >= LIVE_AUDIBLE_RMS_THRESHOLD {
            self.last_audible_ms = frame_end;
        }
    }

    pub fn idle(&mut self, now: u64) {
        if now.saturating_sub(self.last_packet_ms) > 350 {
            self.voiced_now = false;
            self.last_rms = 0;
        }
    }

    fn classify_window(&self, start_ms: u64, end_ms: u64) -> &'static str {
        let mut total = 0usize;
        let mut voiced_cnt = 0usize;
        let mut audible_cnt = 0usize;
        let mut sum_rms = 0.0f64;
        let mut max_rms = 0u32;
        let mut has_spike = false;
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
        }
        if total == 0 {
            return "silent";
        }
        let mean_rms = sum_rms / total as f64;
        let speech_ratio = voiced_cnt as f64 / total as f64;
        let audible_ratio = audible_cnt as f64 / total as f64;
        let spike_burst =
            has_spike || (max_rms >= 420 && (max_rms as f64) >= mean_rms.max(60.0) * 2.4);

        if audible_ratio < 0.08 {
            "silent"
        } else if spike_burst && speech_ratio < 0.22 && audible_ratio < 0.65 {
            "sfx"
        } else if speech_ratio >= 0.20 {
            "speech"
        } else if audible_ratio >= 0.55 && mean_rms >= 150.0 {
            "music"
        } else {
            "ambient"
        }
    }

    pub fn status(&self, now: u64) -> LiveAudioStatus {
        let last_signal_ms = self.last_voiced_ms.max(self.last_audible_ms);
        let receiving = now.saturating_sub(self.last_packet_ms) <= 1500;
        let kind = if !receiving {
            "silent"
        } else {
            self.classify_window(self.ring_end_ms.saturating_sub(2500), self.ring_end_ms)
        };
        LiveAudioStatus {
            active: true,
            whisper_active: false,
            receiving_audio: receiving,
            voiced_now: matches!(kind, "speech" | "sfx")
                && now.saturating_sub(self.last_packet_ms) <= 800,
            kind: kind.to_string(),
            last_rms: self.last_rms,
            last_signal_ms,
            scope: "app".to_string(),
            error: None,
        }
    }

    /// Pulls up to `max_ms` (1s..=12s) of raw 16kHz mono WAV for Gemma 4 E4B `input_audio`,
    /// automatically trimming leading and trailing silence (±200ms padding) to cut audio tokens!
    #[allow(dead_code)]
    pub fn recent_wav_window(
        &self,
        max_ms: u32,
        since_ms: u64,
        max_stale_ms: u64,
        now: u64,
    ) -> Option<LiveAudioClip> {
        self.recent_wav_window_filtered(max_ms, since_ms, max_stale_ms, now, false)
    }

    /// Variant that optionally requires `"speech"` or `"sfx"` in the selected audio window so
    /// background proactive checks skip encoding/sending pure BGM/ambient/silent WAVs.
    pub fn recent_wav_window_filtered(
        &self,
        max_ms: u32,
        since_ms: u64,
        max_stale_ms: u64,
        now: u64,
        require_speech_or_sfx: bool,
    ) -> Option<LiveAudioClip> {
        let latest_signal_ms = self.last_voiced_ms.max(self.last_audible_ms);
        if self.ring.len() < LIVE_MIN_SAMPLES
            || latest_signal_ms == 0
            || now.saturating_sub(latest_signal_ms) > max_stale_ms
        {
            return None;
        }
        let window_ms = max_ms.clamp(1_000, 12_000) as u64;
        let ring_len_ms = (self.ring.len() / LIVE_SAMPLES_PER_MS) as u64;
        let ring_start_ms = self.ring_end_ms.saturating_sub(ring_len_ms);
        let effective_since = since_ms.max(self.seek_floor_ms);
        let floor_ms = if effective_since > 0 && self.ring_end_ms.saturating_sub(effective_since) >= 1_200 {
            effective_since.saturating_sub(250).max(self.seek_floor_ms)
        } else {
            self.ring_end_ms
                .saturating_sub(window_ms.min(6_000))
                .max(self.seek_floor_ms)
        };
        let desired_start_ms = self
            .ring_end_ms
            .saturating_sub(window_ms)
            .max(floor_ms)
            .max(ring_start_ms);
        if require_speech_or_sfx {
            let kind = self.classify_window(desired_start_ms, self.ring_end_ms);
            if !matches!(kind, "speech" | "sfx") {
                return None;
            }
        }
        let skip_ms = desired_start_ms.saturating_sub(ring_start_ms);
        let skip_samples = ((skip_ms as usize) * LIVE_SAMPLES_PER_MS).min(self.ring.len());
        let pcm: Vec<i16> = self.ring.iter().skip(skip_samples).copied().collect();
        if pcm.len() < LIVE_MIN_SAMPLES {
            return None;
        }

        let mut audible_frames = 0usize;
        let mut first_audible: Option<usize> = None;
        let mut last_audible: usize = 0;
        for (idx, chunk) in pcm.chunks(320).enumerate() {
            if chunk.is_empty() {
                continue;
            }
            let energy =
                chunk.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / chunk.len() as f64;
            if energy > AUDIBLE_CHUNK_ENERGY {
                audible_frames += 1;
                if first_audible.is_none() {
                    first_audible = Some(idx);
                }
                last_audible = idx;
            }
        }
        let Some(first_idx) = first_audible.filter(|_| audible_frames >= 8) else {
            return None;
        };

        let mut start_sample = first_idx.saturating_sub(WAV_TRIM_PAD_CHUNKS) * 320;
        let mut end_sample = ((last_audible + 1 + WAV_TRIM_PAD_CHUNKS) * 320).min(pcm.len());
        if end_sample.saturating_sub(start_sample) < LIVE_MIN_SAMPLES {
            end_sample = (start_sample + LIVE_MIN_SAMPLES).min(pcm.len());
            start_sample = end_sample.saturating_sub(LIVE_MIN_SAMPLES);
        }
        let trimmed = &pcm[start_sample..end_sample];
        let normalized = normalize_pcm_for_asr(trimmed);
        let trailing_ms = ((pcm.len() - end_sample) / LIVE_SAMPLES_PER_MS) as u64;
        let trimmed_end_ms = self.ring_end_ms.saturating_sub(trailing_ms);
        let duration_ms = (trimmed.len() / LIVE_SAMPLES_PER_MS) as u64;
        let start_ms = trimmed_end_ms.saturating_sub(duration_ms);
        let wav = encode_wav_16k_mono_pcm(&normalized);
        Some(LiveAudioClip {
            start_ms,
            end_ms: trimmed_end_ms,
            duration_ms,
            wav_base64: STANDARD.encode(&wav),
        })
    }
}

pub(crate) struct CapturedFrameRef<'a> {
    pub width: u32,
    pub height: u32,
    pub bgra: &'a [u8],
    pub title: String,
    pub captured_at: u64,
}

/// Thread-local reusable GDI capture surface so the 5 FPS visual loop performs ZERO per-frame
/// `CreateCompatibleDC` / `CreateDIBSection` / `8.3 MB Vec` allocations unless window dimensions change.
pub(crate) struct CaptureSurface {
    hdc_screen: *mut core::ffi::c_void,
    hdc_mem: *mut core::ffi::c_void,
    hbmp: *mut core::ffi::c_void,
    old_bmp: *mut core::ffi::c_void,
    bits: *mut u8,
    hdc_tmp: *mut core::ffi::c_void,
    hbmp_tmp: *mut core::ffi::c_void,
    old_tmp: *mut core::ffi::c_void,
    tmp_bits: *mut u8,
    w: i32,
    h: i32,
    bgra: Vec<u8>,
}

impl CaptureSurface {
    pub(crate) fn new() -> Self {
        Self {
            hdc_screen: std::ptr::null_mut(),
            hdc_mem: std::ptr::null_mut(),
            hbmp: std::ptr::null_mut(),
            old_bmp: std::ptr::null_mut(),
            bits: std::ptr::null_mut(),
            hdc_tmp: std::ptr::null_mut(),
            hbmp_tmp: std::ptr::null_mut(),
            old_tmp: std::ptr::null_mut(),
            tmp_bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
            bgra: Vec::new(),
        }
    }

    unsafe fn release_bitmaps(&mut self) {
        if !self.hdc_mem.is_null() && !self.old_bmp.is_null() {
            SelectObject(self.hdc_mem, self.old_bmp);
            self.old_bmp = std::ptr::null_mut();
        }
        if !self.hbmp.is_null() {
            DeleteObject(self.hbmp);
            self.hbmp = std::ptr::null_mut();
        }
        self.bits = std::ptr::null_mut();

        if !self.hdc_tmp.is_null() && !self.old_tmp.is_null() {
            SelectObject(self.hdc_tmp, self.old_tmp);
            self.old_tmp = std::ptr::null_mut();
        }
        if !self.hbmp_tmp.is_null() {
            DeleteObject(self.hbmp_tmp);
            self.hbmp_tmp = std::ptr::null_mut();
        }
        self.tmp_bits = std::ptr::null_mut();
        self.w = 0;
        self.h = 0;
    }

    unsafe fn ensure_size(&mut self, src_w: i32, src_h: i32) -> Result<(), String> {
        if self.hdc_screen.is_null() {
            self.hdc_screen = GetDC(std::ptr::null_mut());
            if self.hdc_screen.is_null() {
                return Err("화면 DC를 열지 못했습니다.".into());
            }
        }
        if self.hdc_mem.is_null() {
            self.hdc_mem = CreateCompatibleDC(self.hdc_screen);
            if self.hdc_mem.is_null() {
                return Err("메모리 DC를 생성하지 못했습니다.".into());
            }
        }
        if self.hdc_tmp.is_null() {
            self.hdc_tmp = CreateCompatibleDC(self.hdc_screen);
        }
        if self.w == src_w && self.h == src_h && !self.hbmp.is_null() && !self.bits.is_null() {
            return Ok(());
        }

        self.release_bitmaps();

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
            self.hdc_screen,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if hbmp.is_null() || bits.is_null() {
            return Err("창 캡처 버퍼를 할당하지 못했습니다.".into());
        }
        self.old_bmp = SelectObject(self.hdc_mem, hbmp);
        self.hbmp = hbmp;
        self.bits = bits as *mut u8;

        if !self.hdc_tmp.is_null() {
            let mut tmp_bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let hbmp_tmp = CreateDIBSection(
                self.hdc_screen,
                &bmi,
                DIB_RGB_COLORS,
                &mut tmp_bits,
                std::ptr::null_mut(),
                0,
            );
            if !hbmp_tmp.is_null() && !tmp_bits.is_null() {
                self.old_tmp = SelectObject(self.hdc_tmp, hbmp_tmp);
                self.hbmp_tmp = hbmp_tmp;
                self.tmp_bits = tmp_bits as *mut u8;
            } else if !hbmp_tmp.is_null() {
                DeleteObject(hbmp_tmp);
            }
        }

        let total = (src_w as usize) * (src_h as usize) * 4;
        if self.bgra.len() != total {
            self.bgra.resize(total, 0);
        }
        self.w = src_w;
        self.h = src_h;
        Ok(())
    }

    pub(crate) fn capture_window(
        &mut self,
        window: usize,
        pid: u32,
    ) -> Result<CapturedFrameRef<'_>, String> {
        use windows_sys::Win32::UI::HiDpi::{
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        struct ScopedPerMonitorDpi(DPI_AWARENESS_CONTEXT);
        impl Drop for ScopedPerMonitorDpi {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let _ = SetThreadDpiAwarenessContext(self.0);
                    }
                }
            }
        }
        if window == 0 || pid == 0 {
            return Err("대상 창이 지정되지 않았습니다.".into());
        }
        let hwnd = window as HWND;
        unsafe {
            // Ensure GetWindowRect, GetSystemMetrics, PrintWindow, and desktop BitBlt ALL use
            // 100% consistent physical-pixel coordinates on 125%/150%/200% Windows DPI scaling!
            let _dpi_guard = ScopedPerMonitorDpi(SetThreadDpiAwarenessContext(
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            ));
            if IsWindowVisible(hwnd) == 0 || pid_for(hwnd) != pid {
                return Err("공유 대상 창이 종료됐거나 숨겨졌습니다.".into());
            }
            if IsIconic(hwnd) != 0 {
                return Err("공유 대상 창이 최소화되어 있습니다.".into());
            }
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return Err("창 좌표를 읽지 못했습니다.".into());
            }
            let src_w = rect.right - rect.left;
            let src_h = rect.bottom - rect.top;
            if src_w < 16 || src_h < 16 {
                return Err("창 크기가 너무 작습니다.".into());
            }
            self.ensure_size(src_w, src_h)?;

            let mut ok = PrintWindow(hwnd, self.hdc_mem, 2) != 0;
            if !ok {
                let hdc_win = GetWindowDC(hwnd);
                if !hdc_win.is_null() {
                    ok = BitBlt(self.hdc_mem, 0, 0, src_w, src_h, hdc_win, 0, 0, SRCCOPY) != 0;
                    ReleaseDC(hwnd, hdc_win);
                }
            }
            if !ok || pid_for(hwnd) != pid {
                return Err("창 화면을 캡처하지 못했습니다.".into());
            }
            overlay_unoccluded_desktop_pixels_with_tmp(
                hwnd,
                &rect,
                src_w,
                src_h,
                self.hdc_screen,
                self.hdc_mem,
                self.hdc_tmp,
                self.tmp_bits,
            );
            let captured_at = current_unix_ms();
            let total = (src_w as usize) * (src_h as usize) * 4;
            std::ptr::copy_nonoverlapping(self.bits, self.bgra.as_mut_ptr(), total);
            let title = window_title(hwnd);
            Ok(CapturedFrameRef {
                width: src_w as u32,
                height: src_h as u32,
                bgra: &self.bgra[..total],
                title,
                captured_at,
            })
        }
    }
}

impl Drop for CaptureSurface {
    fn drop(&mut self) {
        unsafe {
            self.release_bitmaps();
            if !self.hdc_mem.is_null() {
                DeleteDC(self.hdc_mem);
                self.hdc_mem = std::ptr::null_mut();
            }
            if !self.hdc_tmp.is_null() {
                DeleteDC(self.hdc_tmp);
                self.hdc_tmp = std::ptr::null_mut();
            }
            if !self.hdc_screen.is_null() {
                ReleaseDC(std::ptr::null_mut(), self.hdc_screen);
                self.hdc_screen = std::ptr::null_mut();
            }
        }
    }
}

type TranscriptionSlot = Mutex<Option<Arc<Mutex<Transcriber>>>>;

struct Session {
    token: String,
    scope: &'static str,
    running: Arc<AtomicBool>,
    live: Arc<Mutex<LiveAudioBuffer>>,
    speech: Arc<TranscriptionSlot>,
    worker: Option<std::thread::JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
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
pub struct AppAudio {
    active: Mutex<Option<Session>>,
    external_transcripts: Mutex<VecDeque<(u64, String)>>,
}

impl AppAudio {
    /// Stops any running OS WASAPI/Whisper audio session (used by Exclusive Input when a browser extension connects).
    pub fn stop_any_active(&self) -> bool {
        self.active.lock().unwrap().take().is_some()
    }

    /// Appends a clean external caption/ASR line (from browser extension DOM captions or `asr_router`)
    /// so `search_transcript` works identically with zero local Whisper loaded.
    pub fn push_external_transcript_line(&self, at_ms: u64, text: &str) {
        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.chars().count() < 2 {
            return;
        }
        let mut ring = self.external_transcripts.lock().unwrap();
        if ring.back().is_some_and(|(_, prev)| prev == &clean) {
            return;
        }
        ring.push_back((at_ms, clean));
        while ring.len() > 240 {
            ring.pop_front();
        }
    }

    pub fn clear_external_transcripts(&self) {
        self.external_transcripts.lock().unwrap().clear();
    }

    /// Pulls raw 16kHz mono WAV directly inside Rust for Gemma 4 E4B native `input_audio` (zero IPC base64 overhead).
    pub fn pull_native_wav(
        &self,
        token: &str,
        max_ms: u32,
        since_ms: u64,
        max_stale_ms: u64,
    ) -> Option<LiveAudioClip> {
        self.pull_native_wav_filtered(token, max_ms, since_ms, max_stale_ms, false)
    }

    /// Searches BOTH the external caption/ASR ring (extension mode) AND the active Whisper archive (`search_transcript`).
    pub fn search_transcript_lines(&self, token: Option<&str>, query: &str, limit: usize) -> Vec<(u64, String)> {
        let max_out = limit.clamp(1, 20);
        let q_tokens: Vec<String> = query
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
            .filter(|w| w.chars().count() >= 2)
            .collect();

        let mut results: Vec<(u64, String)> = {
            let ext = self.external_transcripts.lock().unwrap();
            if q_tokens.is_empty() {
                ext.iter().rev().take(max_out).cloned().collect::<Vec<_>>().into_iter().rev().collect()
            } else {
                let mut hits: Vec<(u64, String)> = ext
                    .iter()
                    .filter(|(_, text)| {
                        let low = text.to_lowercase();
                        q_tokens.iter().any(|kw| low.contains(kw))
                    })
                    .cloned()
                    .collect();
                if hits.len() > max_out {
                    hits = hits.split_off(hits.len() - max_out);
                }
                hits
            }
        };

        let speech = {
            let active = self.active.lock().unwrap();
            active.as_ref().and_then(|session| {
                if let Some(tok) = token {
                    if !tok.is_empty() && session.token != tok {
                        return None;
                    }
                }
                Some(session.speech.clone())
            })
        };
        if let Some(speech) = speech {
            let guard = speech.lock().unwrap();
            if let Some(tr) = guard.as_ref() {
                if let Ok(t) = tr.lock() {
                    for line in t.search_lines(query, max_out) {
                        if !results.iter().any(|(_, existing)| existing == &line.1) {
                            results.push(line);
                        }
                    }
                }
            }
        }
        if results.len() > max_out {
            results = results.split_off(results.len() - max_out);
        }
        results
    }

    pub fn pull_native_wav_filtered(
        &self,
        token: &str,
        max_ms: u32,
        since_ms: u64,
        max_stale_ms: u64,
        require_speech_or_sfx: bool,
    ) -> Option<LiveAudioClip> {
        let live = {
            let active = self.active.lock().unwrap();
            active.as_ref().filter(|s| s.token == token)?.live.clone()
        };
        let now = current_unix_ms();
        let clip = live.lock().unwrap().recent_wav_window_filtered(
            max_ms,
            since_ms,
            max_stale_ms,
            now,
            require_speech_or_sfx,
        );
        clip
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioScope {
    App,
    System,
}

fn clean_verbatim_model_path(p: std::path::PathBuf) -> std::path::PathBuf {
    let raw = p.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{stripped}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(stripped)
    } else {
        p
    }
}

pub(crate) fn resolve_whisper_model_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let mut candidates = Vec::new();
    if let Ok(res) = app.path().resource_dir() {
        candidates.push(res.join("models").join("ggml-small-q5_1.bin"));
        candidates.push(res.join("ggml-small-q5_1.bin"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("models").join("ggml-small-q5_1.bin"));
            candidates.push(dir.join("resources").join("models").join("ggml-small-q5_1.bin"));
        }
    }
    candidates.push(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("models")
            .join("ggml-small-q5_1.bin"),
    );
    for c in candidates {
        let cleaned = clean_verbatim_model_path(c);
        if cleaned.is_file() {
            return Ok(cleaned);
        }
    }
    Err("Whisper 모델 파일(models/ggml-small-q5_1.bin)을 찾지 못했습니다.".into())
}

fn audio_transcriber(
    app: &AppHandle,
    running: Arc<AtomicBool>,
    language: Language,
) -> Result<Arc<Mutex<Transcriber>>, String> {
    let model = resolve_whisper_model_path(app)?;
    let mut transcriber = Transcriber::new(model, running)?;
    transcriber.set_language(language);
    Ok(Arc::new(Mutex::new(transcriber)))
}

#[tauri::command]
pub fn start_app_audio(
    app: AppHandle,
    state: State<AppAudio>,
    token: String,
    window: usize,
    pid: u32,
    scope: AudioScope,
    language: Option<Language>,
    enable_whisper: Option<bool>,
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
    let scope_label: &'static str = match scope {
        AudioScope::App => "app",
        AudioScope::System => "system",
    };
    let mut active = state.active.lock().unwrap();
    if active.is_some() {
        return Err("이전 소리 공유를 먼저 종료해 주세요.".into());
    }
    let running = Arc::new(AtomicBool::new(true));
    let live = Arc::new(Mutex::new(LiveAudioBuffer::default()));
    let error = Arc::new(Mutex::new(None));
    let initial_speech = if enable_whisper.unwrap_or(true) {
        audio_transcriber(&app, running.clone(), language.unwrap_or_default()).ok()
    } else {
        None
    };
    let speech = Arc::new(Mutex::new(initial_speech));
    let worker_running = running.clone();
    let worker_live = live.clone();
    let worker_speech = speech.clone();
    let worker_error = error.clone();
    let worker = std::thread::Builder::new()
        .name("app-audio".into())
        .spawn(move || {
            if let Err(e) = capture(
                window,
                pid,
                &worker_running,
                Some(&worker_live),
                &worker_speech,
            ) {
                worker_running.store(false, Ordering::Release);
                *worker_error.lock().unwrap() = Some(e.to_string());
            }
        })
        .map_err(|e| e.to_string())?;
    let session = Session {
        token,
        scope: scope_label,
        running,
        live,
        speech,
        worker: Some(worker),
        error,
    };
    *active = Some(session);
    Ok(())
}

fn capture(
    window: usize,
    pid: u32,
    running: &AtomicBool,
    live: Option<&Mutex<LiveAudioBuffer>>,
    speech_slot: &TranscriptionSlot,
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
    let clock = AudioClock::anchor();
    client.start_stream()?;
    while running.load(Ordering::Acquire) {
        if !system_mode && pid_for(window as HWND) != pid {
            return Err("소리 공유 대상이 종료됐습니다.".into());
        }
        let _ = event.wait_for_event(150);
        let speech = speech_slot.lock().unwrap().clone();
        let now = current_unix_ms();
        while running.load(Ordering::Acquire) && capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            queue.clear();
            let packet = capture.read_from_device_to_deque(&mut queue)?;
            if live.is_some() || speech.is_some() {
                let bytes = queue.len();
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
                partial.extend(queue.drain(..));
                let mut frame = [0i16; 320];
                while partial.len() >= 640 {
                    for slot in &mut frame {
                        let lo = partial.pop_front().unwrap_or(0);
                        let hi = partial.pop_front().unwrap_or(0);
                        *slot = i16::from_le_bytes([lo, hi]);
                    }
                    frame_end += 20;
                    let energy =
                        frame.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / frame.len() as f64;
                    let voiced =
                        vad.is_voice_segment(&frame).unwrap_or(false) && energy > AUDIBLE_CHUNK_ENERGY;
                    if let Some(l) = live {
                        l.lock().unwrap().push(&frame, frame_end, voiced);
                    }
                    if let Some(s) = &speech {
                        s.lock().unwrap().push(&frame, frame_end, voiced);
                    }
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
    client.stop_stream()?;
    Ok(())
}

#[tauri::command]
pub fn live_audio_status(state: State<AppAudio>, token: String) -> Option<LiveAudioStatus> {
    let (live, running, has_whisper, scope, err) = {
        let active = state.active.lock().unwrap();
        let session = active.as_ref().filter(|s| s.token == token)?;
        let has_w = session.speech.lock().unwrap().is_some();
        let err = session.error.lock().unwrap().clone();
        (
            session.live.clone(),
            session.running.clone(),
            has_w,
            session.scope,
            err,
        )
    };
    let now = current_unix_ms();
    let mut st = live.lock().unwrap().status(now);
    st.active = running.load(Ordering::Acquire);
    st.whisper_active = has_whisper;
    st.scope = scope.to_string();
    st.error = err;
    Some(st)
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
        let active = state.active.lock().unwrap();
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
pub fn stop_app_audio(state: State<AppAudio>, token: String) {
    let mut active = state.active.lock().unwrap();
    if active.as_ref().is_some_and(|s| s.token == token) {
        active.take();
    }
}

#[tauri::command]
pub fn app_audio_mark_seek(state: State<AppAudio>, token: String) {
    let now_ms = current_unix_ms();
    let active = state.active.lock().unwrap();
    if let Some(session) = active.as_ref().filter(|s| s.token == token) {
        session.live.lock().unwrap().mark_seek_boundary(now_ms);
        if let Some(speech) = session.speech.lock().unwrap().as_ref() {
            speech.lock().unwrap().reset_pending_on_seek();
        }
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
    fn capture_clock_maps_delayed_audio_and_detects_active_signals() {
        let clock = AudioClock {
            unix_ms: 12_000,
            qpc_100ns: 60_000_000,
        };
        assert_eq!(clock.packet_start(40_000_000), 10_000);
        assert_eq!(clock.packet_start(61_000_000), 12_100);

        let mut speech_buf = LiveAudioBuffer::default();
        let voiced = vec![800i16; 320];
        for i in 1..=90 {
            speech_buf.push(&voiced, 10_000 + i * 20, true);
        }
        assert_eq!(speech_buf.status(11_900).kind, "speech");

        let mut sfx_buf = LiveAudioBuffer::default();
        let quiet = vec![5i16; 320];
        let boom = vec![1800i16; 320];
        let mut t = 20_000u64;
        for _ in 0..40 {
            t += 20;
            sfx_buf.push(&quiet, t, false);
        }
        for _ in 0..6 {
            t += 20;
            sfx_buf.push(&boom, t, false);
        }
        for _ in 0..15 {
            t += 20;
            sfx_buf.push(&quiet, t, false);
        }
        assert_eq!(sfx_buf.status(t + 50).kind, "sfx");

        let mut music_buf = LiveAudioBuffer::default();
        let flat_bgm = vec![180i16; 320];
        let mut bt = 30_000u64;
        for _ in 0..60 {
            bt += 20;
            music_buf.push(&flat_bgm, bt, false);
        }
        assert_eq!(music_buf.status(bt + 50).kind, "music");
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
    fn recent_wav_window_trims_leading_trailing_silence_and_rejects_silent_or_stale() {
        let quiet = vec![5i16; 320];
        let voiced = vec![800i16; 320];

        // 1) Pure silence -> None (0 audio tokens!)
        let mut silent_buf = LiveAudioBuffer::default();
        let mut t = 5_000u64;
        for _ in 0..100 {
            t += 20;
            silent_buf.push(&quiet, t, false);
        }
        assert!(silent_buf.recent_wav_window(6_000, 0, 10_000, t).is_none());

        // 2) 3.0s leading silence + 1.5s speech + 3.0s trailing silence -> trimmed to ~1.9s (±200ms padding)!
        let mut buf = LiveAudioBuffer::default();
        let mut bt = 10_000u64;
        for _ in 0..150 {
            bt += 20;
            buf.push(&quiet, bt, false);
        }
        for _ in 0..75 {
            bt += 20;
            buf.push(&voiced, bt, true);
        }
        for _ in 0..150 {
            bt += 20;
            buf.push(&quiet, bt, false);
        }
        let clip = buf
            .recent_wav_window(10_000, 10_000, 15_000, bt + 100)
            .expect("speech surrounded by silence should produce trimmed WAV");
        assert!(
            clip.duration_ms >= 1_700 && clip.duration_ms <= 2_100,
            "expected ~1900ms trimmed WAV, got {}ms",
            clip.duration_ms
        );
        assert_eq!(clip.start_ms, 12_800);
        assert_eq!(clip.end_ms, 14_700);
        assert!(!clip.wav_base64.is_empty());

        // 3) Stale audio older than max_stale_ms -> None
        assert!(buf.recent_wav_window(10_000, 0, 2_000, bt + 100).is_none());

        // 4) Proactive speech/SFX filter rejects pure BGM music while allowing user chat & speech!
        let mut music_buf = LiveAudioBuffer::default();
        let flat_bgm = vec![180i16; 320];
        let mut mt = 30_000u64;
        for _ in 0..80 {
            mt += 20;
            music_buf.push(&flat_bgm, mt, false);
        }
        assert!(music_buf.recent_wav_window_filtered(6_000, 0, 10_000, mt + 50, false).is_some());
        assert!(music_buf.recent_wav_window_filtered(6_000, 0, 10_000, mt + 50, true).is_none());
        assert!(buf.recent_wav_window_filtered(10_000, 10_000, 15_000, bt + 100, true).is_some());
    }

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
        let live = Arc::new(Mutex::new(LiveAudioBuffer::default()));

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
            let live = live.clone();
            std::thread::spawn(move || {
                capture(
                    window,
                    pid,
                    &running,
                    Some(&live),
                    &Mutex::new(speech),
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
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            heard = live.lock().unwrap().status(now).last_signal_ms > 0;
            if let Some(s) = &speech {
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

    #[test]
    fn normalizes_quiet_pcm_without_clipping_and_leaves_silence_untouched() {
        // Quiet -26 dBFS sine wave (amplitude ~1600 -> RMS ~1130)
        let quiet: Vec<i16> = (0..1600)
            .map(|i| ((i as f64 * 0.12).sin() * 1600.0) as i16)
            .collect();
        let boosted = normalize_pcm_for_asr(&quiet);
        let rms_before = (quiet.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / quiet.len() as f64).sqrt();
        let rms_after = (boosted.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / boosted.len() as f64).sqrt();
        let peak_after = boosted.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
        assert!(rms_after > rms_before * 3.0, "expected quiet PCM boost: {rms_before} -> {rms_after}");
        assert!(peak_after <= 30_000, "peak clipped: {peak_after}");

        // Pure near-silence stays untouched (does not amplify noise floor!)
        let silent = vec![10i16; 320];
        assert_eq!(normalize_pcm_for_asr(&silent), silent);
    }

    #[test]
    fn seek_boundary_drops_pre_seek_audio_and_accepts_fresh_post_seek_audio() {
        let mut buf = LiveAudioBuffer::default();
        let voiced = vec![900i16; 320];
        let mut t = 50_000u64;
        for _ in 0..100 {
            t += 20;
            buf.push(&voiced, t, true);
        }
        assert!(buf.recent_wav_window_filtered(5_000, 0, 7_500, t + 50, true).is_some());

        // User rewinds at t + 100 -> pre-seek audio MUST be flushed immediately!
        let seek_ms = t + 100;
        buf.mark_seek_boundary(seek_ms);
        assert!(buf.recent_wav_window_filtered(5_000, 0, 7_500, seek_ms + 50, true).is_none());

        // Straggler packet from before seek boundary is ignored
        buf.push(&voiced, seek_ms - 20, true);
        assert!(buf.recent_wav_window_filtered(5_000, 0, 7_500, seek_ms + 50, true).is_none());

        // Fresh post-seek audio (1.6s) is cleanly captured with start_ms >= seek_ms!
        let mut t2 = seek_ms;
        for _ in 0..80 {
            t2 += 20;
            buf.push(&voiced, t2, true);
        }
        let clip = buf
            .recent_wav_window_filtered(5_000, 0, 7_500, t2 + 40, true)
            .expect("fresh post-seek audio must be returned");
        assert!(clip.start_ms >= seek_ms, "start_ms {} < seek_ms {}", clip.start_ms, seek_ms);
    }
}
