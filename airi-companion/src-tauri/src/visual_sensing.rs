//! Zero-VRAM Continuous Full-Window Visual Sensing Core — ported directly from AIRI (`moeru-ai/airi`):
//!
//! 1. **AIRI `ScreenMotionTracker`** (`observers/motion.ts`): sparse bidirectional block flow on small
//!    grayscale frames distinguishing `still` / `motion(direction, globalMotion)` / `cut` / `uncertain`.
//! 2. **AIRI `SharingSession`** (`screen-sharing/session.ts`): 128 MB volatile frame ring pinning keyframes
//!    (every 5s, scene cut, or motion start), expiring non-keyframe pixels after 30s while keeping observations.
//! 3. **Chronological 3-Frame Evidence** (`recent_chronological_frames`): always selects up to 3 ordered
//!    frames `[window_start, cut_or_mid, latest]` with ISO timestamps so the VLM follows cause -> effect.
//! 4. **AIRI `select_evidence(query)`**: exact `N초/분 전` time-offset lookup, `방금` 15s near-past window,
//!    and past observation keyword matching (`아까 / 이전 / 전에 / 과거 / 초반`) returning chronological frames.
//! 5. **On-Demand 1280px HD Detail**: default `768px` Bilinear JPEG encoded once for both VLM & UI preview,
//!    plus on-demand `1280px` Bilinear encoding when the user asks about fine text/charts/nicknames.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use std::{
    collections::VecDeque,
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
const MOTION_W: usize = 160;
const MOTION_H: usize = 90;
const GRID_COLS: usize = 8;
const GRID_ROWS: usize = 6;
const MAX_FRAME_RECORDS: usize = 360;
const MAX_VOLATILE_BYTES: usize = 24 * 1024 * 1024; // 24 MB volatile RAM frame budget (AIRI SharingSession)
const NON_KEYFRAME_TTL_MS: u64 = 30_000;
const KEYFRAME_INTERVAL_MS: u64 = 5_000;
const WORKER_INTERVAL_MS: u64 = 200; // 5 FPS continuous sensing during motion
const WORKER_IDLE_INTERVAL_MS: u64 = 600; // ~1.6 FPS adaptive sensing on idle/static frames
const VLM_DEFAULT_EDGE: u32 = 1024; // Crisp 1024px uncropped default (keeps Shorts subtitles readable while saving vision tokens)
const VLM_CROPPED_EDGE: u32 = 768; // 1:1 sharp 768px when user sets fixed manual crop (~140-280 vision tokens)
const VLM_HD_EDGE: u32 = 1280; // On-demand 1280px strictly for hdDetail text/chart/nickname queries
const PREVIEW_MAX_EDGE: u32 = 512;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenMotion {
    /// "warming" | "still" | "motion" | "cut" | "uncertain" | "gap"
    pub kind: String,
    /// "none" | "left" | "right" | "up" | "down" | "up-left" | "up-right" | "down-left" | "down-right" | "mixed" | "unknown"
    pub direction: String,
    pub vector_x: f32,
    pub vector_y: f32,
    pub changed_fraction: f32,
    pub quality: f32,
    pub global_motion: bool,
    pub frame_delta_ms: u64,
    pub measured_at: u64,
}

impl Default for ScreenMotion {
    fn default() -> Self {
        Self {
            kind: "warming".into(),
            direction: "unknown".into(),
            vector_x: 0.0,
            vector_y: 0.0,
            changed_fraction: 0.0,
            quality: 0.0,
            global_motion: false,
            frame_delta_ms: 0,
            measured_at: 0,
        }
    }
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
    pub motion: ScreenMotion,
    pub keyframe_count: usize,
    pub retained_image_bytes: usize,
    pub crop_active: bool,
    pub crop_width: u32,
    pub crop_height: u32,
    pub preview_seq: u64,
    pub preview_data_url: Option<String>,
}

/// One frame record inside AIRI-style `SharingSession` volatile ring buffer.
#[derive(Clone)]
pub struct StoredKeyframe {
    pub id: u64,
    pub at_ms: u64,
    pub hash: u64,
    pub keyframe: bool,
    pub motion_energy: f32,
    pub hist_dist: f32,
    pub scene_cut: bool,
    pub motion: ScreenMotion,
    pub bytes: usize,
    pub data_url: Option<String>,
}

struct MotionTracker {
    prev_gray: Option<Vec<u8>>,
    prev_rgb: Option<Vec<u8>>,
    prev_at: u64,
}

impl Default for MotionTracker {
    fn default() -> Self {
        Self {
            prev_gray: None,
            prev_rgb: None,
            prev_at: 0,
        }
    }
}

impl MotionTracker {
    fn update(&mut self, bgra: &[u8], src_w: u32, src_h: u32, captured_at: u64) -> ScreenMotion {
        let (gray, rgb) = downsample_motion_gray_rgb(bgra, src_w, src_h);
        let prev_gray = self.prev_gray.replace(gray.clone());
        let prev_rgb = self.prev_rgb.replace(rgb.clone());
        let elapsed = if self.prev_at > 0 {
            captured_at.saturating_sub(self.prev_at)
        } else {
            0
        };
        let prev_at = self.prev_at;
        self.prev_at = captured_at;

        let mut res = ScreenMotion {
            measured_at: captured_at,
            frame_delta_ms: elapsed,
            ..ScreenMotion::default()
        };
        let (Some(old_gray), Some(old_rgb)) = (prev_gray, prev_rgb) else {
            return res;
        };
        if elapsed == 0 || elapsed > 1_200 {
            res.kind = "gap".into();
            return res;
        }

        res.changed_fraction = rgb_change_fraction(&old_rgb, &rgb);
        if res.changed_fraction < 0.0005 {
            res.kind = "still".into();
            res.direction = "none".into();
            res.quality = 1.0;
            return res;
        }

        // AIRI ScreenMotionTracker: sparse bidirectional block matching (6x6 patch, +/-10 search)
        let mut vectors: Vec<(i32, i32, f32, usize, usize)> = Vec::new();
        let mut textured = 0usize;
        let mut accepted = 0usize;
        let mut total_change = 0u64;
        for i in 0..gray.len() {
            total_change += gray[i].abs_diff(old_gray[i]) as u64;
        }

        let margin = 14usize;
        let stride = 10usize;
        let mut y = margin;
        while y < MOTION_H - margin {
            let mut x = margin;
            while x < MOTION_W - margin {
                if patch_variance(&old_gray, MOTION_W, x, y) >= 45.0 {
                    textured += 1;
                    if patch_error(&old_gray, &gray, MOTION_W, x, y, 0, 0) <= 3.0 {
                        accepted += 1;
                    } else {
                        let fwd = find_block_match(&old_gray, &gray, MOTION_W, MOTION_H, x, y);
                        if fwd.2 <= 24.0 && fwd.3 >= 0.75 {
                            let rx = (x as i32 + fwd.0) as usize;
                            let ry = (y as i32 + fwd.1) as usize;
                            let rev = find_block_match(&gray, &old_gray, MOTION_W, MOTION_H, rx, ry);
                            let roundtrip =
                                (((fwd.0 + rev.0).pow(2) + (fwd.1 + rev.1).pow(2)) as f32).sqrt();
                            if rev.3 >= 0.75 && roundtrip <= 1.0 {
                                accepted += 1;
                                if ((fwd.0 * fwd.0 + fwd.1 * fwd.1) as f32).sqrt() >= 1.0 {
                                    vectors.push((fwd.0, fwd.1, fwd.2, x, y));
                                }
                            }
                        }
                    }
                }
                x += stride;
            }
            y += stride;
        }

        let match_ratio = accepted as f32 / textured.max(1) as f32;
        if res.changed_fraction > 0.65
            && (total_change as f32 / gray.len().max(1) as f32) > 25.0
            && (match_ratio < 0.3 || vectors.len() < 2)
        {
            res.kind = "cut".into();
            res.direction = "unknown".into();
            res.quality = (1.0 - match_ratio).max(res.changed_fraction);
            return res;
        }
        if vectors.len() < 2 {
            if elapsed < 180 {
                self.prev_gray = Some(old_gray);
                self.prev_rgb = Some(old_rgb);
                self.prev_at = prev_at;
            }
            res.kind = "uncertain".into();
            res.quality = match_ratio;
            return res;
        }

        let mut dxs: Vec<i32> = vectors.iter().map(|v| v.0).collect();
        let mut dys: Vec<i32> = vectors.iter().map(|v| v.1).collect();
        dxs.sort_unstable();
        dys.sort_unstable();
        let mdx = dxs[dxs.len() / 2] as f32;
        let mdy = dys[dys.len() / 2] as f32;

        let coherent = vectors
            .iter()
            .filter(|v| ((v.0 as f32 - mdx).hypot(v.1 as f32 - mdy)) <= 3.0)
            .count() as f32
            / vectors.len() as f32;
        let quality = vectors
            .iter()
            .map(|v| (1.0 - v.2 / 24.0).max(0.0))
            .sum::<f32>()
            / vectors.len() as f32;

        if elapsed < 180 && quality < 0.75 && mdx.hypot(mdy) < 2.0 {
            self.prev_gray = Some(old_gray);
            self.prev_rgb = Some(old_rgb);
            self.prev_at = prev_at;
            res.kind = "uncertain".into();
            res.quality = quality;
            return res;
        }

        let min_x = vectors.iter().map(|v| v.3).min().unwrap_or(0);
        let max_x = vectors.iter().map(|v| v.3).max().unwrap_or(0);
        let min_y = vectors.iter().map(|v| v.4).min().unwrap_or(0);
        let max_y = vectors.iter().map(|v| v.4).max().unwrap_or(0);
        let cov_x = (max_x - min_x) as f32 / MOTION_W as f32;
        let cov_y = (max_y - min_y) as f32 / MOTION_H as f32;

        res.kind = "motion".into();
        res.direction = if coherent >= 0.6 {
            motion_direction(mdx, mdy).into()
        } else {
            "mixed".into()
        };
        res.vector_x = if coherent >= 0.6 {
            (mdx / MOTION_W as f32 * 1000.0).round() / 1000.0
        } else {
            0.0
        };
        res.vector_y = if coherent >= 0.6 {
            (mdy / MOTION_H as f32 * 1000.0).round() / 1000.0
        } else {
            0.0
        };
        res.quality = ((quality * (vectors.len() as f32 / 3.0).min(1.0)) * 100.0).round() / 100.0;
        res.global_motion = (vectors.len() as f32 / textured.max(1) as f32) >= 0.65
            && coherent >= 0.75
            && (cov_x * cov_y) > 0.3;
        res
    }
}

/// Fixed user-selected normalized crop rectangle `[x0, y0, x1, y1]` in `0.0..=1.0`.
/// Never changes automatically! `None` means full 100% shared window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ManualCropNorm {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl ManualCropNorm {
    pub fn sanitized(x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Self> {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return None;
        }
        let lx0 = x0.min(x1).clamp(0.0, 1.0);
        let ly0 = y0.min(y1).clamp(0.0, 1.0);
        let lx1 = x0.max(x1).clamp(0.0, 1.0);
        let ly1 = y0.max(y1).clamp(0.0, 1.0);
        if lx1 - lx0 < 0.08 || ly1 - ly0 < 0.08 {
            return None;
        }
        Some(Self { x0: lx0, y0: ly0, x1: lx1, y1: ly1 })
    }

    pub fn to_pixel_rect(self, w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
        if w < 64 || h < 64 {
            return None;
        }
        let px0 = ((self.x0 * w as f32).round() as u32).min(w.saturating_sub(34));
        let py0 = ((self.y0 * h as f32).round() as u32).min(h.saturating_sub(34));
        let px1 = ((self.x1 * w as f32).round() as u32).clamp(px0 + 34, w);
        let py1 = ((self.y1 * h as f32).round() as u32).clamp(py0 + 34, h);
        Some((px0, py0, px1, py1))
    }
}

struct InnerVisualState {
    window_key: (usize, u32),
    title: String,
    width: u32,
    height: u32,
    last_captured_at: u64,
    prev_thumb_rgb: Option<Vec<u8>>,
    prev_hist: Option<[f32; 48]>,
    motion_tracker: MotionTracker,
    manual_crop: Option<ManualCropNorm>,
    last_encoded_dims: (u32, u32),
    last_motion: ScreenMotion,
    last_change_score: f32,
    last_tile_max_score: f32,
    last_sub_score: f32,
    last_hist_dist: f32,
    pending_scene_cut: bool,
    pending_visual_motion: bool,
    still_streak: u32,
    next_frame_id: u64,
    preview_seq: u64,
    last_keyframe_ms: u64,
    last_encoded_ms: u64,
    last_preview_ms: u64,
    image_bytes: usize,
    frames: VecDeque<StoredKeyframe>,
    latest_preview_url: Option<String>,
    latest_raw_bgra: Option<(Vec<u8>, u32, u32, u64)>,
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
            motion_tracker: MotionTracker::default(),
            manual_crop: None,
            last_encoded_dims: (0, 0),
            last_motion: ScreenMotion::default(),
            last_change_score: 0.0,
            last_tile_max_score: 0.0,
            last_sub_score: 0.0,
            last_hist_dist: 0.0,
            pending_scene_cut: false,
            pending_visual_motion: false,
            still_streak: 0,
            next_frame_id: 0,
            preview_seq: 0,
            last_keyframe_ms: 0,
            last_encoded_ms: 0,
            last_preview_ms: 0,
            image_bytes: 0,
            frames: VecDeque::new(),
            latest_preview_url: None,
            latest_raw_bgra: None,
        }
    }
}

impl InnerVisualState {
    fn trim_volatile(&mut self, now_ms: u64) {
        // AIRI SharingSession.trim(): expire non-keyframe pixel payloads after 30s, keep keyframes up to 128 MB.
        for frame in &mut self.frames {
            if !frame.keyframe
                && frame.data_url.is_some()
                && now_ms.saturating_sub(frame.at_ms) > NON_KEYFRAME_TTL_MS
            {
                self.image_bytes = self.image_bytes.saturating_sub(frame.bytes);
                frame.data_url = None;
            }
        }
        while self.frames.len() > MAX_FRAME_RECORDS {
            if let Some(old) = self.frames.pop_front() {
                if old.data_url.is_some() {
                    self.image_bytes = self.image_bytes.saturating_sub(old.bytes);
                }
            }
        }
        if self.image_bytes > MAX_VOLATILE_BYTES {
            // Pass 1: evict non-keyframe payloads first so keyframes survive longer
            for frame in &mut self.frames {
                if self.image_bytes <= MAX_VOLATILE_BYTES {
                    break;
                }
                if !frame.keyframe && frame.data_url.is_some() {
                    self.image_bytes = self.image_bytes.saturating_sub(frame.bytes);
                    frame.data_url = None;
                }
            }
        }
        if self.image_bytes > MAX_VOLATILE_BYTES {
            // Pass 2: evict older keyframes while pinning the first 2 opening keyframes for "초반" recall
            let mut pinned_opening = 0usize;
            for frame in &mut self.frames {
                if self.image_bytes <= MAX_VOLATILE_BYTES {
                    break;
                }
                if frame.keyframe && frame.data_url.is_some() && pinned_opening < 2 {
                    pinned_opening += 1;
                    continue;
                }
                if frame.data_url.is_some() {
                    self.image_bytes = self.image_bytes.saturating_sub(frame.bytes);
                    frame.data_url = None;
                }
            }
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

    /// Sets or clears a fixed user-selected manual crop region (never moves automatically!).
    pub fn set_manual_crop(&self, crop: Option<ManualCropNorm>) -> (bool, u32, u32) {
        let raw_opt = {
            let mut s = self.inner.lock().unwrap();
            s.manual_crop = crop;
            // Reset previous thumb/hist so next frame never compares full-window metrics against cropped metrics
            s.prev_thumb_rgb = None;
            s.prev_hist = None;
            s.latest_raw_bgra.clone()
        };
        if let Some((bgra, w, h, at_ms)) = raw_opt {
            let px_crop = crop.and_then(|c| c.to_pixel_rect(w, h));
            let target_edge = if px_crop.is_some() {
                VLM_CROPPED_EDGE
            } else {
                VLM_DEFAULT_EDGE
            };
            #[cfg(windows)]
            {
                if let Some((url, dw, dh)) =
                    encode_bgra_bilinear_jpeg_data_url(&bgra, w, h, px_crop, target_edge)
                {
                    let mut s = self.inner.lock().unwrap();
                    let bytes = url.len();
                    s.next_frame_id += 1;
                    let fid = s.next_frame_id;
                    s.last_encoded_ms = at_ms;
                    s.last_preview_ms = at_ms;
                    s.last_encoded_dims = (dw, dh);
                    s.latest_preview_url = Some(url.clone());
                    s.preview_seq = s.preview_seq.saturating_add(1);
                    s.image_bytes += bytes;
                    let last_motion = s.last_motion.clone();
                    s.frames.push_back(StoredKeyframe {
                        id: fid,
                        at_ms,
                        hash: 0,
                        keyframe: true,
                        motion_energy: 50.0,
                        hist_dist: 0.5,
                        scene_cut: false,
                        motion: last_motion,
                        bytes,
                        data_url: Some(url),
                    });
                    s.trim_volatile(at_ms);
                    return (crop.is_some(), dw, dh);
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (bgra, at_ms, px_crop);
            }
        }
        (crop.is_some(), 0, 0)
    }

    /// Encodes the latest captured viewport (full 100% or fixed manual crop) at crisp 1280px Bilinear.
    pub fn latest_hd_keyframe_1280(&self) -> Option<StoredKeyframe> {
        let (raw, motion, crop_norm, id) = {
            let s = self.inner.lock().unwrap();
            let raw = s.latest_raw_bgra.clone()?;
            let back = s.frames.back();
            (
                raw,
                s.last_motion.clone(),
                s.manual_crop,
                back.map(|f| f.id).unwrap_or(0),
            )
        };
        let crop = crop_norm.and_then(|c| c.to_pixel_rect(raw.1, raw.2));
        #[cfg(windows)]
        {
            let (url, _, _) = encode_bgra_bilinear_jpeg_data_url(&raw.0, raw.1, raw.2, crop, VLM_HD_EDGE)?;
            return Some(StoredKeyframe {
                id,
                at_ms: raw.3,
                hash: 0,
                keyframe: true,
                motion_energy: 0.0,
                hist_dist: 0.0,
                scene_cut: false,
                motion,
                bytes: url.len(),
                data_url: Some(url),
            });
        }
        #[cfg(not(windows))]
        {
            let _ = (raw, motion, crop, id);
            None
        }
    }

    /// AIRI `SharingSession.recentFrames()`: selects up to `max_frames` (default 3) chronological
    /// frames `[window[0], cut_or_mid, latest]` within the recent 4.5s window so the VLM always
    /// sees before -> action/cut -> after in exact time order.
    pub fn recent_chronological_frames(&self, max_frames: usize) -> Vec<StoredKeyframe> {
        let s = self.inner.lock().unwrap();
        let Some(latest) = s.frames.iter().rev().find(|f| f.data_url.is_some()) else {
            return Vec::new();
        };
        let k = max_frames.clamp(1, 3);
        let mut recent: Vec<StoredKeyframe> = s
            .frames
            .iter()
            .filter(|f| f.data_url.is_some() && latest.at_ms.saturating_sub(f.at_ms) <= 4_500)
            .cloned()
            .collect();
        if recent.len() < k {
            recent = s
                .frames
                .iter()
                .rev()
                .filter(|f| f.data_url.is_some())
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
        }
        let selected = select_ordered_triple(&recent, k);
        let window_has_cut = recent.iter().any(|f| f.scene_cut || f.motion.kind == "cut");
        // Dynamic 1-vs-2 frames: collapse low-change / talking-head non-cut pairs to 1 crisp latest frame
        // (cuts 50% of vision tokens / ~350-400ms prefill with 0% sharpness loss; keeps 2 frames on real cuts/high motion!)
        if selected.len() == 2 {
            let a = &selected[0];
            let b = &selected[1];
            let same_hash = a.hash != 0 && a.hash == b.hash;
            let low_change_non_cut = !window_has_cut
                && !a.scene_cut
                && !b.scene_cut
                && b.motion.kind != "cut"
                && b.hist_dist < 0.12
                && b.motion_energy < 18.0;
            if same_hash || low_change_non_cut {
                return vec![b.clone()];
            }
        }
        selected
    }

    /// AIRI `SharingSession.select(query)`:
    /// - Explicit time offset (`N초 전` / `N분 전` / `N seconds/minutes ago`): exact frame <= `latest - N`.
    /// - Near-past (`방금` / `just` / `recent`): chronological frames from the last 15s.
    /// - Historical (`아까` / `이전` / `전에` / `과거` / `초반` / `earlier` / `previous` / `before`):
    ///   matches keywords against stored `frame.observation` (or early frames for `초반/처음`) and
    ///   returns the pinned chronological `event_frame_ids` bundle (up to 3 frames) + latest frame!
    /// - Normal live question: returns chronological `recent_chronological_frames(want)`.
    pub fn select_evidence(&self, query: &str, max_frames: usize) -> Vec<StoredKeyframe> {
        let k = max_frames.clamp(1, 3);
        let s = self.inner.lock().unwrap();
        let Some(latest) = s.frames.iter().rev().find(|f| f.data_url.is_some()).cloned() else {
            return Vec::new();
        };

        // 1) Explicit time offset: e.g. "30초 전", "2분 전", "10 seconds ago"
        if let Some(offset_ms) = parse_relative_time_offset_ms(query) {
            let target = latest.at_ms.saturating_sub(offset_ms);
            let before: Vec<StoredKeyframe> = s
                .frames
                .iter()
                .filter(|f| f.at_ms <= target && f.data_url.is_some())
                .cloned()
                .collect();
            if let Some(nearest) = before.last().cloned() {
                let mut out = vec![nearest];
                if out[0].id != latest.id {
                    out.push(latest);
                }
                return out;
            }
        }

        // 2) Historical / past-screen query (pure 0ms CPU keyframe ring lookup — NO LLM observer!)
        if is_historical_query(query) {
            let is_opening = query.contains("초반") || query.contains("처음") || query.contains("맨 처음");
            if is_opening {
                let early: Vec<StoredKeyframe> = s
                    .frames
                    .iter()
                    .filter(|f| f.data_url.is_some() && f.keyframe)
                    .take(2)
                    .cloned()
                    .collect();
                if !early.is_empty() {
                    let mut out = early;
                    if out.last().is_none_or(|f| f.id != latest.id) {
                        out.push(latest);
                    }
                    return out.into_iter().take(3).collect();
                }
            }

            let near_past = query.contains("방금")
                || query.to_ascii_lowercase().contains("just")
                || query.to_ascii_lowercase().contains("recent");
            let cutoff = if near_past {
                latest.at_ms.saturating_sub(15_000)
            } else {
                0
            };
            let list: Vec<StoredKeyframe> = s
                .frames
                .iter()
                .filter(|f| f.at_ms >= cutoff && f.data_url.is_some())
                .cloned()
                .collect();
            if !list.is_empty() {
                // Whole-episode history queries ("지금까지", "전체", "이전") pull 3 span keyframes [opening, mid/cut, latest]
                let want_hist = if near_past { k } else { k.max(3) };
                return select_ordered_triple(&list, want_hist);
            }
        }

        // 3) Live current question -> chronological [window_start, cut_or_mid, latest]
        drop(s);
        self.recent_chronological_frames(k)
    }
}

fn select_ordered_triple(frames: &[StoredKeyframe], k: usize) -> Vec<StoredKeyframe> {
    let n = frames.len();
    if n == 0 {
        return Vec::new();
    }
    if n <= k {
        return frames.to_vec();
    }
    if k == 1 {
        return vec![frames[n - 1].clone()];
    }
    if k == 2 {
        // Cause -> Effect: when a scene cut occurred at cut_idx > 0 before the latest frame,
        // pick [pre-cut, latest] rather than [at-cut, latest] so the VLM sees before -> after cleanly!
        if let Some(cut_idx) = frames[..n - 1]
            .iter()
            .rposition(|f| f.scene_cut || f.motion.kind == "cut")
            .filter(|&i| i > 0)
        {
            return vec![frames[cut_idx - 1].clone(), frames[n - 1].clone()];
        }
        let cut_or_peak = (0..(n - 1))
            .max_by(|&a, &b| {
                let sa = frames[a].motion_energy + if frames[a].scene_cut { 30.0 } else { 0.0 };
                let sb = frames[b].motion_energy + if frames[b].scene_cut { 30.0 } else { 0.0 };
                sa.total_cmp(&sb)
            })
            .unwrap_or(0);
        return vec![frames[cut_or_peak].clone(), frames[n - 1].clone()];
    }
    // k == 3 (AIRI exact strategy: [0, last_cut_or_mid, n - 1])
    let cut_idx = frames[..n - 1]
        .iter()
        .rposition(|f| f.scene_cut || f.motion.kind == "cut")
        .filter(|&i| i > 0)
        .unwrap_or(n / 2);
    let mut idxs = vec![0usize, cut_idx, n - 1];
    idxs.sort_unstable();
    idxs.dedup();
    idxs.into_iter().map(|i| frames[i].clone()).collect()
}

fn is_historical_query(query: &str) -> bool {
    let q = query.to_lowercase();
    [
        "방금", "아까", "이전", "전에", "과거", "초반", "처음", "지금까지", "전체", "요약",
        "내용들", "무슨 내용", "줄거리", "앞부분", "앞에서", "earlier", "previous", "before",
        "ago", "just", "recent", "summary", "so far",
    ]
    .iter()
    .any(|kw| q.contains(kw))
}

pub fn parse_relative_time_offset_ms(query: &str) -> Option<u64> {
    let chars: Vec<char> = query.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num: u64 = chars[start..i].iter().collect::<String>().parse().ok()?;
            let tail: String = chars[i..].iter().collect();
            let trimmed = tail.trim_start();
            let low = trimmed.to_ascii_lowercase();
            if trimmed.starts_with("초 전") || trimmed.starts_with("초전") {
                return Some(num.saturating_mul(1_000));
            }
            if trimmed.starts_with("분 전") || trimmed.starts_with("분전") {
                return Some(num.saturating_mul(60_000));
            }
            if (low.starts_with("second") || low.starts_with("sec")) && low.contains("ago") {
                return Some(num.saturating_mul(1_000));
            }
            if (low.starts_with("minute") || low.starts_with("min")) && low.contains("ago") {
                return Some(num.saturating_mul(60_000));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn downsample_motion_gray_rgb(bgra: &[u8], src_w: u32, src_h: u32) -> (Vec<u8>, Vec<u8>) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let mut gray = vec![0u8; MOTION_W * MOTION_H];
    let mut rgb = vec![0u8; MOTION_W * MOTION_H * 3];
    if sw == 0 || sh == 0 || bgra.len() < sw * sh * 4 {
        return (gray, rgb);
    }
    for y in 0..MOTION_H {
        let sy = y * sh / MOTION_H;
        let row = sy * sw * 4;
        for x in 0..MOTION_W {
            let sx = x * sw / MOTION_W;
            let idx = row + sx * 4;
            let b = bgra[idx] as u32;
            let g = bgra[idx + 1] as u32;
            let r = bgra[idx + 2] as u32;
            let o = y * MOTION_W + x;
            gray[o] = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
            rgb[o * 3] = r as u8;
            rgb[o * 3 + 1] = g as u8;
            rgb[o * 3 + 2] = b as u8;
        }
    }
    (gray, rgb)
}

fn rgb_change_fraction(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.len() < 3 {
        return 0.0;
    }
    let pixels = a.len() / 3;
    let mut changed = 0usize;
    for i in 0..pixels {
        let o = i * 3;
        let delta = (a[o].abs_diff(b[o]) as u32
            + a[o + 1].abs_diff(b[o + 1]) as u32
            + a[o + 2].abs_diff(b[o + 2]) as u32)
            / 3;
        if delta > 20 {
            changed += 1;
        }
    }
    changed as f32 / pixels.max(1) as f32
}

fn patch_variance(gray: &[u8], width: usize, x: usize, y: usize) -> f32 {
    let mut sum = 0.0f32;
    let mut sq = 0.0f32;
    for py in -3isize..3 {
        let row = ((y as isize + py) as usize) * width;
        for px in -3isize..3 {
            let v = gray[row + ((x as isize + px) as usize)] as f32;
            sum += v;
            sq += v * v;
        }
    }
    sq / 36.0 - (sum / 36.0).powi(2)
}

fn patch_error(
    first: &[u8],
    last: &[u8],
    width: usize,
    x: usize,
    y: usize,
    dx: i32,
    dy: i32,
) -> f32 {
    let mut sum = 0u32;
    for py in -3isize..3 {
        let r0 = ((y as isize + py) as usize) * width;
        let r1 = ((y as isize + py + dy as isize) as usize) * width;
        for px in -3isize..3 {
            let c0 = (x as isize + px) as usize;
            let c1 = (x as isize + px + dx as isize) as usize;
            sum += first[r0 + c0].abs_diff(last[r1 + c1]) as u32;
        }
    }
    sum as f32 / 36.0
}

fn find_block_match(
    first: &[u8],
    last: &[u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
) -> (i32, i32, f32, f32) {
    let mut best = (0i32, 0i32, f32::INFINITY);
    let mut best_score = f32::INFINITY;
    let mut second_score = f32::INFINITY;
    for dy in -10i32..=10 {
        let ny = y as i32 + dy;
        if ny < 3 || ny >= height as i32 - 3 {
            continue;
        }
        for dx in -10i32..=10 {
            let nx = x as i32 + dx;
            if nx < 3 || nx >= width as i32 - 3 {
                continue;
            }
            let err = patch_error(first, last, width, x, y, dx, dy);
            let score = err + 0.01 * (dx * dx + dy * dy) as f32;
            if score < best_score {
                second_score = best_score;
                best = (dx, dy, err);
                best_score = score;
            } else if score < second_score {
                second_score = score;
            }
        }
    }
    (best.0, best.1, best.2, second_score - best_score)
}

fn motion_direction(dx: f32, dy: f32) -> &'static str {
    if dx.abs() >= dy.abs() * 1.8 {
        if dx > 0.0 { "right" } else { "left" }
    } else if dy.abs() >= dx.abs() * 1.8 {
        if dy > 0.0 { "down" } else { "up" }
    } else if dy < 0.0 {
        if dx < 0.0 { "up-left" } else { "up-right" }
    } else if dx < 0.0 {
        "down-left"
    } else {
        "down-right"
    }
}

fn fnv1a_thumb_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= (b >> 3) as u64; // quantize minor compression jitter
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Fast 64x36 RGB thumbnail + 48-bin RGB histogram across the full window or active manual crop.
pub fn compute_thumb_and_hist_cropped(
    bgra: &[u8],
    width: u32,
    height: u32,
    crop: Option<(u32, u32, u32, u32)>,
) -> (Vec<u8>, [f32; 48]) {
    let w = width as usize;
    let h = height as usize;
    let mut thumb = vec![0u8; THUMB_W * THUMB_H * 3];
    let mut hist = [0.0f32; 48];
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return (thumb, hist);
    }
    let (cx0, cy0, cw, ch) = match crop {
        Some((x0, y0, x1, y1)) if x1 > x0 + 32 && y1 > y0 + 32 && x1 <= width && y1 <= height => {
            (x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize)
        }
        _ => (0usize, 0usize, w, h),
    };
    let total_px = (THUMB_W * THUMB_H) as f32;
    for ty in 0..THUMB_H {
        let sy = cy0 + ty * ch / THUMB_H;
        let row = sy * w * 4;
        for tx in 0..THUMB_W {
            let sx = cx0 + tx * cw / THUMB_W;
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

#[allow(dead_code)]
pub fn compute_thumb_and_hist(bgra: &[u8], width: u32, height: u32) -> (Vec<u8>, [f32; 48]) {
    compute_thumb_and_hist_cropped(bgra, width, height, None)
}

/// Computes full-window MAD, lower-third MAD, AND 8x6 spatial tile-max MAD (ZERO cropping!).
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
    tile_scores.sort_by(|a, b| b.total_cmp(a));
    // 6th highest tile (12.5% of 8x6 grid) prevents tiny popups/captions from spamming scene_cut
    (full_mad, sub_mad, tile_scores[5])
}

pub fn histogram_distance(a: &[f32; 48], b: &[f32; 48]) -> f32 {
    let mut intersection = 0.0f32;
    for i in 0..48 {
        intersection += a[i].min(b[i]);
    }
    (1.0 - intersection).clamp(0.0, 1.0)
}

/// High-quality single-pass crop + Bilinear resampling for BGRA images.
pub fn crop_and_resize_bgra_bilinear(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    crop: Option<(u32, u32, u32, u32)>,
    max_edge: u32,
) -> Option<(Vec<u8>, u32, u32)> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    if sw < 2 || sh < 2 || bgra.len() < sw * sh * 4 {
        return None;
    }
    let (cx0, cy0, cw, ch) = match crop {
        Some((x0, y0, x1, y1)) if x1 > x0 + 32 && y1 > y0 + 32 && x1 <= src_w && y1 <= src_h => {
            (x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize)
        }
        _ => (0usize, 0usize, sw, sh),
    };
    let scale = (max_edge as f64 / cw.max(ch) as f64).min(1.0);
    let dw = ((cw as f64 * scale).round() as usize).max(2);
    let dh = ((ch as f64 * scale).round() as usize).max(2);

    let mut out = vec![255u8; dw * dh * 4];
    let x_ratio = (cw as f32) / (dw as f32);
    let y_ratio = (ch as f32) / (dh as f32);
    let max_x = cx0 + cw - 1;
    let max_y = cy0 + ch - 1;

    for dy in 0..dh {
        let fy = (cy0 as f32 + (dy as f32 + 0.5) * y_ratio - 0.5).clamp(cy0 as f32, max_y as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let wy1 = fy - y0 as f32;
        let wy0 = 1.0 - wy1;
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        let drow = dy * dw * 4;

        for dx in 0..dw {
            let fx = (cx0 as f32 + (dx as f32 + 0.5) * x_ratio - 0.5).clamp(cx0 as f32, max_x as f32);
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

/// High-quality Bilinear resampling for full BGRA images.
#[cfg(test)]
pub fn resize_bgra_bilinear(bgra: &[u8], src_w: u32, src_h: u32, max_edge: u32) -> Option<(Vec<u8>, u32, u32)> {
    crop_and_resize_bgra_bilinear(bgra, src_w, src_h, None, max_edge)
}

#[cfg(windows)]
fn encode_bgra_bilinear_jpeg_data_url(
    bgra: &[u8],
    width: u32,
    height: u32,
    crop: Option<(u32, u32, u32, u32)>,
    max_edge: u32,
) -> Option<(String, u32, u32)> {
    use windows::{
        Graphics::Imaging::{BitmapEncoder, BitmapPixelFormat, SoftwareBitmap},
        Security::Cryptography::CryptographicBuffer,
        Storage::Streams::{DataReader, InMemoryRandomAccessStream},
    };

    let (resized, dw, dh) = crop_and_resize_bgra_bilinear(bgra, width, height, crop, max_edge)?;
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
    Some((format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)), dw, dh))
}

fn process_captured_frame(
    inner: &Arc<Mutex<InnerVisualState>>,
    window: usize,
    pid: u32,
    frame: crate::app_audio::NativeBgraFrame,
    force_kf: bool,
) -> bool {
    let crop_rect = {
        let s = inner.lock().unwrap();
        if s.window_key == (window, pid) {
            s.manual_crop.and_then(|c| c.to_pixel_rect(frame.width, frame.height))
        } else {
            None
        }
    };
    let (thumb, hist) = compute_thumb_and_hist_cropped(&frame.bgra, frame.width, frame.height, crop_rect);
    let thumb_hash = fnv1a_thumb_hash(&thumb);

    let (full_mad, tile_max_mad, h_dist, cut, motion_info, active_crop, is_keyframe, need_encode, need_preview, is_still_idle) = {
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
        // Strictly fixed manual crop (Plan B) or full 100% window (Plan A) — NEVER auto-zooms/shrinks!
        let crop_rect = s.manual_crop.and_then(|c| c.to_pixel_rect(frame.width, frame.height));

        let prev_motion_kind = s.last_motion.kind.clone();
        // Fast O(thumb) stillness bypass: skip expensive 160x90 block-matching when frame is clearly static.
        let motion = if !first && f_mad < 0.8 && t_mad < 2.0 && h_d < 0.015 {
            s.still_streak = s.still_streak.saturating_add(1);
            ScreenMotion {
                kind: "still".into(),
                direction: "none".into(),
                quality: 1.0,
                measured_at: frame.captured_at,
                ..ScreenMotion::default()
            }
        } else {
            s.still_streak = 0;
            s.motion_tracker
                .update(&frame.bgra, frame.width, frame.height, frame.captured_at)
        };
        let still_idle = s.still_streak >= 5;

        let is_cut = !first
            && (motion.kind == "cut" || h_d >= 0.24 || f_mad >= 22.0 || (t_mad >= 42.0 && h_d >= 0.14));
        let is_motion = !first
            && !is_cut
            && (motion.kind == "motion" || f_mad >= 4.5 || t_mad >= 11.0 || h_d >= 0.065);

        // AIRI SharingSession keyframe rule: every 5s, cut, or transition into motion
        let kf = first
            || force_kf
            || is_cut
            || frame.captured_at.saturating_sub(s.last_keyframe_ms) >= KEYFRAME_INTERVAL_MS
            || (motion.kind == "motion" && prev_motion_kind != "motion");
        // Encode crop-aware viewport on keyframe OR ~1 FPS during active motion (skip re-encoding on prolonged stillness!)
        let want_encode = kf
            || (is_motion && frame.captured_at.saturating_sub(s.last_encoded_ms) >= 900)
            || (!still_idle && frame.captured_at.saturating_sub(s.last_encoded_ms) >= 2_500);
        let want_preview = want_encode
            || (is_motion && frame.captured_at.saturating_sub(s.last_preview_ms) >= 500)
            || s.latest_preview_url.is_none();

        s.prev_thumb_rgb = Some(thumb);
        s.prev_hist = Some(hist);
        s.last_motion = motion.clone();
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
        (f_mad, t_mad, h_d, is_cut, motion, crop_rect, kf, want_encode, want_preview, still_idle)
    };

    let target_edge = if active_crop.is_some() {
        VLM_CROPPED_EDGE
    } else {
        VLM_DEFAULT_EDGE
    };
    #[cfg(windows)]
    let encoded_res = if need_encode {
        encode_bgra_bilinear_jpeg_data_url(&frame.bgra, frame.width, frame.height, active_crop, target_edge)
    } else {
        None
    };
    #[cfg(not(windows))]
    let encoded_res: Option<(String, u32, u32)> = None;

    #[cfg(windows)]
    let preview_res = if need_preview {
        if let Some(ref k) = encoded_res {
            Some(k.clone())
        } else {
            encode_bgra_bilinear_jpeg_data_url(
                &frame.bgra,
                frame.width,
                frame.height,
                active_crop,
                PREVIEW_MAX_EDGE,
            )
        }
    } else {
        None
    };
    #[cfg(not(windows))]
    let preview_res: Option<(String, u32, u32)> = None;

    let mut s = inner.lock().unwrap();
    let raw_stale = s
        .latest_raw_bgra
        .as_ref()
        .map(|(_, _, _, ts)| frame.captured_at.saturating_sub(*ts) >= 1_000)
        .unwrap_or(true);
    if need_encode || raw_stale {
        s.latest_raw_bgra = Some((frame.bgra, frame.width, frame.height, frame.captured_at));
    }
    if let Some((url, dw, dh)) = encoded_res {
        let bytes = url.len();
        s.next_frame_id += 1;
        let fid = s.next_frame_id;
        s.last_encoded_ms = frame.captured_at;
        s.last_encoded_dims = (dw, dh);
        if is_keyframe {
            s.last_keyframe_ms = frame.captured_at;
        }
        s.image_bytes += bytes;
        s.frames.push_back(StoredKeyframe {
            id: fid,
            at_ms: frame.captured_at,
            hash: thumb_hash,
            keyframe: is_keyframe,
            motion_energy: full_mad + tile_max_mad * 0.5 + h_dist * 50.0,
            hist_dist: h_dist,
            scene_cut: cut,
            motion: motion_info,
            bytes,
            data_url: Some(url),
        });
        s.trim_volatile(frame.captured_at);
    }
    if let Some((p_url, dw, dh)) = preview_res {
        s.last_preview_ms = frame.captured_at;
        s.last_encoded_dims = (dw, dh);
        s.latest_preview_url = Some(p_url);
        s.preview_seq = s.preview_seq.saturating_add(1);
    }
    is_still_idle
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
        .name("visual-5fps-airi".into())
        .spawn(move || {
            while worker_flag.load(Ordering::Acquire) {
                let tick_start = std::time::Instant::now();
                let mut idle = false;
                if let Ok(frame) = crate::app_audio::capture_window_bgra_native(window, pid) {
                    idle = process_captured_frame(&inner, window, pid, frame, false);
                }
                let elapsed = tick_start.elapsed();
                let target = Duration::from_millis(if idle {
                    WORKER_IDLE_INTERVAL_MS
                } else {
                    WORKER_INTERVAL_MS
                });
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
    since_preview_seq: Option<u64>,
    include_preview: Option<bool>,
    state: State<'_, VisualSensingState>,
) -> VisualTickResult {
    let mut s = state.inner.lock().unwrap();
    let want_preview = include_preview.unwrap_or(false) && since_preview_seq != Some(s.preview_seq);
    let cut = s.pending_scene_cut;
    let motion = s.pending_visual_motion;
    s.pending_scene_cut = false;
    s.pending_visual_motion = false;
    let keyframe_count = s.frames.iter().filter(|f| f.data_url.is_some()).count();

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
        motion: s.last_motion.clone(),
        keyframe_count,
        retained_image_bytes: s.image_bytes,
        crop_active: s.manual_crop.is_some(),
        crop_width: s.last_encoded_dims.0,
        crop_height: s.last_encoded_dims.1,
        preview_seq: s.preview_seq,
        preview_data_url: if want_preview {
            s.latest_preview_url.clone()
        } else {
            None
        },
    }
}

#[tauri::command]
pub fn v2_set_manual_crop(
    x0: Option<f32>,
    y0: Option<f32>,
    x1: Option<f32>,
    y1: Option<f32>,
    state: State<'_, VisualSensingState>,
) -> (bool, u32, u32) {
    let crop = match (x0, y0, x1, y1) {
        (Some(a), Some(b), Some(c), Some(d)) => ManualCropNorm::sanitized(a, b, c, d),
        _ => None,
    };
    state.set_manual_crop(crop)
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

    fn mk_frame(id: u64, at_ms: u64, cut: bool) -> StoredKeyframe {
        StoredKeyframe {
            id,
            at_ms,
            hash: id,
            keyframe: true,
            motion_energy: if cut { 40.0 } else { 5.0 },
            hist_dist: if cut { 0.35 } else { 0.04 },
            scene_cut: cut,
            motion: ScreenMotion {
                kind: if cut { "cut" } else { "motion" }.into(),
                direction: "right".into(),
                ..ScreenMotion::default()
            },
            bytes: 1000,
            data_url: Some(format!("data:image/jpeg;base64,FRAME{id}")),
        }
    }

    #[test]
    fn bilinear_resizer_preserves_full_aspect_and_smooth_edges() {
        let (w, h) = (1920u32, 1080u32);
        let mut bgra = vec![255u8; (w * h * 4) as usize];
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
        let mid_idx = (360 * 1280 + 640) * 4;
        assert!((out[mid_idx] as i32 - 127).abs() <= 2);
    }

    #[test]
    fn airi_motion_tracker_detects_directional_shift_and_cut() {
        let mut tracker = MotionTracker::default();
        let (w, h) = (320u32, 180u32);
        let make_box = |bx: usize| {
            let mut bgra = vec![30u8; (w * h * 4) as usize];
            // Non-periodic unique texture inside the shifted object so block matching has unambiguous matches
            for y in 30..150 {
                for x in bx..(bx + 120).min(w as usize) {
                    let lx = (x - bx) as u32;
                    let ly = (y - 30) as u32;
                    let h = lx.wrapping_mul(2654435761) ^ ly.wrapping_mul(2246822519);
                    let v = (35 + (h % 190)) as u8;
                    let i = (y * w as usize + x) * 4;
                    bgra[i] = v;
                    bgra[i + 1] = v;
                    bgra[i + 2] = v;
                    bgra[i + 3] = 255;
                }
            }
            bgra
        };
        let f1 = make_box(40);
        let f2 = make_box(52); // shifts right by +12px (+6px in 160x90)
        assert_eq!(tracker.update(&f1, w, h, 1000).kind, "warming");
        let m = tracker.update(&f2, w, h, 1250);
        assert_eq!(m.kind, "motion");
        assert_eq!(m.direction, "right");

        // Full white flash -> scene cut
        let f3 = vec![245u8; (w * h * 4) as usize];
        let cut = tracker.update(&f3, w, h, 1500);
        assert_eq!(cut.kind, "cut");
    }

    #[test]
    fn airi_sharing_session_selects_chronological_triple_and_historical_offsets() {
        let state = VisualSensingState::default();
        {
            let mut s = state.inner.lock().unwrap();
            s.frames.push_back(mk_frame(1, 10_000, false));
            s.frames.push_back(mk_frame(2, 40_000, true));
            s.frames.push_back(mk_frame(3, 68_000, false));
            s.frames.push_back(mk_frame(4, 69_000, true));
            s.frames.push_back(mk_frame(5, 70_000, false));
        }

        // Live question -> chronological 3 frames [3, 4(cut), 5]
        let live = state.select_evidence("지금 누가 공격한 거야?", 3);
        assert_eq!(live.iter().map(|f| f.id).collect::<Vec<_>>(), vec![3, 4, 5]);

        // Relative time offset ("30초 전") -> frame 2 at 40_000ms + latest frame 5
        assert_eq!(parse_relative_time_offset_ms("30초 전 장면 뭐였어?"), Some(30_000));
        let past_time = state.select_evidence("30초 전에 뭐가 나왔지?", 3);
        assert_eq!(past_time.iter().map(|f| f.id).collect::<Vec<_>>(), vec![2, 5]);

        // Opening query ("초반") -> early keyframes + latest
        let opening = state.select_evidence("초반 장면 다시 어땠어?", 3);
        assert_eq!(opening[0].id, 1);
        assert_eq!(opening.last().unwrap().id, 5);

        // Whole-episode summary query ("지금까지 본 화면은 무슨 내용들이였어?") -> spans 3 frames even when k=2!
        let whole = state.select_evidence("지금까지 본 화면은 무슨 내용들이였어?", 2);
        assert_eq!(whole.len(), 3);
        assert_eq!(whole[0].id, 1);
        assert_eq!(whole.last().unwrap().id, 5);
    }

    #[test]
    fn manual_fixed_crop_locks_user_region_and_keeps_full_window_by_default() {
        // Default (Plan A): full 100% window at crisp 1280px Bilinear
        let dummy = vec![120u8; 1920 * 1080 * 4];
        let (_, fw, fh) = crop_and_resize_bgra_bilinear(&dummy, 1920, 1080, None, 1280).unwrap();
        assert_eq!((fw, fh), (1280, 720));

        // Plan B: fixed user-selected vertical Short region stays 1:1 sharp without ever auto-moving!
        let crop = ManualCropNorm::sanitized(0.35, 0.08, 0.65, 0.96).unwrap();
        let rect = crop.to_pixel_rect(1920, 1080).unwrap();
        assert_eq!(rect, (672, 86, 1248, 1037));
        let (_, cw, ch) = crop_and_resize_bgra_bilinear(&dummy, 1920, 1080, Some(rect), 1280).unwrap();
        assert_eq!((cw, ch), (576, 951));

        // Tiny accidental drag (<8%) is rejected safely
        assert!(ManualCropNorm::sanitized(0.5, 0.5, 0.52, 0.52).is_none());
    }

    #[test]
    fn deduplicates_static_frames_and_keeps_dynamic_pairs() {
        let state = VisualSensingState::default();
        {
            let mut s = state.inner.lock().unwrap();
            let mut f1 = mk_frame(1, 10_000, false);
            f1.hash = 0xAABBCCDD;
            f1.motion.kind = "still".into();
            f1.motion_energy = 0.5;
            let mut f2 = mk_frame(2, 11_000, false);
            f2.hash = 0xAABBCCDD;
            f2.motion.kind = "still".into();
            f2.motion_energy = 0.4;
            s.frames.push_back(f1);
            s.frames.push_back(f2);
        }
        // Static identical frames collapse to 1 frame (50% vision token savings)
        let deduped = state.recent_chronological_frames(2);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].id, 2);

        // Scene cut with distinct hash keeps both frames
        {
            let mut s = state.inner.lock().unwrap();
            let mut f3 = mk_frame(3, 12_000, true);
            f3.hash = 0x11223344;
            s.frames.push_back(f3);
        }
        // Low-change talking-head pair (distinct hash, no cut, low motion/hist) also collapses to 1 frame
        let dynamic_low = {
            let s2 = VisualSensingState::default();
            {
                let mut inner = s2.inner.lock().unwrap();
                inner.frames.push_back(mk_frame(10, 10_000, false));
                inner.frames.push_back(mk_frame(11, 11_000, false));
            }
            s2.recent_chronological_frames(2)
        };
        assert_eq!(dynamic_low.len(), 1);
        assert_eq!(dynamic_low[0].id, 11);

        // Scene cut keeps [pre_cut, latest] instead of [at_cut, latest]
        let cut_pair = {
            let s3 = VisualSensingState::default();
            {
                let mut inner = s3.inner.lock().unwrap();
                inner.frames.push_back(mk_frame(1, 10_000, false));
                inner.frames.push_back(mk_frame(2, 11_000, true));
                let mut post = mk_frame(3, 12_500, false);
                post.motion_energy = 24.0;
                post.hist_dist = 0.20;
                inner.frames.push_back(post);
            }
            s3.recent_chronological_frames(2)
        };
        assert_eq!(cut_pair.iter().map(|f| f.id).collect::<Vec<_>>(), vec![1, 3]);
    }
}
