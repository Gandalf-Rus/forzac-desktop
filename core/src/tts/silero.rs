//! Russian ONNX backend for `Silero v5_cis_base` (MIT) + open-source Russian stress dictionary.
//!
//! Text normalization, `+` stress placement, symbol tokenization, and speed resampling are always compiled and tested
//! in `forzac-core`. Actual ONNX Runtime execution is compiled behind the `tts-onnx` feature with dynamic loading of
//! `libonnxruntime.so` (`FORZAC_ORT` or `lib/forzac/libonnxruntime.so`).

use std::collections::HashMap;
use std::path::Path;

use super::stress_ru::StressDict;
#[cfg(feature = "tts-onnx")]
use super::{AudioBuffer, TtsBackend, TtsError};

/// Default Silero Cyrillic + punctuation symbol table (used when `manifest.json` omits an explicit list).
pub const DEFAULT_SYMBOLS: &str = "_~абвгдеёжзийклмнопрстуфхцчшщъыьэюя+ !?,.:;—-\"«»()";

/// Default sample rate of `Silero v5_cis_base`.
pub const SAMPLE_RATE: u32 = 24_000;

/// Character-level tokenizer matching a Silero model's symbol vocabulary.
#[derive(Debug, Clone)]
pub struct SileroTokenizer {
    vocab: HashMap<char, i64>,
    sos_id: i64,
    eos_id: i64,
    space_id: i64,
}

impl SileroTokenizer {
    pub fn from_symbols(symbols: &str) -> Self {
        let mut vocab = HashMap::new();
        for (i, ch) in symbols.chars().enumerate() {
            vocab.entry(ch).or_insert(i as i64);
        }
        let space_id = *vocab.get(&' ').unwrap_or(&0);
        Self { vocab, sos_id: 0, eos_id: 0, space_id }
    }

    pub fn from_map(vocab: HashMap<char, i64>, sos_id: i64, eos_id: i64) -> Self {
        let space_id = *vocab.get(&' ').unwrap_or(&0);
        Self { vocab, sos_id, eos_id, space_id }
    }

    /// Converts normalized, `+`-stressed Russian text into `[sos, *ids, eos]` token IDs for ONNX input.
    pub fn encode(&self, stressed_text: &str) -> Vec<i64> {
        let mut ids = Vec::with_capacity(stressed_text.chars().count() + 4);
        ids.push(self.sos_id);
        for ch in stressed_text.chars() {
            let lc = ch.to_lowercase().next().unwrap_or(ch);
            if let Some(&id) = self.vocab.get(&lc) {
                ids.push(id);
            } else if lc.is_whitespace() {
                ids.push(self.space_id);
            }
        }
        // Silero v5 edge duration clamps slice `1..-3`, requiring at least 4 tokens total.
        let pad_id = self.vocab.get(&'.').copied().unwrap_or(self.space_id);
        while ids.len() < 3 {
            ids.push(pad_id);
        }
        ids.push(self.eos_id);
        ids
    }
}

/// Linear-interpolation time-scale resampling used when playback speed differs from `1.0×`.
pub fn resample_speed(samples: &[f32], speed: f32) -> Vec<f32> {
    if samples.is_empty() || (speed - 1.0).abs() < 0.01 {
        return samples.to_vec();
    }
    let speed = speed.clamp(0.5, 2.5);
    let out_len = ((samples.len() as f32) / speed).max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = (i as f32) * speed;
        let idx = (pos as usize).min(samples.len() - 1);
        let frac = pos - idx as f32;
        let a = samples[idx];
        let b = samples[(idx + 1).min(samples.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Parsed metadata from `manifest.json` inside a `Silero v5_cis_base` voice pack.
pub struct SileroManifest {
    pub tokenizer: SileroTokenizer,
    pub speaker_id: i64,
    pub sample_rate: u32,
}

/// Parses `manifest.json` (`symbols`, `sos_id`, `eos_id`, `default_speaker`, `speakers`, `sample_rate`), falling back
/// cleanly to defaults when fields are absent.
pub fn load_manifest(pack_dir: &Path) -> SileroManifest {
    let Ok(raw) = std::fs::read_to_string(pack_dir.join("manifest.json")) else {
        return SileroManifest { tokenizer: SileroTokenizer::from_symbols(DEFAULT_SYMBOLS), speaker_id: 14, sample_rate: SAMPLE_RATE };
    };
    let sos_id = parse_json_int(&raw, "\"sos_id\"").unwrap_or(2);
    let eos_id = parse_json_int(&raw, "\"eos_id\"").unwrap_or(1);
    let sample_rate = parse_json_int(&raw, "\"sample_rate\"").map_or(SAMPLE_RATE, |v| v as u32);
    let vocab = parse_json_char_map(&raw, "\"symbols\"");
    let tokenizer =
        if vocab.is_empty() { SileroTokenizer::from_symbols(DEFAULT_SYMBOLS) } else { SileroTokenizer::from_map(vocab, sos_id, eos_id) };
    let default_speaker = parse_json_str(&raw, "\"default_speaker\"").unwrap_or_else(|| "ru_dmitriy".to_owned());
    let speaker_id = parse_json_str_int_map(&raw, "\"speakers\"").get(&default_speaker).copied().unwrap_or(14);
    SileroManifest { tokenizer, speaker_id, sample_rate }
}

fn parse_json_int(raw: &str, key: &str) -> Option<i64> {
    let pos = raw.find(key)?;
    let rest = raw[pos + key.len()..].trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '-').unwrap_or(rest.len());
    rest[..end].parse::<i64>().ok()
}

fn parse_json_str(raw: &str, key: &str) -> Option<String> {
    let pos = raw.find(key)?;
    let rest = raw[pos + key.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn parse_json_str_int_map(raw: &str, key: &str) -> HashMap<String, i64> {
    let mut map = HashMap::new();
    let Some(pos) = raw.find(key) else { return map };
    let rest = &raw[pos + key.len()..];
    let Some(open) = rest.find('{') else { return map };
    let Some(close) = rest[open..].find('}') else { return map };
    for line in rest[open + 1..open + close].lines() {
        let line = line.trim().trim_end_matches(',');
        if let Some(rest) = line.strip_prefix('"')
            && let Some(q) = rest.find('"')
        {
            let k = &rest[..q];
            let after = rest[q + 1..].trim_start().strip_prefix(':').unwrap_or("").trim();
            if let Ok(v) = after.parse::<i64>() {
                map.insert(k.to_owned(), v);
            }
        }
    }
    map
}

fn parse_json_char_map(raw: &str, key: &str) -> HashMap<char, i64> {
    let mut map = HashMap::new();
    for (k, v) in parse_json_str_int_map(raw, key) {
        let mut chars = k.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            map.insert(ch, v);
        }
    }
    map
}

/// Prepares Russian text with `StressDict` and encodes it with `SileroTokenizer`.
pub fn prepare_and_encode(dict: &StressDict, tokenizer: &SileroTokenizer, text: &str) -> Vec<i64> {
    let stressed = dict.prepare(text);
    tokenizer.encode(&stressed)
}

#[cfg(feature = "tts-onnx")]
pub struct SileroBackend {
    session: ort::session::Session,
    dict: StressDict,
    tokenizer: SileroTokenizer,
    speaker_id: i64,
    sample_rate: u32,
}

#[cfg(feature = "tts-onnx")]
impl SileroBackend {
    /// Opens a `Silero v5_cis_base` ONNX voice pack directory (`manifest.json`, `model.onnx`, `stress_ru.bin`).
    pub fn open(pack_dir: &Path, ort_lib: Option<&Path>, threads: usize) -> Result<Self, TtsError> {
        let model_path = pack_dir.join("model.onnx");
        let stress_path = pack_dir.join("stress_ru.bin");
        if !model_path.is_file() {
            return Err(TtsError::MissingVoice(format!("missing {}", model_path.display())));
        }
        let dict = if stress_path.is_file() {
            StressDict::load(&stress_path).map_err(|e| TtsError::MissingVoice(e.to_string()))?
        } else {
            StressDict::new()
        };
        let manifest = load_manifest(pack_dir);
        let env = super::init_ort(ort_lib)?;
        let session = ort::session::Session::builder(env)
            .map_err(|e| TtsError::Synthesis(e.to_string()))?
            .with_intra_threads(threads.max(1))
            .map_err(|e| TtsError::Synthesis(e.to_string()))?
            .with_inter_threads(1)
            .map_err(|e| TtsError::Synthesis(e.to_string()))?
            .with_config_entry("session.intra_op.allow_spinning", "0")
            .map_err(|e| TtsError::Synthesis(e.to_string()))?
            .with_config_entry("session.inter_op.allow_spinning", "0")
            .map_err(|e| TtsError::Synthesis(e.to_string()))?
            .commit_from_file(&model_path)
            .map_err(|e| TtsError::Synthesis(e.to_string()))?;
        Ok(Self { session, dict, tokenizer: manifest.tokenizer, speaker_id: manifest.speaker_id, sample_rate: manifest.sample_rate })
    }
}

#[cfg(feature = "tts-onnx")]
impl TtsBackend for SileroBackend {
    fn synthesize(&mut self, text: &str, speed: f32) -> Result<AudioBuffer, TtsError> {
        let ids = prepare_and_encode(&self.dict, &self.tokenizer, text);
        if ids.len() < 4 {
            return Ok(AudioBuffer { samples: Vec::new(), sample_rate: self.sample_rate });
        }
        let ids_t = ort::value::Tensor::from_array(([1usize, ids.len()], ids)).map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let spk_t = ort::value::Tensor::from_array(([1usize], vec![self.speaker_id])).map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let spd_t =
            ort::value::Tensor::from_array(([1usize], vec![speed.clamp(0.5, 2.5)])).map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let outputs = self
            .session
            .run(ort::inputs![
                "input_ids" => ids_t,
                "speaker_id" => spk_t,
                "speed" => spd_t,
            ])
            .map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let (_, slice) = outputs[0].try_extract_tensor::<f32>().map_err(|e| TtsError::Synthesis(e.to_string()))?;
        Ok(AudioBuffer { samples: slice.to_vec(), sample_rate: self.sample_rate })
    }
}
