//! Lazy ASR Router (`asr_router.rs`) — Zero-RAM by default when browser DOM captions are flowing,
//! activating either Cloud Transcription (`gpt-4o-mini-transcribe`, 0 MB local RAM) or
//! Local Lazy Whisper (`ggml-small-q5_1.bin`, unloaded automatically on caption resume / 60s idle)
//! ONLY for captionless live/video streams (>10s playing without captions).

use crate::{
    app_audio::resolve_whisper_model_path,
    transcription::{Language, Transcriber},
    AppSettings,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tauri::AppHandle;

const CAPTION_FRESH_WINDOW_MS: u64 = 10_000;
const CAPTIONLESS_TRIGGER_DELAY_MS: u64 = 10_000;
const LOCAL_WHISPER_IDLE_UNLOAD_MS: u64 = 60_000;
const HOP: usize = 320; // 20 ms at 16 kHz
const LIMIT: usize = 5400 * 16;
const PAUSE: usize = 600 * 16;
const MIN_AUDIBLE_RMS: f64 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsrFallbackMode {
    Cloud,
    LocalLazy,
    Off,
}

impl AsrFallbackMode {
    pub fn from_setting(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local_lazy" | "local" | "whisper" => Self::LocalLazy,
            "off" | "none" | "disabled" => Self::Off,
            _ => Self::Cloud,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cloud => "cloud",
            Self::LocalLazy => "local_lazy",
            Self::Off => "off",
        }
    }
}

#[derive(Default)]
struct LocalLazySlot {
    transcriber: Option<Arc<Mutex<Transcriber>>>,
    running: Option<Arc<AtomicBool>>,
    last_cursor: u64,
    last_used_ms: u64,
}

impl LocalLazySlot {
    fn unload(&mut self) {
        if let Some(flag) = self.running.take() {
            flag.store(false, Ordering::Release);
        }
        self.transcriber = None;
        self.last_cursor = 0;
        self.last_used_ms = 0;
    }
}

#[derive(Default)]
struct AsrRouterInner {
    last_caption_wall_ms: u64,
    playing_without_captions_since_ms: u64,
    active: bool,
    pcm_accum: Vec<i16>,
    pcm_start_ms: u64,
    last_pcm_wall_ms: u64,
    cloud_backoff_until_ms: u64,
    local: LocalLazySlot,
}

#[derive(Default)]
pub struct AsrRouterState(Mutex<AsrRouterInner>);

/// Wraps signed 16-bit mono 16kHz PCM samples into a standard 44-byte RIFF/WAVE payload.
pub fn encode_pcm16k_wav(samples: &[i16]) -> Vec<u8> {
    let sample_rate: u32 = 16_000;
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

fn compute_pcm_rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

pub(crate) struct Utterance {
    pub start: u64,
    pub end: u64,
    pub text: String,
}

// Timestamp the audio interval, not the packet that triggered inference.
impl AsrRouterInner {
    fn break_stream(&mut self) {
        self.pcm_accum.clear();
        self.last_pcm_wall_ms = 0;
        if let Some(tr) = &self.local.transcriber {
            let mut tr = tr.lock().unwrap();
            tr.reset_pending_on_seek();
            self.local.last_cursor = tr.snapshot_since(0, 0, None).cursor;
        }
    }
    fn window(&mut self, samples: &[i16], start: u64, end: u64) -> Option<(Vec<i16>, u64, u64)> {
        if self.last_pcm_wall_ms > 0
            && (end <= self.last_pcm_wall_ms
                || (start != 0 && start.abs_diff(self.last_pcm_wall_ms) > 500)
                || end.saturating_sub(self.last_pcm_wall_ms) > (samples.len() / 16) as u64 + 500)
        {
            self.break_stream();
        }
        self.last_pcm_wall_ms = end;
        self.pcm_accum.extend_from_slice(samples);
        self.pcm_start_ms = end.saturating_sub((self.pcm_accum.len() / 16) as u64);
        let mut voiced = 0;
        let mut quiet = 0;
        for (i, frame) in self.pcm_accum.chunks_exact(HOP).enumerate() {
            if compute_pcm_rms(frame) >= MIN_AUDIBLE_RMS {
                voiced += HOP;
                quiet = 0;
            } else {
                quiet += HOP;
            }
            let len = (i + 1) * HOP;
            if voiced >= 3200 && (quiet >= PAUSE || len >= LIMIT) {
                let data = self.pcm_accum.drain(..len).collect();
                let until = end.saturating_sub((self.pcm_accum.len() / 16) as u64);
                return Some((data, self.pcm_start_ms, until));
            }
        }
        if voiced < 3200 {
            // Bound silence, but keep the start of the next utterance.
            let drop = quiet
                .saturating_sub(16 * 200)
                .max(self.pcm_accum.len().saturating_sub(LIMIT));
            self.pcm_accum.drain(..drop);
        }
        None
    }
}

impl AsrRouterState {
    pub fn discontinuity(&self) {
        self.0.lock().unwrap().break_stream()
    }

    pub fn reset(&self) {
        let mut inner = self.0.lock().unwrap();
        inner.last_caption_wall_ms = 0;
        inner.playing_without_captions_since_ms = 0;
        inner.active = false;
        inner.pcm_accum.clear();
        inner.pcm_start_ms = 0;
        inner.last_pcm_wall_ms = 0;
        inner.local.unload();
    }

    #[allow(dead_code)]
    pub fn is_active(&self) -> bool {
        self.0.lock().unwrap().active
    }

    pub fn has_recent_captions(&self, now_ms: u64) -> bool {
        let inner = self.0.lock().unwrap();
        inner.last_caption_wall_ms > 0
            && now_ms.saturating_sub(inner.last_caption_wall_ms) < CAPTION_FRESH_WINDOW_MS
    }

    /// Marks that a clean DOM caption arrived; immediately disables ASR fallback & unloads any lazy Whisper model.
    /// Returns `true` if ASR transitioned from Active -> Off (caller should push `audioCapture: false`).
    pub fn note_caption(&self, wall_ms: u64) -> bool {
        let mut inner = self.0.lock().unwrap();
        inner.last_caption_wall_ms = wall_ms;
        inner.playing_without_captions_since_ms = 0;
        inner.pcm_accum.clear();
        inner.local.unload();
        let was_active = inner.active;
        inner.active = false;
        was_active
    }

    /// Evaluates whether the extension should stream PCM audio for captionless ASR fallback.
    /// Returns `(should_capture_audio, state_changed)`.
    pub fn evaluate_media_state(
        &self,
        is_playing: bool,
        is_ad: bool,
        mode: AsrFallbackMode,
        now_ms: u64,
    ) -> (bool, bool) {
        let mut inner = self.0.lock().unwrap();
        let prev_active = inner.active;

        // Unload idle local Whisper if unused for >60s
        if inner.local.transcriber.is_some()
            && inner.local.last_used_ms > 0
            && now_ms.saturating_sub(inner.local.last_used_ms) > LOCAL_WHISPER_IDLE_UNLOAD_MS
        {
            inner.local.unload();
        }

        if mode == AsrFallbackMode::Off || !is_playing || is_ad {
            inner.playing_without_captions_since_ms = 0;
            inner.active = false;
            if prev_active {
                inner.break_stream();
            }
            return (false, prev_active != inner.active);
        }

        let caption_fresh = inner.last_caption_wall_ms > 0
            && now_ms.saturating_sub(inner.last_caption_wall_ms) < CAPTION_FRESH_WINDOW_MS;
        if caption_fresh {
            inner.playing_without_captions_since_ms = 0;
            inner.active = false;
            inner.pcm_accum.clear();
            inner.local.unload();
            return (false, prev_active != inner.active);
        }

        if inner.playing_without_captions_since_ms == 0 {
            inner.playing_without_captions_since_ms = now_ms;
        }
        let elapsed = now_ms.saturating_sub(inner.playing_without_captions_since_ms);
        inner.active = elapsed >= CAPTIONLESS_TRIGGER_DELAY_MS;
        (inner.active, prev_active != inner.active)
    }

    /// Ingests base64-encoded 16kHz mono signed-16 LE PCM from the extension, groups audible
    /// speech, and routes transcription to Cloud (`gpt-4o-mini-transcribe`) or Local Lazy Whisper.
    pub async fn ingest_audio_pcm(
        &self,
        app: Option<&AppHandle>,
        client: &reqwest::Client,
        settings: &AppSettings,
        pcm16k_base64: &str,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Vec<Utterance>, String> {
        let mode = AsrFallbackMode::from_setting(&settings.asr_fallback_mode);
        if mode == AsrFallbackMode::Off {
            return Ok(vec![]);
        }

        let raw_bytes = STANDARD
            .decode(pcm16k_base64.trim())
            .map_err(|e| format!("audio_pcm base64 디코딩 실패: {e}"))?;
        if raw_bytes.len() < 4 || raw_bytes.len() > 1_024_000 {
            return Ok(vec![]);
        }
        let mut samples = Vec::with_capacity(raw_bytes.len() / 2);
        for pair in raw_bytes.chunks_exact(2) {
            samples.push(i16::from_le_bytes([pair[0], pair[1]]));
        }

        let Some((chunk_to_transcribe, from_ms, end_ms)) = ({
            let mut inner = self.0.lock().unwrap();
            if !inner.active {
                return Ok(vec![]);
            }
            inner.window(&samples, start_ms, end_ms)
        }) else {
            return Ok(vec![]);
        };
        match mode {
            AsrFallbackMode::Cloud => {
                let cloud_in_backoff = {
                    let inner = self.0.lock().unwrap();
                    inner.cloud_backoff_until_ms > end_ms
                };
                if !cloud_in_backoff {
                    match transcribe_via_cloud_openai(client, settings, &chunk_to_transcribe).await
                    {
                        Ok(res) => {
                            return Ok(res
                                .into_iter()
                                .map(|text| Utterance {
                                    start: from_ms,
                                    end: end_ms,
                                    text,
                                })
                                .collect())
                        }
                        Err(err) if err.contains("401") || err.contains("429") => {
                            {
                                let mut inner = self.0.lock().unwrap();
                                inner.cloud_backoff_until_ms = end_ms.saturating_add(300_000);
                            }
                            if let Some(app_handle) = app {
                                if let Ok(local_res) = self
                                    .transcribe_via_local_lazy(
                                        app_handle,
                                        &chunk_to_transcribe,
                                        end_ms,
                                    )
                                    .await
                                {
                                    return Ok(local_res);
                                }
                            }
                            return Err(format!(
                                "{err} (5분간 클라우드 전사 대기 · local_lazy 전환 권장)"
                            ));
                        }
                        Err(err) => return Err(err),
                    }
                }
                let Some(app_handle) = app else {
                    return Ok(vec![]);
                };
                self.transcribe_via_local_lazy(app_handle, &chunk_to_transcribe, end_ms)
                    .await
            }
            AsrFallbackMode::LocalLazy => {
                let Some(app_handle) = app else {
                    return Ok(vec![]);
                };
                self.transcribe_via_local_lazy(app_handle, &chunk_to_transcribe, end_ms)
                    .await
            }
            AsrFallbackMode::Off => Ok(vec![]),
        }
    }

    async fn transcribe_via_local_lazy(
        &self,
        app: &AppHandle,
        samples: &[i16],
        end_ms: u64,
    ) -> Result<Vec<Utterance>, String> {
        let (tr, cursor) = {
            let mut inner = self.0.lock().unwrap();
            if inner.local.transcriber.is_none() {
                let model_path = resolve_whisper_model_path(app)?;
                let flag = Arc::new(AtomicBool::new(true));
                let mut transcriber = Transcriber::new(model_path, flag.clone())?;
                transcriber.set_language(Language::Auto);
                inner.local.running = Some(flag);
                inner.local.transcriber = Some(Arc::new(Mutex::new(transcriber)));
                inner.local.last_cursor = 0;
            }
            inner.local.last_used_ms = end_ms;
            (
                inner.local.transcriber.as_ref().unwrap().clone(),
                inner.local.last_cursor,
            )
        };

        let tr_ref = tr.clone();
        let samples_owned = samples.to_vec();
        let (lines, new_cursor) = tokio::task::spawn_blocking(move || {
            let mut guard = tr.lock().unwrap();
            let step_ms = 20u64;
            let total_chunks = samples_owned.len() / 320;
            let mut t = end_ms.saturating_sub((total_chunks as u64) * step_ms);
            for frame in samples_owned.chunks_exact(320) {
                t += step_ms;
                let rms = compute_pcm_rms(frame);
                guard.push(frame, t, rms >= MIN_AUDIBLE_RMS);
            }
            let seq = guard.question(end_ms);
            drop(guard);
            let deadline = std::time::Instant::now() + Duration::from_millis(1_800);
            loop {
                let snap = tr.lock().unwrap().snapshot_since(end_ms, seq, Some(cursor));
                if !snap.pending || std::time::Instant::now() >= deadline {
                    let joined = snap
                        .completed
                        .into_iter()
                        .filter(|r| !r.text.trim().is_empty() && r.start < r.end)
                        .map(|r| Utterance {
                            start: r.start,
                            end: r.end,
                            text: r.text.trim().to_owned(),
                        })
                        .collect::<Vec<_>>();
                    return (joined, snap.cursor);
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        })
        .await
        .map_err(|e| e.to_string())?;

        {
            let mut inner = self.0.lock().unwrap();
            if !inner
                .local
                .transcriber
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, &tr_ref))
            {
                return Ok(vec![]);
            }
            inner.local.last_cursor = new_cursor;
        }
        Ok(lines)
    }
}

async fn transcribe_via_cloud_openai(
    client: &reqwest::Client,
    settings: &AppSettings,
    samples: &[i16],
) -> Result<Option<String>, String> {
    let api_key = settings.api_key.trim();
    if api_key.is_empty() {
        return Err("클라우드 ASR(gpt-4o-mini-transcribe)에 필요한 API 키가 비어 있습니다.".into());
    }
    let base = crate::normalize_base_url(&settings.base_url);
    let endpoint = if base.contains("openai.com") {
        format!("{base}/audio/transcriptions")
    } else {
        "https://api.openai.com/v1/audio/transcriptions".to_string()
    };

    let wav_bytes = encode_pcm16k_wav(samples);
    let file_part = Part::bytes(wav_bytes)
        .file_name("chunk.wav")
        .mime_str("audio/wav")
        .map_err(|e| e.to_string())?;
    let form = Form::new()
        .text("model", "gpt-4o-mini-transcribe")
        .text("language", "ko")
        .text("response_format", "json")
        .part("file", file_part);

    let resp = client
        .post(&endpoint)
        .bearer_auth(api_key)
        .multipart(form)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("클라우드 전사 요청 실패: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "클라우드 전사 HTTP 오류 ({status}): {}",
            body.chars().take(160).collect::<String>()
        ));
    }
    let val: Value = resp.json().await.map_err(|e| e.to_string())?;
    let text = val
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() >= 2 {
        Ok(Some(text))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_off_while_captions_flow_activates_after_10s_captionless_and_resets_on_caption_or_ad() {
        let router = AsrRouterState::default();

        // Captions arriving -> stays OFF (0 MB RAM)
        assert!(!router.note_caption(1_000));
        assert_eq!(
            router.evaluate_media_state(true, false, AsrFallbackMode::Cloud, 5_000),
            (false, false)
        );
        assert!(router.has_recent_captions(5_000));

        // 10s after last caption -> clock starts at t=12_000, not active yet
        assert_eq!(
            router.evaluate_media_state(true, false, AsrFallbackMode::Cloud, 12_000),
            (false, false)
        );
        // 9s later -> still waiting
        assert_eq!(
            router.evaluate_media_state(true, false, AsrFallbackMode::Cloud, 21_000),
            (false, false)
        );
        // 10s elapsed without captions -> activates ASR fallback!
        assert_eq!(
            router.evaluate_media_state(true, false, AsrFallbackMode::Cloud, 22_000),
            (true, true)
        );
        assert!(router.is_active());

        // Ad starts -> immediately turns OFF
        assert_eq!(
            router.evaluate_media_state(true, true, AsrFallbackMode::Cloud, 23_000),
            (false, true)
        );
        assert!(!router.is_active());

        // Re-activate after 10s captionless, then new DOM caption resumes -> immediately turns OFF!
        router.evaluate_media_state(true, false, AsrFallbackMode::LocalLazy, 30_000);
        assert_eq!(
            router.evaluate_media_state(true, false, AsrFallbackMode::LocalLazy, 40_500),
            (true, true)
        );
        assert!(
            router.note_caption(41_000),
            "note_caption must signal Active -> Off transition"
        );
        assert!(!router.is_active());

        // Mode::Off never activates
        assert_eq!(
            router.evaluate_media_state(true, false, AsrFallbackMode::Off, 80_000),
            (false, false)
        );
    }

    #[test]
    fn splits_on_pause_across_packets_and_preserves_tail() {
        let mut a = AsrRouterInner::default();
        assert!(a.window(&vec![800; 24000], 1000, 2500).is_none());
        let mut b = vec![0; 9600];
        b.resize(24000, 900);
        let (w, start, end) = a.window(&b, 2500, 4000).unwrap();
        assert_eq!(
            (w.len(), start, end, a.pcm_accum.len()),
            (33600, 1000, 3100, 14400)
        );
        assert_eq!(a.window(&vec![0; 9600], 4000, 4600).unwrap().1, 3100);
        assert!(a.window(&vec![500; 24000], 4600, 6100).is_none());
        assert!(a.window(&vec![0; 24000], 8200, 9700).is_none());
        assert!(a.pcm_accum.len() <= 3200);
    }

    #[test]
    fn forced_window_bounds_continuous_audio_and_resets() {
        let mut a = AsrRouterInner::default();
        let (w, _, t) = a.window(&vec![600; 96000], 1000, 7000).unwrap();
        assert_eq!((w.len(), t, a.pcm_accum.len()), (LIMIT, 6400, 9600));
        a.break_stream();
        assert!(a.window(&vec![0; 96000], 7000, 13000).is_none());
        assert!(a.pcm_accum.len() <= 3200);
    }

    #[test]
    fn encodes_valid_16k_mono_wav_payload() {
        let pcm = vec![0i16, 1200, -1200, 3400];
        let wav = encode_pcm16k_wav(&pcm);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + pcm.len() * 2);
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(data_len, 8);
    }
}
