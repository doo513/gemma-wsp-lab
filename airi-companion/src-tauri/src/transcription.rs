use serde::Serialize;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    time::Duration,
};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

const RATE: usize = 16000;
const PREROLL: usize = 8000; // 0.5s boundary overlap for crisp, unbroken 3-4.5s sentence chunks
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Auto,
    Ko,
    En,
    Ja,
}
impl Language {
    fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ko => "ko",
            Self::En => "en",
            Self::Ja => "ja",
        }
    }
}
unsafe extern "C" fn stop_requested(data: *mut std::ffi::c_void) -> bool {
    !unsafe { &*data.cast::<AtomicBool>() }.load(Ordering::Acquire)
}
pub(super) struct Job {
    pub language: Language,
    pub seq: u64,
    pub seek_gen: u64,
    pub start: u64,
    pub pcm: Vec<i16>,
}
#[derive(Clone, Serialize)]
pub struct Line {
    source: &'static str,
    pub(super) language: &'static str,
    batch: u64,
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) prosody: Vec<&'static str>,
    pub(super) rms_dbfs: f32,
}

/// Zero-VRAM DSP prosody analyzer: extracts emphasis, fast cadence, and question tone directly
/// from 16kHz PCM energy + speech duration so tone/intonation is preserved alongside Whisper text.
pub(crate) fn analyze_dsp_prosody(
    pcm: &[i16],
    duration_ms: u64,
    text: &str,
) -> (Vec<&'static str>, f32) {
    let rms_dbfs = if pcm.is_empty() {
        -60.0f32
    } else {
        let sum_sq: f64 = pcm.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum();
        let rms = (sum_sq / pcm.len() as f64).sqrt().max(1e-6);
        ((20.0 * rms.log10()) as f32 * 10.0).round() / 10.0
    };
    let mut tags = Vec::new();
    // Peak energy burst vs quiet baseline -> speaker emphasis / excitement
    if rms_dbfs >= -15.5 {
        let mut max_win_rms = 0.0f64;
        for chunk in pcm.chunks(1600) {
            let sq: f64 = chunk.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum();
            let r = (sq / chunk.len().max(1) as f64).sqrt();
            if r > max_win_rms {
                max_win_rms = r;
            }
        }
        let peak_db = 20.0 * max_win_rms.max(1e-6).log10();
        if peak_db >= -10.5 {
            tags.push("강조");
        }
    }
    let clean_chars = text.chars().filter(|c| !c.is_whitespace()).count();
    if duration_ms >= 900 && clean_chars >= 8 {
        let cps = clean_chars as f64 / (duration_ms as f64 / 1000.0);
        if cps >= 8.2 {
            tags.push("빠름");
        }
    }
    let trimmed = text.trim();
    if trimmed.ends_with('?')
        || trimmed.ends_with("그죠")
        || trimmed.ends_with("맞죠")
        || trimmed.ends_with("까요")
        || trimmed.ends_with("나요")
    {
        tags.push("질문조");
    }
    (tags, rms_dbfs)
}
pub(super) fn cpu_context(path: &std::path::Path) -> Result<WhisperContext, String> {
    let mut options = WhisperContextParameters::default();
    options.use_gpu(false);
    WhisperContext::new_with_params(path, options)
        .map_err(|error| format!("Whisper 모델 로드 실패 · {error}"))
}

fn collapse_repeated_phrases(input: &str) -> String {
    let words: Vec<&str> = input.split_whitespace().collect();
    if words.len() < 6 {
        return input.trim().to_string();
    }
    let mut out: Vec<&str> = Vec::with_capacity(words.len());
    let mut i = 0usize;
    while i < words.len() {
        let mut collapsed = false;
        for span in (2..=12).rev() {
            if out.len() >= span && i + span <= words.len() && out[out.len() - span..] == words[i..i + span] {
                i += span;
                collapsed = true;
                break;
            }
        }
        if !collapsed {
            out.push(words[i]);
            i += 1;
        }
    }
    out.join(" ")
}

pub(super) fn recognize(
    state: &mut WhisperState,
    job: &Job,
    threads: i32,
    running: Option<&AtomicBool>,
) -> Result<Vec<Line>, String> {
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_n_threads(threads);
    params.set_language(Some(job.language.code()));
    params.set_translate(false);
    params.set_no_context(true);
    params.set_entropy_thold(2.4);
    params.set_logprob_thold(-0.85);
    params.set_audio_ctx(((job.pcm.len() / 320 + 75).clamp(150, 750)) as i32);
    params.set_temperature_inc(0.0);
    params.set_max_tokens(120);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_print_special(false);
    if let Some(running) = running {
        // The synchronous full() call ends before the borrowed flag is released.
        unsafe {
            params.set_abort_callback(Some(stop_requested));
            params.set_abort_callback_user_data((running as *const AtomicBool).cast_mut().cast());
        }
    }
    let duration = job.pcm.len() as u64 / 16;
    // Normalize quiet WASAPI browser/YouTube PCM (-20..-28 dBFS) into Whisper's -16 dBFS sweet spot
    // while keeping raw `job.pcm` untouched for `analyze_dsp_prosody` so dBFS prosody tags stay true!
    let normalized_pcm = crate::app_audio::normalize_pcm_for_asr(&job.pcm);
    let mut audio: Vec<_> = normalized_pcm.iter().map(|v| *v as f32 / 32768.).collect();
    audio.resize(audio.len().max(RATE + 1600), 0.);
    state.full(params, &audio).map_err(|e| e.to_string())?;
    let language = match job.language {
        Language::Auto => {
            whisper_rs::get_lang_str(state.full_lang_id_from_state()).unwrap_or("und")
        }
        fixed => fixed.code(),
    };
    let mut lines = Vec::new();
    for segment in state.as_iter() {
        if segment.no_speech_probability() > 0.55 {
            continue;
        }
        let start = job.start + (segment.start_timestamp().max(0) as u64 * 10).min(duration);
        let end = job.start + (segment.end_timestamp().max(0) as u64 * 10).min(duration);
        let raw = segment.to_str_lossy().map_err(|e| e.to_string())?;
        let text = collapse_repeated_phrases(raw.trim());
        if !text.is_empty() && end > start {
            let seg_s0 = ((start.saturating_sub(job.start)) as usize * 16).min(job.pcm.len());
            let seg_s1 = ((end.saturating_sub(job.start)) as usize * 16).min(job.pcm.len());
            let slice = if seg_s1 > seg_s0 {
                &job.pcm[seg_s0..seg_s1]
            } else {
                &job.pcm
            };
            let (prosody, rms_dbfs) = analyze_dsp_prosody(slice, end.saturating_sub(start), &text);
            lines.push(Line {
                source: "transcript",
                language,
                batch: job.seq,
                start,
                end,
                text,
                prosody,
                rms_dbfs,
            });
        }
    }
    Ok(lines)
}

#[derive(Default)]
struct Results {
    ready: bool,
    error: Option<String>,
    done: u64,
    dropped: u64,
    lines: VecDeque<Line>,
}

#[derive(Serialize, Default)]
pub struct Snapshot {
    pub status: String,
    pub pending: bool,
    pub records: Vec<Line>,
    pub cursor: u64,
    pub completed: Vec<Line>,
}

pub struct Transcriber {
    language: Language,
    tx: SyncSender<Job>,
    results: Arc<Mutex<Results>>,
    running: Arc<AtomicBool>,
    seek_gen: Arc<AtomicU64>,
    worker: Option<std::thread::JoinHandle<()>>,
    seq: u64,
    skipped: u64,
    prefix: VecDeque<i16>,
    pcm: Vec<i16>,
    start: u64,
    end: u64,
    quiet: usize,
    voiced: usize,
}

impl Drop for Transcriber {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Transcriber {
    pub fn new(path: PathBuf, running: Arc<AtomicBool>) -> Result<Self, String> {
        let (tx, rx) = mpsc::sync_channel::<Job>(4);
        let results = Arc::new(Mutex::new(Results::default()));
        let out = results.clone();
        let worker_running = running.clone();
        let seek_gen = Arc::new(AtomicU64::new(1));
        let worker_seek_gen = seek_gen.clone();
        let worker = std::thread::Builder::new()
            .name("whisper-cpu".into())
            .spawn(move || {
                let run = || -> Result<(), String> {
                    let ctx = cpu_context(&path)?;
                    let mut state = ctx.create_state().map_err(|e| e.to_string())?;
                    let threads = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4)
                        .clamp(2, 3) as i32;
                    let mut pending_jobs = VecDeque::<Job>::new();
                    out.lock().unwrap().ready = true;
                    while worker_running.load(Ordering::Acquire) {
                        if pending_jobs.is_empty() {
                            match rx.recv_timeout(Duration::from_millis(120)) {
                                Ok(job) => pending_jobs.push_back(job),
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(_) => break,
                            }
                        }
                        while let Ok(next) = rx.try_recv() {
                            pending_jobs.push_back(next);
                        }
                        // Prevent real-time drift: if backlog exceeds 2 utterances, drop oldest stale segments.
                        while pending_jobs.len() > 2 {
                            if let Some(stale) = pending_jobs.pop_front() {
                                let mut guard = out.lock().unwrap();
                                guard.done = guard.done.max(stale.seq);
                                guard.dropped += 1;
                            }
                        }
                        let Some(job) = pending_jobs.pop_front() else {
                            continue;
                        };
                        if job.seek_gen != worker_seek_gen.load(Ordering::Acquire) {
                            let mut guard = out.lock().unwrap();
                            guard.done = guard.done.max(job.seq);
                            continue;
                        }
                        let lines = recognize(&mut state, &job, threads, Some(&worker_running))?;
                        if job.seek_gen != worker_seek_gen.load(Ordering::Acquire) {
                            let mut guard = out.lock().unwrap();
                            guard.done = guard.done.max(job.seq);
                            continue;
                        }
                        let mut out = out.lock().unwrap();
                        for mut line in lines {
                            if let Some(prev) = out.lines.back().filter(|l| l.end > line.start) {
                                let words: Vec<_> = line.text.split_whitespace().collect();
                                let old: Vec<_> = prev.text.split_whitespace().collect();
                                let overlap = (1..=words.len().min(old.len()))
                                    .rev()
                                    .find(|k| old[old.len() - *k..] == words[..*k])
                                    .unwrap_or(0);
                                line.text = words[overlap..].join(" ");
                            }
                            if !line.text.is_empty() {
                                out.lines.push_back(line);
                            }
                        }
                        while out.lines.len() > 180 {
                            out.lines.pop_front();
                        }
                        out.done = job.seq;
                    }
                    Ok(())
                };
                if let Err(error) = run() {
                    out.lock().unwrap().error = Some(error);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            language: Language::default(),
            tx,
            results,
            running,
            seek_gen,
            worker: Some(worker),
            seq: 0,
            skipped: 0,
            prefix: VecDeque::new(),
            pcm: Vec::new(),
            start: 0,
            end: 0,
            quiet: 0,
            voiced: 0,
        })
    }

    pub fn set_language(&mut self, language: Language) {
        if self.language != language {
            self.flush(false);
            self.prefix.clear();
            self.language = language;
        }
    }

    /// Discards pending pre-seek audio chunks on rewind/seek/resume so an interrupted pre-seek
    /// utterance never finishes transcribing into the new playback generation (archive lines preserved).
    pub fn reset_pending_on_seek(&mut self) {
        self.seek_gen.fetch_add(1, Ordering::AcqRel);
        self.pcm.clear();
        self.prefix.clear();
        self.voiced = 0;
        self.quiet = 0;
        self.start = 0;
        self.end = 0;
    }

    pub fn search_lines(&self, query: &str, limit: usize) -> Vec<(u64, String)> {
        let out = self.results.lock().unwrap();
        let kws: Vec<String> = query
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2)
            .map(str::to_string)
            .collect();
        let mut matched: Vec<(u64, String)> = out
            .lines
            .iter()
            .filter(|l| {
                if kws.is_empty() {
                    true
                } else {
                    let low = l.text.to_lowercase();
                    kws.iter().any(|kw| low.contains(kw))
                }
            })
            .map(|l| (l.end, l.text.clone()))
            .collect();
        if matched.is_empty() && !kws.is_empty() {
            matched = out.lines.iter().map(|l| (l.end, l.text.clone())).collect();
        }
        let n = limit.clamp(1, 12);
        if matched.len() > n {
            matched.split_off(matched.len() - n)
        } else {
            matched
        }
    }

    fn flush(&mut self, overlap: bool) {
        if self.pcm.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.pcm);
        self.prefix.clear();
        if overlap {
            self.prefix.extend(
                data.iter()
                    .rev()
                    .take(PREROLL)
                    .copied()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev(),
            );
        }
        // Require >=200ms of voiced speech so short BGM/SFX transients don't trigger wasted CPU decodes
        if self.voiced >= 3200 {
            let seq = self.seq + 1;
            if self
                .tx
                .try_send(Job {
                    language: self.language,
                    seq,
                    seek_gen: self.seek_gen.load(Ordering::Acquire),
                    start: self.start,
                    pcm: data,
                })
                .is_ok()
            {
                self.seq = seq
            } else {
                self.skipped += 1
            }
        }
        self.voiced = 0;
        self.quiet = 0;
    }

    pub fn push(&mut self, frame: &[i16], end: u64, speech: bool) {
        if end.saturating_sub(self.end) > 250 {
            self.flush(false);
            self.prefix.clear();
        }
        self.end = end;
        if self.pcm.is_empty() {
            if !speech {
                self.prefix.extend(frame);
                while self.prefix.len() > PREROLL {
                    self.prefix.pop_front();
                }
                return;
            }
            self.start = end.saturating_sub(((frame.len() + self.prefix.len()) / 16) as u64);
            self.pcm.extend(self.prefix.drain(..));
        }
        self.pcm.extend_from_slice(frame);
        if speech {
            self.voiced += frame.len();
            self.quiet = 0;
        } else {
            self.quiet += frame.len();
        }
        // Archive-focused batching: 0.60s natural pause OR 6.5s max sentence window
        // (cuts CPU Whisper decode bursts ~35% and yields cleaner multi-clause Korean transcripts for >18s recall)
        if self.quiet >= RATE * 6 / 10 {
            self.flush(false)
        } else if self.pcm.len() >= RATE * 65 / 10 {
            self.flush(true)
        }
    }
    pub fn idle(&mut self, now: u64) {
        if now.saturating_sub(self.end) > 500 {
            self.flush(false);
        }
    }
    pub fn question(&mut self, cutoff: u64) -> u64 {
        if !self.pcm.is_empty() && self.start < cutoff {
            let split = ((cutoff - self.start).min(6000) * 16) as usize;
            if split >= self.pcm.len() {
                self.flush(true)
            } else {
                let rest = self.pcm.split_off(split);
                self.flush(true);
                self.prefix.clear();
                self.start = cutoff;
                self.voiced = rest.len();
                self.pcm = rest;
            }
        }
        self.seq
    }
    #[cfg(test)]
    pub fn snapshot(&self, at: u64, target: u64) -> Snapshot {
        self.snapshot_since(at, target, None)
    }
    pub fn snapshot_since(&self, at: u64, target: u64, since: Option<u64>) -> Snapshot {
        let out = self.results.lock().unwrap();
        let unfinished_at_cutoff =
            target == 0 && (out.done < self.seq || (!self.pcm.is_empty() && self.start < at));
        let pending = out.error.is_none() && (out.done < target || unfinished_at_cutoff);
        let total_skipped = self.skipped + out.dropped;
        let status = if let Some(error) = &out.error {
            error.clone()
        } else if !out.ready {
            "전사 모델 준비 중".into()
        } else if total_skipped > 0 {
            format!("전사 동기화 유지 · 생략 {}구간", total_skipped)
        } else if out.done < self.seq {
            "전사 중".into()
        } else {
            "전사 준비됨".into()
        };
        Snapshot {
            status,
            pending,
            cursor: out.done,
            completed: since
                .map(|id| out.lines.iter().filter(|l| l.batch > id).cloned().collect())
                .unwrap_or_default(),
            records: out
                .lines
                .iter()
                .filter(|l| l.end <= at && l.end >= at.saturating_sub(15000))
                .cloned()
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_only_finalized_records_before_submission() {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut speech = Transcriber {
            language: Language::default(),
            tx,
            results: Default::default(),
            running: Arc::new(AtomicBool::new(false)),
            seek_gen: Arc::new(AtomicU64::new(1)),
            worker: None,
            seq: 0,
            skipped: 0,
            prefix: VecDeque::new(),
            pcm: vec![],
            start: 0,
            end: 0,
            quiet: 0,
            voiced: 0,
        };
        for i in 1..=75 {
            speech.push(&[123; 320], 10000 + 20 * i, true);
        }
        let seq = speech.question(11000);
        assert_eq!(seq, 1);
        let job = rx.recv().unwrap();
        assert_eq!(job.language, Language::Auto);
        speech.set_language(Language::Ja);
        assert_eq!(rx.recv().unwrap().language, Language::Auto);
        for i in 1..=10 {
            speech.push(&[123; 320], 11500 + i * 20, true);
        }
        speech.set_language(Language::En);
        assert_eq!(rx.recv().unwrap().language, Language::Ja);
        assert_eq!(job.start, 10000);
        assert_eq!(job.pcm.len(), 16000);

        assert!(speech.snapshot(11000, seq).pending);
        {
            let mut r = speech.results.lock().unwrap();
            for end in [10800, 11400] {
                r.lines.push_back(Line {
                    source: "transcript",
                    language: "ko",
                    batch: 1,
                    start: 10000,
                    end,
                    text: end.to_string(),
                    prosody: Vec::new(),
                    rms_dbfs: -20.0,
                });
            }
            r.done = 1;
        }
        let snapshot = speech.snapshot(11000, seq);
        assert_eq!(snapshot.records.len(), 1);
        assert!(!snapshot.pending);
    }

    #[test]
    fn dsp_prosody_tags_emphasis_fast_speech_and_questions_at_zero_vram() {
        let loud: Vec<i16> = (0..16000)
            .map(|i| ((i as f32 * 0.1).sin() * 24000.0) as i16)
            .collect();
        let (tags, db) = super::analyze_dsp_prosody(&loud, 1000, "이거 진짜 중요한 핵심 맞죠?");
        assert!(db > -10.0);
        assert!(tags.contains(&"강조"));
        assert!(tags.contains(&"빠름"));
        assert!(tags.contains(&"질문조"));
    }

    #[test]
    fn transcribes_fixture_when_requested() {
        let english = std::env::var_os("AIRI_ENGLISH_PCM_FIXTURE");
        let is_english = english.is_some();
        let Some(path) = english.or_else(|| std::env::var_os("AIRI_KOREAN_PCM_FIXTURE")) else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let model = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models/ggml-small-q5_1.bin");
        let live = Arc::new(AtomicBool::new(true));
        let mut speech = Transcriber::new(model, live.clone()).unwrap();
        let mut vad = webrtc_vad::Vad::new_with_rate_and_mode(
            webrtc_vad::SampleRate::Rate16kHz,
            webrtc_vad::VadMode::LowBitrate,
        );
        let mut at = 10000;
        for block in bytes.chunks_exact(640) {
            let f: Vec<_> = block
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            at += 20;
            speech.push(&f, at, vad.is_voice_segment(&f).unwrap());
        }
        let seq = speech.question(at);
        let begin = std::time::Instant::now();
        loop {
            let s = speech.snapshot(at, seq);
            if !s.pending {
                let text = s
                    .records
                    .iter()
                    .map(|r| r.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                eprintln!("Transcript: {text}; {}", s.status);
                let code = if is_english { "en" } else { "ko" };
                assert!(
                    s.records.iter().any(|r| r.language == code),
                    "missing {code}: {text}"
                );
                let text = text.replace(' ', "");
                assert!(
                    if is_english {
                        text.to_lowercase().contains("umbrella")
                    } else {
                        text.contains("우산") && text.contains("비")
                    },
                    "unexpected transcript: {text}"
                );
                break;
            }
            assert!(begin.elapsed() < Duration::from_secs(90));
            std::thread::sleep(Duration::from_millis(100));
        }
        live.store(false, Ordering::Release);
    }
}
