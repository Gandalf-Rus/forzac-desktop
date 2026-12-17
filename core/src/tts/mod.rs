//! Offline neural text-to-speech (`tts`): sentence extraction, voice pack manifest, backend trait, and playback queue.
//!
//! `core/` stays free of UI, networking, and audio hardware. Shells drive [`TtsEngine`] on a background worker thread,
//! play returned [`AudioBuffer`] PCM chunks, and highlight the current [`Utterance`] range on the page.

pub mod kokoro;
pub mod silero;
pub mod stress_ru;
pub mod text;
pub mod voices;

use std::fmt;
#[cfg(feature = "tts-onnx")]
use std::path::Path;
#[cfg(feature = "tts-onnx")]
use std::sync::OnceLock;

use crate::model::{Book, Locator};
use crate::settings::{DEFAULT_TTS_SPEED, TTS_SPEEDS};
pub use text::{Utterance, UtteranceKind, book_language, chapter_utterances, utterance_at};
pub use voices::{VOICE_PACKS, VoiceEngine, VoicePack, file_sha256, is_installed, pack_dir, pack_for, verify_sha256};

/// Mono floating-point PCM audio returned by a [`TtsBackend`].
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl AudioBuffer {
    /// Duration of the buffer in seconds.
    pub fn duration_secs(&self) -> f32 {
        if self.sample_rate == 0 { 0.0 } else { self.samples.len() as f32 / self.sample_rate as f32 }
    }
}

/// Errors returned by a [`TtsBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtsError {
    /// Voice pack files are missing or unreadable.
    MissingVoice(String),
    /// ONNX runtime or model inference failed.
    Synthesis(String),
}

impl fmt::Display for TtsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TtsError::MissingVoice(msg) => write!(f, "missing voice: {msg}"),
            TtsError::Synthesis(msg) => write!(f, "synthesis failed: {msg}"),
        }
    }
}

impl std::error::Error for TtsError {}

/// Pluggable offline speech synthesis backend (Silero ONNX, Kokoro ONNX, or mock in tests).
pub trait TtsBackend: Send {
    fn synthesize(&mut self, text: &str, speed: f32) -> Result<AudioBuffer, TtsError>;
}

/// Initializes ONNX Runtime dynamically once (`FORZAC_ORT` env var, explicit path, `lib/forzac/libonnxruntime.so`, or
/// dev `target/onnxruntime/*/lib/libonnxruntime.so`).
#[cfg(feature = "tts-onnx")]
pub fn init_ort(explicit_lib: Option<&Path>) -> Result<&'static ort::environment::Environment, TtsError> {
    static INIT: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();
    let res = INIT.get_or_init(|| {
        let path = explicit_lib
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("FORZAC_ORT").map(std::path::PathBuf::from))
            .or_else(|| {
                let exe = std::env::current_exe().ok()?;
                let root = exe.parent()?.parent()?;
                let installed = root.join("lib/forzac/libonnxruntime.so");
                if installed.is_file() {
                    return Some(installed);
                }
                // Development layout: target/release/forzac -> target/onnxruntime/<ver>-<arch>/lib/libonnxruntime.so
                let ort_dir = root.join("onnxruntime");
                std::fs::read_dir(ort_dir)
                    .ok()?
                    .filter_map(|e| e.ok())
                    .map(|e| e.path().join("lib/libonnxruntime.so"))
                    .find(|p| p.is_file())
            })
            .ok_or_else(|| "libonnxruntime.so not found (run scripts/onnxruntime.sh or set FORZAC_ORT)".to_owned())?;
        ort::init_from(&path).map_err(|e| e.to_string())?.with_name("forzac-tts").build().map_err(|e| e.to_string())
    });
    res.as_ref().map_err(|e| TtsError::MissingVoice(e.clone()))
}

/// Opens the appropriate ONNX backend for `pack` in `pack_dir`.
#[cfg(feature = "tts-onnx")]
pub fn open_backend(pack: &VoicePack, pack_dir: &Path, ort_lib: Option<&Path>, threads: usize) -> Result<Box<dyn TtsBackend>, TtsError> {
    match pack.engine {
        VoiceEngine::SileroV5Cis => Ok(Box::new(silero::SileroBackend::open(pack_dir, ort_lib, threads)?)),
        VoiceEngine::Kokoro82mInt8 => Ok(Box::new(kokoro::KokoroBackend::open(pack_dir, ort_lib, threads)?)),
    }
}

/// Current playback state of [`TtsEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

/// One synthesised narration chunk ready for playback alongside its exact book span.
#[derive(Debug, Clone, PartialEq)]
pub struct SynthesisedChunk {
    pub utterance: Utterance,
    pub audio: AudioBuffer,
}

/// Cursor into a book's utterances across chapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cursor {
    chapter: usize,
    index: usize,
}

/// Stateful narration engine: walks utterances across chapters, tracks playback state and speed, and holds a 1-sentence
/// lookahead buffer that is invalidated immediately on jump, stop, or speed change.
pub struct TtsEngine {
    state: PlaybackState,
    speed_index: usize,
    /// Cached utterances of `cached_chapter`.
    cached_chapter: Option<usize>,
    utterances: Vec<Utterance>,
    cursor: Option<Cursor>,
    /// One pre-synthesised next chunk for gapless sentence transitions.
    lookahead: Option<(Cursor, SynthesisedChunk)>,
}

impl Default for TtsEngine {
    fn default() -> Self {
        Self::new(DEFAULT_TTS_SPEED)
    }
}

impl TtsEngine {
    pub fn new(speed_index: usize) -> Self {
        Self {
            state: PlaybackState::Stopped,
            speed_index: speed_index.min(TTS_SPEEDS.len() - 1),
            cached_chapter: None,
            utterances: Vec::new(),
            cursor: None,
            lookahead: None,
        }
    }

    pub fn state(&self) -> PlaybackState {
        self.state
    }

    pub fn speed(&self) -> f32 {
        TTS_SPEEDS[self.speed_index]
    }

    pub fn speed_index(&self) -> usize {
        self.speed_index
    }

    /// Updates playback speed preset and invalidates any pre-synthesised lookahead chunk at the old speed.
    pub fn set_speed_index(&mut self, index: usize) {
        let clamped = index.min(TTS_SPEEDS.len() - 1);
        if clamped != self.speed_index {
            self.speed_index = clamped;
            self.lookahead = None;
        }
    }

    /// Current utterance being spoken or paused on, if active.
    pub fn current(&self) -> Option<&Utterance> {
        let cur = self.cursor?;
        (self.cached_chapter == Some(cur.chapter)).then(|| self.utterances.get(cur.index)).flatten()
    }

    /// Starts (or jumps) narration at the utterance containing `at` (or the first utterance after `at`, scanning
    /// forward across empty chapters). Returns `false` if the book has no speakable text from `at` onwards (or is a
    /// PDF / picture-only book).
    pub fn start(&mut self, book: &Book, at: Locator) -> bool {
        if book.page_count().is_some() || book.chapters.is_empty() {
            self.stop();
            return false;
        }
        self.lookahead = None;
        if let Some(cur) = self.locate(book, at) {
            self.cursor = Some(cur);
            self.state = PlaybackState::Playing;
            true
        } else {
            self.stop();
            false
        }
    }

    /// Toggles between `Playing` and `Paused` when active; does nothing when `Stopped`.
    pub fn toggle_pause(&mut self) -> PlaybackState {
        self.state = match self.state {
            PlaybackState::Playing => PlaybackState::Paused,
            PlaybackState::Paused => PlaybackState::Playing,
            PlaybackState::Stopped => PlaybackState::Stopped,
        };
        self.state
    }

    pub fn pause(&mut self) {
        if self.state == PlaybackState::Playing {
            self.state = PlaybackState::Paused;
        }
    }

    pub fn resume(&mut self) {
        if self.state == PlaybackState::Paused {
            self.state = PlaybackState::Playing;
        }
    }

    /// Stops playback and drops all queued lookahead audio.
    pub fn stop(&mut self) {
        self.state = PlaybackState::Stopped;
        self.cursor = None;
        self.lookahead = None;
    }

    /// Moves to the next (`delta > 0`) or previous (`delta < 0`) utterance across chapter boundaries, invalidating
    /// lookahead. Returns the new utterance if moved, or `None` at book boundaries.
    pub fn step(&mut self, book: &Book, delta: i32) -> Option<&Utterance> {
        let cur = self.cursor?;
        let next = if delta > 0 {
            self.next_cursor(book, cur)
        } else if delta < 0 {
            self.prev_cursor(book, cur)
        } else {
            Some(cur)
        }?;
        self.ensure_chapter(book, next.chapter);
        self.cursor = Some(next);
        self.lookahead = None;
        self.current()
    }

    /// Returns either an already-prefetched chunk for the current cursor, or `(utterance, speed)` to synthesise
    /// outside any lock.
    pub fn take_current_work(&mut self, book: &Book) -> Option<Result<SynthesisedChunk, (Utterance, f32)>> {
        let cur = self.cursor?;
        if let Some((cached_cur, chunk)) = self.lookahead.take()
            && cached_cur == cur
        {
            return Some(Ok(chunk));
        }
        self.ensure_chapter(book, cur.chapter);
        let utterance = self.utterances.get(cur.index).cloned()?;
        Some(Err((utterance, self.speed())))
    }

    /// Returns `(utterance, speed)` for the next utterance if it is not yet cached in `lookahead`, so synthesis can
    /// run outside any lock.
    pub fn peek_prefetch_work(&self, book: &Book) -> Option<(Utterance, f32)> {
        let cur = self.cursor?;
        let next = self.next_cursor(book, cur)?;
        if self.lookahead.as_ref().is_some_and(|(c, _)| *c == next) {
            return None;
        }
        let utterance = if self.cached_chapter == Some(next.chapter) {
            self.utterances.get(next.index).cloned()
        } else {
            chapter_utterances(book, next.chapter).into_iter().nth(next.index)
        }?;
        Some((utterance, self.speed()))
    }

    /// Stores a pre-synthesised chunk for the next cursor (if the cursor still has a next utterance matching `chunk`).
    pub fn store_lookahead(&mut self, book: &Book, chunk: SynthesisedChunk) {
        if let Some(cur) = self.cursor
            && let Some(next) = self.next_cursor(book, cur)
        {
            self.lookahead = Some((next, chunk));
        }
    }

    /// Synthesises the current utterance (using lookahead if already prepared).
    pub fn synthesise_current(&mut self, book: &Book, backend: &mut dyn TtsBackend) -> Result<Option<SynthesisedChunk>, TtsError> {
        let Some(cur) = self.cursor else { return Ok(None) };
        if let Some((cached_cur, chunk)) = self.lookahead.take()
            && cached_cur == cur
        {
            return Ok(Some(chunk));
        }
        self.ensure_chapter(book, cur.chapter);
        let Some(utterance) = self.utterances.get(cur.index).cloned() else { return Ok(None) };
        let audio = backend.synthesize(&utterance.text, self.speed())?;
        Ok(Some(SynthesisedChunk { utterance, audio }))
    }

    /// Pre-synthesises the next utterance after `cursor` (if any and not yet cached) so transitions stay gapless.
    pub fn prefetch_next(&mut self, book: &Book, backend: &mut dyn TtsBackend) -> Result<bool, TtsError> {
        let Some(cur) = self.cursor else { return Ok(false) };
        let Some(next) = self.next_cursor(book, cur) else { return Ok(false) };
        if self.lookahead.as_ref().is_some_and(|(c, _)| *c == next) {
            return Ok(true);
        }
        let utterance = if self.cached_chapter == Some(next.chapter) {
            self.utterances.get(next.index).cloned()
        } else {
            chapter_utterances(book, next.chapter).into_iter().nth(next.index)
        };
        let Some(utterance) = utterance else { return Ok(false) };
        let audio = backend.synthesize(&utterance.text, self.speed())?;
        self.lookahead = Some((next, SynthesisedChunk { utterance, audio }));
        Ok(true)
    }

    /// Advances the cursor to the next utterance after finishing the current one. Stops cleanly at the end of the book.
    pub fn advance(&mut self, book: &Book) -> Option<&Utterance> {
        let cur = self.cursor?;
        let Some(next) = self.next_cursor(book, cur) else {
            self.stop();
            return None;
        };
        self.ensure_chapter(book, next.chapter);
        self.cursor = Some(next);
        self.current()
    }

    fn ensure_chapter(&mut self, book: &Book, chapter: usize) {
        if self.cached_chapter != Some(chapter) {
            self.utterances = chapter_utterances(book, chapter);
            self.cached_chapter = Some(chapter);
        }
    }

    fn locate(&mut self, book: &Book, at: Locator) -> Option<Cursor> {
        for ch in at.chapter..book.chapters.len() {
            self.ensure_chapter(book, ch);
            let target = if ch == at.chapter { at } else { Locator { chapter: ch, block: 0, offset: 0 } };
            if let Some(index) = utterance_at(&self.utterances, target) {
                return Some(Cursor { chapter: ch, index });
            }
        }
        None
    }

    fn next_cursor(&self, book: &Book, cur: Cursor) -> Option<Cursor> {
        let len =
            if self.cached_chapter == Some(cur.chapter) { self.utterances.len() } else { chapter_utterances(book, cur.chapter).len() };
        if cur.index + 1 < len {
            return Some(Cursor { chapter: cur.chapter, index: cur.index + 1 });
        }
        for ch in (cur.chapter + 1)..book.chapters.len() {
            if !chapter_utterances(book, ch).is_empty() {
                return Some(Cursor { chapter: ch, index: 0 });
            }
        }
        None
    }

    fn prev_cursor(&self, book: &Book, cur: Cursor) -> Option<Cursor> {
        if cur.index > 0 {
            return Some(Cursor { chapter: cur.chapter, index: cur.index - 1 });
        }
        for ch in (0..cur.chapter).rev() {
            let len = chapter_utterances(book, ch).len();
            if len > 0 {
                return Some(Cursor { chapter: ch, index: len - 1 });
            }
        }
        None
    }
}

/// Pitch-preserving WSOLA (Waveform Similarity Overlap-Add) time-scale modification for mono PCM speech.
///
/// Used both by backends without a native duration model (Silero) and for instant `<1 ms` mid-sentence speed changes
/// on already-synthesised audio tails.
pub fn time_stretch_wsola(samples: &[f32], sample_rate: u32, speed: f32) -> Vec<f32> {
    if samples.is_empty() || sample_rate == 0 || (speed - 1.0).abs() < 0.01 {
        return samples.to_vec();
    }
    let speed = speed.clamp(0.5, 2.5);
    let win = (((sample_rate as usize * 24) / 1000) & !1).max(64);
    let hop = win / 2;
    if samples.len() < win * 2 {
        return samples.to_vec();
    }
    let delta = ((sample_rate as usize * 8) / 1000).min(hop);
    let hann: Vec<f32> = (0..win).map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / win as f32).cos())).collect();

    let out_len = ((samples.len() as f64) / speed as f64).round().max(1.0) as usize;
    let mut out = vec![0.0f32; out_len + win];

    // Seed the first frame without fading in from zero.
    out[..hop].copy_from_slice(&samples[..hop]);
    for i in hop..win {
        out[i] = samples[i] * hann[i];
    }

    let max_start = samples.len() - win;
    let mut prev_in = 0usize;
    let mut out_pos = hop;

    while out_pos < out_len {
        let ideal_in = ((out_pos as f64) * speed as f64).round() as usize;
        if ideal_in > max_start {
            break;
        }
        let nat = prev_in + hop;
        let best_in = if nat <= max_start && delta > 0 {
            let lo = ideal_in.saturating_sub(delta);
            let hi = (ideal_in + delta).min(max_start);
            let tmpl = &samples[nat..nat + win];
            let mut best = ideal_in;
            let mut best_score = f32::NEG_INFINITY;
            // Coarse search (step 2, decimated inner loop by 4), then ±1 refinement: <1 ms for 3 s of 24 kHz audio.
            let mut cand = lo;
            while cand <= hi {
                let score = wsola_corr(tmpl, &samples[cand..cand + win], 4);
                if score > best_score {
                    best_score = score;
                    best = cand;
                }
                cand += 2;
            }
            for cand in [best.saturating_sub(1), (best + 1).min(hi)] {
                if cand >= lo && cand <= hi {
                    let score = wsola_corr(tmpl, &samples[cand..cand + win], 2);
                    if score > best_score {
                        best_score = score;
                        best = cand;
                    }
                }
            }
            best
        } else {
            ideal_in
        };

        let frame = &samples[best_in..best_in + win];
        for i in 0..win {
            out[out_pos + i] += frame[i] * hann[i];
        }
        prev_in = best_in;
        out_pos += hop;
    }

    out.truncate(out_len);
    for s in &mut out {
        *s = s.clamp(-1.0, 1.0);
    }
    out
}

fn wsola_corr(a: &[f32], b: &[f32], step: usize) -> f32 {
    let mut dot = 0.0f32;
    let mut eb = 1e-9f32;
    let mut i = 0;
    while i < a.len() {
        dot += a[i] * b[i];
        eb += b[i] * b[i];
        i += step;
    }
    dot / eb.sqrt()
}

#[cfg(test)]
mod tests;
