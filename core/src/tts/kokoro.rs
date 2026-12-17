//! English ONNX backend for `Kokoro-82M` INT8 (Apache-2.0) with a permissive lexicon + rule-based G2P fallback.
//!
//! Avoids GPL-3.0 `espeak-ng` completely so Forzac stays under MPL-2.0: words are looked up in `lexicon_en.bin`
//! (UTF-8 `word\tipa_phonemes` built from permissive sources like CMUdict / Misaki), with a deterministic English
//! grapheme-to-IPA fallback for out-of-vocabulary words.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

#[cfg(feature = "tts-onnx")]
use super::{AudioBuffer, TtsBackend, TtsError};

/// Kokoro-82M output sample rate.
pub const SAMPLE_RATE: u32 = 24_000;
/// Maximum phoneme sequence length accepted by Kokoro-82M (`[0, *tokens, 0]` <= 512).
pub const MAX_TOKENS: usize = 510;
/// Width of one Kokoro speaker style embedding vector (`[1, 256]`).
pub const STYLE_DIM: usize = 256;

/// Permissive English word -> IPA phoneme lexicon (`lexicon_en.bin`).
#[derive(Debug, Default, Clone)]
pub struct EnglishLexicon {
    entries: HashMap<String, String>,
}

impl EnglishLexicon {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses either official Misaki `us_gold.json` (JSON `{ "word": "ipa" }` or `{ "word": { "DEFAULT": "ipa" } }`)
    /// or tab-separated `word\tipa` lines.
    pub fn parse(content: &str) -> Self {
        let trimmed = content.trim_start();
        if trimmed.starts_with('{') {
            return Self::parse_misaki_json(trimmed);
        }
        let mut entries = HashMap::new();
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((word, ipa)) = line.split_once('\t') {
                let key = word.trim().to_ascii_lowercase();
                let first = ipa.split(',').next().unwrap_or("").trim().trim_matches('/').trim();
                if !key.is_empty() && !first.is_empty() {
                    entries.entry(key).or_insert_with(|| first.to_owned());
                }
            }
        }
        Self { entries }
    }

    /// Lightweight zero-dependency parser for Misaki's `us_gold.json` format.
    fn parse_misaki_json(json: &str) -> Self {
        let mut entries = HashMap::new();
        let mut current_obj_key: Option<String> = None;
        for line in json.lines() {
            let line = line.trim();
            if let Some(ref key) = current_obj_key {
                if line.starts_with('}') {
                    current_obj_key = None;
                } else if let Some((k, v)) = parse_json_kv(line)
                    && k == "DEFAULT"
                    && !v.is_empty()
                {
                    entries.entry(key.clone()).or_insert(v);
                }
                continue;
            }
            if let Some((k, rest)) = split_json_key(line) {
                let lower = k.to_ascii_lowercase();
                if rest.starts_with('{') {
                    current_obj_key = Some(lower);
                } else if let Some(val) = parse_json_string(rest)
                    && !val.is_empty()
                {
                    entries.entry(lower).or_insert(val);
                }
            }
        }
        Self { entries }
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let content = fs::read_to_string(path)?;
        Ok(Self::parse(&content))
    }

    /// Converts English prose into a Misaki IPA phoneme string using dictionary lookup, Misaki function-word &
    /// morphology rules (`-ed`, `-s`, `-ing`, British `-our`), and a deterministic fallback.
    pub fn phonemize(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i].is_ascii_alphabetic() {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphabetic() || matches!(chars[i], '\'' | '\u{2019}')) {
                    i += 1;
                }
                let word: String = chars[start..i].iter().map(|&c| if c == '\u{2019}' { '\'' } else { c }).collect();
                let lower = word.trim_matches('\'').to_ascii_lowercase();
                if lower.is_empty() {
                    continue;
                }
                if let Some(ipa) = self.lookup(&lower) {
                    out.push_str(&ipa);
                } else {
                    out.push_str(&fallback_english_ipa(&lower));
                }
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        out
    }

    fn lookup(&self, lower: &str) -> Option<String> {
        // High-frequency unstressed function words and honorifics (exact Misaki `en.py` forms).
        match lower {
            "a" => return Some("ɐ".to_owned()),
            "the" => return Some("ðə".to_owned()),
            "to" => return Some("tə".to_owned()),
            "of" => return Some("ʌv".to_owned()),
            "and" => return Some("ænd".to_owned()),
            "mr" => return Some("mˈɪstəɹ".to_owned()),
            "mrs" => return Some("mˈɪsəz".to_owned()),
            "ms" => return Some("mˈɪz".to_owned()),
            "dr" => return Some("dˈɑktəɹ".to_owned()),
            _ => {}
        }
        if let Some(ipa) = self.entries.get(lower) {
            return Some(ipa.clone());
        }
        // Possessive `'s`.
        if let Some(stem) = lower.strip_suffix("'s")
            && let Some(ipa) = self.lookup(stem)
        {
            return Some(append_s(ipa));
        }
        // Regular `-ed` / `-d` past tense (e.g. "lived" -> "live" + "d", "called" -> "call" + "d").
        if let Some(stem) = lower.strip_suffix("ed") {
            let base = self
                .entries
                .get(stem)
                .or_else(|| self.entries.get(&format!("{stem}e")))
                .or_else(|| stem.strip_suffix('i').and_then(|s| self.entries.get(&format!("{s}y"))))
                .or_else(|| {
                    let b = stem.as_bytes();
                    (b.len() >= 2 && b[b.len() - 1] == b[b.len() - 2]).then(|| self.entries.get(&stem[..stem.len() - 1])).flatten()
                });
            if let Some(ipa) = base {
                return Some(append_ed(ipa.clone()));
            }
        }
        // Regular `-ing` participle (e.g. "spying" -> "spy" + "ɪŋ", "craning" -> "crane" + "ɪŋ").
        if let Some(stem) = lower.strip_suffix("ing") {
            let base = self.entries.get(stem).or_else(|| self.entries.get(&format!("{stem}e"))).or_else(|| {
                let b = stem.as_bytes();
                (b.len() >= 2 && b[b.len() - 1] == b[b.len() - 2]).then(|| self.entries.get(&stem[..stem.len() - 1])).flatten()
            });
            if let Some(ipa) = base {
                return Some(format!("{ipa}ɪŋ"));
            }
        }
        // Regular plural / 3rd-person `-s` / `-es` (e.g. "neighbours" -> "neighbor" + "z").
        if let Some(stem) = lower.strip_suffix("ies")
            && let Some(ipa) = self.entries.get(&format!("{stem}y"))
        {
            return Some(append_s(ipa.clone()));
        }
        if let Some(stem) = lower.strip_suffix("es")
            && let Some(ipa) = self.entries.get(stem)
        {
            return Some(append_s(ipa.clone()));
        }
        if let Some(stem) = lower.strip_suffix('s')
            && let Some(ipa) = self.entries.get(stem)
        {
            return Some(append_s(ipa.clone()));
        }
        // British `-our` -> American `-or` (e.g. "neighbour" -> "neighbor", "neighbours" -> "neighbors").
        if lower.contains("our") {
            let us = lower.replacen("our", "or", 1);
            if us != lower {
                return self.lookup(&us);
            }
        }
        None
    }
}

fn append_s(mut ipa: String) -> String {
    match ipa.chars().last() {
        Some('s' | 'z' | 'ʃ' | 'ʒ' | 'ʧ' | 'ʤ') => ipa.push_str("ᵻz"),
        Some('p' | 't' | 'k' | 'f' | 'θ') => ipa.push('s'),
        _ => ipa.push('z'),
    }
    ipa
}

fn append_ed(mut ipa: String) -> String {
    match ipa.chars().last() {
        Some('t' | 'd') => ipa.push_str("ᵻd"),
        Some('p' | 'k' | 'f' | 's' | 'ʃ' | 'ʧ' | 'θ') => ipa.push('t'),
        _ => ipa.push('d'),
    }
    ipa
}

/// Deterministic rule-based English grapheme-to-IPA fallback for words missing from `lexicon_en.bin`.
fn split_json_key(line: &str) -> Option<(String, &str)> {
    let rest = line.strip_prefix('"')?;
    let (key, after) = parse_json_string_inner(rest)?;
    let after = after.trim_start().strip_prefix(':')?.trim_start();
    Some((key, after))
}

fn parse_json_kv(line: &str) -> Option<(String, String)> {
    let (k, rest) = split_json_key(line)?;
    let v = parse_json_string(rest)?;
    Some((k, v))
}

fn parse_json_string(s: &str) -> Option<String> {
    let rest = s.strip_prefix('"')?;
    let (val, _) = parse_json_string_inner(rest)?;
    Some(val)
}

fn parse_json_string_inner(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, &s[i + 1..])),
            '\\' => match chars.next()?.1 {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?.1);
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(c) = char::from_u32(code)
                    {
                        out.push(c);
                    }
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

fn fallback_english_ipa(word: &str) -> String {
    let bytes = word.as_bytes();
    let mut out = String::with_capacity(word.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &word[i..];
        let (phoneme, step) = if rest.starts_with("tion") {
            ("ʃən", 4)
        } else if rest.starts_with("ch") {
            ("ʧ", 2)
        } else if rest.starts_with("sh") {
            ("ʃ", 2)
        } else if rest.starts_with("th") {
            ("θ", 2)
        } else if rest.starts_with("ph") {
            ("f", 2)
        } else if rest.starts_with("ng") {
            ("ŋ", 2)
        } else if rest.starts_with("ee") || rest.starts_with("ea") {
            ("iː", 2)
        } else if rest.starts_with("oo") {
            ("uː", 2)
        } else {
            let p = match bytes[i] {
                b'a' => "æ",
                b'c' => "k",
                b'e' => "ɛ",
                b'i' => "ɪ",
                b'j' => "ʤ",
                b'o' => "ɒ",
                b'q' => "k",
                b'r' => "ɹ",
                b'u' => "ʌ",
                b'x' => "ks",
                b'y' => "j",
                other if other.is_ascii_alphabetic() => {
                    out.push(other as char);
                    i += 1;
                    continue;
                }
                _ => "",
            };
            (p, 1)
        };
        out.push_str(phoneme);
        i += step;
    }
    out
}

/// Normalises standard IPA (e.g. from `open-dict-data/ipa-dict` `en_US.txt`) to Kokoro-82M v1.0 Misaki symbols.
pub fn normalize_ipa_for_kokoro(ipa: &str) -> String {
    let mut s = ipa
        .replace("eɪ", "A")
        .replace("aɪ", "I")
        .replace("oʊ", "O")
        .replace("aʊ", "W")
        .replace("ɔɪ", "Y")
        .replace("tʃ", "ʧ")
        .replace("dʒ", "ʤ")
        .replace("ɝ", "ɜɹ")
        .replace('ɫ', "l")
        .replace('g', "ɡ");
    // Standard English IPA sometimes writes ASCII `r`; Kokoro uses `ɹ` (123).
    s = s.replace('r', "ɹ");
    s
}

/// Maps Kokoro IPA characters to the exact `onnx-community/Kokoro-82M-v1.0-ONNX` `tokenizer.json` IDs, wrapped with `0`.
pub fn encode_kokoro_ipa(ipa: &str) -> Vec<i64> {
    let norm = normalize_ipa_for_kokoro(ipa);
    let mut ids = Vec::with_capacity(norm.chars().count().min(MAX_TOKENS) + 2);
    ids.push(0);
    for ch in norm.chars() {
        if ids.len() > MAX_TOKENS {
            break;
        }
        if let Some(id) = kokoro_token_id(ch) {
            ids.push(id);
        }
    }
    ids.push(0);
    ids
}

fn kokoro_token_id(ch: char) -> Option<i64> {
    // Exact vocabulary from `onnx-community/Kokoro-82M-v1.0-ONNX/tokenizer.json`.
    let id = match ch {
        ';' => 1,
        ':' => 2,
        ',' => 3,
        '.' => 4,
        '!' => 5,
        '?' => 6,
        '—' | '–' => 9,
        '…' => 10,
        '"' => 11,
        '(' => 12,
        ')' => 13,
        '“' => 14,
        '”' => 15,
        ' ' => 16,
        '\u{0303}' => 17,
        'ʣ' => 18,
        'ʥ' => 19,
        'ʦ' => 20,
        'ʨ' => 21,
        'ᵝ' => 22,
        'ꭧ' => 23,
        'A' => 24,
        'I' => 25,
        'O' => 31,
        'Q' => 33,
        'S' => 35,
        'T' => 36,
        'W' => 39,
        'Y' => 41,
        'ᵊ' => 42,
        'a' => 43,
        'b' => 44,
        'c' => 45,
        'd' => 46,
        'e' => 47,
        'f' => 48,
        'h' => 50,
        'i' => 51,
        'j' => 52,
        'k' => 53,
        'l' => 54,
        'm' => 55,
        'n' => 56,
        'o' => 57,
        'p' => 58,
        'q' => 59,
        'r' => 60,
        's' => 61,
        't' => 62,
        'u' => 63,
        'v' => 64,
        'w' => 65,
        'x' => 66,
        'y' => 67,
        'z' => 68,
        'ɑ' => 69,
        'ɐ' => 70,
        'ɒ' => 71,
        'æ' => 72,
        'β' => 75,
        'ɔ' => 76,
        'ɕ' => 77,
        'ç' => 78,
        'ɖ' => 80,
        'ð' => 81,
        'ʤ' => 82,
        'ə' => 83,
        'ɚ' => 85,
        'ɛ' => 86,
        'ɜ' => 87,
        'ɟ' => 90,
        'ɡ' => 92,
        'ɥ' => 99,
        'ɨ' => 101,
        'ɪ' => 102,
        'ʝ' => 103,
        'ɯ' => 110,
        'ɰ' => 111,
        'ŋ' => 112,
        'ɳ' => 113,
        'ɲ' => 114,
        'ɴ' => 115,
        'ø' => 116,
        'ɸ' => 118,
        'θ' => 119,
        'œ' => 120,
        'ɹ' => 123,
        'ɾ' => 125,
        'ɻ' => 126,
        'ʁ' => 128,
        'ɽ' => 129,
        'ʂ' => 130,
        'ʃ' => 131,
        'ʈ' => 132,
        'ʧ' => 133,
        'ʊ' => 135,
        'ʋ' => 136,
        'ʌ' => 138,
        'ɣ' => 139,
        'ɤ' => 140,
        'χ' => 142,
        'ʎ' => 143,
        'ʒ' => 147,
        'ʔ' => 148,
        'ˈ' => 156,
        'ˌ' => 157,
        'ː' => 158,
        'ʰ' => 162,
        'ʲ' => 164,
        '↓' => 169,
        '→' => 171,
        '↗' => 172,
        '↘' => 173,
        'ᵻ' => 177,
        _ => return None,
    };
    Some(id)
}

/// Extracts a 256-float speaker style vector for `token_len` from a raw little-endian `voices.bin` table.
pub fn style_vector(voices_bytes: &[u8], token_len: usize) -> Vec<f32> {
    let row_bytes = STYLE_DIM * 4;
    if voices_bytes.len() < row_bytes {
        return vec![0.0; STYLE_DIM];
    }
    let rows = voices_bytes.len() / row_bytes;
    let row = token_len.min(rows - 1);
    let slice = &voices_bytes[row * row_bytes..(row + 1) * row_bytes];
    slice.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)).collect()
}

#[cfg(feature = "tts-onnx")]
pub struct KokoroBackend {
    session: ort::session::Session,
    lexicon: EnglishLexicon,
    voices: Vec<u8>,
    input_name: String,
}

#[cfg(feature = "tts-onnx")]
impl KokoroBackend {
    /// Opens a `Kokoro-82M` INT8 voice pack (`model.int8.onnx`, `voices.bin`, `lexicon_en.bin`).
    pub fn open(pack_dir: &Path, ort_lib: Option<&Path>, threads: usize) -> Result<Self, TtsError> {
        let model_path = pack_dir.join("model.int8.onnx");
        let voices_path = pack_dir.join("voices.bin");
        let lex_path = pack_dir.join("lexicon_en.bin");
        if !model_path.is_file() || !voices_path.is_file() {
            return Err(TtsError::MissingVoice(format!("missing Kokoro pack files in {}", pack_dir.display())));
        }
        let voices = fs::read(&voices_path).map_err(|e| TtsError::MissingVoice(e.to_string()))?;
        let lexicon = if lex_path.is_file() {
            EnglishLexicon::load(&lex_path).map_err(|e| TtsError::MissingVoice(e.to_string()))?
        } else {
            EnglishLexicon::new()
        };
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
        let input_name =
            if session.inputs().iter().any(|i| i.name() == "input_ids") { "input_ids".to_owned() } else { "tokens".to_owned() };
        Ok(Self { session, lexicon, voices, input_name })
    }
}

#[cfg(feature = "tts-onnx")]
impl TtsBackend for KokoroBackend {
    fn synthesize(&mut self, text: &str, speed: f32) -> Result<AudioBuffer, TtsError> {
        let ipa = self.lexicon.phonemize(text);
        let ids = encode_kokoro_ipa(&ipa);
        if ids.len() <= 2 {
            return Ok(AudioBuffer { samples: Vec::new(), sample_rate: SAMPLE_RATE });
        }
        let style = style_vector(&self.voices, ids.len().saturating_sub(2));
        let ids_tensor = ort::value::Tensor::from_array(([1usize, ids.len()], ids)).map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let style_tensor = ort::value::Tensor::from_array(([1usize, STYLE_DIM], style)).map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let speed_tensor = ort::value::Tensor::from_array(([1usize], vec![speed])).map_err(|e| TtsError::Synthesis(e.to_string()))?;

        let outputs = self
            .session
            .run(ort::inputs![
                self.input_name.as_str() => ids_tensor,
                "style" => style_tensor,
                "speed" => speed_tensor,
            ])
            .map_err(|e| TtsError::Synthesis(e.to_string()))?;
        let (_, slice) = outputs[0].try_extract_tensor::<f32>().map_err(|e| TtsError::Synthesis(e.to_string()))?;
        Ok(AudioBuffer { samples: slice.to_vec(), sample_rate: SAMPLE_RATE })
    }
}
