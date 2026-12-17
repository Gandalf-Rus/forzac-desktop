//! Russian text normalization and `+` stress placement for `Silero v5_cis_base` (MIT).
//!
//! `v5_cis_base` expects an explicit `+` immediately before the stressed vowel of each Russian word (e.g. `к+ошка`,
//! `приш+ёл`). Words with `ё` are stressed deterministically; multi-syllable words are looked up in an open-source
//! stress dictionary (`stress_ru.bin` inside the `ru` voice pack), with a deterministic fallback for out-of-vocabulary
//! words and basic expansion of numbers and common abbreviations.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

const YO_FLAG: u8 = 0x80;
const IDX_MASK: u8 = 0x7F;

/// Compact Russian stress dictionary mapping lowercased unstressed word -> stressed vowel char index (plus bit `0x80`
/// when `е` at that index should be restored to `ё`).
#[derive(Debug, Default, Clone)]
pub struct StressDict {
    entries: HashMap<String, u8>,
}

impl StressDict {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses a UTF-8 stress dictionary where each non-empty line is a stressed Russian word with `+` before the
    /// stressed vowel (e.g. `к+ошка`, `приш+ёл`). Lines starting with `#` are ignored. Words containing `ё` are also
    /// indexed under their `е` spelling so books printed without `ё` get automatic `ё` restoration.
    pub fn parse(content: &str) -> Self {
        let mut entries = HashMap::new();
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((plain, idx)) = parse_stressed_word(line)
                && idx <= IDX_MASK as usize
            {
                let idx_u8 = idx as u8;
                if plain.contains('ё') {
                    let without_yo = plain.replace('ё', "е");
                    entries.entry(without_yo).or_insert(idx_u8 | YO_FLAG);
                }
                entries.entry(plain).or_insert(idx_u8);
            }
        }
        Self { entries }
    }

    /// Loads `stress_ru.bin` from disk (auto-detecting gzip compression or plain UTF-8 text).
    pub fn load(path: &Path) -> io::Result<Self> {
        let raw = fs::read(path)?;
        let content = if raw.starts_with(&[0x1f, 0x8b]) {
            let mut dec = flate2::read::GzDecoder::new(raw.as_slice());
            let mut s = String::new();
            dec.read_to_string(&mut s)?;
            s
        } else {
            String::from_utf8(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        };
        Ok(Self::parse(&content))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Normalizes Russian text (abbreviations, numbers) and inserts `+` stress markers for `Silero v5_cis_base`.
    pub fn prepare(&self, text: &str) -> String {
        let expanded = expand_abbreviations(text);
        let mut out = String::with_capacity(expanded.len() + expanded.len() / 5);
        let chars: Vec<char> = expanded.chars().collect();
        let mut i = 0usize;

        while i < chars.len() {
            let c = chars[i];
            if c.is_ascii_digit() {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                let digits: String = chars[start..i].iter().collect();
                if let Ok(n) = digits.parse::<u64>()
                    && n <= 999_999
                {
                    let words = number_to_russian(n);
                    out.push_str(&self.stress_sentence_words(&words));
                } else {
                    out.push_str(&digits);
                }
            } else if is_cyrillic_or_plus(c) {
                let start = i;
                while i < chars.len() && is_cyrillic_or_plus(chars[i]) {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                out.push_str(&self.stress_word(&word));
            } else {
                out.push(c);
                i += 1;
            }
        }
        out
    }

    fn stress_sentence_words(&self, phrase: &str) -> String {
        phrase.split(' ').map(|w| self.stress_word(w)).collect::<Vec<_>>().join(" ")
    }

    /// Inserts `+` before the stressed vowel of a single Cyrillic word (preserving original casing).
    pub fn stress_word(&self, word: &str) -> String {
        if word.contains('+') {
            return word.to_owned();
        }
        let chars: Vec<char> = word.chars().collect();
        let vowels: Vec<usize> = chars.iter().enumerate().filter_map(|(i, &c)| is_ru_vowel(c).then_some(i)).collect();
        if vowels.is_empty() {
            return word.to_owned();
        }

        // 1. `ё`/`Ё` is always stressed in Russian.
        if let Some(yo_idx) = chars.iter().position(|&c| matches!(c, 'ё' | 'Ё')) {
            return insert_plus(&chars, yo_idx);
        }

        let lower = word.to_lowercase();

        // 2. Single-syllable words: leave unstressed proclitic/enclitic particles unstressed, stress content words.
        if vowels.len() == 1 {
            if is_unstressed_particle(&lower) {
                return word.to_owned();
            }
            return insert_plus(&chars, vowels[0]);
        }

        // 3. Dictionary lookup (including automatic `е -> ё` restoration when flagged).
        if let Some(&packed) = self.entries.get(&lower) {
            let idx = (packed & IDX_MASK) as usize;
            if idx < chars.len() && is_ru_vowel(chars[idx]) {
                if packed & YO_FLAG != 0 && matches!(chars[idx], 'е' | 'Е') {
                    let mut restored = chars;
                    restored[idx] = if restored[idx] == 'Е' { 'Ё' } else { 'ё' };
                    return insert_plus(&restored, idx);
                }
                return insert_plus(&chars, idx);
            }
        }

        // 4. Out-of-vocabulary fallback: penultimate vowel (natural Russian stem default).
        let fallback = vowels[vowels.len().saturating_sub(2)];
        insert_plus(&chars, fallback)
    }
}

fn parse_stressed_word(s: &str) -> Option<(String, usize)> {
    let plus_pos = s.find('+')?;
    let mut plain = String::with_capacity(s.len() - 1);
    let mut stress_char_idx = None;
    let mut char_idx = 0usize;
    for (byte_pos, ch) in s.char_indices() {
        if byte_pos == plus_pos {
            stress_char_idx = Some(char_idx);
            continue;
        }
        if ch == '+' {
            continue;
        }
        for lc in ch.to_lowercase() {
            plain.push(lc);
            char_idx += 1;
        }
    }
    let idx = stress_char_idx?;
    (idx < char_idx).then_some((plain, idx))
}

fn insert_plus(chars: &[char], vowel_idx: usize) -> String {
    let mut out = String::with_capacity(chars.len() * 2 + 1);
    for (i, &c) in chars.iter().enumerate() {
        if i == vowel_idx {
            out.push('+');
        }
        out.push(c);
    }
    out
}

fn is_ru_vowel(c: char) -> bool {
    matches!(c, 'а' | 'е' | 'ё' | 'и' | 'о' | 'у' | 'ы' | 'э' | 'ю' | 'я' | 'А' | 'Е' | 'Ё' | 'И' | 'О' | 'У' | 'Ы' | 'Э' | 'Ю' | 'Я')
}

fn is_cyrillic_or_plus(c: char) -> bool {
    c == '+' || ('\u{0400}'..='\u{04FF}').contains(&c)
}

fn is_unstressed_particle(lower: &str) -> bool {
    matches!(
        lower,
        "а" | "и"
            | "о"
            | "у"
            | "в"
            | "к"
            | "с"
            | "во"
            | "со"
            | "ко"
            | "об"
            | "от"
            | "до"
            | "из"
            | "за"
            | "на"
            | "по"
            | "не"
            | "ни"
            | "но"
            | "же"
            | "ли"
            | "бы"
            | "да"
            | "ну"
            | "то"
    )
}

fn expand_abbreviations(text: &str) -> String {
    let mut s = text.to_owned();
    for (abbr, full) in [
        ("т. е.", "то есть"),
        ("т. д.", "так далее"),
        ("т. п.", "тому подобное"),
        ("т.е.", "то есть"),
        ("т.д.", "так далее"),
        ("т.п.", "тому подобное"),
        ("и др.", "и другие"),
        ("и пр.", "и прочее"),
        ("см. стр.", "смотри страницу"),
        ("стр.", "страница"),
        ("рис.", "рисунок"),
    ] {
        if s.contains(abbr) {
            s = s.replace(abbr, full);
        }
    }
    s
}

/// Converts a non-negative integer `0..=999_999` into cardinal Russian words.
pub fn number_to_russian(n: u64) -> String {
    if n == 0 {
        return "ноль".to_owned();
    }
    let mut parts = Vec::new();
    let thousands = (n / 1000) as usize;
    let rest = (n % 1000) as usize;

    if thousands > 0 {
        push_triplet(thousands, true, &mut parts);
        let unit = match (thousands % 10, thousands % 100) {
            (1, h) if h != 11 => "тысяча",
            (2..=4, h) if !(12..=14).contains(&h) => "тысячи",
            _ => "тысяч",
        };
        parts.push(unit);
    }
    if rest > 0 {
        push_triplet(rest, false, &mut parts);
    }
    parts.join(" ")
}

fn push_triplet(n: usize, feminine: bool, out: &mut Vec<&'static str>) {
    const HUNDREDS: [&str; 10] = ["", "сто", "двести", "триста", "четыреста", "пятьсот", "шестьсот", "семьсот", "восемьсот", "девятьсот"];
    const TENS: [&str; 10] = ["", "", "двадцать", "тридцать", "сорок", "пятьдесят", "шестьдесят", "семьдесят", "восемьдесят", "девяносто"];
    const TEENS: [&str; 10] = [
        "десять",
        "одиннадцать",
        "двенадцать",
        "тринадцать",
        "четырнадцать",
        "пятнадцать",
        "шестнадцать",
        "семнадцать",
        "восемнадцать",
        "девятнадцать",
    ];
    const ONES_M: [&str; 10] = ["", "один", "два", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять"];
    const ONES_F: [&str; 10] = ["", "одна", "две", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять"];

    let h = n / 100;
    let t = (n % 100) / 10;
    let o = n % 10;
    if h > 0 {
        out.push(HUNDREDS[h]);
    }
    if t == 1 {
        out.push(TEENS[o]);
    } else {
        if t > 1 {
            out.push(TENS[t]);
        }
        if o > 0 {
            out.push(if feminine { ONES_F[o] } else { ONES_M[o] });
        }
    }
}
