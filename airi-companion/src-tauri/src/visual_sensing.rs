//! Zero-VRAM Continuous Visual Sensing Core (5 FPS Background Ring Buffer + Active-ROI + Storyboard).
//!
//! Solves missed fast actions & 9:16 Reels/Shorts inside 16:9 windows purely in native Rust (0 MiB VRAM):
//! 1. Dedicated 5 FPS (200ms) background BGRA capture thread completely decoupled from JS & OCR.
//! 2. Spatial-Variance Active Video ROI Auto-Tracker (8x6 grid): ignores 75% static browser chrome
//!    and locks onto the actual playing video region (9:16 Reels/Shorts, 16:9 YouTube, PiP, slides).
//! 3. Motion-Peak Rolling Ring Buffer (up to 60 ROI-cropped frames in Rust RAM, ~12 MB RAM).
//! 4. Pure-Rust Temporal Storyboard Composer: stitches 4 (2x2) or 6 (3x2) peak-action chronological
//!    frames with crisp pixel-drawn `#1 -4s .. #4 NOW` badges into ONE 768px JPEG (~280 VLM tokens!).
//! 5. Throttled native WinRT OCR with geometric persistent-banner auto-masking & monotonic event log.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};
use tauri::State;

const THUMB_W: usize = 64;
const THUMB_H: usize = 36;
const GRID_COLS: usize = 8;
const GRID_ROWS: usize = 6;
const MAX_RING_FRAMES: usize = 60;
const MAX_KEYFRAMES: usize = 16;
const BANNER_PERSIST_MS: u64 = 4_000;
const WORKER_INTERVAL_MS: u64 = 200; // 5 FPS continuous sensing

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRoi {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub locked: bool,
}

impl Default for ActiveRoi {
    fn default() -> Self {
        Self {
            x0: 0.0,
            y0: 0.0,
            x1: 1.0,
            y1: 1.0,
            locked: false,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrLineBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualTickResult {
    pub captured_at: u64,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub change_score: f32,
    pub subtitle_change_score: f32,
    pub hist_distance: f32,
    pub scene_cut: bool,
    pub visual_motion: bool,
    pub visual_swipe: bool,
    pub ocr_ran: bool,
    pub new_ocr_lines: Vec<String>,
    pub last_ocr_seq: u64,
    pub masked_banner_count: usize,
    pub keyframe_stored: bool,
    pub keyframe_count: usize,
    pub ring_frame_count: usize,
    pub active_roi: ActiveRoi,
    pub preview_data_url: Option<String>,
    pub storyboard_data_url: Option<String>,
}

#[derive(Clone)]
pub struct StoredKeyframe {
    pub at_ms: u64,
    pub scene_cut: bool,
    pub data_url: String,
}

#[derive(Clone)]
pub struct RingFrame {
    pub seq: u64,
    pub at_ms: u64,
    pub motion_energy: f32,
    pub scene_cut: bool,
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

pub(crate) struct BannerRecord {
    first_seen_ms: u64,
    last_seen_ms: u64,
    seen_count: u32,
}

struct InnerVisualState {
    window_key: (usize, u32),
    title: String,
    width: u32,
    height: u32,
    last_captured_at: u64,
    prev_thumb_rgb: Option<Vec<u8>>,
    prev_roi_hist: Option<[f32; 48]>,
    cell_activity: [f32; GRID_COLS * GRID_ROWS],
    active_roi: ActiveRoi,
    last_change_score: f32,
    last_sub_score: f32,
    last_hist_dist: f32,
    pending_scene_cut: bool,
    pending_visual_motion: bool,
    pending_visual_swipe: bool,
    last_swipe_at_ms: u64,
    last_keyframe_ms: u64,
    last_ring_ms: u64,
    last_ocr_ms: u64,
    last_preview_ms: u64,
    ring_seq: u64,
    ocr_seq: u64,
    masked_banner_count: usize,
    banners: HashMap<String, BannerRecord>,
    recent_ocr: VecDeque<(u64, String)>,
    ocr_log: VecDeque<(u64, u64, String)>, // (seq, at_ms, text)
    ring_frames: VecDeque<RingFrame>,
    keyframes: VecDeque<StoredKeyframe>,
    latest_preview_url: Option<String>,
    last_storyboard_url: Option<String>,
}

impl Default for InnerVisualState {
    fn default() -> Self {
        Self {
            window_key: (0, 0),
            title: String::new(),
            width: 0,
            height: 0,
            last_captured_at: 0,
            prev_thumb_rgb: None,
            prev_roi_hist: None,
            cell_activity: [0.0; GRID_COLS * GRID_ROWS],
            active_roi: ActiveRoi::default(),
            last_change_score: 0.0,
            last_sub_score: 0.0,
            last_hist_dist: 0.0,
            pending_scene_cut: false,
            pending_visual_motion: false,
            pending_visual_swipe: false,
            last_swipe_at_ms: 0,
            last_keyframe_ms: 0,
            last_ring_ms: 0,
            last_ocr_ms: 0,
            last_preview_ms: 0,
            ring_seq: 0,
            ocr_seq: 0,
            masked_banner_count: 0,
            banners: HashMap::new(),
            recent_ocr: VecDeque::new(),
            ocr_log: VecDeque::new(),
            ring_frames: VecDeque::new(),
            keyframes: VecDeque::new(),
            latest_preview_url: None,
            last_storyboard_url: None,
        }
    }
}

struct WorkerSlot {
    running: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub struct VisualSensingState {
    inner: Arc<Mutex<InnerVisualState>>,
    worker: Mutex<Option<WorkerSlot>>,
}

impl Default for VisualSensingState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(InnerVisualState::default())),
            worker: Mutex::new(None),
        }
    }
}

impl Drop for VisualSensingState {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl VisualSensingState {
    pub fn stop_worker(&self) {
        if let Some(slot) = self.worker.lock().unwrap().take() {
            slot.running.store(false, Ordering::Release);
            let _ = slot.handle.join();
        }
    }

    pub fn reset(&self) {
        self.stop_worker();
        let mut s = self.inner.lock().unwrap();
        *s = InnerVisualState::default();
    }

    pub fn clear_episode_motion(&self) {
        let mut s = self.inner.lock().unwrap();
        s.banners.clear();
        s.recent_ocr.clear();
        s.pending_scene_cut = false;
        s.pending_visual_motion = false;
        s.pending_visual_swipe = false;
    }

    pub fn latest_keyframe(&self) -> Option<StoredKeyframe> {
        self.inner.lock().unwrap().keyframes.back().cloned()
    }

    pub fn recent_keyframes(&self, count: usize) -> Vec<StoredKeyframe> {
        let s = self.inner.lock().unwrap();
        let skip = s.keyframes.len().saturating_sub(count);
        s.keyframes.iter().skip(skip).cloned().collect()
    }

    /// Synthesize a chronological 2x2 or 3x2 temporal storyboard JPEG directly from the 5 FPS Rust RAM ring buffer.
    /// Returns `(storyboard_data_url, panel_count, newest_frame_ms)`.
    pub fn build_temporal_storyboard(
        &self,
        since_ms: u64,
        max_panels: usize,
    ) -> Option<(String, usize, u64)> {
        let frames: Vec<RingFrame> = {
            let s = self.inner.lock().unwrap();
            if s.ring_frames.is_empty() {
                return None;
            }
            let latest_ms = s.ring_frames.back().map(|f| f.at_ms).unwrap_or(0);
            let floor_ms = if since_ms > 0 && latest_ms.saturating_sub(since_ms) <= 18_000 {
                since_ms
            } else {
                latest_ms.saturating_sub(7_500)
            };
            let window: Vec<RingFrame> = s
                .ring_frames
                .iter()
                .filter(|f| f.at_ms >= floor_ms)
                .cloned()
                .collect();
            if window.len() >= 2 {
                window
            } else {
                let take_n = max_panels.clamp(2, 6);
                let skip = s.ring_frames.len().saturating_sub(take_n);
                s.ring_frames.iter().skip(skip).cloned().collect()
            }
        };

        let picked = pick_diverse_chronological_frames(&frames, max_panels.clamp(1, 6));
        if picked.is_empty() {
            return None;
        }
        let newest_ms = picked.last().map(|f| f.at_ms).unwrap_or(0);
        let (bgra, sw, sh) = stitch_storyboard_bgra(&picked)?;
        #[cfg(windows)]
        let url = encode_bgra_resized_jpeg_data_url(&bgra, sw, sh, 840)?;
        #[cfg(not(windows))]
        let url = {
            let _ = (&bgra, sw, sh);
            return None;
        };
        {
            let mut s = self.inner.lock().unwrap();
            s.last_storyboard_url = Some(url.clone());
        }
        Some((url, picked.len(), newest_ms))
    }
}

/// Fast 64x36 RGB thumbnail directly from native BGRA.
pub fn compute_thumb_rgb(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut thumb = vec![0u8; THUMB_W * THUMB_H * 3];
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return thumb;
    }
    for ty in 0..THUMB_H {
        let sy = ty * h / THUMB_H;
        let row = sy * w * 4;
        for tx in 0..THUMB_W {
            let sx = tx * w / THUMB_W;
            let idx = row + sx * 4;
            let out = (ty * THUMB_W + tx) * 3;
            thumb[out] = bgra[idx + 2];
            thumb[out + 1] = bgra[idx + 1];
            thumb[out + 2] = bgra[idx];
        }
    }
    thumb
}

/// Computes normalized 48-bin RGB histogram restricted to the active video ROI inside the 64x36 thumbnail.
pub fn compute_roi_hist(thumb: &[u8], roi: ActiveRoi) -> [f32; 48] {
    let mut hist = [0.0f32; 48];
    if thumb.len() < THUMB_W * THUMB_H * 3 {
        return hist;
    }
    let x0 = ((roi.x0 * THUMB_W as f32).floor() as usize).min(THUMB_W - 1);
    let x1 = ((roi.x1 * THUMB_W as f32).ceil() as usize).clamp(x0 + 1, THUMB_W);
    let y0 = ((roi.y0 * THUMB_H as f32).floor() as usize).min(THUMB_H - 1);
    let y1 = ((roi.y1 * THUMB_H as f32).ceil() as usize).clamp(y0 + 1, THUMB_H);

    let mut count = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = (y * THUMB_W + x) * 3;
            hist[(thumb[idx] as usize) >> 4] += 1.0;
            hist[16 + ((thumb[idx + 1] as usize) >> 4)] += 1.0;
            hist[32 + ((thumb[idx + 2] as usize) >> 4)] += 1.0;
            count += 1;
        }
    }
    let denom = (count.max(1) as f32) * 3.0;
    for bin in &mut hist {
        *bin /= denom;
    }
    hist
}

/// Backward-compatible full-frame thumb + hist helper.
pub fn compute_thumb_and_hist(bgra: &[u8], width: u32, height: u32) -> (Vec<u8>, [f32; 48]) {
    let thumb = compute_thumb_rgb(bgra, width, height);
    let hist = compute_roi_hist(&thumb, ActiveRoi::default());
    (thumb, hist)
}

/// Updates the 8x6 spatial activity EMA map and locks onto the playing video region (e.g. 9:16 Reel inside 16:9 Chrome).
pub fn update_active_roi(
    prev: &[u8],
    curr: &[u8],
    cell_activity: &mut [f32; GRID_COLS * GRID_ROWS],
    current_roi: ActiveRoi,
) -> (ActiveRoi, f32, f32) {
    if prev.len() != curr.len() || prev.len() < THUMB_W * THUMB_H * 3 {
        return (current_roi, 25.0, 25.0);
    }
    let cell_w = THUMB_W / GRID_COLS;
    let cell_h = THUMB_H / GRID_ROWS;

    for cy in 0..GRID_ROWS {
        for cx in 0..GRID_COLS {
            let mut sum = 0u64;
            let mut n = 0u64;
            for y in (cy * cell_h)..((cy + 1) * cell_h) {
                for x in (cx * cell_w)..((cx + 1) * cell_w) {
                    let i = (y * THUMB_W + x) * 3;
                    sum += prev[i].abs_diff(curr[i]) as u64;
                    sum += prev[i + 1].abs_diff(curr[i + 1]) as u64;
                    sum += prev[i + 2].abs_diff(curr[i + 2]) as u64;
                    n += 3;
                }
            }
            let mad = sum as f32 / n.max(1) as f32;
            let ci = cy * GRID_COLS + cx;
            // Decay gently when static so a brief pause doesn't lose the video box, adapt quickly on motion
            cell_activity[ci] = cell_activity[ci] * 0.88 + mad * 0.12;
        }
    }

    let max_act = cell_activity.iter().copied().fold(0.0f32, f32::max);
    let mut next_roi = current_roi;
    if max_act >= 2.0 {
        let thresh = (max_act * 0.22).max(1.1);
        let (mut min_cx, mut min_cy) = (GRID_COLS, GRID_ROWS);
        let (mut max_cx, mut max_cy) = (0usize, 0usize);
        let mut active_cells = 0usize;
        for cy in 0..GRID_ROWS {
            for cx in 0..GRID_COLS {
                if cell_activity[cy * GRID_COLS + cx] >= thresh {
                    min_cx = min_cx.min(cx);
                    min_cy = min_cy.min(cy);
                    max_cx = max_cx.max(cx);
                    max_cy = max_cy.max(cy);
                    active_cells += 1;
                }
            }
        }
        if active_cells >= 4 {
            let tx0 = (min_cx as f32 / GRID_COLS as f32 - 0.03).clamp(0.0, 0.85);
            let ty0 = (min_cy as f32 / GRID_ROWS as f32 - 0.03).clamp(0.0, 0.85);
            let tx1 = ((max_cx + 1) as f32 / GRID_COLS as f32 + 0.03).clamp(tx0 + 0.14, 1.0);
            let ty1 = ((max_cy + 1) as f32 / GRID_ROWS as f32 + 0.03).clamp(ty0 + 0.22, 1.0);
            let w_frac = tx1 - tx0;
            let h_frac = ty1 - ty0;
            if w_frac >= 0.14 && h_frac >= 0.22 {
                if !current_roi.locked {
                    next_roi = ActiveRoi {
                        x0: tx0,
                        y0: ty0,
                        x1: tx1,
                        y1: ty1,
                        locked: true,
                    };
                } else {
                    next_roi = ActiveRoi {
                        x0: current_roi.x0 * 0.78 + tx0 * 0.22,
                        y0: current_roi.y0 * 0.78 + ty0 * 0.22,
                        x1: current_roi.x1 * 0.78 + tx1 * 0.22,
                        y1: current_roi.y1 * 0.78 + ty1 * 0.22,
                        locked: true,
                    };
                }
            }
        }
    }

    // Compute L1 MAD strictly inside the active ROI + lower-third subtitle band of that ROI!
    let x0 = ((next_roi.x0 * THUMB_W as f32).floor() as usize).min(THUMB_W - 1);
    let x1 = ((next_roi.x1 * THUMB_W as f32).ceil() as usize).clamp(x0 + 1, THUMB_W);
    let y0 = ((next_roi.y0 * THUMB_H as f32).floor() as usize).min(THUMB_H - 1);
    let y1 = ((next_roi.y1 * THUMB_H as f32).ceil() as usize).clamp(y0 + 1, THUMB_H);
    let sub_y0 = y0 + ((y1 - y0) * 2 / 3);

    let mut roi_sum = 0u64;
    let mut roi_n = 0u64;
    let mut sub_sum = 0u64;
    let mut sub_n = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * THUMB_W + x) * 3;
            let d = prev[i].abs_diff(curr[i]) as u64
                + prev[i + 1].abs_diff(curr[i + 1]) as u64
                + prev[i + 2].abs_diff(curr[i + 2]) as u64;
            roi_sum += d;
            roi_n += 3;
            if y >= sub_y0 {
                sub_sum += d;
                sub_n += 3;
            }
        }
    }
    let roi_mad = roi_sum as f32 / roi_n.max(1) as f32;
    let sub_mad = sub_sum as f32 / sub_n.max(1) as f32;
    (next_roi, roi_mad, sub_mad)
}

pub fn thumb_l1_metrics(prev: &[u8], curr: &[u8]) -> (f32, f32) {
    if prev.len() != curr.len() || prev.is_empty() {
        return (255.0, 255.0);
    }
    let mut full_sum = 0u64;
    let mut sub_sum = 0u64;
    let mut sub_count = 0u64;
    let sub_start_y = THUMB_H * 2 / 3;
    for y in 0..THUMB_H {
        let row_start = y * THUMB_W * 3;
        let row_end = row_start + THUMB_W * 3;
        for i in row_start..row_end {
            let d = prev[i].abs_diff(curr[i]) as u64;
            full_sum += d;
            if y >= sub_start_y {
                sub_sum += d;
                sub_count += 1;
            }
        }
    }
    let full_mad = full_sum as f32 / prev.len() as f32;
    let sub_mad = if sub_count > 0 {
        sub_sum as f32 / sub_count as f32
    } else {
        full_mad
    };
    (full_mad, sub_mad)
}

/// Histogram intersection distance in [0.0, 1.0]. >= 0.22 strongly indicates a shot boundary / cut.
pub fn histogram_distance(a: &[f32; 48], b: &[f32; 48]) -> f32 {
    let mut intersection = 0.0f32;
    for i in 0..48 {
        intersection += a[i].min(b[i]);
    }
    (1.0 - intersection).clamp(0.0, 1.0)
}

/// Crops the active video ROI from BGRA and resizes to compact RGB (`max_edge` px) for the RAM ring buffer.
pub fn extract_roi_rgb(
    bgra: &[u8],
    width: u32,
    height: u32,
    roi: ActiveRoi,
    max_edge: u32,
) -> (Vec<u8>, u32, u32) {
    let sw = width as usize;
    let sh = height as usize;
    if sw < 2 || sh < 2 || bgra.len() < sw * sh * 4 {
        return (Vec::new(), 0, 0);
    }
    let rx0 = ((roi.x0 * sw as f32).floor() as usize).min(sw - 2);
    let ry0 = ((roi.y0 * sh as f32).floor() as usize).min(sh - 2);
    let rx1 = ((roi.x1 * sw as f32).ceil() as usize).clamp(rx0 + 2, sw);
    let ry1 = ((roi.y1 * sh as f32).ceil() as usize).clamp(ry0 + 2, sh);
    let cw = rx1 - rx0;
    let ch = ry1 - ry0;

    let scale = (max_edge as f64 / cw.max(ch) as f64).min(1.0);
    let dw = ((cw as f64 * scale).round() as usize).max(2);
    let dh = ((ch as f64 * scale).round() as usize).max(2);
    let mut rgb = vec![0u8; dw * dh * 3];
    for y in 0..dh {
        let sy = ry0 + (y * ch / dh);
        let srow = sy * sw * 4;
        let drow = y * dw * 3;
        for x in 0..dw {
            let sx = rx0 + (x * cw / dw);
            let si = srow + sx * 4;
            let di = drow + x * 3;
            rgb[di] = bgra[si + 2];
            rgb[di + 1] = bgra[si + 1];
            rgb[di + 2] = bgra[si];
        }
    }
    (rgb, dw as u32, dh as u32)
}

/// Picks up to `max_panels` frames in strict chronological order:
/// always includes first & last frame, and picks the highest motion-energy peak in each intermediate time bucket!
pub fn pick_diverse_chronological_frames(frames: &[RingFrame], max_panels: usize) -> Vec<RingFrame> {
    let n = frames.len();
    let k = max_panels.clamp(1, 6);
    if n <= k {
        return frames.to_vec();
    }
    if k == 1 {
        return vec![frames[n - 1].clone()];
    }
    if k == 2 {
        return vec![frames[0].clone(), frames[n - 1].clone()];
    }

    let mut chosen = Vec::with_capacity(k);
    chosen.push(frames[0].clone());

    let inner_n = n - 2;
    let buckets = k - 2;
    for b in 0..buckets {
        let b_start = 1 + (b * inner_n) / buckets;
        let b_end = (1 + ((b + 1) * inner_n) / buckets).max(b_start + 1).min(n - 1);
        let mut best_idx = b_start;
        let mut best_score = -1.0f32;
        for i in b_start..b_end {
            let boost = if frames[i].scene_cut { 30.0 } else { 0.0 };
            let score = frames[i].motion_energy + boost;
            if score > best_score {
                best_score = score;
                best_idx = i;
            }
        }
        chosen.push(frames[best_idx].clone());
    }
    chosen.push(frames[n - 1].clone());
    chosen
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        's' | 'S' => [0x0E, 0x11, 0x10, 0x0E, 0x01, 0x11, 0x0E],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0x00; 7],
    }
}

fn draw_badge(
    bgra: &mut [u8],
    canvas_w: usize,
    canvas_h: usize,
    x0: usize,
    y0: usize,
    label: &str,
    accent_bgr: [u8; 3],
) {
    let scale = 2usize;
    let char_w = 6 * scale;
    let pad_x = 6usize;
    let pad_y = 4usize;
    let box_w = label.chars().count() * char_w + pad_x * 2;
    let box_h = 7 * scale + pad_y * 2;
    for y in y0..(y0 + box_h).min(canvas_h) {
        for x in x0..(x0 + box_w).min(canvas_w) {
            let di = (y * canvas_w + x) * 4;
            bgra[di] = accent_bgr[0];
            bgra[di + 1] = accent_bgr[1];
            bgra[di + 2] = accent_bgr[2];
            bgra[di + 3] = 255;
        }
    }
    for (ci, ch) in label.chars().enumerate() {
        let rows = glyph_5x7(ch);
        let gx = x0 + pad_x + ci * char_w;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5usize {
                if (bits >> (4 - rx)) & 1 == 1 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + rx * scale + sx;
                            let py = y0 + pad_y + ry * scale + sy;
                            if px < canvas_w && py < canvas_h {
                                let di = (py * canvas_w + px) * 4;
                                bgra[di] = 255;
                                bgra[di + 1] = 255;
                                bgra[di + 2] = 255;
                                bgra[di + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Pure-Rust Temporal Storyboard Stitcher: combines 1..6 chronological frames into ONE crisp BGRA grid
/// with clean borders and `#1 -4s .. #4 NOW` panel labels.
pub fn stitch_storyboard_bgra(frames: &[RingFrame]) -> Option<(Vec<u8>, u32, u32)> {
    let count = frames.len();
    if count == 0 {
        return None;
    }
    let (cols, rows) = match count {
        1 => (1usize, 1usize),
        2 => (2, 1),
        3 | 4 => (2, 2),
        _ => (3, 2),
    };
    let sample = &frames[count - 1];
    let is_portrait = sample.height > sample.width;
    let (cell_w, cell_h) = if is_portrait {
        if cols == 3 { (248usize, 320usize) } else { (300usize, 380usize) }
    } else if cols == 3 {
        (264usize, 198usize)
    } else {
        (380usize, 256usize)
    };
    let gap = 6usize;
    let canvas_w = cols * cell_w + (cols + 1) * gap;
    let canvas_h = rows * cell_h + (rows + 1) * gap;
    let mut canvas = vec![0u8; canvas_w * canvas_h * 4];
    // Dark neutral slate background (#12161c)
    for px in canvas.chunks_exact_mut(4) {
        px[0] = 28;
        px[1] = 22;
        px[2] = 18;
        px[3] = 255;
    }

    let newest_ms = frames[count - 1].at_ms;
    for (idx, frame) in frames.iter().take(cols * rows).enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let cx0 = gap + col * (cell_w + gap);
        let cy0 = gap + row * (cell_h + gap);

        let fw = frame.width as usize;
        let fh = frame.height as usize;
        if fw >= 2 && fh >= 2 && frame.rgb.len() >= fw * fh * 3 {
            // Preserve aspect ratio inside cell
            let scale = (cell_w as f64 / fw as f64).min(cell_h as f64 / fh as f64);
            let rw = ((fw as f64 * scale).round() as usize).clamp(1, cell_w);
            let rh = ((fh as f64 * scale).round() as usize).clamp(1, cell_h);
            let ox = cx0 + (cell_w - rw) / 2;
            let oy = cy0 + (cell_h - rh) / 2;
            for y in 0..rh {
                let sy = y * fh / rh;
                let srow = sy * fw * 3;
                let drow = (oy + y) * canvas_w * 4;
                for x in 0..rw {
                    let sx = x * fw / rw;
                    let si = srow + sx * 3;
                    let di = drow + (ox + x) * 4;
                    canvas[di] = frame.rgb[si + 2];
                    canvas[di + 1] = frame.rgb[si + 1];
                    canvas[di + 2] = frame.rgb[si];
                    canvas[di + 3] = 255;
                }
            }
        }

        let is_last = idx + 1 == count;
        let delta_s = newest_ms.saturating_sub(frame.at_ms) as f32 / 1000.0;
        let label = if is_last {
            format!("#{} NOW", idx + 1)
        } else if delta_s < 1.0 {
            format!("#{} -0.{}s", idx + 1, ((delta_s * 10.0).round() as u32).clamp(1, 9))
        } else {
            format!("#{} -{}s", idx + 1, delta_s.round() as u32)
        };
        let accent = if is_last {
            [62, 138, 68] // green for NOW
        } else {
            [115, 72, 42] // deep blue-slate for earlier steps
        };
        draw_badge(&mut canvas, canvas_w, canvas_h, cx0 + 4, cy0 + 4, &label, accent);
    }

    Some((canvas, canvas_w as u32, canvas_h as u32))
}

fn normalize_ocr_key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() || ('\u{AC00}'..='\u{D7A3}').contains(c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Geometric fixed-banner filter: suppresses persistent Shorts/Reels headers & watermarks by bbox persistence.
pub fn filter_persistent_banners(
    lines: Vec<OcrLineBox>,
    now_ms: u64,
    banners: &mut HashMap<String, BannerRecord>,
    recent_ocr: &mut VecDeque<(u64, String)>,
) -> (Vec<String>, usize) {
    banners.retain(|_, rec| now_ms.saturating_sub(rec.last_seen_ms) <= 12_000);
    while recent_ocr
        .front()
        .is_some_and(|(ts, _)| now_ms.saturating_sub(*ts) > 15_000)
    {
        recent_ocr.pop_front();
    }

    let mut fresh = Vec::new();
    let mut masked_count = 0usize;

    for line in lines {
        let clean = line.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let norm = normalize_ocr_key(&clean);
        if norm.chars().count() < 2 {
            continue;
        }
        let qx = (line.x * 20.0).round() as i32;
        let qy = (line.y * 20.0).round() as i32;
        let spatial_key = format!("{qx}:{qy}:{norm}");

        let entry = banners.entry(spatial_key).or_insert(BannerRecord {
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
            seen_count: 0,
        });
        entry.last_seen_ms = now_ms;
        entry.seen_count += 1;

        let is_top_banner = line.y < 0.18 && entry.seen_count >= 2;
        let is_persistent =
            now_ms.saturating_sub(entry.first_seen_ms) >= BANNER_PERSIST_MS && entry.seen_count >= 2;
        if is_top_banner || is_persistent {
            masked_count += 1;
            continue;
        }

        if recent_ocr.iter().any(|(_, old)| old == &norm) {
            continue;
        }
        recent_ocr.push_back((now_ms, norm));
        if recent_ocr.len() > 24 {
            recent_ocr.pop_front();
        }
        fresh.push(clean);
    }

    (fresh, masked_count)
}

#[cfg(windows)]
fn run_winrt_ocr_bgra(bgra: &[u8], width: u32, height: u32) -> Vec<OcrLineBox> {
    use windows::{
        Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
        Media::Ocr::OcrEngine,
        Security::Cryptography::CryptographicBuffer,
    };

    if width < 16 || height < 16 || bgra.len() < (width as usize) * (height as usize) * 4 {
        return Vec::new();
    }
    let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() else {
        return Vec::new();
    };
    let Ok(ibuf) = CryptographicBuffer::CreateFromByteArray(bgra) else {
        return Vec::new();
    };
    let Ok(bitmap) = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    ) else {
        return Vec::new();
    };
    let Ok(op) = engine.RecognizeAsync(&bitmap) else {
        return Vec::new();
    };
    let Ok(result) = op.join() else {
        return Vec::new();
    };
    let Ok(lines) = result.Lines() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let count = lines.Size().unwrap_or(0).min(40);
    let fw = width as f32;
    let fh = height as f32;
    for i in 0..count {
        let Ok(line) = lines.GetAt(i) else {
            continue;
        };
        let text = line
            .Text()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default()
            .trim()
            .to_string();
        if text.is_empty() {
            continue;
        }
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (fw, fh, 0.0f32, 0.0f32);
        if let Ok(words) = line.Words() {
            let wcount = words.Size().unwrap_or(0);
            for j in 0..wcount {
                if let Ok(word) = words.GetAt(j) {
                    if let Ok(r) = word.BoundingRect() {
                        min_x = min_x.min(r.X);
                        min_y = min_y.min(r.Y);
                        max_x = max_x.max(r.X + r.Width);
                        max_y = max_y.max(r.Y + r.Height);
                    }
                }
            }
        }
        if max_x <= min_x || max_y <= min_y {
            (min_x, min_y, max_x, max_y) = (0.0, 0.0, fw, fh);
        }
        out.push(OcrLineBox {
            text,
            x: (min_x / fw).clamp(0.0, 1.0),
            y: (min_y / fh).clamp(0.0, 1.0),
            w: ((max_x - min_x) / fw).clamp(0.0, 1.0),
            h: ((max_y - min_y) / fh).clamp(0.0, 1.0),
        });
    }
    out
}

#[cfg(windows)]
fn encode_bgra_resized_jpeg_data_url(
    bgra: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
) -> Option<String> {
    use windows::{
        Graphics::Imaging::{BitmapEncoder, BitmapPixelFormat, SoftwareBitmap},
        Security::Cryptography::CryptographicBuffer,
        Storage::Streams::{DataReader, InMemoryRandomAccessStream},
    };

    let (sw, sh) = (width as usize, height as usize);
    if sw < 2 || sh < 2 || bgra.len() < sw * sh * 4 {
        return None;
    }
    let scale = (max_edge as f64 / sw.max(sh) as f64).min(1.0);
    let dw = ((sw as f64 * scale).round() as usize).max(2);
    let dh = ((sh as f64 * scale).round() as usize).max(2);

    let resized: Vec<u8> = if dw == sw && dh == sh {
        bgra[..sw * sh * 4].to_vec()
    } else {
        let mut buf = vec![0u8; dw * dh * 4];
        for y in 0..dh {
            let sy = y * sh / dh;
            let srow = sy * sw * 4;
            let drow = y * dw * 4;
            for x in 0..dw {
                let sx = x * sw / dw;
                let si = srow + sx * 4;
                let di = drow + x * 4;
                buf[di] = bgra[si];
                buf[di + 1] = bgra[si + 1];
                buf[di + 2] = bgra[si + 2];
                buf[di + 3] = 255;
            }
        }
        buf
    };

    let ibuf = CryptographicBuffer::CreateFromByteArray(&resized).ok()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        dw as i32,
        dh as i32,
    )
    .ok()?;
    let stream = InMemoryRandomAccessStream::new().ok()?;
    let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::JpegEncoderId().ok()?, &stream)
        .ok()?
        .join()
        .ok()?;
    encoder.SetSoftwareBitmap(&bitmap).ok()?;
    encoder.FlushAsync().ok()?.join().ok()?;

    let size = stream.Size().ok()? as u32;
    if size == 0 {
        return None;
    }
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    reader.LoadAsync(size).ok()?.join().ok()?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)))
}

#[cfg(windows)]
fn encode_rgb_jpeg_data_url(rgb: &[u8], width: u32, height: u32) -> Option<String> {
    let n = (width as usize) * (height as usize);
    if width < 2 || height < 2 || rgb.len() < n * 3 {
        return None;
    }
    let mut bgra = vec![255u8; n * 4];
    for i in 0..n {
        bgra[i * 4] = rgb[i * 3 + 2];
        bgra[i * 4 + 1] = rgb[i * 3 + 1];
        bgra[i * 4 + 2] = rgb[i * 3];
    }
    encode_bgra_resized_jpeg_data_url(&bgra, width, height, width.max(height))
}

fn process_captured_frame(
    inner: &Arc<Mutex<InnerVisualState>>,
    window: usize,
    pid: u32,
    frame: crate::app_audio::NativeBgraFrame,
    allow_ocr: bool,
    force_kf: bool,
) {
    let thumb = compute_thumb_rgb(&frame.bgra, frame.width, frame.height);
    let (
        roi,
        roi_mad,
        sub_mad,
        h_dist,
        cut,
        motion,
        swipe,
        need_ring,
        need_kf,
        need_ocr,
        need_preview,
    ) = {
        let mut s = inner.lock().unwrap();
        if s.window_key != (window, pid) {
            *s = InnerVisualState::default();
            s.window_key = (window, pid);
        }
        let first = s.prev_thumb_rgb.is_none();
        let (next_roi, r_mad, s_mad) = {
            let InnerVisualState {
                prev_thumb_rgb,
                cell_activity,
                active_roi,
                ..
            } = &mut *s;
            if let Some(prev) = prev_thumb_rgb.as_deref() {
                update_active_roi(prev, &thumb, cell_activity, *active_roi)
            } else {
                (ActiveRoi::default(), 28.0, 28.0)
            }
        };
        let hist = compute_roi_hist(&thumb, next_roi);
        let h_d = s
            .prev_roi_hist
            .as_ref()
            .map(|p| histogram_distance(p, &hist))
            .unwrap_or(0.5);

        let is_cut = !first && (h_d >= 0.24 || r_mad >= 24.0);
        let is_swipe = !first
            && h_d >= 0.44
            && r_mad >= 30.0
            && frame.captured_at.saturating_sub(s.last_swipe_at_ms) >= 1_800;
        let is_motion = !first && !is_cut && (r_mad >= 4.5 || h_d >= 0.065);

        let want_ring = first
            || force_kf
            || is_cut
            || is_swipe
            || ((r_mad >= 3.5 || h_d >= 0.05)
                && frame.captured_at.saturating_sub(s.last_ring_ms) >= 280)
            || frame.captured_at.saturating_sub(s.last_ring_ms) >= 1_000;
        let want_kf = first
            || force_kf
            || is_cut
            || is_swipe
            || frame.captured_at.saturating_sub(s.last_keyframe_ms) >= 2_500;
        let want_ocr = allow_ocr
            && (first
                || ((is_cut || is_swipe || s_mad >= 3.8 || r_mad >= 5.5)
                    && frame.captured_at.saturating_sub(s.last_ocr_ms) >= 900));
        let want_preview =
            first || is_cut || is_motion || frame.captured_at.saturating_sub(s.last_preview_ms) >= 350;

        s.prev_thumb_rgb = Some(thumb);
        s.prev_roi_hist = Some(hist);
        s.active_roi = next_roi;
        s.title = frame.title.clone();
        s.width = frame.width;
        s.height = frame.height;
        s.last_captured_at = frame.captured_at;
        s.last_change_score = r_mad;
        s.last_sub_score = s_mad;
        s.last_hist_dist = h_d;
        if is_cut {
            s.pending_scene_cut = true;
        }
        if is_motion {
            s.pending_visual_motion = true;
        }
        if is_swipe {
            s.pending_visual_swipe = true;
            s.last_swipe_at_ms = frame.captured_at;
        }
        (
            next_roi,
            r_mad,
            s_mad,
            h_d,
            is_cut,
            is_motion,
            is_swipe,
            want_ring,
            want_kf,
            want_ocr,
            want_preview,
        )
    };

    // Fast ROI crop for the 5 FPS RAM ring buffer (<1ms CPU)
    let ring_rgb = if need_ring || need_preview {
        Some(extract_roi_rgb(&frame.bgra, frame.width, frame.height, roi, 384))
    } else {
        None
    };

    #[cfg(windows)]
    let preview_url = if need_preview {
        ring_rgb
            .as_ref()
            .and_then(|(rgb, rw, rh)| encode_rgb_jpeg_data_url(rgb, *rw, *rh))
    } else {
        None
    };
    #[cfg(not(windows))]
    let preview_url: Option<String> = None;

    #[cfg(windows)]
    let kf_url = if need_kf {
        encode_bgra_resized_jpeg_data_url(&frame.bgra, frame.width, frame.height, 768)
    } else {
        None
    };
    #[cfg(not(windows))]
    let kf_url: Option<String> = None;

    #[cfg(windows)]
    let raw_ocr = if need_ocr {
        run_winrt_ocr_bgra(&frame.bgra, frame.width, frame.height)
    } else {
        Vec::new()
    };
    #[cfg(not(windows))]
    let raw_ocr: Vec<OcrLineBox> = Vec::new();

    let mut s = inner.lock().unwrap();
    if need_ring {
        if let Some((rgb, rw, rh)) = ring_rgb {
            if rw >= 2 && rh >= 2 {
                s.ring_seq += 1;
                let seq = s.ring_seq;
                s.last_ring_ms = frame.captured_at;
                s.ring_frames.push_back(RingFrame {
                    seq,
                    at_ms: frame.captured_at,
                    motion_energy: roi_mad + h_dist * 55.0,
                    scene_cut: cut || swipe,
                    width: rw,
                    height: rh,
                    rgb,
                });
                while s.ring_frames.len() > MAX_RING_FRAMES {
                    s.ring_frames.pop_front();
                }
            }
        }
    }
    if let Some(p_url) = preview_url {
        s.last_preview_ms = frame.captured_at;
        s.latest_preview_url = Some(p_url);
    }
    if let Some(k_url) = kf_url {
        s.last_keyframe_ms = frame.captured_at;
        s.keyframes.push_back(StoredKeyframe {
            at_ms: frame.captured_at,
            scene_cut: cut || swipe,
            data_url: k_url,
        });
        while s.keyframes.len() > MAX_KEYFRAMES {
            s.keyframes.pop_front();
        }
    }
    if need_ocr {
        s.last_ocr_ms = frame.captured_at;
        let InnerVisualState {
            banners,
            recent_ocr,
            ..
        } = &mut *s;
        let (fresh, masked) =
            filter_persistent_banners(raw_ocr, frame.captured_at, banners, recent_ocr);
        s.masked_banner_count = masked;
        for line in fresh {
            s.ocr_seq += 1;
            let seq = s.ocr_seq;
            s.ocr_log.push_back((seq, frame.captured_at, line));
            while s.ocr_log.len() > 60 {
                s.ocr_log.pop_front();
            }
        }
    }
    let _ = (sub_mad, motion);
}

#[tauri::command]
pub fn v2_start_visual_stream(
    window: usize,
    pid: u32,
    state: State<'_, VisualSensingState>,
) -> Result<(), String> {
    state.stop_worker();
    {
        let mut s = state.inner.lock().unwrap();
        *s = InnerVisualState::default();
        s.window_key = (window, pid);
    }
    let running = Arc::new(AtomicBool::new(true));
    let worker_flag = running.clone();
    let inner = state.inner.clone();
    let handle = std::thread::Builder::new()
        .name("visual-5fps".into())
        .spawn(move || {
            while worker_flag.load(Ordering::Acquire) {
                let tick_start = std::time::Instant::now();
                if let Ok(frame) = crate::app_audio::capture_window_bgra_native(window, pid) {
                    process_captured_frame(&inner, window, pid, frame, true, false);
                }
                let elapsed = tick_start.elapsed();
                let target = Duration::from_millis(WORKER_INTERVAL_MS);
                if elapsed < target {
                    std::thread::sleep(target - elapsed);
                }
            }
        })
        .map_err(|e| format!("5 FPS 시각 스레드 시작 실패: {e}"))?;

    *state.worker.lock().unwrap() = Some(WorkerSlot { running, handle });
    Ok(())
}

#[tauri::command]
pub fn v2_stop_visual_stream(state: State<'_, VisualSensingState>) {
    state.stop_worker();
}

/// Ultra-fast (<0.5ms) non-blocking read of the 5 FPS background visual ring buffer & OCR log.
#[tauri::command]
pub fn v2_poll_visual_summary(
    since_ocr_seq: Option<u64>,
    include_preview: Option<bool>,
    include_storyboard: Option<bool>,
    state: State<'_, VisualSensingState>,
) -> VisualTickResult {
    let floor_seq = since_ocr_seq.unwrap_or(0);
    let want_preview = include_preview.unwrap_or(false);
    let want_sb = include_storyboard.unwrap_or(false);
    let mut s = state.inner.lock().unwrap();
    let new_ocr_lines: Vec<String> = s
        .ocr_log
        .iter()
        .filter(|(seq, _, _)| *seq > floor_seq)
        .map(|(_, _, txt)| txt.clone())
        .collect();
    let cut = s.pending_scene_cut;
    let motion = s.pending_visual_motion;
    let swipe = s.pending_visual_swipe;
    s.pending_scene_cut = false;
    s.pending_visual_motion = false;
    s.pending_visual_swipe = false;

    VisualTickResult {
        captured_at: s.last_captured_at,
        title: s.title.clone(),
        width: s.width,
        height: s.height,
        change_score: (s.last_change_score * 10.0).round() / 10.0,
        subtitle_change_score: (s.last_sub_score * 10.0).round() / 10.0,
        hist_distance: (s.last_hist_dist * 1000.0).round() / 1000.0,
        scene_cut: cut,
        visual_motion: motion,
        visual_swipe: swipe,
        ocr_ran: !new_ocr_lines.is_empty(),
        new_ocr_lines,
        last_ocr_seq: s.ocr_seq,
        masked_banner_count: s.masked_banner_count,
        keyframe_stored: !s.keyframes.is_empty(),
        keyframe_count: s.keyframes.len(),
        ring_frame_count: s.ring_frames.len(),
        active_roi: s.active_roi,
        preview_data_url: if want_preview {
            s.latest_preview_url.clone()
        } else {
            None
        },
        storyboard_data_url: if want_sb {
            s.last_storyboard_url.clone()
        } else {
            None
        },
    }
}

/// On-demand single synchronous visual tick (also forces an immediate fresh capture when user submits chat).
#[tauri::command]
pub async fn v2_sense_visual_tick(
    window: usize,
    pid: u32,
    force_keyframe: Option<bool>,
    run_ocr: Option<bool>,
    include_preview: Option<bool>,
    state: State<'_, VisualSensingState>,
) -> Result<VisualTickResult, String> {
    let force_kf = force_keyframe.unwrap_or(false);
    let allow_ocr = run_ocr.unwrap_or(true);
    let want_preview = include_preview.unwrap_or(false);
    let inner = state.inner.clone();
    let prev_ocr_seq = inner.lock().unwrap().ocr_seq;

    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let frame = crate::app_audio::capture_window_bgra_native(window, pid)?;
        process_captured_frame(&inner, window, pid, frame, allow_ocr, force_kf);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;

    Ok(v2_poll_visual_summary(
        Some(prev_ocr_seq),
        Some(want_preview),
        Some(false),
        state,
    ))
}

#[tauri::command]
pub fn v2_reset_visual_sensing(
    visual: State<'_, VisualSensingState>,
    os: State<'_, crate::os_sensing::OsSensingState>,
) {
    visual.reset();
    os.clear_cursors();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_boundary_detector_distinguishes_cut_from_static_frame() {
        let dark = vec![20u8; 64 * 36 * 4];
        let mut bright = vec![230u8; 64 * 36 * 4];
        for px in bright.chunks_exact_mut(4) {
            px[0] = 240;
            px[1] = 200;
            px[2] = 40;
            px[3] = 255;
        }
        let (t1, h1) = compute_thumb_and_hist(&dark, 64, 36);
        let (t2, h2) = compute_thumb_and_hist(&bright, 64, 36);
        assert_eq!(histogram_distance(&h1, &h1), 0.0);
        assert!(histogram_distance(&h1, &h2) > 0.5);
        let (mad, _) = thumb_l1_metrics(&t1, &t2);
        assert!(mad > 100.0);
    }

    #[test]
    fn active_roi_locks_onto_vertical_center_reel_ignoring_static_chrome() {
        // Simulate 16:9 Chrome window (64x36 thumb) where only center 25% (x=24..40) changes!
        let prev = vec![240u8; THUMB_W * THUMB_H * 3];
        let mut curr = prev.clone();
        for y in 2..34 {
            for x in 24..40 {
                let i = (y * THUMB_W + x) * 3;
                curr[i] = 40;
                curr[i + 1] = 80;
                curr[i + 2] = 160;
            }
        }
        let mut activity = [0.0f32; GRID_COLS * GRID_ROWS];
        let mut roi = ActiveRoi::default();
        let mut last_mad = 0.0f32;
        for _ in 0..8 {
            let (next_roi, r_mad, _) = update_active_roi(&prev, &curr, &mut activity, roi);
            roi = next_roi;
            last_mad = r_mad;
        }
        assert!(roi.locked);
        assert!(roi.x0 >= 0.25 && roi.x1 <= 0.75, "ROI should lock to center reel: {roi:?}");
        // Whole-frame MAD would be diluted by 75% static borders, but ROI MAD stays huge!
        assert!(last_mad > 80.0, "ROI MAD should reflect real video motion: {last_mad}");
    }

    #[test]
    fn peak_motion_picker_preserves_all_three_actions_chronologically() {
        let mut frames = Vec::new();
        for i in 0..12 {
            let energy = match i {
                2 => 45.0,  // Action 1 peak
                6 => 52.0,  // Action 2 peak
                9 => 48.0,  // Action 3 peak
                _ => 3.0,
            };
            frames.push(RingFrame {
                seq: i as u64 + 1,
                at_ms: 1000 + i as u64 * 300,
                motion_energy: energy,
                scene_cut: false,
                width: 40,
                height: 60,
                rgb: vec![(i * 20) as u8; 40 * 60 * 3],
            });
        }
        let picked = pick_diverse_chronological_frames(&frames, 5);
        assert_eq!(picked.len(), 5);
        // Must include first, Action 1 (#3), Action 2 (#7), Action 3 (#10), and latest (#12) in order!
        let seqs: Vec<u64> = picked.iter().map(|f| f.seq).collect();
        assert_eq!(seqs, vec![1, 3, 7, 10, 12]);

        let (bgra, w, h) = stitch_storyboard_bgra(&picked).unwrap();
        assert_eq!(bgra.len(), (w as usize) * (h as usize) * 4);
        assert!(w >= 700 && h >= 600);
    }

    #[test]
    fn spatial_banner_masking_suppresses_persistent_shorts_title_while_keeping_new_subtitles() {
        let mut banners = HashMap::new();
        let mut recent = VecDeque::new();
        let top_banner = OcrLineBox {
            text: "4000년 중국 무술이 최강의 원시인과 맞붙은 결과".into(),
            x: 0.1,
            y: 0.05,
            w: 0.8,
            h: 0.08,
        };
        let sub1 = OcrLineBox {
            text: "그는 고문을 여섯 번 견뎠다".into(),
            x: 0.15,
            y: 0.82,
            w: 0.7,
            h: 0.06,
        };
        let (fresh1, masked1) = filter_persistent_banners(
            vec![top_banner.clone(), sub1],
            1_000,
            &mut banners,
            &mut recent,
        );
        assert_eq!(fresh1.len(), 2);
        assert_eq!(masked1, 0);

        let sub2 = OcrLineBox {
            text: "그리고 군주론을 메디치 가문에 바쳤다".into(),
            x: 0.15,
            y: 0.82,
            w: 0.7,
            h: 0.06,
        };
        let (fresh2, masked2) = filter_persistent_banners(
            vec![top_banner, sub2],
            6_000,
            &mut banners,
            &mut recent,
        );
        assert_eq!(masked2, 1);
        assert_eq!(fresh2, vec!["그리고 군주론을 메디치 가문에 바쳤다"]);
    }
}
