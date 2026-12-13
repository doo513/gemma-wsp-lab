//! Zero-VRAM Continuous Full-Window Visual Sensing Core (5 FPS + 1280px Bilinear + Beat Snapshot Archive).
//!
//! Architectural principles:
//! 1. ALWAYS captures 100% of the shared window — ZERO destructive auto-cropping.
//! 2. Uses an 8x6 spatial tile-max metric purely for motion sensitivity (detects small animated areas
//!    inside wide windows without ever cropping a single pixel).
//! 3. High-quality Bilinear resampling (`1280px` full-window JPEG keyframes for VLM vision, `768px`
//!    Bilinear live UI preview) so Korean nicknames, small subtitles, and anime faces stay crisp.
//! 4. Dedicated 5 FPS (200ms) Rust background worker decoupled from JS & throttled WinRT OCR.
//! 5. Per-Beat Original 1280px JPEG Archive (up to 60 beats = 30+ min in ~5–6 MB RAM) for direct
//!    side-by-side past-vs-present visual recall in Stage 3.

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
const MAX_KEYFRAMES: usize = 20;
const MAX_BEAT_SNAPSHOTS: usize = 60;
const BANNER_PERSIST_MS: u64 = 4_000;
const WORKER_INTERVAL_MS: u64 = 200; // 5 FPS continuous sensing
const VLM_DEFAULT_EDGE: u32 = 768;
const VLM_HD_EDGE: u32 = 1280;
const PREVIEW_MAX_EDGE: u32 = 768;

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
    pub tile_max_score: f32,
    pub subtitle_change_score: f32,
    pub hist_distance: f32,
    pub scene_cut: bool,
    pub visual_motion: bool,
    pub ocr_ran: bool,
    pub new_ocr_lines: Vec<String>,
    pub last_ocr_seq: u64,
    pub masked_banner_count: usize,
    pub keyframe_count: usize,
    pub beat_snapshot_count: usize,
    pub preview_data_url: Option<String>,
}

#[derive(Clone)]
pub struct StoredKeyframe {
    pub at_ms: u64,
    pub motion_energy: f32,
    pub scene_cut: bool,
    pub data_url: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BeatSnapshot {
    pub beat_id: u64,
    pub at_ms: u64,
    pub ts_label: String,
    #[serde(skip_serializing)]
    pub data_url: String,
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
    prev_hist: Option<[f32; 48]>,
    last_change_score: f32,
    last_tile_max_score: f32,
    last_sub_score: f32,
    last_hist_dist: f32,
    pending_scene_cut: bool,
    pending_visual_motion: bool,
    last_keyframe_ms: u64,
    last_ocr_ms: u64,
    last_preview_ms: u64,
    ocr_seq: u64,
    masked_banner_count: usize,
    banners: HashMap<String, BannerRecord>,
    recent_ocr: VecDeque<(u64, String)>,
    ocr_log: VecDeque<(u64, u64, String)>, // (seq, at_ms, text)
    keyframes: VecDeque<StoredKeyframe>,   // Fast 768px full-window Bilinear JPEGs (~140 tok each)
    beat_snapshots: VecDeque<BeatSnapshot>, // Future Step 2 archive
    latest_preview_url: Option<String>,    // 768px full-window Bilinear JPEG shared with UI preview
    latest_raw_bgra: Option<(Vec<u8>, u32, u32, u64)>, // On-demand 1280px HD encoding only for text/chart queries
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
            prev_hist: None,
            last_change_score: 0.0,
            last_tile_max_score: 0.0,
            last_sub_score: 0.0,
            last_hist_dist: 0.0,
            pending_scene_cut: false,
            pending_visual_motion: false,
            last_keyframe_ms: 0,
            last_ocr_ms: 0,
            last_preview_ms: 0,
            ocr_seq: 0,
            masked_banner_count: 0,
            banners: HashMap::new(),
            recent_ocr: VecDeque::new(),
            ocr_log: VecDeque::new(),
            keyframes: VecDeque::new(),
            beat_snapshots: VecDeque::new(),
            latest_preview_url: None,
            latest_raw_bgra: None,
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

    pub fn latest_keyframe(&self) -> Option<StoredKeyframe> {
        self.inner.lock().unwrap().keyframes.back().cloned()
    }

    /// Encodes the latest captured full window at crisp 1280px Bilinear on-demand (for small text/charts).
    #[allow(dead_code)]
    pub fn latest_hd_keyframe_1280(&self) -> Option<StoredKeyframe> {
        let raw = self.inner.lock().unwrap().latest_raw_bgra.clone()?;
        #[cfg(windows)]
        {
            let url = encode_bgra_bilinear_jpeg_data_url(&raw.0, raw.1, raw.2, VLM_HD_EDGE)?;
            return Some(StoredKeyframe {
                at_ms: raw.3,
                motion_energy: 0.0,
                scene_cut: false,
                data_url: url,
            });
        }
        #[cfg(not(windows))]
        {
            let _ = raw;
            None
        }
    }

    /// Picks up to `max_frames` representative 768px full-window frames since `since_ms`
    /// (always ending with the newest frame; when `max_frames >= 2` and >=2 keyframes exist,
    /// guarantees a distinct prior frame + newest frame so temporal motion/animation is always visible!).
    pub fn representative_keyframes_since(
        &self,
        since_ms: u64,
        max_frames: usize,
    ) -> Vec<StoredKeyframe> {
        let s = self.inner.lock().unwrap();
        if s.keyframes.is_empty() {
            return Vec::new();
        }
        let k = max_frames.clamp(1, 3);
        let candidates: Vec<StoredKeyframe> = if since_ms > 0 {
            let list: Vec<StoredKeyframe> = s
                .keyframes
                .iter()
                .filter(|f| f.at_ms > since_ms)
                .cloned()
                .collect();
            if list.len() >= k {
                list
            } else {
                // Fall back to recent buffer so 2-frame motion/art comparison ALWAYS has a distinct earlier frame!
                s.keyframes.iter().rev().take(8).cloned().collect::<Vec<_>>().into_iter().rev().collect()
            }
        } else {
            s.keyframes.iter().cloned().collect()
        };

        let n = candidates.len();
        if n <= k {
            return candidates;
        }
        if k == 1 {
            return vec![candidates[n - 1].clone()];
        }
        if k == 2 {
            // Pick earliest strong change or first + latest
            let mid_idx = (0..(n - 1))
                .max_by(|&a, &b| {
                    let sa = candidates[a].motion_energy + if candidates[a].scene_cut { 25.0 } else { 0.0 };
                    let sb = candidates[b].motion_energy + if candidates[b].scene_cut { 25.0 } else { 0.0 };
                    sa.total_cmp(&sb)
                })
                .unwrap_or(0);
            return vec![candidates[mid_idx].clone(), candidates[n - 1].clone()];
        }
        // k == 3: earliest + peak middle + latest
        let mid_idx = (1..(n - 1))
            .max_by(|&a, &b| {
                let sa = candidates[a].motion_energy + if candidates[a].scene_cut { 25.0 } else { 0.0 };
                let sb = candidates[b].motion_energy + if candidates[b].scene_cut { 25.0 } else { 0.0 };
                sa.total_cmp(&sb)
            })
            .unwrap_or(n / 2);
        vec![
            candidates[0].clone(),
            candidates[mid_idx].clone(),
            candidates[n - 1].clone(),
        ]
    }

    /// Stage 3: Pin the current crisp 1280px keyframe as a permanent Beat Snapshot in RAM (~100 KB each, 60 beats ≈ 6 MB).
    pub fn store_beat_snapshot(&self, beat_id: u64, ts_label: String) -> Option<BeatSnapshot> {
        let mut s = self.inner.lock().unwrap();
        let kf = s.keyframes.back()?.clone();
        let snap = BeatSnapshot {
            beat_id,
            at_ms: kf.at_ms,
            ts_label,
            data_url: kf.data_url,
        };
        s.beat_snapshots.push_back(snap.clone());
        while s.beat_snapshots.len() > MAX_BEAT_SNAPSHOTS {
            s.beat_snapshots.pop_front();
        }
        Some(snap)
    }

    pub fn get_beat_snapshot(&self, beat_id: u64) -> Option<BeatSnapshot> {
        self.inner
            .lock()
            .unwrap()
            .beat_snapshots
            .iter()
            .find(|b| b.beat_id == beat_id)
            .cloned()
    }

    pub fn clear_beat_snapshots(&self) {
        self.inner.lock().unwrap().beat_snapshots.clear();
    }
}

/// Fast 64x36 RGB thumbnail + 48-bin RGB histogram across the full shared window.
pub fn compute_thumb_and_hist(bgra: &[u8], width: u32, height: u32) -> (Vec<u8>, [f32; 48]) {
    let w = width as usize;
    let h = height as usize;
    let mut thumb = vec![0u8; THUMB_W * THUMB_H * 3];
    let mut hist = [0.0f32; 48];
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return (thumb, hist);
    }
    let total_px = (THUMB_W * THUMB_H) as f32;
    for ty in 0..THUMB_H {
        let sy = ty * h / THUMB_H;
        let row = sy * w * 4;
        for tx in 0..THUMB_W {
            let sx = tx * w / THUMB_W;
            let idx = row + sx * 4;
            let b = bgra[idx];
            let g = bgra[idx + 1];
            let r = bgra[idx + 2];
            let out = (ty * THUMB_W + tx) * 3;
            thumb[out] = r;
            thumb[out + 1] = g;
            thumb[out + 2] = b;
            hist[(r as usize) >> 4] += 1.0;
            hist[16 + ((g as usize) >> 4)] += 1.0;
            hist[32 + ((b as usize) >> 4)] += 1.0;
        }
    }
    let denom = total_px * 3.0;
    for bin in &mut hist {
        *bin /= denom;
    }
    (thumb, hist)
}

/// Computes full-window MAD, lower-third subtitle MAD, AND 8x6 spatial tile-max MAD
/// (high motion sensitivity on small video windows inside large browsers WITHOUT cropping any pixel!).
pub fn compute_tile_motion_metrics(prev: &[u8], curr: &[u8]) -> (f32, f32, f32) {
    if prev.len() != curr.len() || prev.len() < THUMB_W * THUMB_H * 3 {
        return (255.0, 255.0, 255.0);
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

    let cell_w = THUMB_W / GRID_COLS;
    let cell_h = THUMB_H / GRID_ROWS;
    let mut tile_scores = [0.0f32; GRID_COLS * GRID_ROWS];
    for cy in 0..GRID_ROWS {
        for cx in 0..GRID_COLS {
            let mut sum = 0u64;
            let mut n = 0u64;
            for y in (cy * cell_h)..((cy + 1) * cell_h) {
                for x in (cx * cell_w)..((cx + 1) * cell_w) {
                    let i = (y * THUMB_W + x) * 3;
                    sum += prev[i].abs_diff(curr[i]) as u64
                        + prev[i + 1].abs_diff(curr[i + 1]) as u64
                        + prev[i + 2].abs_diff(curr[i + 2]) as u64;
                    n += 3;
                }
            }
            tile_scores[cy * GRID_COLS + cx] = sum as f32 / n.max(1) as f32;
        }
    }
    // Use 2nd-highest tile MAD to reject single-tile blinking cursor/notification noise while keeping small video sensitivity!
    tile_scores.sort_by(|a, b| b.total_cmp(a));
    let tile_max_mad = tile_scores[1];
    (full_mad, sub_mad, tile_max_mad)
}

pub fn histogram_distance(a: &[f32; 48], b: &[f32; 48]) -> f32 {
    let mut intersection = 0.0f32;
    for i in 0..48 {
        intersection += a[i].min(b[i]);
    }
    (1.0 - intersection).clamp(0.0, 1.0)
}

/// High-quality Bilinear resampling for BGRA images so small Korean text, nicknames, and subtitles stay crisp.
pub fn resize_bgra_bilinear(bgra: &[u8], src_w: u32, src_h: u32, max_edge: u32) -> Option<(Vec<u8>, u32, u32)> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    if sw < 2 || sh < 2 || bgra.len() < sw * sh * 4 {
        return None;
    }
    let scale = (max_edge as f64 / sw.max(sh) as f64).min(1.0);
    let dw = ((sw as f64 * scale).round() as usize).max(2);
    let dh = ((sh as f64 * scale).round() as usize).max(2);
    if dw == sw && dh == sh {
        return Some((bgra[..sw * sh * 4].to_vec(), src_w, src_h));
    }

    let mut out = vec![255u8; dw * dh * 4];
    let x_ratio = (sw as f32) / (dw as f32);
    let y_ratio = (sh as f32) / (dh as f32);
    let max_x = sw - 1;
    let max_y = sh - 1;

    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, max_y as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let wy1 = fy - y0 as f32;
        let wy0 = 1.0 - wy1;
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        let drow = dy * dw * 4;

        for dx in 0..dw {
            let fx = ((dx as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, max_x as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(max_x);
            let wx1 = fx - x0 as f32;
            let wx0 = 1.0 - wx1;

            let i00 = row0 + x0 * 4;
            let i10 = row0 + x1 * 4;
            let i01 = row1 + x0 * 4;
            let i11 = row1 + x1 * 4;

            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let di = drow + dx * 4;
            for c in 0..3 {
                let v = bgra[i00 + c] as f32 * w00
                    + bgra[i10 + c] as f32 * w10
                    + bgra[i01 + c] as f32 * w01
                    + bgra[i11 + c] as f32 * w11;
                out[di + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            out[di + 3] = 255;
        }
    }
    Some((out, dw as u32, dh as u32))
}

fn normalize_ocr_key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() || ('\u{AC00}'..='\u{D7A3}').contains(c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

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

        let is_top_banner = line.y < 0.14 && entry.seen_count >= 2;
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
fn encode_bgra_bilinear_jpeg_data_url(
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

    let (resized, dw, dh) = resize_bgra_bilinear(bgra, width, height, max_edge)?;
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

fn process_captured_frame(
    inner: &Arc<Mutex<InnerVisualState>>,
    window: usize,
    pid: u32,
    frame: crate::app_audio::NativeBgraFrame,
    allow_ocr: bool,
    force_kf: bool,
) {
    let (thumb, hist) = compute_thumb_and_hist(&frame.bgra, frame.width, frame.height);
    let (
        full_mad,
        sub_mad,
        tile_max_mad,
        h_dist,
        cut,
        motion,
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
        let (f_mad, s_mad, t_mad) = s
            .prev_thumb_rgb
            .as_deref()
            .map(|p| compute_tile_motion_metrics(p, &thumb))
            .unwrap_or((30.0, 30.0, 30.0));
        let h_d = s
            .prev_hist
            .as_ref()
            .map(|p| histogram_distance(p, &hist))
            .unwrap_or(0.5);

        // High-sensitivity change detection via full-frame + tile-max (NEVER crops the image!)
        let is_cut = !first && (h_d >= 0.22 || f_mad >= 20.0 || t_mad >= 36.0);
        let is_motion = !first && !is_cut && (f_mad >= 4.5 || t_mad >= 11.0 || h_d >= 0.065);

        let want_kf = first
            || force_kf
            || is_cut
            || (is_motion && frame.captured_at.saturating_sub(s.last_keyframe_ms) >= 900)
            || frame.captured_at.saturating_sub(s.last_keyframe_ms) >= 2_200;
        let want_ocr = allow_ocr
            && (first
                || ((is_cut || s_mad >= 3.8 || t_mad >= 10.0)
                    && frame.captured_at.saturating_sub(s.last_ocr_ms) >= 950));
        let want_preview =
            first || is_cut || is_motion || frame.captured_at.saturating_sub(s.last_preview_ms) >= 350;

        s.prev_thumb_rgb = Some(thumb);
        s.prev_hist = Some(hist);
        s.title = frame.title.clone();
        s.width = frame.width;
        s.height = frame.height;
        s.last_captured_at = frame.captured_at;
        s.last_change_score = f_mad;
        s.last_tile_max_score = t_mad;
        s.last_sub_score = s_mad;
        s.last_hist_dist = h_d;
        if is_cut {
            s.pending_scene_cut = true;
        }
        if is_motion {
            s.pending_visual_motion = true;
        }
        (f_mad, s_mad, t_mad, h_d, is_cut, is_motion, want_kf, want_ocr, want_preview)
    };

    // Always encode 100% FULL SHARED WINDOW at 768px Bilinear ONCE (shared by VLM keyframes & UI preview!)
    #[cfg(windows)]
    let kf_url = if need_kf {
        encode_bgra_bilinear_jpeg_data_url(&frame.bgra, frame.width, frame.height, VLM_DEFAULT_EDGE)
    } else {
        None
    };
    #[cfg(not(windows))]
    let kf_url: Option<String> = None;

    #[cfg(windows)]
    let preview_url = if need_preview {
        if let Some(ref k) = kf_url {
            Some(k.clone())
        } else {
            encode_bgra_bilinear_jpeg_data_url(
                &frame.bgra,
                frame.width,
                frame.height,
                PREVIEW_MAX_EDGE,
            )
        }
    } else {
        None
    };
    #[cfg(not(windows))]
    let preview_url: Option<String> = None;

    #[cfg(windows)]
    let raw_ocr = if need_ocr {
        run_winrt_ocr_bgra(&frame.bgra, frame.width, frame.height)
    } else {
        Vec::new()
    };
    #[cfg(not(windows))]
    let raw_ocr: Vec<OcrLineBox> = Vec::new();

    let mut s = inner.lock().unwrap();
    if need_kf || s.latest_raw_bgra.is_none() {
        s.latest_raw_bgra = Some((frame.bgra, frame.width, frame.height, frame.captured_at));
    }
    if let Some(k_url) = kf_url {
        s.last_keyframe_ms = frame.captured_at;
        s.keyframes.push_back(StoredKeyframe {
            at_ms: frame.captured_at,
            motion_energy: full_mad + tile_max_mad * 0.5 + h_dist * 50.0,
            scene_cut: cut,
            data_url: k_url,
        });
        while s.keyframes.len() > MAX_KEYFRAMES {
            s.keyframes.pop_front();
        }
    }
    if let Some(p_url) = preview_url {
        s.last_preview_ms = frame.captured_at;
        s.latest_preview_url = Some(p_url);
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
        .name("visual-5fps-hd".into())
        .spawn(move || {
            while worker_flag.load(Ordering::Acquire) {
                let tick_start = std::time::Instant::now();
                if let Ok(frame) = crate::app_audio::capture_window_bgra_native(window, pid) {
                    // WinRT OCR permanently disabled on real-time video path (Gemma 4 E4B reads screen directly!)
                    process_captured_frame(&inner, window, pid, frame, false, false);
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

#[tauri::command]
pub fn v2_poll_visual_summary(
    since_ocr_seq: Option<u64>,
    include_preview: Option<bool>,
    state: State<'_, VisualSensingState>,
) -> VisualTickResult {
    let floor_seq = since_ocr_seq.unwrap_or(0);
    let want_preview = include_preview.unwrap_or(false);
    let mut s = state.inner.lock().unwrap();
    let new_ocr_lines: Vec<String> = s
        .ocr_log
        .iter()
        .filter(|(seq, _, _)| *seq > floor_seq)
        .map(|(_, _, txt)| txt.clone())
        .collect();
    let cut = s.pending_scene_cut;
    let motion = s.pending_visual_motion;
    s.pending_scene_cut = false;
    s.pending_visual_motion = false;

    VisualTickResult {
        captured_at: s.last_captured_at,
        title: s.title.clone(),
        width: s.width,
        height: s.height,
        change_score: (s.last_change_score * 10.0).round() / 10.0,
        tile_max_score: (s.last_tile_max_score * 10.0).round() / 10.0,
        subtitle_change_score: (s.last_sub_score * 10.0).round() / 10.0,
        hist_distance: (s.last_hist_dist * 1000.0).round() / 1000.0,
        scene_cut: cut,
        visual_motion: motion,
        ocr_ran: !new_ocr_lines.is_empty(),
        new_ocr_lines,
        last_ocr_seq: s.ocr_seq,
        masked_banner_count: s.masked_banner_count,
        keyframe_count: s.keyframes.len(),
        beat_snapshot_count: s.beat_snapshots.len(),
        preview_data_url: if want_preview {
            s.latest_preview_url.clone()
        } else {
            None
        },
    }
}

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
    let allow_ocr = run_ocr.unwrap_or(false);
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
    fn bilinear_resizer_preserves_full_aspect_and_smooth_edges() {
        let (w, h) = (1920u32, 1080u32);
        let mut bgra = vec![255u8; (w * h * 4) as usize];
        // Horizontal gradient so bilinear interpolation produces smooth midpoint values
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                let v = (x * 255 / w as usize) as u8;
                bgra[i] = v;
                bgra[i + 1] = v;
                bgra[i + 2] = v;
            }
        }
        let (out, dw, dh) = resize_bgra_bilinear(&bgra, w, h, 1280).unwrap();
        assert_eq!((dw, dh), (1280, 720));
        assert_eq!(out.len(), (1280 * 720 * 4) as usize);
        let mid_idx = (360 * 1280 + 640) * 4;
        assert!((out[mid_idx] as i32 - 127).abs() <= 2);
    }

    #[test]
    fn tile_max_detects_small_moving_video_without_cropping_full_window() {
        let prev = vec![240u8; THUMB_W * THUMB_H * 3];
        let mut curr = prev.clone();
        // Only a small 16x12 video box changes inside a mostly static full window
        for y in 6..18 {
            for x in 24..40 {
                let i = (y * THUMB_W + x) * 3;
                curr[i] = 40;
                curr[i + 1] = 60;
                curr[i + 2] = 180;
            }
        }
        let (full_mad, _, tile_max_mad) = compute_tile_motion_metrics(&prev, &curr);
        assert!(full_mad < 15.0);
        assert!(tile_max_mad > 100.0, "tile_max_mad should catch small moving box: {tile_max_mad}");
    }

    #[test]
    fn beat_snapshot_archive_retains_and_recalls_past_frames() {
        let state = VisualSensingState::default();
        {
            let mut s = state.inner.lock().unwrap();
            s.keyframes.push_back(StoredKeyframe {
                at_ms: 10_000,
                motion_energy: 20.0,
                scene_cut: true,
                data_url: "data:image/jpeg;base64,PAST_BEAT_1".into(),
            });
        }
        let snap1 = state.store_beat_snapshot(1, "00:10".into()).unwrap();
        assert_eq!(snap1.beat_id, 1);

        {
            let mut s = state.inner.lock().unwrap();
            s.keyframes.push_back(StoredKeyframe {
                at_ms: 180_000,
                motion_energy: 15.0,
                scene_cut: false,
                data_url: "data:image/jpeg;base64,CURRENT_FRAME".into(),
            });
        }
        let recalled = state.get_beat_snapshot(1).unwrap();
        assert_eq!(recalled.data_url, "data:image/jpeg;base64,PAST_BEAT_1");
        assert_eq!(
            state.latest_keyframe().unwrap().data_url,
            "data:image/jpeg;base64,CURRENT_FRAME"
        );
    }

    #[test]
    fn spatial_banner_masking_suppresses_persistent_header_while_keeping_new_subtitles() {
        let mut banners = HashMap::new();
        let mut recent = VecDeque::new();
        let top_banner = OcrLineBox {
            text: "고정 상단 배너 제목".into(),
            x: 0.1,
            y: 0.05,
            w: 0.8,
            h: 0.06,
        };
        let sub1 = OcrLineBox {
            text: "첫 번째 자막입니다".into(),
            x: 0.15,
            y: 0.85,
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
            text: "두 번째 새로운 자막".into(),
            x: 0.15,
            y: 0.85,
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
        assert_eq!(fresh2, vec!["두 번째 새로운 자막"]);
    }
}
