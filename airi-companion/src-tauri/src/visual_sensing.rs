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
const MAX_FRAME_RECORDS: usize = 720;
const MAX_VOLATILE_BYTES: usize = 24 * 1024 * 1024; // 24 MB volatile RAM frame budget (AIRI SharingSession)
const NON_KEYFRAME_TTL_MS: u64 = 30_000;
const KEYFRAME_INTERVAL_MS: u64 = 5_000;
const WORKER_INTERVAL_MS: u64 = 200; // 5 FPS continuous sensing during motion
const WORKER_IDLE_INTERVAL_MS: u64 = 600; // ~1.6 FPS adaptive sensing on idle/static frames
const VLM_DEFAULT_EDGE: u32 = 1024; // 3x 1024px gives 1.78x sharper subtitle/visual detail even in non-fullscreen browsers (~560ms prefill)
const VLM_CROPPED_EDGE: u32 = 1024; // 1:1 sharp 1024px when user sets fixed manual crop
const VLM_HD_EDGE: u32 = 1280; // On-demand 1280px strictly for hdDetail text/chart/HUD queries
const PREVIEW_MAX_EDGE: u32 = 512;
const PLAYING_REFRESH_INTERVAL_MS: u64 = 2_200; // Keep live frames <=2.2s fresh even on calm talking-head shots
pub(crate) const LIVE_FRAME_MAX_AGE_MS: u64 = 4_000; // Reject stale/frozen frames >4s behind live audio/clock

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
    pub window_live_active: bool,
    pub captured_at: u64,
    pub last_encoded_ms: u64,
    pub capture_stale: bool,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    Video,
    Desktop,
}

impl EvidenceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Desktop => "desktop",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    Found,
    NotFound,
}

impl EvidenceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::NotFound => "not_found",
        }
    }
}

#[derive(Clone)]
pub struct LabeledEvidence {
    pub label: String,
    pub frame: StoredKeyframe,
}

#[derive(Clone)]
pub struct EvidenceSelection {
    pub status: EvidenceStatus,
    pub collected_ids: Vec<u64>,
    pub selected: Vec<LabeledEvidence>,
    pub reason: String,
}

/// One frame record inside AIRI-style `SharingSession` volatile ring buffer.
// Keep the player's clock independent of the application watch clock.
#[derive(Clone, Copy, Default)]
pub struct FrameTiming {
    pub received_ms: Option<u64>,
    pub player_ms: Option<u64>,
    pub presented_ms: Option<u64>,
    pub decoder_us: Option<i64>,
}

#[derive(Clone)]
pub struct StoredKeyframe {
    pub asset: uuid::Uuid,
    pub timing: FrameTiming,
    pub id: u64,
    pub episode_id: String,
    pub source: EvidenceSource,
    pub at_ms: u64,
    pub media_position_ms: Option<u64>,
    pub playback_gen: u64,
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
    fn update(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        crop: Option<(u32, u32, u32, u32)>,
        captured_at: u64,
    ) -> ScreenMotion {
        let (gray, rgb) = downsample_motion_gray_rgb(bgra, src_w, src_h, crop);
        let prev_gray = self.prev_gray.replace(gray);
        let prev_rgb = self.prev_rgb.replace(rgb);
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

        let gray = self.prev_gray.as_deref().unwrap();
        let rgb = self.prev_rgb.as_deref().unwrap();
        res.changed_fraction = rgb_change_fraction(&old_rgb, rgb);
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
                    if patch_error(&old_gray, gray, MOTION_W, x, y, 0, 0) <= 3.0 {
                        accepted += 1;
                    } else {
                        let fwd = find_block_match(&old_gray, gray, MOTION_W, MOTION_H, x, y);
                        if fwd.2 <= 24.0 && fwd.3 >= 0.75 {
                            let rx = (x as i32 + fwd.0) as usize;
                            let ry = (y as i32 + fwd.1) as usize;
                            let rev = find_block_match(gray, &old_gray, MOTION_W, MOTION_H, rx, ry);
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
    episode_id: String,
    media_pos_anchor: Option<(u64, u64, bool)>, // (wall_ms, media_position_ms, is_playing)
    media_duration_ms: u64,
    playback_gen: u64,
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
    force_next_encode: bool,
    still_streak: u32,
    next_frame_id: u64,
    preview_seq: u64,
    last_keyframe_ms: u64,
    last_encoded_ms: u64,
    last_verified_fresh_ms: u64,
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
            episode_id: String::new(),
            media_pos_anchor: None,
            media_duration_ms: 0,
            playback_gen: 1,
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
            force_next_encode: false,
            still_streak: 0,
            next_frame_id: 0,
            preview_seq: 0,
            last_keyframe_ms: 0,
            last_encoded_ms: 0,
            last_verified_fresh_ms: 0,
            last_preview_ms: 0,
            image_bytes: 0,
            frames: VecDeque::new(),
            latest_preview_url: None,
            latest_raw_bgra: None,
        }
    }
}

impl InnerVisualState {
    fn estimate_media_position_ms(&self, wall_ms: u64) -> Option<u64> {
        let (anchor_wall, anchor_pos, is_playing) = self.media_pos_anchor?;
        let pos = if is_playing {
            anchor_pos.saturating_add(wall_ms.saturating_sub(anchor_wall))
        } else {
            anchor_pos
        };
        if self.media_duration_ms > 0 {
            Some(pos.min(self.media_duration_ms))
        } else {
            Some(pos)
        }
    }
    fn trim_volatile(&mut self, now_ms: u64) {
        // Expire non-keyframe pixel payloads after 30s and drop pixel-less shells immediately
        // so frames VecDeque stays clean and current-episode opening keyframes stay protected.
        for frame in &mut self.frames {
            if !frame.keyframe
                && frame.data_url.is_some()
                && now_ms.saturating_sub(frame.at_ms) > NON_KEYFRAME_TTL_MS
            {
                self.image_bytes = self.image_bytes.saturating_sub(frame.bytes);
                frame.data_url = None;
            }
        }
        self.frames.retain(|f| f.data_url.is_some());

        let cur_ep = self.episode_id.clone();
        let is_cur_opening = |idx: usize, frames: &VecDeque<StoredKeyframe>| -> bool {
            let mut seen = 0usize;
            for (i, f) in frames.iter().enumerate() {
                let same_ep = cur_ep.is_empty() || f.episode_id == cur_ep;
                if same_ep && f.keyframe && f.data_url.is_some() {
                    if i == idx {
                        return seen < 2;
                    }
                    seen += 1;
                    if seen >= 2 {
                        return false;
                    }
                }
            }
            false
        };

        while self.frames.len() > MAX_FRAME_RECORDS {
            let evict_idx = self
                .frames
                .iter()
                .enumerate()
                .find(|(i, f)| !f.keyframe && !is_cur_opening(*i, &self.frames))
                .or_else(|| {
                    self.frames
                        .iter()
                        .enumerate()
                        .find(|(i, _)| !is_cur_opening(*i, &self.frames))
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            if let Some(old) = self.frames.remove(evict_idx) {
                if old.data_url.is_some() {
                    self.image_bytes = self.image_bytes.saturating_sub(old.bytes);
                }
            } else {
                break;
            }
        }
        if self.image_bytes > MAX_VOLATILE_BYTES {
            // Retain a sparse historical spine plus recent change frames under
            // the existing RAM ceiling. Consecutive cuts cannot evict all history.
            let mut buckets=std::collections::BTreeSet::new();
            let current=self.episode_id.clone();
            for f in &mut self.frames {
                if self.image_bytes<=MAX_VOLATILE_BYTES {break}
                if f.data_url.is_none() || now_ms.saturating_sub(f.at_ms)<45000 { continue }
                if f.episode_id==current && f.playback_gen==self.playback_gen && f.keyframe &&
                    buckets.insert(f.media_position_ms.unwrap_or(f.at_ms)/5000) { continue }
                self.image_bytes=self.image_bytes.saturating_sub(f.bytes);
                f.data_url=None;
            }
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
            // Pass 2: evict older keyframes while pinning the first 2 keyframes of the CURRENT episode
            let mut pinned_opening = 0usize;
            for frame in &mut self.frames {
                if self.image_bytes <= MAX_VOLATILE_BYTES {
                    break;
                }
                let same_ep = cur_ep.is_empty() || frame.episode_id == cur_ep;
                if same_ep && frame.keyframe && frame.data_url.is_some() && pinned_opening < 2 {
                    pinned_opening += 1;
                    continue;
                }
                if frame.data_url.is_some() {
                    self.image_bytes = self.image_bytes.saturating_sub(frame.bytes);
                    frame.data_url = None;
                }
            }
        }
        self.frames.retain(|f| f.data_url.is_some());
    }
}

struct WorkerSlot {
    running: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub struct VisualSensingState {
    inner: Arc<Mutex<InnerVisualState>>,
    preview_requested: Arc<AtomicBool>,
    worker: Mutex<Option<WorkerSlot>>,
}

impl Default for VisualSensingState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(InnerVisualState::default())),
            preview_requested: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        }
    }
}

impl Drop for VisualSensingState {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[derive(Clone, Default)]
pub struct BeatSpanSelection {
    pub collected_ids: Vec<u64>,
    pub frames: Vec<StoredKeyframe>,
    pub span_start_ms: u64,
    pub span_end_ms: u64,
    pub gap_detected: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub oldest_available_ms: u64,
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
            // Reset previous thumb/hist/motion so next frame never compares full-window metrics against cropped metrics
            s.prev_thumb_rgb = None;
            s.prev_hist = None;
            s.motion_tracker = MotionTracker::default();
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
                    let ep_id = s.episode_id.clone();
                    let media_pos = s.estimate_media_position_ms(at_ms);
                    let pgen = s.playback_gen;
                    s.frames.push_back(StoredKeyframe {
                asset: uuid::Uuid::new_v4(),
                timing: FrameTiming::default(),
                        id: fid,
                        episode_id: ep_id,
                        source: EvidenceSource::Video,
                        at_ms,
                        media_position_ms: media_pos,
                        playback_gen: pgen,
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
        let (raw_opt, fallback_latest, motion, crop_norm, id, episode_id, media_position_ms, playback_gen) = {
            let s = self.inner.lock().unwrap();
            let raw_opt = s.latest_raw_bgra.clone();
            let fallback_latest = s
                .frames
                .iter()
                .rev()
                .find(|f| f.data_url.is_some())
                .cloned();
            let raw_ts = raw_opt.as_ref().map(|r| r.3).unwrap_or(0);
            let back = s.frames.back();
            (
                raw_opt,
                fallback_latest,
                s.last_motion.clone(),
                s.manual_crop,
                back.map(|f| f.id).unwrap_or(0),
                s.episode_id.clone(),
                s.estimate_media_position_ms(raw_ts),
                s.playback_gen,
            )
        };
        let Some(raw) = raw_opt else {
            // Extension-ingested 1024px 100%-cropped video frames have no raw BGRA buffer; return latest JPEG directly!
            return fallback_latest;
        };
        let crop = crop_norm.and_then(|c| c.to_pixel_rect(raw.1, raw.2));
        #[cfg(windows)]
        {
            let (url, _, _) = encode_bgra_bilinear_jpeg_data_url(&raw.0, raw.1, raw.2, crop, VLM_HD_EDGE)?;
            return Some(StoredKeyframe {
                asset: uuid::Uuid::new_v4(),
                timing: FrameTiming::default(),
                id,
                episode_id,
                source: EvidenceSource::Video,
                at_ms: raw.3,
                media_position_ms,
                playback_gen,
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
            let _ = (raw, motion, crop, id, episode_id, media_position_ms, playback_gen);
            None
        }
    }

    /// Synchronizes SMTC playback clock into the visual keyframe ring and detects rewind/seek jumps
    /// (`playback_gen += 1`) and pause→play resumes while preserving prior keyframes so past/current
    /// scenes remain comparable and the very next frame after seek/resume is encoded immediately.
    pub fn sync_playback_clock(
        &self,
        episode_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_playing: bool,
        now_ms: u64,
    ) -> (u64, Option<String>, bool) {
        self.sync_player_state(episode_id,position_ms,duration_ms,is_playing,now_ms,None)
    }

    // A live clock and a VOD cursor have different origins, even if the
    // player and video ID have not changed. Invalidate old image evidence.
    pub fn change_media_clock(&self, episode_id: &str) {
        let mut state=self.inner.lock().unwrap();
        if state.episode_id==episode_id {
            state.playback_gen=state.playback_gen.saturating_add(1);
            state.media_pos_anchor=None;
            state.force_next_encode=true;
        }
    }

    /// Adapters with a seek event distinguish buffering/stalls from intentional seeks.
    pub fn sync_player_state(&self, episode_id:&str,position_ms:u64,duration_ms:u64,
        is_playing:bool,now_ms:u64,seeked:Option<bool>)->(u64, Option<String>, bool) {
        let mut s = self.inner.lock().unwrap();
        let mut jump_kind: Option<String> = None;
        if !episode_id.is_empty() && s.episode_id != episode_id {
            s.episode_id = episode_id.to_string();
            s.playback_gen = 1;
            s.media_pos_anchor = (position_ms > 0 || duration_ms > 0).then_some((now_ms, position_ms, is_playing));
            s.media_duration_ms = duration_ms;
            s.force_next_encode = true;
            s.still_streak = 0;
            return (s.playback_gen, Some("episode_switch".into()), false);
        }
        s.media_duration_ms = duration_ms;
        let was_playing = s.media_pos_anchor.map(|(_, _, p)| p).unwrap_or(false);
        let resumed = s.media_pos_anchor.is_some() && !was_playing && is_playing;
        if position_ms > 0 || s.media_pos_anchor.is_some() {
            if let Some(expected_pos) = s.estimate_media_position_ms(now_ms).filter(|_|seeked!=Some(false)) {
                let threshold = if seeked==Some(true) { 0 } else { 2_500 };
                if position_ms.saturating_add(threshold) < expected_pos {
                    s.playback_gen = s.playback_gen.saturating_add(1);
                    jump_kind = Some("rewind".into());
                } else if position_ms > expected_pos.saturating_add(if seeked==Some(true){0}else{8_000}) {
                    s.playback_gen = s.playback_gen.saturating_add(1);
                    jump_kind = Some("seek_forward".into());
                }
            }
            if jump_kind.is_some() || resumed {
                s.force_next_encode = true;
                s.still_streak = 0;
            }
            s.media_pos_anchor = Some((now_ms, position_ms, is_playing));
        }
        (s.playback_gen, jump_kind, resumed)
    }

    /// Selects up to `max_frames` (1..=4) evenly-spaced ~1 FPS chronological frames within the recent 4.5s window:
    /// - Strictly isolates to `latest.playback_gen` & `latest.episode_id` so rewinds NEVER mix pre-seek & post-seek frames.
    /// - Enforces `max_age_ms` when > 0 so frozen/occluded frames NEVER pair with newer live audio (fixes L381 drift hallucination).
    /// - Runs O(k) perceptual deduplication to drop redundant static frames.
    pub fn recent_chronological_frames_since_bounded(
        &self,
        max_frames: usize,
        since_frame_ms: u64,
        max_age_ms: u64,
        now_ms: u64,
    ) -> (Vec<u64>, Vec<StoredKeyframe>) {
        let s = self.inner.lock().unwrap();
        let collected_ids: Vec<u64> = s
            .frames
            .iter()
            .rev()
            .filter(|f| f.data_url.is_some())
            .take(64)
            .map(|f| f.id)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        // Enforce active `s.playback_gen` so right after a rewind/seek before a new frame is
        // encoded, stale frames from `gen - 1` NEVER leak into live turns!
        let target_gen = if s.playback_gen > 0 {
            s.playback_gen
        } else {
            s.frames
                .iter()
                .rev()
                .find(|f| f.data_url.is_some())
                .map(|f| f.playback_gen)
                .unwrap_or(1)
        };
        let Some(latest) = s
            .frames
            .iter()
            .rev()
            .find(|f| f.data_url.is_some() && f.playback_gen == target_gen)
        else {
            return (collected_ids, Vec::new());
        };
        let effective_fresh_ms = latest.at_ms.max(s.last_verified_fresh_ms);
        if max_age_ms > 0 && now_ms > 0 && now_ms.saturating_sub(effective_fresh_ms) > max_age_ms {
            return (collected_ids, Vec::new());
        }
        let target_ep = latest.episode_id.as_str();
        let same_gen = |f: &&StoredKeyframe| -> bool {
            f.data_url.is_some()
                && f.playback_gen == target_gen
                && (target_ep.is_empty() || f.episode_id == target_ep)
        };
        let k = max_frames.clamp(1, 4);
        let floor_window = latest.at_ms.saturating_sub(4_500);
        let effective_floor = if since_frame_ms > 0 && latest.at_ms.saturating_sub(since_frame_ms) >= 1_200 {
            since_frame_ms.saturating_sub(800).max(floor_window)
        } else {
            floor_window
        };
        let mut recent: Vec<StoredKeyframe> = s
            .frames
            .iter()
            .filter(|f| same_gen(f) && f.at_ms >= effective_floor)
            .cloned()
            .collect();
        if recent.len() < k.min(2) {
            recent = s
                .frames
                .iter()
                .filter(|f| same_gen(f) && f.at_ms >= floor_window)
                .cloned()
                .collect();
        }
        if recent.len() < k {
            // Bounded fallback (<=12s): never pull 40s-old frames into unlabeled live 3-frame turns!
            let fallback_floor = latest.at_ms.saturating_sub(12_000);
            recent = s
                .frames
                .iter()
                .rev()
                .filter(|f| same_gen(f) && f.at_ms >= fallback_floor)
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
        }
        let selected = select_ordered_triple(&recent, k);
        (collected_ids, dedup_static_frames(selected))
    }

    pub fn recent_chronological_frames_since(
        &self,
        max_frames: usize,
        since_frame_ms: u64,
    ) -> (Vec<u64>, Vec<StoredKeyframe>) {
        self.recent_chronological_frames_since_bounded(max_frames, since_frame_ms, 0, 0)
    }

    #[cfg(test)]
    pub fn recent_chronological_frames(&self, max_frames: usize) -> Vec<StoredKeyframe> {
        self.recent_chronological_frames_since(max_frames, 0).1
    }

    /// Structured P2 Evidence Retrieval with strict honest `NotFound` contract:
    /// - NEVER silently substitutes latest frames when requested past evidence does not exist!
    /// - Distinguishes `compare_past_current`, `relative_offset`, `past_recall`, and `live_chat`.
    /// - Preserves `media_position_ms` and `playback_gen` across rewinds/seeks.
    pub fn select_evidence_structured(
        &self,
        query: &str,
        intent_kind: Option<&str>,
        since_frame_ms: u64,
        max_frames: usize,
    ) -> EvidenceSelection {
        let k = max_frames.clamp(1, 4);
        let s = self.inner.lock().unwrap();
        let all_valid: Vec<StoredKeyframe> = s
            .frames
            .iter()
            .filter(|f| f.data_url.is_some())
            .cloned()
            .collect();
        let collected_ids: Vec<u64> = all_valid
            .iter()
            .rev()
            .take(64)
            .map(|f| f.id)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let Some(latest) = all_valid.last().cloned() else {
            return EvidenceSelection {
                status: EvidenceStatus::NotFound,
                collected_ids,
                selected: Vec::new(),
                reason: "no_frames_captured".into(),
            };
        };

        let same_ep: Vec<StoredKeyframe> = if !latest.episode_id.is_empty() {
            let filtered: Vec<StoredKeyframe> = all_valid
                .iter()
                .filter(|f| f.episode_id.is_empty() || f.episode_id == latest.episode_id)
                .cloned()
                .collect();
            if filtered.is_empty() { all_valid.clone() } else { filtered }
        } else {
            all_valid.clone()
        };

        let effective_intent = intent_kind.unwrap_or_else(|| {
            if parse_relative_time_offset_ms(query).is_some() {
                "relative_offset"
            } else if is_comparison_query(query) {
                "compare_past_current"
            } else if is_historical_query(query) {
                "past_recall"
            } else {
                "live_chat"
            }
        });

        // 1) Explicit time offset: e.g. "30초 전", "2분 전" — STRICT NotFound if unrecorded!
        // Anchor relative offsets to question-time wall/media clock rather than a stale stored frame!
        if effective_intent == "relative_offset" || parse_relative_time_offset_ms(query).is_some() {
            if let Some(offset_ms) = parse_relative_time_offset_ms(query) {
                let ref_wall_ms = if latest.at_ms > 1_000_000_000_000 {
                    crate::app_audio::current_unix_ms()
                        .max(s.last_verified_fresh_ms)
                        .max(latest.at_ms)
                } else {
                    s.last_verified_fresh_ms.max(latest.at_ms)
                };
                let ref_media_ms = s
                    .estimate_media_position_ms(ref_wall_ms)
                    .or(latest.media_position_ms);
                let target_wall = ref_wall_ms.checked_sub(offset_ms);
                let target_media = ref_media_ms.and_then(|p| p.checked_sub(offset_ms));
                let earliest_wall = same_ep.first().map(|f| f.at_ms).unwrap_or(ref_wall_ms);
                let wall_span = ref_wall_ms.saturating_sub(earliest_wall);
                let min_gap = (offset_ms / 2).max(5_000);

                // First try matching by media playback position (survives rewinds!), then by wall clock.
                let media_match = target_media.and_then(|tm| {
                    let cur_mp = ref_media_ms?;
                    same_ep
                        .iter()
                        .filter(|f| {
                            f.media_position_ms.is_some_and(|mp| {
                                mp.abs_diff(tm) <= 12_000 && cur_mp.abs_diff(mp) >= min_gap
                            })
                        })
                        .min_by_key(|f| f.media_position_ms.unwrap_or(u64::MAX).abs_diff(tm))
                        .cloned()
                });
                let wall_match = if let Some(tw) = target_wall {
                    if wall_span.saturating_add(8_000) >= offset_ms {
                        same_ep
                            .iter()
                            .filter(|f| {
                                f.at_ms >= tw.saturating_sub(15_000)
                                    && f.at_ms <= tw.saturating_add(6_000)
                                    && ref_wall_ms.saturating_sub(f.at_ms) >= min_gap
                            })
                            .min_by_key(|f| f.at_ms.abs_diff(tw))
                            .cloned()
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(past) = media_match.or(wall_match) {
                    let mut selected = vec![LabeledEvidence {
                        label: format_evidence_label("과거 장면", &past, ref_wall_ms),
                        frame: past,
                    }];
                    if is_comparison_query(query) {
                        selected.push(LabeledEvidence {
                            label: format_evidence_label("현재 장면", &latest, ref_wall_ms),
                            frame: latest,
                        });
                    }
                    return EvidenceSelection {
                        status: EvidenceStatus::Found,
                        collected_ids,
                        selected,
                        reason: "relative_offset_matched".into(),
                    };
                }
                return EvidenceSelection {
                    status: EvidenceStatus::NotFound,
                    collected_ids,
                    selected: Vec::new(),
                    reason: format!("no_frame_at_offset_{}ms", offset_ms),
                };
            }
        }

        // 2) Past vs Current comparison ("아까 나온 사람이 지금 나온 사람이야?")
        if effective_intent == "compare_past_current" {
            let past_candidates: Vec<StoredKeyframe> = same_ep
                .iter()
                .filter(|f| is_distinct_past_frame(f, &latest, 12_000))
                .cloned()
                .collect();
            if past_candidates.is_empty() {
                return EvidenceSelection {
                    status: EvidenceStatus::NotFound,
                    collected_ids,
                    selected: Vec::new(),
                    reason: "no_distinct_past_frame_for_comparison".into(),
                };
            }
            // Prefer past frames from an earlier playback_gen if rewound, otherwise span past keyframes.
            let prev_gen_past: Vec<StoredKeyframe> = past_candidates
                .iter()
                .filter(|f| f.playback_gen != latest.playback_gen)
                .cloned()
                .collect();
            let pool = if !prev_gen_past.is_empty() {
                &prev_gen_past
            } else {
                &past_candidates
            };
            let picked_past = select_ordered_triple(pool, 2.min(k.saturating_sub(1).max(1)));
            let mut selected: Vec<LabeledEvidence> = picked_past
                .into_iter()
                .map(|f| LabeledEvidence {
                    label: format_evidence_label("과거 장면", &f, latest.at_ms),
                    frame: f,
                })
                .collect();
            selected.push(LabeledEvidence {
                label: format_evidence_label("현재 장면", &latest, latest.at_ms),
                frame: latest,
            });
            return EvidenceSelection {
                status: EvidenceStatus::Found,
                collected_ids,
                selected,
                reason: "compare_past_and_current".into(),
            };
        }

        // 3) Past recall ("아까", "초반", "이전 장면", "방금", "지금까지/전체 요약")
        if effective_intent == "past_recall" {
            let is_opening =
                query.contains("초반") || query.contains("처음") || query.contains("맨 처음");
            let is_whole_summary = query.contains("지금까지")
                || query.contains("전체 요약")
                || query.contains("전체 내용")
                || query.contains("전체 줄거리")
                || query.contains("전체적으로")
                || query.contains("요약")
                || query.to_ascii_lowercase().contains("so far")
                || query.to_ascii_lowercase().contains("summary");
            let is_near_past = query.contains("방금")
                || query.to_ascii_lowercase().contains("just")
                || query.to_ascii_lowercase().contains("recent");

            if is_whole_summary {
                let picked = select_ordered_triple(&same_ep, k.max(3));
                let selected = picked
                    .into_iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let role = if i == 0 {
                            "초반 장면"
                        } else if f.id == latest.id {
                            "현재 장면"
                        } else {
                            "중간 장면"
                        };
                        LabeledEvidence {
                            label: format_evidence_label(role, &f, latest.at_ms),
                            frame: f,
                        }
                    })
                    .collect();
                return EvidenceSelection {
                    status: EvidenceStatus::Found,
                    collected_ids,
                    selected,
                    reason: "whole_episode_summary".into(),
                };
            }

            if is_opening {
                let early: Vec<StoredKeyframe> = same_ep
                    .iter()
                    .filter(|f| {
                        f.keyframe
                            && (is_distinct_past_frame(f, &latest, 12_000)
                                || f.media_position_ms.is_some_and(|p| p <= 45_000))
                    })
                    .take(2)
                    .cloned()
                    .collect();
                if early.is_empty() {
                    return EvidenceSelection {
                        status: EvidenceStatus::NotFound,
                        collected_ids,
                        selected: Vec::new(),
                        reason: "no_opening_keyframes".into(),
                    };
                }
                let selected = early
                    .into_iter()
                    .map(|f| LabeledEvidence {
                        label: format_evidence_label("초반 장면", &f, latest.at_ms),
                        frame: f,
                    })
                    .collect();
                return EvidenceSelection {
                    status: EvidenceStatus::Found,
                    collected_ids,
                    selected,
                    reason: "opening_recall".into(),
                };
            }

            if is_near_past {
                let cutoff = latest.at_ms.saturating_sub(15_000);
                let near: Vec<StoredKeyframe> = same_ep
                    .iter()
                    .filter(|f| f.at_ms >= cutoff)
                    .cloned()
                    .collect();
                let picked = select_ordered_triple(&near, k.min(3));
                let selected = picked
                    .into_iter()
                    .map(|f| LabeledEvidence {
                        label: format_evidence_label("방금 장면", &f, latest.at_ms),
                        frame: f,
                    })
                    .collect();
                return EvidenceSelection {
                    status: EvidenceStatus::Found,
                    collected_ids,
                    selected,
                    reason: "near_past_recall".into(),
                };
            }

            let older: Vec<StoredKeyframe> = same_ep
                .iter()
                .filter(|f| is_distinct_past_frame(f, &latest, 12_000))
                .cloned()
                .collect();
            if older.is_empty() {
                return EvidenceSelection {
                    status: EvidenceStatus::NotFound,
                    collected_ids,
                    selected: Vec::new(),
                    reason: "no_past_frames_before_cutoff".into(),
                };
            }
            let picked = select_ordered_triple(&older, k.min(3));
            let selected = picked
                .into_iter()
                .map(|f| LabeledEvidence {
                    label: format_evidence_label("과거 장면", &f, latest.at_ms),
                    frame: f,
                })
                .collect();
            return EvidenceSelection {
                status: EvidenceStatus::Found,
                collected_ids,
                selected,
                reason: "past_recall_matched".into(),
            };
        }

        // 4) Live current question -> recent chronological frames (respecting since_frame_ms)
        drop(s);
        let (ids, live) = self.recent_chronological_frames_since(k, since_frame_ms);
        let status = if live.is_empty() {
            EvidenceStatus::NotFound
        } else {
            EvidenceStatus::Found
        };
        let selected = live
            .into_iter()
            .map(|f| LabeledEvidence {
                label: String::new(),
                frame: f,
            })
            .collect();
        EvidenceSelection {
            status,
            collected_ids: ids,
            selected,
            reason: "live_recent".into(),
        }
    }

    /// Direct tool-callable lookup for `inspect_past_frames(timestamp_sec)`:
    /// fetches up to `max_frames` stored frames nearest `timestamp_sec` (by `media_position_ms`,
    /// falling back to elapsed wall offset from episode start). Never fakes with the latest frame.
    #[cfg(test)]
    pub fn select_frame_near_timestamp(&self, timestamp_sec: u64, max_frames: usize) -> EvidenceSelection {
        self.frames_at_question(timestamp_sec,max_frames,u64::MAX,None)
    }

    // Direct window sharing has no bridge and no browser frame IDs.
    // Filter by the current window episode before choosing frame spacing.
    pub fn window_observation_batch(&self,scope:&crate::companion::Scope,cutoff:u64,limit:usize)->Vec<StoredKeyframe>{
        let s=self.inner.lock().unwrap();
        if !scope.live || s.window_key.0==0 || s.episode_id!=scope.episode || s.playback_gen!=scope.generation || limit==0 {
            return Vec::new();
        }
        let frames=s.frames.iter().filter(|f|f.playback_gen==s.playback_gen && f.episode_id==s.episode_id &&
            f.data_url.is_some() && f.at_ms>=scope.started_ms && f.at_ms>scope.after_frame_ms &&
            f.at_ms<=cutoff && cutoff-f.at_ms<=8000 && f.media_position_ms.is_some()
        ).cloned().collect::<Vec<_>>();
        dedup_static_frames(select_ordered_triple(&frames,limit.min(4)))
    }

    /// Up to four IDs selected by the scheduler, in the active generation and
    /// entirely before the observation boundary. Missing images stay missing.
    pub fn observation_scenes(&self, ids:&[u64], cutoff:u64, position:u64) -> Vec<StoredKeyframe> {
        if ids.is_empty() || ids.len()>4 {return Vec::new()}
        let s=self.inner.lock().unwrap();
        let mut frames:Vec<_>=s.frames.iter().rev().filter(|f| {
            ids.contains(&f.id) && f.data_url.is_some() && f.episode_id==s.episode_id &&
                f.playback_gen==s.playback_gen && f.at_ms<=cutoff && cutoff-f.at_ms<=14_000 &&
                f.media_position_ms.is_some_and(|p|p<=position)
        }).take(4).cloned().collect();
        frames.reverse();
        frames
    }

    /// Capability check for planning only. Never decode or clone pixels.
    pub fn has_frame_pair(&self,scope:&crate::companion::Scope,cutoff:u64)->bool{
        let s=self.inner.lock().unwrap();
        if scope.media_key.strip_prefix("video:").is_some_and(|id|id!=s.episode_id){return false}
        let mut times=s.frames.iter().filter(|f|{
            f.data_url.is_some() && f.episode_id==s.episode_id && f.at_ms<=cutoff &&
                scope.allows_frame(f.media_position_ms,f.at_ms,f.playback_gen)
        }).filter_map(|f|f.media_position_ms).filter(|t|*t<=scope.position_ms.unwrap_or(u64::MAX));
        let Some(first)=times.next() else{return false};
        times.any(|t|t!=first)
    }

    pub fn segment_frames(&self,scope:&crate::companion::Scope,range:(u64,u64),cutoff:u64,limit:usize)->Vec<StoredKeyframe>{
        let s=self.inner.lock().unwrap();
        let selected:Vec<_>=s.frames.iter().filter(|f|{
            f.data_url.is_some() && f.episode_id==s.episode_id && f.at_ms<=cutoff &&
            f.media_position_ms.is_some_and(|ms|ms>=range.0 && ms<=range.1 && ms<=scope.position_ms.unwrap_or(u64::MAX)) &&
            scope.allows_frame(f.media_position_ms,f.at_ms,f.playback_gen)
        }).collect();
        let n=selected.len().min(limit.min(4));
        (0..n).map(|i|selected[if n==1{selected.len()-1}else{i*(selected.len()-1)/(n-1)}].clone()).collect()
    }

    pub fn stored_range(&self,scope:&crate::companion::Scope,cutoff:u64)->Option<(u64,u64)>{
        let s=self.inner.lock().unwrap();
        let mut times=s.frames.iter().filter(|f|f.data_url.is_some()&&f.episode_id==s.episode_id &&
          f.at_ms>=scope.started_ms && f.at_ms<=cutoff && f.playback_gen==scope.generation)
          .filter_map(|f|f.media_position_ms).filter(|&t| t<=scope.position_ms.unwrap_or(u64::MAX));
        let first=times.next()?;
        Some(times.fold((first,first),|(lo,hi),x|(lo.min(x),hi.max(x))))
    }

    pub fn available_assets(&self) -> std::collections::HashSet<String> {
        let state=self.inner.lock().unwrap();
        state.frames.iter().filter(|f| f.data_url.is_some() && f.playback_gen==state.playback_gen && f.episode_id==state.episode_id)
            .map(|f| format!("frame-{}",f.asset.simple())).collect()
    }

    pub fn current_at_question(&self, cutoff:u64) -> Option<StoredKeyframe> {
        let s=self.inner.lock().unwrap();
        s.frames.iter().rev().find(|f| f.data_url.is_some() && f.at_ms<=cutoff
            && f.playback_gen==s.playback_gen && f.episode_id==s.episode_id).cloned()
    }

    pub fn frames_at_question(&self, timestamp_sec:u64, max_frames:usize, cutoff:u64, position:Option<u64>)-> EvidenceSelection {
        let k = max_frames.clamp(1, 2);
        let target_ms = timestamp_sec.saturating_mul(1_000);
        let s = self.inner.lock().unwrap();
        let all_valid: Vec<StoredKeyframe> = s
            .frames
            .iter()
            .filter(|f| f.data_url.is_some() && f.at_ms<=cutoff && f.episode_id==s.episode_id && f.playback_gen==s.playback_gen
                && !matches!((position, f.media_position_ms),(Some(now),Some(p)) if p>now || target_ms>now))
            .cloned()
            .collect();
        let collected_ids: Vec<u64> = all_valid
            .iter()
            .rev()
            .take(64)
            .map(|f| f.id)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let Some(latest) = all_valid.last().cloned() else {
            return EvidenceSelection {
                status: EvidenceStatus::NotFound,
                collected_ids,
                selected: Vec::new(),
                reason: "no_frames_captured".into(),
            };
        };
        let same_ep: Vec<StoredKeyframe> = if !latest.episode_id.is_empty() {
            let filtered: Vec<StoredKeyframe> = all_valid
                .iter()
                .filter(|f| f.episode_id == latest.episode_id)
                .cloned()
                .collect();
            if filtered.is_empty() { all_valid.clone() } else { filtered }
        } else {
            all_valid.clone()
        };

        let mut matches: Vec<(u64, StoredKeyframe)> = same_ep
            .iter()
            .filter_map(|f| {
                let mp = f.media_position_ms?;
                let diff = mp.abs_diff(target_ms);
                (diff <= 15_000).then(|| (diff, f.clone()))
            })
            .collect();

        // Only fall back to wall-clock offset from episode start when frames have NO real `media_position_ms`;
        // if real playback positions exist and none are within ±15s of `target_ms`, honestly return NotFound!
        if matches.is_empty() && !same_ep.iter().any(|f| f.media_position_ms.is_some()) {
            if let Some(first_wall) = same_ep.first().map(|f| f.at_ms) {
                let target_wall = first_wall.saturating_add(target_ms);
                matches = same_ep
                    .iter()
                    .filter_map(|f| {
                        let diff = f.at_ms.abs_diff(target_wall);
                        (diff <= 15_000).then(|| (diff, f.clone()))
                    })
                    .collect();
            }
        }

        if matches.is_empty() {
            return EvidenceSelection {
                status: EvidenceStatus::NotFound,
                collected_ids,
                selected: Vec::new(),
                reason: format!("no_frame_near_{timestamp_sec}s"),
            };
        }
        matches.sort_by_key(|(d, _)| *d);
        let mut picked: Vec<StoredKeyframe> = matches.into_iter().take(k).map(|(_, f)| f).collect();
        picked.sort_by_key(|f| f.at_ms);
        let selected = picked
            .into_iter()
            .map(|f| LabeledEvidence {
                label: format_evidence_label("과거 장면", &f, latest.at_ms),
                frame: f,
            })
            .collect();
        EvidenceSelection {
            status: EvidenceStatus::Found,
            collected_ids,
            selected,
            reason: format!("timestamp_near_{timestamp_sec}s"),
        }
    }

    /// Ingests a pre-cropped 1024px JPEG frame pushed from an external adapter (e.g. Chrome/Edge MV3 extension
    /// over `ws://127.0.0.1:9935`), validating JPEG SOI/EOI magic bytes and populating the exact same 24 MB
    /// keyframe ring + `playback_gen` + live preview used by `inspect_past_frames`, `latest_beat_frames`, and `logs/replay/`.
    pub fn ingest_external_frame(
        &self,
        jpeg_base64: &str,
        jpeg: Option<&[u8]>,
        width: u32,
        height: u32,
        media_pos_ms: Option<u64>,
        wall_ms: u64,
        scene_cut: bool,
        title: Option<&str>,
    ) -> Result<VisualTickResult, String> {
        self.ingest_timed_frame(jpeg_base64,jpeg,width,height,media_pos_ms,wall_ms,scene_cut,title,FrameTiming::default())
    }

    pub fn ingest_timed_frame(&self, jpeg_base64:&str, jpeg:Option<&[u8]>,width:u32,height:u32,
        media_pos_ms:Option<u64>,wall_ms:u64,scene_cut:bool,title:Option<&str>,timing:FrameTiming
    )->Result<VisualTickResult,String>{
        let raw_b64 = jpeg_base64
            .trim()
            .strip_prefix("data:image/jpeg;base64,")
            .or_else(|| jpeg_base64.trim().strip_prefix("data:image/jpg;base64,"))
            .unwrap_or_else(|| jpeg_base64.trim());
        let decoded_text;
        let decoded = if let Some(bytes) = jpeg {
            if bytes.len() > 2_100_000 { return Err("외부 JPEG 크기 초과".into()) }
            bytes
        } else {
            if raw_b64.is_empty() || raw_b64.len() > 2_800_000 {
                return Err("외부 JPEG 페이로드 크기가 유효 범위를 벗어났습니다.".into());
            }
            decoded_text = STANDARD.decode(raw_b64)
                .map_err(|e| format!("외부 JPEG base64 디코딩 실패: {e}"))?;
            decoded_text.as_slice()
        };
        let byte_len = decoded.len();
        let magic_ok = byte_len >= 4
            && decoded[0] == 0xFF
            && decoded[1] == 0xD8
            && decoded[byte_len - 2] == 0xFF
            && decoded[byte_len - 1] == 0xD9;
        if !magic_ok {
            return Err("유효한 JPEG 매직 바이트(FFD8..FFD9)가 아닙니다.".into());
        }

        // Fast 64-bit FNV-1a perceptual/payload hash for duplicate suppression
        let mut hash = 0xcbf29ce484222325u64;
        let stride = (byte_len / 2048).max(1);
        for &b in decoded.iter().step_by(stride) {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }

        // Native model and UI expect a data URL. Encode binary input once, after deduplication.
        let eff_wall = if wall_ms > 0 {
            wall_ms
        } else {
            crate::app_audio::current_unix_ms()
        };

        let mut s = self.inner.lock().unwrap();
        if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
            s.title = t.to_string();
        }
        let w = width.max(1);
        let h = height.max(1);
        s.width = w;
        s.height = h;
        s.last_encoded_dims = (w, h);
        s.last_captured_at = eff_wall;
        s.last_verified_fresh_ms = eff_wall;
        s.latest_raw_bgra = None;

        let prev_hash = s.frames.back().map(|f| f.hash).unwrap_or(0);
        let is_exact_dup = prev_hash != 0 && prev_hash == hash && !scene_cut;
        let is_keyframe = scene_cut
            || s.frames.is_empty()
            || eff_wall.saturating_sub(s.last_keyframe_ms) >= KEYFRAME_INTERVAL_MS;
        let motion_kind = if scene_cut {
            "cut"
        } else if is_exact_dup {
            "still"
        } else {
            "motion"
        };
        let motion = ScreenMotion {
            kind: motion_kind.into(),
            direction: if scene_cut { "mixed".into() } else { "none".into() },
            vector_x: 0.0,
            vector_y: 0.0,
            changed_fraction: if scene_cut { 0.45 } else if is_exact_dup { 0.0 } else { 0.12 },
            quality: 1.0,
            global_motion: scene_cut,
            frame_delta_ms: eff_wall.saturating_sub(s.last_encoded_ms).min(10_000),
            measured_at: eff_wall,
        };

        let resolved_media_pos = media_pos_ms.or_else(|| s.estimate_media_position_ms(eff_wall));
        let should_push = !is_exact_dup || eff_wall.saturating_sub(s.last_encoded_ms) >= PLAYING_REFRESH_INTERVAL_MS;
        if should_push {
            let mut data_url = String::from("data:image/jpeg;base64,");
            if jpeg.is_some() { STANDARD.encode_string(decoded, &mut data_url) }
            else { data_url.push_str(raw_b64) }
            s.next_frame_id += 1;
            let frame_id = s.next_frame_id;
            let stored_bytes = data_url.len();
            let ep = s.episode_id.clone();
            let pgen = s.playback_gen.max(1);
            s.frames.push_back(StoredKeyframe {
                asset: uuid::Uuid::new_v4(),
                timing,
                id: frame_id,
                episode_id: ep,
                source: EvidenceSource::Video,
                at_ms: eff_wall,
                media_position_ms: resolved_media_pos,
                playback_gen: pgen,
                hash,
                keyframe: is_keyframe,
                motion_energy: if scene_cut { 22.0 } else if is_exact_dup { 0.0 } else { 9.0 },
                hist_dist: if scene_cut { 0.40 } else if is_exact_dup { 0.0 } else { 0.10 },
                scene_cut,
                motion: motion.clone(),
                bytes: stored_bytes,
                data_url: Some(data_url.clone()),
            });
            s.image_bytes += stored_bytes;
            s.last_encoded_ms = eff_wall;
            if is_keyframe {
                s.last_keyframe_ms = eff_wall;
            }
            s.preview_seq += 1;
            s.latest_preview_url = Some(data_url);
            s.last_preview_ms = eff_wall;
            s.trim_volatile(eff_wall);
        }

        s.last_motion = motion.clone();
        s.last_change_score = if scene_cut { 0.45 } else if is_exact_dup { 0.0 } else { 0.12 };
        s.last_tile_max_score = if scene_cut { 28.0 } else if is_exact_dup { 0.0 } else { 10.0 };
        s.last_hist_dist = if scene_cut { 0.40 } else if is_exact_dup { 0.0 } else { 0.10 };
        if scene_cut {
            s.pending_scene_cut = true;
        } else if !is_exact_dup {
            s.pending_visual_motion = true;
        }

        let keyframe_count = s
            .frames
            .iter()
            .filter(|f| f.keyframe && f.data_url.is_some())
            .count();
        Ok(VisualTickResult {
            window_live_active: false,
            captured_at: eff_wall,
            last_encoded_ms: s.last_encoded_ms,
            capture_stale: false,
            title: s.title.clone(),
            width: w,
            height: h,
            change_score: s.last_change_score,
            tile_max_score: s.last_tile_max_score,
            subtitle_change_score: 0.0,
            hist_distance: s.last_hist_dist,
            scene_cut,
            visual_motion: !is_exact_dup,
            motion,
            keyframe_count,
            retained_image_bytes: s.image_bytes,
            crop_active: true,
            crop_width: w,
            crop_height: h,
            preview_seq: s.preview_seq,
            preview_data_url: s.latest_preview_url.clone(),
        })
    }

    /// Span-aware frame selection (`REQ-OBS-02`):
    /// uses `since_ms` (when > 0) instead of a fixed 20s clamp so catch-up turns after chat/delays
    /// sample across the real missed interval, and honestly sets `gap_detected` when older frames
    /// were already evicted from the 24 MB volatile ring buffer.
    pub fn select_beat_frames_since(
        &self,
        since_ms: u64,
        fallback_window_ms: u64,
        max_frames: usize,
        now_ms: u64,
    ) -> BeatSpanSelection {
        let s = self.inner.lock().unwrap();
        let collected_ids: Vec<u64> = s
            .frames
            .iter()
            .rev()
            .filter(|f| f.data_url.is_some())
            .take(64)
            .map(|f| f.id)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let target_gen = if s.playback_gen > 0 {
            s.playback_gen
        } else {
            s.frames
                .iter()
                .rev()
                .find(|f| f.data_url.is_some())
                .map(|f| f.playback_gen)
                .unwrap_or(1)
        };
        let Some(latest) = s
            .frames
            .iter()
            .rev()
            .find(|f| f.data_url.is_some() && f.playback_gen == target_gen && (s.episode_id.is_empty() || f.episode_id==s.episode_id))
        else {
            return BeatSpanSelection {
                collected_ids,
                ..BeatSpanSelection::default()
            };
        };
        let effective_fresh_ms = latest.at_ms.max(s.last_verified_fresh_ms);
        if now_ms > 0
            && now_ms.saturating_sub(effective_fresh_ms) > LIVE_FRAME_MAX_AGE_MS.saturating_mul(2)
        {
            return BeatSpanSelection {
                collected_ids,
                ..BeatSpanSelection::default()
            };
        }
        let target_ep = latest.episode_id.as_str();
        let same_gen_ep: Vec<&StoredKeyframe> = s
            .frames
            .iter()
            .filter(|f| {
                f.data_url.is_some()
                    && f.playback_gen == target_gen
                    && (target_ep.is_empty() || f.episode_id == target_ep)
            })
            .collect();
        let oldest_available_ms = same_gen_ep.first().map(|f| f.at_ms).unwrap_or(latest.at_ms);
        let desired_floor = if since_ms > 0 && since_ms < latest.at_ms {
            // Bound extreme stale markers to 5 minutes so we don't scan arbitrary old history.
            since_ms.max(latest.at_ms.saturating_sub(300_000))
        } else {
            latest.at_ms.saturating_sub(fallback_window_ms.clamp(3_000, 20_000))
        };
        let gap_detected = since_ms > 0
            && since_ms < latest.at_ms
            && oldest_available_ms > since_ms.saturating_add(2_000);
        let pool: Vec<StoredKeyframe> = same_gen_ep
            .into_iter()
            .filter(|f| f.at_ms >= desired_floor)
            .cloned()
            .collect();
        // When catching up a compressed span (>20s), allow up to 3 evenly spaced frames.
        let eff_max = if latest.at_ms.saturating_sub(desired_floor) > 20_000 {
            max_frames.max(3)
        } else {
            max_frames
        };
        let k = eff_max.clamp(1, 3);
        let frames = dedup_static_frames(select_ordered_triple(&pool, k));
        let span_start_ms = frames.first().map(|f| f.at_ms).unwrap_or(desired_floor);
        let span_end_ms = frames.last().map(|f| f.at_ms).unwrap_or(latest.at_ms);
        BeatSpanSelection {
            collected_ids,
            frames,
            span_start_ms,
            span_end_ms,
            gap_detected,
            oldest_available_ms,
        }
    }

    #[cfg(test)]
    pub fn select_evidence(&self, query: &str, max_frames: usize) -> Vec<StoredKeyframe> {
        self.select_evidence_structured(query, None, 0, max_frames)
            .selected
            .into_iter()
            .map(|le| le.frame)
            .collect()
    }
}

fn is_distinct_past_frame(candidate: &StoredKeyframe, latest: &StoredKeyframe, min_gap_ms: u64) -> bool {
    if candidate.id == latest.id {
        return false;
    }
    if candidate.playback_gen != latest.playback_gen {
        return true;
    }
    if latest.at_ms.saturating_sub(candidate.at_ms) >= min_gap_ms {
        return true;
    }
    if let (Some(cp), Some(lp)) = (candidate.media_position_ms, latest.media_position_ms) {
        if cp.abs_diff(lp) >= min_gap_ms {
            return true;
        }
    }
    false
}

fn format_clock_mmss(ms: u64) -> String {
    let sec = ms / 1000;
    format!("{:02}:{:02}", sec / 60, sec % 60)
}

fn format_evidence_label(role: &str, f: &StoredKeyframe, latest_wall_ms: u64) -> String {
    let src = match f.source {
        EvidenceSource::Video => "영상",
        EvidenceSource::Desktop => "작업창",
    };
    if let Some(mp) = f.media_position_ms {
        format!("[{role} · {src} {}]", format_clock_mmss(mp))
    } else {
        let ago_s = latest_wall_ms.saturating_sub(f.at_ms) / 1000;
        if ago_s >= 3 {
            format!("[{role} · {src} {ago_s}초 전]")
        } else {
            format!("[{role} · {src}]")
        }
    }
}

fn is_comparison_query(query: &str) -> bool {
    let q = query
        .to_lowercase()
        .replace("도전에", "")
        .replace("운전에", "")
        .replace("충전에", "")
        .replace("작전에", "")
        .replace("안전에", "");
    let has_past = ["아까", "이전", "전에", "초반", "처음", "방금 전", "earlier", "before"]
        .iter()
        .any(|k| q.contains(k));
    let has_compare = [
        "지금", "같은 사람", "같은 인물", "같은 애", "같은 거", "비교", "달라", "바뀌", "차이",
        "same person", "compare", "different",
    ]
    .iter()
    .any(|k| q.contains(k));
    has_past && has_compare
}

/// O(k) perceptual deduplication for ordered frames: always preserves the latest frame and
/// every frame carrying scene cuts, motion, or distinct visual hashes; collapses strictly
/// redundant static frames to cut vision prefill tokens on idle/paused/static screens.
fn dedup_static_frames(selected: Vec<StoredKeyframe>) -> Vec<StoredKeyframe> {
    if selected.len() < 2 {
        return selected;
    }
    let last_idx = selected.len() - 1;
    let mut kept = Vec::with_capacity(selected.len());
    for i in 0..last_idx {
        let cur = &selected[i];
        let next = &selected[i + 1];
        let exact_dup = cur.hash != 0 && cur.hash == next.hash && !cur.scene_cut && !next.scene_cut;
        let burst_dup = !cur.scene_cut
            && !next.scene_cut
            && next.at_ms.saturating_sub(cur.at_ms) < 350
            && next.hist_dist < 0.08;
        let static_near_dup = !cur.scene_cut
            && !next.scene_cut
            && next.hist_dist < 0.025
            && next.motion_energy < 7.5
            && (next.motion.kind == "still" || next.motion_energy < 4.5);
        if exact_dup || burst_dup || static_near_dup {
            continue;
        }
        kept.push(cur.clone());
    }
    kept.push(selected[last_idx].clone());
    kept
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
    if k >= 4 {
        // Even temporal-interval 4-frame sampling across [t0 .. t_end]
        let t0 = frames[0].at_ms;
        let t_end = frames[n - 1].at_ms;
        let span = t_end.saturating_sub(t0);
        if span >= 1_600 {
            let pick_near = |target_ms: u64, lo: usize, hi: usize| -> usize {
                (lo..=hi)
                    .min_by_key(|&i| frames[i].at_ms.abs_diff(target_ms))
                    .unwrap_or(lo)
            };
            let i1 = pick_near(t0 + span / 3, 1, n - 2);
            let i2 = pick_near(t0 + (span * 2) / 3, (i1 + 1).min(n - 2), n - 2);
            let mut idxs = vec![0usize, i1, i2, n - 1];
            idxs.sort_unstable();
            idxs.dedup();
            return idxs.into_iter().map(|i| frames[i].clone()).collect();
        }
        let mut idxs = vec![0usize, (n - 1) / 3, (2 * (n - 1)) / 3, n - 1];
        idxs.sort_unstable();
        idxs.dedup();
        return idxs.into_iter().map(|i| frames[i].clone()).collect();
    }
    // k == 3: temporally well-spaced [start, interior cut-or-midpoint, latest] so late burst cuts
    // (0.2s before latest) NEVER steal the middle slot and leave a 3.5s blind hole in the window!
    let t0 = frames[0].at_ms;
    let t_end = frames[n - 1].at_ms;
    let span = t_end.saturating_sub(t0);
    let mid_idx = if span >= 1_600 {
        let min_margin = (span / 5).clamp(500, 900);
        let lo_ms = t0.saturating_add(min_margin);
        let hi_ms = t_end.saturating_sub(min_margin);
        let target_mid = t0 + span / 2;
        // Prefer an interior scene cut if well-spaced from both endpoints, else closest to temporal midpoint
        (1..(n - 1))
            .filter(|&i| frames[i].at_ms >= lo_ms && frames[i].at_ms <= hi_ms)
            .filter(|&i| frames[i].scene_cut || frames[i].motion.kind == "cut")
            .min_by_key(|&i| frames[i].at_ms.abs_diff(target_mid))
            .or_else(|| {
                (1..(n - 1))
                    .filter(|&i| frames[i].at_ms >= lo_ms && frames[i].at_ms <= hi_ms)
                    .min_by_key(|&i| frames[i].at_ms.abs_diff(target_mid))
            })
            .unwrap_or_else(|| {
                (1..(n - 1))
                    .min_by_key(|&i| frames[i].at_ms.abs_diff(target_mid))
                    .unwrap_or(n / 2)
            })
    } else {
        frames[..n - 1]
            .iter()
            .rposition(|f| f.scene_cut || f.motion.kind == "cut")
            .filter(|&i| i > 0)
            .unwrap_or(n / 2)
    };
    let mut idxs = vec![0usize, mid_idx, n - 1];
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

fn downsample_motion_gray_rgb(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    crop: Option<(u32, u32, u32, u32)>,
) -> (Vec<u8>, Vec<u8>) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let mut gray = vec![0u8; MOTION_W * MOTION_H];
    let mut rgb = vec![0u8; MOTION_W * MOTION_H * 3];
    if sw == 0 || sh == 0 || bgra.len() < sw * sh * 4 {
        return (gray, rgb);
    }
    let (cx0, cy0, cw, ch) = match crop {
        Some((x0, y0, x1, y1)) if x1 > x0 && y1 > y0 && (x1 as usize) <= sw && (y1 as usize) <= sh => {
            (x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize)
        }
        _ => (0, 0, sw, sh),
    };
    for y in 0..MOTION_H {
        let sy = cy0 + y * ch / MOTION_H;
        let row = sy * sw * 4;
        for x in 0..MOTION_W {
            let sx = cx0 + x * cw / MOTION_W;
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

/// High-quality single-pass crop + Bilinear resampling for BGRA images using a precomputed
/// 1D Q8 fixed-point horizontal LUT (3x–5x faster CPU resize with zero inner-loop float ops).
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

    // Precompute horizontal byte offsets & Q8 weights once per frame (O(dw) instead of O(dw*dh))
    let mut x_lut: Vec<(usize, usize, u32, u32)> = Vec::with_capacity(dw);
    for dx in 0..dw {
        let fx = (cx0 as f32 + (dx as f32 + 0.5) * x_ratio - 0.5).clamp(cx0 as f32, max_x as f32);
        let x0 = fx.floor() as usize;
        let x1 = (x0 + 1).min(max_x);
        let wx1 = ((fx - x0 as f32) * 256.0).round() as u32;
        let wx0 = 256 - wx1;
        x_lut.push((x0 * 4, x1 * 4, wx0, wx1));
    }

    let row_stride = sw * 4;
    for dy in 0..dh {
        let fy = (cy0 as f32 + (dy as f32 + 0.5) * y_ratio - 0.5).clamp(cy0 as f32, max_y as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let wy1 = ((fy - y0 as f32) * 256.0).round() as u32;
        let wy0 = 256 - wy1;
        let r0 = &bgra[y0 * row_stride..(y0 + 1) * row_stride];
        let r1 = &bgra[y1 * row_stride..(y1 + 1) * row_stride];
        let drow = &mut out[dy * dw * 4..(dy + 1) * dw * 4];

        for (dx, &(o0, o1, wx0, wx1)) in x_lut.iter().enumerate() {
            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;
            let di = dx * 4;
            drow[di] = ((r0[o0] as u32 * w00
                + r0[o1] as u32 * w10
                + r1[o0] as u32 * w01
                + r1[o1] as u32 * w11
                + 32_768)
                >> 16) as u8;
            drow[di + 1] = ((r0[o0 + 1] as u32 * w00
                + r0[o1 + 1] as u32 * w10
                + r1[o0 + 1] as u32 * w01
                + r1[o1 + 1] as u32 * w11
                + 32_768)
                >> 16) as u8;
            drow[di + 2] = ((r0[o0 + 2] as u32 * w00
                + r0[o1 + 2] as u32 * w10
                + r1[o0 + 2] as u32 * w01
                + r1[o1 + 2] as u32 * w11
                + 32_768)
                >> 16) as u8;
            drow[di + 3] = 255;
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
pub(crate) fn encode_bgra_1280_jpeg_public(bgra: &[u8], width: u32, height: u32) -> Option<String> {
    encode_bgra_bilinear_jpeg_data_url(bgra, width, height, None, VLM_HD_EDGE).map(|(u, _, _)| u)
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
        core::HSTRING,
        Foundation::PropertyValue,
        Graphics::Imaging::{
            BitmapEncoder, BitmapPixelFormat, BitmapPropertySet, BitmapTypedValue, SoftwareBitmap,
        },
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
    let jpeg_id = BitmapEncoder::JpegEncoderId().ok()?;
    let encoder = if let Ok(props) = BitmapPropertySet::new() {
        if let Ok(pv) = PropertyValue::CreateSingle(0.78) {
            if let Ok(tv) = BitmapTypedValue::Create(&pv, windows::Foundation::PropertyType::Single)
            {
                let _ = props.Insert(&HSTRING::from("ImageQuality"), &tv);
                BitmapEncoder::CreateWithEncodingOptionsAsync(jpeg_id, &stream, &props)
                    .ok()?
                    .join()
                    .ok()?
            } else {
                BitmapEncoder::CreateAsync(jpeg_id, &stream)
                    .ok()?
                    .join()
                    .ok()?
            }
        } else {
            BitmapEncoder::CreateAsync(jpeg_id, &stream)
                .ok()?
                .join()
                .ok()?
        }
    } else {
        BitmapEncoder::CreateAsync(jpeg_id, &stream)
            .ok()?
            .join()
            .ok()?
    };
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
    preview_requested: &AtomicBool,
    window: usize,
    pid: u32,
    frame: crate::app_audio::CapturedFrameRef<'_>,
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
    let (thumb, hist) = compute_thumb_and_hist_cropped(frame.bgra, frame.width, frame.height, crop_rect);
    let thumb_hash = fnv1a_thumb_hash(&thumb);

    let (
        full_mad,
        tile_max_mad,
        h_dist,
        cut,
        motion_info,
        active_crop,
        is_keyframe,
        need_encode,
        need_preview,
        is_still_idle,
        snap_gen,
        snap_ep,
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
        // Strictly fixed manual crop (Plan B) or full 100% window (Plan A) — NEVER auto-zooms/shrinks!
        let crop_rect = s.manual_crop.and_then(|c| c.to_pixel_rect(frame.width, frame.height));

        let prev_motion_kind = s.last_motion.kind.clone();
        // Lower-third subtitle change (burned-in captions changing on a calm talking-head shot)
        let is_sub_change = !first && s_mad >= 2.2;
        let is_actively_playing = s.media_pos_anchor.is_some_and(|(_, _, p)| p);
        // Fast O(thumb) stillness bypass: skip expensive 160x90 block-matching when frame is clearly static.
        let motion = if !first && !is_sub_change && f_mad < 0.8 && t_mad < 2.0 && h_d < 0.015 {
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
                .update(frame.bgra, frame.width, frame.height, crop_rect, frame.captured_at)
        };
        let still_idle = s.still_streak >= 5;

        let is_cut = !first
            && (motion.kind == "cut" || h_d >= 0.24 || f_mad >= 22.0 || (t_mad >= 42.0 && h_d >= 0.14));
        let is_motion = !first
            && !is_cut
            && (motion.kind == "motion" || f_mad >= 4.5 || t_mad >= 11.0 || h_d >= 0.065);

        // AIRI SharingSession keyframe rule: every 5s, cut, motion start, or forced seek/resume boundary
        let forced_now = force_kf || s.force_next_encode;
        if s.force_next_encode {
            s.force_next_encode = false;
        }
        let same_as_last_encoded = !first
            && !forced_now
            && !is_cut
            && !is_sub_change
            && s.frames
                .back()
                .is_some_and(|b| b.data_url.is_some() && b.hash == thumb_hash);
        if same_as_last_encoded {
            // Static slide / calm shot is STILL live and visible — mark visual freshness without redundant JPEG encode!
            s.last_verified_fresh_ms = frame.captured_at;
        }
        let kf = first
            || forced_now
            || is_cut
            || (!same_as_last_encoded
                && frame.captured_at.saturating_sub(s.last_keyframe_ms) >= KEYFRAME_INTERVAL_MS)
            || (motion.kind == "motion" && prev_motion_kind != "motion");
        // Encode ~1 FPS during active motion/subtitles, and cap calm playing refresh at <=2.2s so
        // A/V drift NEVER climbs to 4-5s on static talking-head shots!
        let since_enc = frame.captured_at.saturating_sub(s.last_encoded_ms);
        let want_encode = kf
            || ((is_motion || is_sub_change) && since_enc >= 900)
            || (!still_idle && !same_as_last_encoded && since_enc >= 1_000)
            || (is_actively_playing && !same_as_last_encoded && since_enc >= PLAYING_REFRESH_INTERVAL_MS);
        if same_as_last_encoded && frame.captured_at.saturating_sub(s.last_keyframe_ms) >= KEYFRAME_INTERVAL_MS {
            s.last_keyframe_ms = frame.captured_at;
        }
        // Demand-gated UI preview: skip extra 500ms 512px JPEG encodes when monitor preview is hidden!
        let want_preview = want_encode
            || s.latest_preview_url.is_none()
            || (preview_requested.load(Ordering::Relaxed)
                && is_motion
                && frame.captured_at.saturating_sub(s.last_preview_ms) >= 500);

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
        let snap_gen = s.playback_gen;
        let snap_ep = s.episode_id.clone();
        (
            f_mad,
            t_mad,
            h_d,
            is_cut,
            motion,
            crop_rect,
            kf,
            want_encode,
            want_preview,
            still_idle,
            snap_gen,
            snap_ep,
        )
    };

    let target_edge = if active_crop.is_some() {
        VLM_CROPPED_EDGE
    } else {
        VLM_DEFAULT_EDGE
    };
    #[cfg(windows)]
    let encoded_res = if need_encode {
        encode_bgra_bilinear_jpeg_data_url(frame.bgra, frame.width, frame.height, active_crop, target_edge)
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
                frame.bgra,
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
    // Lock-split seek/reset race guard: if playback_gen, episode_id, or window changed while
    // JPEG encoding was running off-lock, discard this pre-seek frame cleanly!
    let state_consistent =
        s.window_key == (window, pid) && s.playback_gen == snap_gen && s.episode_id == snap_ep;
    if !state_consistent {
        return is_still_idle;
    }
    let raw_stale = s
        .latest_raw_bgra
        .as_ref()
        .map(|(_, _, _, ts)| frame.captured_at.saturating_sub(*ts) >= 1_000)
        .unwrap_or(true);
    if need_encode || raw_stale {
        s.latest_raw_bgra = Some((frame.bgra.to_vec(), frame.width, frame.height, frame.captured_at));
    }
    if let Some((url, dw, dh)) = encoded_res {
        let bytes = url.len();
        s.next_frame_id += 1;
        let fid = s.next_frame_id;
        s.last_encoded_ms = frame.captured_at;
        s.last_verified_fresh_ms = frame.captured_at;
        s.last_encoded_dims = (dw, dh);
        if is_keyframe {
            s.last_keyframe_ms = frame.captured_at;
        }
        s.image_bytes += bytes;
        let media_pos = s.estimate_media_position_ms(frame.captured_at);
        s.frames.push_back(StoredKeyframe {
                asset: uuid::Uuid::new_v4(),
                timing: FrameTiming::default(),
            id: fid,
            episode_id: snap_ep,
            source: EvidenceSource::Video,
            at_ms: frame.captured_at,
            media_position_ms: media_pos,
            playback_gen: snap_gen,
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
    if let Some((p_url, _dw, _dh)) = preview_res {
        s.last_preview_ms = frame.captured_at;
        s.latest_preview_url = Some(p_url);
        s.preview_seq = s.preview_seq.saturating_add(1);
    }
    is_still_idle
}

#[cfg(windows)]
fn read_hwnd_window_title(window: usize) -> String {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetWindowTextW};
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(HWND(window as *mut _), &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

#[cfg(not(windows))]
fn read_hwnd_window_title(_window: usize) -> String {
    String::new()
}

#[tauri::command]
pub fn bind_window_source(window:usize,pid:u32,state:State<'_,VisualSensingState>) {
    state.stop_worker();
    let mut inner=state.inner.lock().unwrap();
    *inner=InnerVisualState::default();
    inner.window_key=(window,pid);
}

impl VisualSensingState {
    pub fn window_live_active(&self) -> bool {
        self.worker.lock().unwrap().as_ref().is_some_and(|w| w.running.load(Ordering::Acquire))
    }

    // Ordinary windows are read once on an authorized tool request.
    pub fn demand_window_frame(&self)->Option<StoredKeyframe>{
        let (window,pid)=self.inner.lock().unwrap().window_key;
        if window==0 || pid==0 || crate::desktop_observer::is_sensitive_privacy_context("",&read_hwnd_window_title(window)){
            return None
        }
        let mut surface=crate::app_audio::CaptureSurface::new();
        let frame=surface.capture_window(window,pid).ok()?;
        let at=frame.captured_at;
        process_captured_frame(&self.inner,&self.preview_requested,window,pid,frame,true);
        self.latest_hd_keyframe_1280().filter(|f| f.at_ms==at)
    }
}

#[tauri::command]
pub fn set_window_live(
    window: usize,
    pid: u32,
    enabled: bool,
    state: State<'_, VisualSensingState>,
    ws: State<'_, crate::ws_ingest::WsIngestState>,
) -> Result<(), String> {
    if ws.status().connected {
        return Err("확장 연결 중에는 창 연속 입력을 시작할 수 없습니다.".into());
    }
    configure_window_live(&state, window, pid, enabled)
}

fn configure_window_live(
    state: &VisualSensingState,
    window: usize,
    pid: u32,
    enabled: bool,
) -> Result<(), String> {
    if window == 0 || pid == 0 || state.inner.lock().unwrap().window_key != (window, pid) {
        return Err("선택한 공유 창이 바뀌었습니다.".into());
    }
    state.stop_worker();
    {
        let mut s = state.inner.lock().unwrap();
        if s.window_key != (window, pid) {
            return Err("공유가 종료되었습니다.".into());
        }
        let episode=std::mem::take(&mut s.episode_id);
        let generation=s.playback_gen.saturating_add(1);
        *s = InnerVisualState::default();
        s.episode_id=episode;
        s.playback_gen=generation;
        s.window_key = (window, pid);
    }
    if !enabled { return Ok(()); }
    let title = read_hwnd_window_title(window);
    if title.is_empty() || crate::desktop_observer::is_sensitive_privacy_context("", &title) {
        return Err("이 창은 연속 관찰할 수 없습니다.".into());
    }
    let running = Arc::new(AtomicBool::new(true));
    let worker_flag = running.clone();
    let inner = state.inner.clone();
    let preview_flag = state.preview_requested.clone();
    let handle = std::thread::Builder::new()
        .name("visual-5fps-airi".into())
        .spawn(move || {
            let mut surface = crate::app_audio::CaptureSurface::new();
            while worker_flag.load(Ordering::Acquire) {
                let tick_start = std::time::Instant::now();
                let mut idle = false;
                // Never follow a tab/title change into a different window context.
                if read_hwnd_window_title(window) != title { break; }
                if let Ok(frame) = surface.capture_window(window, pid) {
                    if read_hwnd_window_title(window) != title || !worker_flag.load(Ordering::Acquire) {
                        break;
                    }
                    idle = process_captured_frame(&inner, &preview_flag, window, pid, frame, false);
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
            worker_flag.store(false, Ordering::Release);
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
    let preview_visible = include_preview.unwrap_or(false);
    let window_live_active = state.window_live_active();
    state
        .preview_requested
        .store(preview_visible, Ordering::Relaxed);
    let mut s = state.inner.lock().unwrap();
    let want_preview = preview_visible && since_preview_seq != Some(s.preview_seq);
    let cut = s.pending_scene_cut;
    let motion = s.pending_visual_motion;
    s.pending_scene_cut = false;
    s.pending_visual_motion = false;
    let keyframe_count = s.frames.iter().filter(|f| f.data_url.is_some()).count();
    let now_ms = crate::app_audio::current_unix_ms();
    let fresh_ms = s.last_encoded_ms.max(s.last_verified_fresh_ms);
    let capture_stale = fresh_ms > 0 && now_ms.saturating_sub(fresh_ms) > LIVE_FRAME_MAX_AGE_MS;

    VisualTickResult {
        window_live_active,
        captured_at: s.last_captured_at,
        last_encoded_ms: s.last_encoded_ms,
        capture_stale,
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
pub fn v2_sync_playback_clock(
    episode_id: String,
    position_ms: u64,
    duration_ms: u64,
    is_playing: bool,
    elapsed_clock: Option<bool>,
    state: State<'_, VisualSensingState>,
) -> serde_json::Value {
    let now_ms = crate::app_audio::current_unix_ms();
    let (playback_gen, jump, resumed) = if elapsed_clock.unwrap_or(false) {
        state.sync_player_state(&episode_id, position_ms.max(1), 0, is_playing, now_ms, Some(false))
    } else {
        state.sync_playback_clock(&episode_id, position_ms, duration_ms, is_playing, now_ms)
    };
    serde_json::json!({
        "playbackGen": playback_gen,
        "positionMs": position_ms,
        "jump": jump,
        "resumed": resumed,
    })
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
                asset: uuid::Uuid::new_v4(),
                timing: FrameTiming::default(),
            id,
            episode_id: "ep-1".into(),
            source: EvidenceSource::Video,
            at_ms,
            media_position_ms: Some(at_ms.saturating_sub(1_000)),
            playback_gen: 1,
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
    fn frame_comparison_requires_distinct_admitted_times() {
        let visual=VisualSensingState::default();
        let mut scope=crate::companion::Scope{media_key:"video:ep-1".into(),generation:1,position_ms:Some(5000),..Default::default()};
        {
            let mut inner=visual.inner.lock().unwrap();
            inner.episode_id="ep-1".into();
            for (i,t) in [1100,1100,2200].into_iter().enumerate(){inner.frames.push_back(mk_frame(i as u64,t,true))}
        }
        assert!(!visual.has_frame_pair(&scope,2100));
        assert!(visual.has_frame_pair(&scope,2200));
        scope.generation=2;
        assert!(!visual.has_frame_pair(&scope,2200));
        scope.generation=1;
        scope.query_window=Some((0,1000));
        assert!(!visual.has_frame_pair(&scope,2200));
    }

    #[test]
    fn window_batches_exclude_consumed_future_and_unrelated_frames() {
        let visual=VisualSensingState::default();
        {
            let mut inner=visual.inner.lock().unwrap();
            inner.window_key=(1,2);
            inner.episode_id="ep-1".into();
            inner.playback_gen=1;
            for id in 1..=7 {inner.frames.push_back(mk_frame(id,id*1000,true))}
        }
        let mut scope=crate::companion::Scope{live:true,episode:"ep-1".into(),generation:1,
            started_ms:1000,after_frame_ms:2000,..Default::default()};
        let batch=visual.window_observation_batch(&scope,6000,4);
        assert_eq!(batch.iter().map(|f|f.id).collect::<Vec<_>>(),[3,4,5,6]);
        scope.live=false;
        assert!(visual.window_observation_batch(&scope,6000,4).is_empty());
        scope.live=true;
        scope.generation=2;
        assert!(visual.window_observation_batch(&scope,6000,4).is_empty());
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
        assert_eq!(tracker.update(&f1, w, h, None, 1000).kind, "warming");
        let m = tracker.update(&f2, w, h, None, 1250);
        assert_eq!(m.kind, "motion");
        assert_eq!(m.direction, "right");

        // Full white flash -> scene cut
        let f3 = vec![245u8; (w * h * 4) as usize];
        let cut = tracker.update(&f3, w, h, None, 1500);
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

        // Relative time offset ("30초 전") -> strictly frame 2 at 40_000ms (never diluted by current frame unless comparing!)
        assert_eq!(parse_relative_time_offset_ms("30초 전 장면 뭐였어?"), Some(30_000));
        let past_time = state.select_evidence_structured("30초 전에 뭐가 나왔지?", None, 0, 3);
        assert_eq!(past_time.status, EvidenceStatus::Found);
        assert_eq!(past_time.selected.iter().map(|e| e.frame.id).collect::<Vec<_>>(), vec![2]);
        assert!(past_time.selected[0].label.contains("과거 장면"));

        // Opening query ("초반") -> strictly early past keyframes without substituting current frame
        let opening = state.select_evidence_structured("초반 장면 다시 어땠어?", None, 0, 3);
        assert_eq!(opening.status, EvidenceStatus::Found);
        assert_eq!(opening.selected[0].frame.id, 1);

        // Whole-episode summary query ("지금까지 본 화면은 무슨 내용들이였어?") -> spans 3 frames [opening, mid, latest]
        let whole = state.select_evidence_structured("지금까지 본 화면은 무슨 내용들이였어?", None, 0, 2);
        assert_eq!(whole.status, EvidenceStatus::Found);
        assert_eq!(whole.selected.len(), 3);
        assert_eq!(whole.selected[0].frame.id, 1);
        assert_eq!(whole.selected.last().unwrap().frame.id, 5);
    }

    #[test]
    fn p2_refuses_unrecorded_past_with_not_found_and_tracks_rewind_generations() {
        let state = VisualSensingState::default();
        // Only 4 seconds of footage recorded so far (at 10s..14s)
        {
            let mut s = state.inner.lock().unwrap();
            s.episode_id = "ep-p2".into();
            s.frames.push_back(mk_frame(1, 10_000, false));
            s.frames.push_back(mk_frame(2, 14_000, false));
        }
        // Asking for "3분 전" or "아까 나온 사람이 지금 나온 사람이야?" with only 4s history MUST return NotFound!
        let missing_offset = state.select_evidence_structured("3분 전 장면 뭐였어?", None, 0, 3);
        assert_eq!(missing_offset.status, EvidenceStatus::NotFound);
        assert!(missing_offset.selected.is_empty());

        let missing_compare = state.select_evidence_structured("아까 나온 사람이 지금 나온 사람이야?", None, 0, 3);
        assert_eq!(missing_compare.status, EvidenceStatus::NotFound);
        assert!(missing_compare.selected.is_empty());

        // Now test rewind detection (`sync_playback_clock`) & past-vs-current comparison across playback_gen
        let (g1, j1, r1) = state.sync_playback_clock("ep-rewind", 60_000, 300_000, true, 100_000);
        assert_eq!(g1, 1);
        assert_eq!(j1.as_deref(), Some("episode_switch"));
        assert!(!r1);
        {
            let mut s = state.inner.lock().unwrap();
            let mut f_past = mk_frame(10, 100_000, true);
            f_past.episode_id = "ep-rewind".into();
            f_past.media_position_ms = Some(60_000);
            f_past.playback_gen = g1;
            s.frames.push_back(f_past);
        }
        // User rewinds from ~01:10 back to 00:15!
        let (g2, j2, r2) = state.sync_playback_clock("ep-rewind", 15_000, 300_000, true, 110_000);
        assert_eq!(g2, 2);
        assert_eq!(j2.as_deref(), Some("rewind"));
        assert!(!r2);
        {
            let mut s = state.inner.lock().unwrap();
            let mut f_cur = mk_frame(11, 111_000, false);
            f_cur.episode_id = "ep-rewind".into();
            f_cur.media_position_ms = Some(16_000);
            f_cur.playback_gen = g2;
            s.frames.push_back(f_cur);
        }
        let cmp = state.select_evidence_structured("아까 나온 사람이 지금 나온 사람이야?", None, 0, 3);
        assert_eq!(cmp.status, EvidenceStatus::Found);
        assert_eq!(cmp.selected.len(), 2);
        assert_eq!(cmp.selected[0].frame.id, 10);
        assert_eq!(cmp.selected[0].frame.playback_gen, 1);
        assert!(cmp.selected[0].label.contains("01:00"));
        assert_eq!(cmp.selected[1].frame.id, 11);
        assert_eq!(cmp.selected[1].frame.playback_gen, 2);
        assert!(cmp.selected[1].label.contains("00:16"));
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
        // Subtle UI/dialog transition (distinct hash, non-cut) keeps all 4 chronological frames (Arm B)
        let dynamic_four = {
            let s2 = VisualSensingState::default();
            {
                let mut inner = s2.inner.lock().unwrap();
                inner.frames.push_back(mk_frame(10, 10_000, false));
                inner.frames.push_back(mk_frame(11, 11_000, false));
                inner.frames.push_back(mk_frame(12, 12_000, false));
                inner.frames.push_back(mk_frame(13, 13_000, false));
                inner.frames.push_back(mk_frame(14, 14_000, false));
            }
            s2.recent_chronological_frames(4)
        };
        assert_eq!(dynamic_four.len(), 4);
        assert_eq!(dynamic_four.first().unwrap().id, 10);
        assert_eq!(dynamic_four.last().unwrap().id, 14);

        // Scene cut with k=2 keeps [pre_cut, latest] instead of [at_cut, latest]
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

        // Near-identical static frames (progress-bar tick changes hash slightly, still low motion) -> collapse 4 -> 1!
        let near_static = {
            let s4 = VisualSensingState::default();
            {
                let mut inner = s4.inner.lock().unwrap();
                for i in 0..4u64 {
                    let mut f = mk_frame(20 + i, 20_000 + i * 1_000, false);
                    f.hash = 100 + i;
                    f.motion.kind = "still".into();
                    f.motion_energy = 1.2;
                    f.hist_dist = 0.004;
                    inner.frames.push_back(f);
                }
            }
            s4.recent_chronological_frames(4)
        };
        assert_eq!(near_static.len(), 1);
        assert_eq!(near_static[0].id, 23);
    }

    #[cfg(windows)]
    #[test]
    fn jpeg_encoder_with_quality_078_encodes_compact_frame() {
        let (w, h) = (1280u32, 720u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let hval = (x as u32).wrapping_mul(2654435761) ^ (y as u32).wrapping_mul(2246822519);
                let i = (y * w as usize + x) * 4;
                bgra[i] = (hval & 255) as u8;
                bgra[i + 1] = ((hval >> 8) & 255) as u8;
                bgra[i + 2] = ((hval >> 16) & 255) as u8;
                bgra[i + 3] = 255;
            }
        }
        let (url, dw, dh) = encode_bgra_bilinear_jpeg_data_url(&bgra, w, h, None, 1024).unwrap();
        assert_eq!((dw, dh), (1024, 576));
        assert!(url.starts_with("data:image/jpeg;base64,"));
        assert!(url.len() > 1_000);
    }

    #[test]
    fn stale_frozen_frames_are_rejected_in_live_mode_but_allowed_for_paused_chat() {
        let state = VisualSensingState::default();
        {
            let mut s = state.inner.lock().unwrap();
            s.episode_id = "ep-stale".into();
            for i in 1..=4u64 {
                let mut f = mk_frame(i, 100_000 + i * 1_000, false);
                f.episode_id = "ep-stale".into();
                f.playback_gen = 1;
                s.frames.push_back(f);
            }
        }
        // 2 seconds later -> fresh, returned for live mode
        let (_, fresh) = state.recent_chronological_frames_since_bounded(3, 0, LIVE_FRAME_MAX_AGE_MS, 106_000);
        assert!(!fresh.is_empty());
        // 24 seconds later (L381 frozen-frame bug scenario!) -> MUST return empty in bounded live mode!
        let (_, stale) = state.recent_chronological_frames_since_bounded(3, 0, LIVE_FRAME_MAX_AGE_MS, 128_400);
        assert!(stale.is_empty(), "stale frames >6s old must NEVER be paired with live audio");
        // Unbounded (paused user chat asking about frozen/paused screen) -> still returns paused frames!
        let (_, paused_chat) = state.recent_chronological_frames_since(3, 0);
        assert!(!paused_chat.is_empty());
    }

    #[test]
    fn explicit_seek_events_distinguish_buffering_from_rewind() {
        let v=VisualSensingState::default();
        v.sync_player_state("a",67000,634000,true,10000,Some(false));
        assert_eq!(v.sync_player_state("a",68000,634000,true,18000,Some(false)).0,1);
        assert_eq!(v.sync_player_state("a",66000,634000,true,18100,Some(true)).0,2);
    }

    #[test]
    fn live_heartbeat_does_not_look_like_a_seek() {
        let v=VisualSensingState::default();
        v.sync_player_state("a",2000,0,true,10000,Some(false));
        for now in [16000,21000,30000] {
            let pos=now-8000;
            assert_eq!(v.sync_player_state("a",pos,0,true,now,Some(false)).0,1);
            assert_eq!(v.inner.lock().unwrap().estimate_media_position_ms(now+500),Some(pos+500));
        }
        assert_eq!(v.sync_playback_clock("a",1000,0,true,31000).0,2);
    }

    #[test]
    fn live_worker_requires_a_bound_window() {
        let v=VisualSensingState::default();
        assert!(configure_window_live(&v,0,0,true).is_err());
        assert!(configure_window_live(&v,42,12,true).is_err());
        assert!(!v.window_live_active());
    }

    #[test]
    fn pause_resume_and_rewind_isolate_live_playback_gen_and_force_keyframe() {
        let state = VisualSensingState::default();
        let (g1, _, _) = state.sync_playback_clock("ep-pr", 500_000, 700_000, true, 1_000_000);
        assert_eq!(g1, 1);
        {
            let mut s = state.inner.lock().unwrap();
            s.force_next_encode = false;
            let mut f1 = mk_frame(100, 1_000_000, true);
            f1.episode_id = "ep-pr".into();
            f1.media_position_ms = Some(500_000);
            f1.playback_gen = 1;
            let mut f2 = mk_frame(101, 1_001_000, false);
            f2.episode_id = "ep-pr".into();
            f2.media_position_ms = Some(501_000);
            f2.playback_gen = 1;
            s.frames.push_back(f1);
            s.frames.push_back(f2);
        }

        // Pause at 08:22 for 25 seconds -> must NOT falsely trigger rewind!
        let (gp, jp, rp) = state.sync_playback_clock("ep-pr", 502_000, 700_000, false, 1_002_000);
        assert_eq!(gp, 1);
        assert!(jp.is_none());
        assert!(!rp);
        let (gp2, jp2, rp2) = state.sync_playback_clock("ep-pr", 502_000, 700_000, false, 1_027_000);
        assert_eq!(gp2, 1);
        assert!(jp2.is_none());
        assert!(!rp2);

        // Resume at 08:22 -> detects resumed=true and sets force_next_encode!
        let (gr, jr, rr) = state.sync_playback_clock("ep-pr", 502_000, 700_000, true, 1_028_000);
        assert_eq!(gr, 1);
        assert!(jr.is_none());
        assert!(rr);
        assert!(state.inner.lock().unwrap().force_next_encode);

        // Now rewind all the way back to 00:00 (position_ms == 0)!
        let (g2, j2, _) = state.sync_playback_clock("ep-pr", 0, 700_000, true, 1_030_000);
        assert_eq!(g2, 2);
        assert_eq!(j2.as_deref(), Some("rewind"));
        assert!(state.inner.lock().unwrap().force_next_encode);
        {
            let mut s = state.inner.lock().unwrap();
            let mut f_rewound = mk_frame(102, 1_030_500, true);
            f_rewound.episode_id = "ep-pr".into();
            f_rewound.media_position_ms = Some(500);
            f_rewound.playback_gen = 2;
            s.frames.push_back(f_rewound);
        }
        // Live selection immediately after rewind MUST ONLY return gen=2 frames (never mixing gen=1 08:20 frames!)
        let (_, live_after_rewind) = state.recent_chronological_frames_since_bounded(3, 0, LIVE_FRAME_MAX_AGE_MS, 1_031_000);
        assert_eq!(live_after_rewind.iter().map(|f| f.id).collect::<Vec<_>>(), vec![102]);
        assert!(live_after_rewind.iter().all(|f| f.playback_gen == 2));
    }

    #[test]
    fn trim_volatile_preserves_opening_keyframes_past_long_video_record_limit() {
        let mut s = InnerVisualState::default();
        // Simulate 15 minutes (900 seconds @ 1 FPS, keyframe every 5s)
        for i in 1..=900u64 {
            let mut f = mk_frame(i, i * 1_000, false);
            f.keyframe = i == 1 || i == 2 || i % 5 == 0;
            f.bytes = 20_000;
            s.image_bytes += f.bytes;
            s.frames.push_back(f);
            s.trim_volatile(i * 1_000);
        }
        let valid_ids: Vec<u64> = s.frames.iter().filter(|f| f.data_url.is_some()).map(|f| f.id).collect();
        assert!(valid_ids.contains(&1), "opening keyframe #1 must survive 15-min video!");
        assert!(valid_ids.contains(&2), "opening keyframe #2 must survive 15-min video!");
        assert!(valid_ids.contains(&900), "latest frame must survive!");
        assert!(s.frames.len() <= MAX_FRAME_RECORDS);
    }

    #[test]
    fn select_ordered_triple_enforces_temporal_spacing_over_late_burst_cuts() {
        // Reproduces exact V3 L547 bug: frames at 03:05.80, 03:07.80 (subtitle!), 03:09.41 (late cut!), 03:09.60 (latest)
        let mut frames = vec![
            mk_frame(3576, 185_800, false),
            mk_frame(3579, 187_800, false),
            mk_frame(3582, 189_410, true), // 0.19s before latest -> MUST NOT steal middle slot!
            mk_frame(3583, 189_600, false),
        ];
        for f in &mut frames {
            f.motion_energy = 18.0;
            f.hist_dist = 0.15;
        }
        let picked = select_ordered_triple(&frames, 3);
        let ids: Vec<u64> = picked.iter().map(|f| f.id).collect();
        assert_eq!(ids, vec![3576, 3579, 3583], "middle frame must span temporal midpoint, not 0.19s before latest");
    }

    #[test]
    fn static_screen_stays_fresh_via_verified_ms_while_frozen_trips_stale() {
        let state = VisualSensingState::default();
        {
            let mut s = state.inner.lock().unwrap();
            s.episode_id = "ep-static".into();
            s.playback_gen = 1;
            let mut f = mk_frame(1, 100_000, true);
            f.episode_id = "ep-static".into();
            f.playback_gen = 1;
            s.frames.push_back(f);
            s.last_encoded_ms = 100_000;
            // Capture thread confirmed at t=115_000 that the static screen is genuinely unchanged (NOT frozen!)
            s.last_verified_fresh_ms = 115_000;
        }
        // At t=116_000 (16s after last encode, 1s after verified fresh): MUST still return the frame!
        let (_, live) = state.recent_chronological_frames_since_bounded(3, 0, LIVE_FRAME_MAX_AGE_MS, 116_000);
        assert_eq!(live.len(), 1, "static talking-head/slide verified fresh must not falsely starve live turns");
        // At t=130_000 (15s after last verified fresh): MUST trip stale guard and return empty!
        let (_, stale) = state.recent_chronological_frames_since_bounded(3, 0, LIVE_FRAME_MAX_AGE_MS, 130_000);
        assert!(stale.is_empty(), "genuinely frozen window past LIVE_FRAME_MAX_AGE_MS must return empty");
    }

    #[test]
    fn select_frame_near_timestamp_finds_matching_keyframe_and_rejects_missing() {
        let state = VisualSensingState::default();
        state.sync_playback_clock("ep-ts", 52_000, 240_000, true, 100_000);
        state.insert_test_frame(52, 100_000, Some(52_000), "data:image/jpeg;base64,PAST52".into());
        state.insert_test_frame(120, 168_000, Some(120_000), "data:image/jpeg;base64,PAST120".into());

        let hit = state.select_frame_near_timestamp(50, 1);
        assert_eq!(hit.status, EvidenceStatus::Found);
        assert_eq!(hit.selected.len(), 1);
        assert_eq!(hit.selected[0].frame.id, 52);

        let miss = state.select_frame_near_timestamp(220, 1);
        assert_eq!(miss.status, EvidenceStatus::NotFound);
        assert!(miss.selected.is_empty());
    }

    #[test]
    fn post_seek_empty_gen_never_leaks_previous_gen_frames_and_relative_offset_uses_question_clock() {
        let state = VisualSensingState::default();
        // Record gen=1 frames at media 00:10 (A) and 00:40 (B)
        state.sync_playback_clock("ep-ab", 10_000, 300_000, true, 100_000);
        state.insert_test_frame(10, 100_000, Some(10_000), "data:image/jpeg;base64,FRAME_A_10S".into());
        state.sync_playback_clock("ep-ab", 40_000, 300_000, true, 130_000);
        state.insert_test_frame(40, 130_000, Some(40_000), "data:image/jpeg;base64,FRAME_B_40S".into());

        // "30초 전 화면의 글자 뭐였어?" MUST select Frame A (10s), NOT Frame B (40s)!
        let sel = state.select_evidence_structured("30초 전 화면의 글자 뭐였어?", Some("relative_offset"), 0, 3);
        assert_eq!(sel.status, EvidenceStatus::Found);
        assert_eq!(sel.reason, "relative_offset_matched");
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.selected[0].frame.id, 10);

        // Even if someone passes `visual_detail` for a query with "30초 전", `relative_offset_matched` is returned
        // (and v2_brain only applies HD live upgrade when `sel.reason == "live_recent"`!)
        let sel_guard = state.select_evidence_structured("30초 전 화면의 글자 뭐였어?", Some("visual_detail"), 0, 3);
        assert_eq!(sel_guard.reason, "relative_offset_matched");
        assert_eq!(sel_guard.selected[0].frame.id, 10);

        // Now rewind to 00:00 -> playback_gen bumps to 2, BEFORE any gen=2 frame is captured!
        let (g2, jump, _) = state.sync_playback_clock("ep-ab", 0, 300_000, true, 135_000);
        assert_eq!(g2, 2);
        assert_eq!(jump.as_deref(), Some("rewind"));
        // Live selection MUST return empty instead of leaking gen=1's 00:40 frame!
        let (_, leaked) = state.recent_chronological_frames_since_bounded(3, 0, LIVE_FRAME_MAX_AGE_MS, 136_000);
        assert!(leaked.is_empty(), "pre-seek gen=1 frames must NEVER leak before gen=2 frames arrive");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Live Windows HWND capture + JPEG pipeline E2E test invoked explicitly"]
    fn live_hwnd_capture_and_jpeg_pipeline_verify() {
        use std::fs;
        use windows_sys::core::BOOL;
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        };

        let target_needle = std::env::var("AIRI_VERIFY_WINDOW_TITLE")
            .expect("Set AIRI_VERIFY_WINDOW_TITLE to the live window title substring");
        let out_path = std::env::var("AIRI_VERIFY_OUT_JPEG")
            .expect("Set AIRI_VERIFY_OUT_JPEG to output JPEG path");

        struct SearchCtx {
            needle: String,
            found: Option<(usize, String)>,
        }
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam as *mut SearchCtx);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title.contains(&ctx.needle) {
                    ctx.found = Some((hwnd as usize, title));
                    return 0;
                }
            }
            1
        }

        let mut ctx = SearchCtx {
            needle: target_needle.clone(),
            found: None,
        };
        unsafe {
            EnumWindows(Some(enum_proc), &mut ctx as *mut SearchCtx as LPARAM);
        }
        let (hwnd, full_title) = ctx
            .found
            .unwrap_or_else(|| panic!("Visible window containing '{target_needle}' not found"));

        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd as HWND, &mut pid);
        }
        let mut surface = crate::app_audio::CaptureSurface::new();
        let captured = surface
            .capture_window(hwnd, pid)
            .expect("CaptureSurface::capture_window failed on real HWND");
        assert!(captured.width >= 320 && captured.height >= 200);

        // Verify captured BGRA pixels are genuinely non-black/non-blank
        let mut luma_sum: u64 = 0;
        let mut color_var: u64 = 0;
        let step = 4 * 17;
        let mut samples = 0u64;
        let mut i = 0usize;
        while i + 3 < captured.bgra.len() {
            let b = captured.bgra[i] as u64;
            let g = captured.bgra[i + 1] as u64;
            let r = captured.bgra[i + 2] as u64;
            luma_sum += (r * 3 + g * 6 + b) / 10;
            color_var += r.abs_diff(b) + g.abs_diff(b);
            samples += 1;
            i += step;
        }
        let mean_luma = luma_sum / samples.max(1);
        let mean_chroma = color_var / samples.max(1);
        assert!(mean_luma > 10, "Captured HWND appears pitch-black (mean_luma={mean_luma})");

        let (data_url, dw, dh) =
            encode_bgra_bilinear_jpeg_data_url(captured.bgra, captured.width, captured.height, None, VLM_DEFAULT_EDGE)
                .expect("WinRT 1024px JPEG encoding failed");
        let (jpeg_bytes, magic_ok, sof_dims) = crate::v2_brain::inspect_jpeg_data_url(&data_url);
        assert!(magic_ok, "Encoded JPEG failed SOI/EOI magic check");
        assert_eq!(sof_dims, Some((dw, dh)));
        assert!(jpeg_bytes > 4_000, "Encoded JPEG too small ({jpeg_bytes} bytes)");

        let (_, b64) = data_url.split_once("base64,").unwrap();
        let raw_jpeg = STANDARD.decode(b64).unwrap();
        if let Some(parent) = std::path::Path::new(&out_path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&out_path, &raw_jpeg).unwrap();
        println!(
            "LIVE_HWND_VERIFY_OK hwnd={} title={:?} src={}x{} out={}x{} bytes={} mean_luma={} mean_chroma={} saved={}",
            hwnd, full_title, captured.width, captured.height, dw, dh, jpeg_bytes, mean_luma, mean_chroma, out_path
        );
    }
}

#[cfg(test)]
impl VisualSensingState {
    pub(crate) fn insert_test_frame(&self, id: u64, at_ms: u64, media_pos_ms: Option<u64>, data_url: String) {
        let mut s = self.inner.lock().unwrap();
        let bytes = data_url.len();
        let ep = if s.episode_id.is_empty() { "ep-test".into() } else { s.episode_id.clone() };
        let gen = s.playback_gen.max(1);
        s.image_bytes += bytes;
        s.last_encoded_ms = s.last_encoded_ms.max(at_ms);
        s.last_verified_fresh_ms = s.last_verified_fresh_ms.max(at_ms);
        s.frames.push_back(StoredKeyframe {
                asset: uuid::Uuid::new_v4(),
                timing: FrameTiming::default(),
            id,
            at_ms,
            media_position_ms: media_pos_ms,
            playback_gen: gen,
            episode_id: ep,
            source: EvidenceSource::Video,
            hash: id.wrapping_mul(0x9E37_79B9_7F4A_7C15),
            data_url: Some(data_url),
            bytes,
            keyframe: true,
            scene_cut: false,
            motion_energy: 15.0,
            hist_dist: 0.12,
            motion: ScreenMotion::default(),
        });
    }
}

#[cfg(test)]
mod phase1_span_tests {
    use super::*;

    #[test]
    fn select_beat_frames_since_catches_up_past_20s_and_flags_evicted_gaps() {
        let visual = VisualSensingState::default();
        // Frames spanning 00:00..00:40 (exceeds old hardcoded 20s clamp!)
        for (idx, t_ms) in [10_000u64, 22_000, 35_000, 48_000].iter().enumerate() {
            let hash_tag = format!("data:image/jpeg;base64,/9j/{}", idx);
            visual.insert_test_frame((idx + 1) as u64, *t_ms, Some(*t_ms), hash_tag);
            // Adjust hash slightly so static dedup doesn't collapse distinct synthetic frames
            let mut s = visual.inner.lock().unwrap();
            if let Some(last) = s.frames.back_mut() {
                last.hist_dist = 0.45;
                last.hash = ((idx + 1) as u64) * 0x1111_2222_3333_4445;
            }
        }
        // Catch-up from t=10s -> covers full 38s span with up to 3 frames, no gap
        let sel = visual.select_beat_frames_since(10_000, 18_000, 2, 49_000);
        assert!(!sel.gap_detected);
        assert!(sel.frames.len() >= 2 && sel.frames.len() <= 3);
        assert_eq!(sel.span_start_ms, 10_000);
        assert_eq!(sel.span_end_ms, 48_000);

        // If `since_ms` predates the oldest frame still in the ring buffer (10_000), flag gap honestly!
        let gap_sel = visual.select_beat_frames_since(2_000, 18_000, 2, 49_000);
        assert!(gap_sel.gap_detected);
        assert_eq!(gap_sel.oldest_available_ms, 10_000);
    }
}
