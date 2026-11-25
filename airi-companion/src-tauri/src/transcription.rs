use serde::Serialize;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    time::Duration,
};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

const RATE: usize = 16000;
const PREROLL: usize = 3200;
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
}
pub(super) fn cpu_context(path: &std::path::Path) -> Result<WhisperContext, String> {
    let mut options = WhisperContextParameters::default();
    options.use_gpu(false);
    WhisperContext::new_with_params(path, options)
        .map_err(|error| format!("Whisper 모델 로드 실패 · {error}"))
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
    params.set_audio_ctx(((job.pcm.len() / 320 + 75).clamp(150, 400)) as i32);
    params.set_temperature_inc(0.0);
    params.set_max_tokens(72);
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
    let mut audio: Vec<_> = job.pcm.iter().map(|v| *v as f32 / 32768.).collect();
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
        if segment.no_speech_probability() > 0.7 {
            continue;
        }
        let start = job.start + (segment.start_timestamp().max(0) as u64 * 10).min(duration);
        let end = job.start + (segment.end_timestamp().max(0) as u64 * 10).min(duration);
        let raw = segment.to_str_lossy().map_err(|e| e.to_string())?;
        let text = raw.trim().to_string();
        if !text.is_empty() && end > start {
            lines.push(Line {
                source: "transcript",
                language,
                batch: job.seq,
                start,
                end,
                text,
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
        let worker = std::thread::Builder::new()
            .name("whisper-cpu".into())
            .spawn(move || {
                let run = || -> Result<(), String> {
                    let ctx = cpu_context(&path)?;
                    let mut state = ctx.create_state().map_err(|e| e.to_string())?;
                    let threads = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4)
                        .clamp(4, 6) as i32;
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
                        let lines = recognize(&mut state, &job, threads, Some(&worker_running))?;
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
        if self.voiced >= 1600 {
            let seq = self.seq + 1;
            if self
                .tx
                .try_send(Job {
                    language: self.language,
                    seq,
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
        if self.quiet >= RATE / 2 {
            self.flush(false)
        } else if self.pcm.len() >= RATE * 6 {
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
                });
            }
            r.done = 1;
        }
        let snapshot = speech.snapshot(11000, seq);
        assert_eq!(snapshot.records.len(), 1);
        assert!(!snapshot.pending);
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
