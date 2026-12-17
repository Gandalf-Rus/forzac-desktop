use std::sync::Arc;

use super::*;
use crate::model::{Block, Book, Chapter, Kind, Locator, Style, StyleRange, StyledText, Table, TableCell};

fn plain(s: &str) -> StyledText {
    StyledText { text: s.to_owned(), styles: Vec::new() }
}

fn sample_book(lang: &str, chapters: Vec<Chapter>) -> Book {
    Book { language: Some(lang.to_owned()), chapters, ..Book::default() }
}

struct MockBackend {
    calls: Vec<(String, f32)>,
}

impl MockBackend {
    fn new() -> Self {
        Self { calls: Vec::new() }
    }
}

impl TtsBackend for MockBackend {
    fn synthesize(&mut self, text: &str, speed: f32) -> Result<AudioBuffer, TtsError> {
        self.calls.push((text.to_owned(), speed));
        Ok(AudioBuffer { samples: vec![0.1; 240], sample_rate: 24_000 })
    }
}

#[test]
fn splits_sentences_with_exact_locators_and_strips_notes_and_soft_hyphens() {
    let raw = "Пер\u{AD}вое пред\u{AD}ложение[1]. Второе? «Третье!»";
    let note_start = raw.find("[1]").unwrap();
    let styled = StyledText {
        text: raw.to_owned(),
        styles: vec![StyleRange { start: note_start, end: note_start + 3, style: Style::NoteRef, target: Some("n1".into()) }],
    };
    let book = sample_book("ru", vec![Chapter { title: None, blocks: vec![Block::Paragraph { text: styled, kind: Kind::Body }] }]);
    let utts = chapter_utterances(&book, 0);
    let texts: Vec<&str> = utts.iter().map(|u| u.text.as_str()).collect();
    assert_eq!(texts, vec!["Первое предложение.", "Второе?", "«Третье!»"]);

    // Verify exact Locator byte offsets back into the original string.
    assert_eq!(utts[0].start, Locator { chapter: 0, block: 0, offset: 0 });
    assert_eq!(utts[0].end, Locator { chapter: 0, block: 0, offset: note_start + 4 });
    assert_eq!(utts[1].start.offset, raw.find("Второе").unwrap());
    assert_eq!(utts[2].start.offset, raw.find("«Третье!»").unwrap());
    assert_eq!(utts[2].end.offset, raw.len());
}

#[test]
fn respects_abbreviations_and_initials() {
    let en = sample_book(
        "en",
        vec![Chapter {
            title: None,
            blocks: vec![Block::Paragraph { text: plain("Dr. J. R. R. Tolkien wrote a book. Mr. Smith read it."), kind: Kind::Body }],
        }],
    );
    let utts = chapter_utterances(&en, 0);
    assert_eq!(utts.len(), 2);
    assert_eq!(utts[0].text, "Dr. J. R. R. Tolkien wrote a book.");
    assert_eq!(utts[1].text, "Mr. Smith read it.");

    let ru = sample_book(
        "ru",
        vec![Chapter {
            title: None,
            blocks: vec![Block::Paragraph {
                text: plain("А. С. Пушкин родился в 1799 г. в Москве. См. стр. 42."), kind: Kind::Body
            }],
        }],
    );
    let ru_utts = chapter_utterances(&ru, 0);
    assert_eq!(ru_utts.len(), 2);
    assert_eq!(ru_utts[0].text, "А. С. Пушкин родился в 1799 г. в Москве.");
    assert_eq!(ru_utts[1].text, "См. стр. 42.");
}

#[test]
fn announces_non_prose_blocks_once_in_book_language() {
    let table = Arc::new(Table {
        rows: vec![
            vec![TableCell { text: plain("H1"), header: true, col_span: 1 }],
            vec![TableCell { text: plain("V1"), header: false, col_span: 1 }],
        ],
    });
    let blocks = vec![
        Block::Heading { text: plain("Глава 1"), level: 1 },
        Block::TableRow { table: Arc::clone(&table), row: 0 },
        Block::TableRow { table, row: 1 },
        Block::Paragraph { text: plain("fn main() {}"), kind: Kind::Code },
        Block::Formula { key: "f1".into() },
        Block::Image { id: "img1".into() },
        Block::EmptyLine,
        Block::Paragraph { text: plain("• Пункт списка."), kind: Kind::ListItem(0) },
    ];
    let book = sample_book("ru", vec![Chapter { title: None, blocks }]);
    let utts = chapter_utterances(&book, 0);
    let summary: Vec<(&str, UtteranceKind)> = utts.iter().map(|u| (u.text.as_str(), u.kind)).collect();
    assert_eq!(
        summary,
        vec![
            ("Глава 1", UtteranceKind::Text),
            ("Таблица", UtteranceKind::Announcement),
            ("Код", UtteranceKind::Announcement),
            ("Формула", UtteranceKind::Announcement),
            ("Иллюстрация", UtteranceKind::Announcement),
            ("Пункт списка.", UtteranceKind::Text),
        ]
    );
}

#[test]
fn engine_lookahead_step_speed_and_cross_chapter_flow() {
    let book = sample_book(
        "en",
        vec![
            Chapter { title: None, blocks: vec![Block::Paragraph { text: plain("One. Two."), kind: Kind::Body }] },
            Chapter { title: None, blocks: vec![Block::EmptyLine] },
            Chapter { title: None, blocks: vec![Block::Paragraph { text: plain("Three."), kind: Kind::Body }] },
        ],
    );
    let mut engine = TtsEngine::default();
    let mut backend = MockBackend::new();

    assert!(engine.start(&book, Locator::default()));
    assert_eq!(engine.state(), PlaybackState::Playing);
    assert_eq!(engine.current().unwrap().text, "One.");

    // Synthesise current + prefetch next.
    let first = engine.synthesise_current(&book, &mut backend).unwrap().unwrap();
    assert_eq!(first.utterance.text, "One.");
    assert!(engine.prefetch_next(&book, &mut backend).unwrap());
    assert_eq!(backend.calls.len(), 2);

    // Advance uses prefetched audio without calling backend again.
    engine.advance(&book);
    let second = engine.synthesise_current(&book, &mut backend).unwrap().unwrap();
    assert_eq!(second.utterance.text, "Two.");
    assert_eq!(backend.calls.len(), 2, "reused lookahead chunk");

    // Prefetch crosses empty chapter 1 into chapter 2.
    assert!(engine.prefetch_next(&book, &mut backend).unwrap());
    assert_eq!(backend.calls.len(), 3);

    // Changing speed invalidates lookahead.
    engine.set_speed_index(2); // 1.25x
    engine.advance(&book);
    let third = engine.synthesise_current(&book, &mut backend).unwrap().unwrap();
    assert_eq!(third.utterance.text, "Three.");
    assert_eq!(backend.calls.last().unwrap().1, 1.25);

    // Step backward across empty chapter back to "Two.".
    assert_eq!(engine.step(&book, -1).unwrap().text, "Two.");

    // Advance past end stops engine.
    assert!(engine.advance(&book).is_some());
    assert!(engine.advance(&book).is_none());
    assert_eq!(engine.state(), PlaybackState::Stopped);
}

#[test]
fn engine_rejects_pdf_and_picture_books() {
    let pdf = Book { pdf: Some(10), ..Book::default() };
    let mut engine = TtsEngine::default();
    assert!(!engine.start(&pdf, Locator::default()));
    assert_eq!(engine.state(), PlaybackState::Stopped);
}

#[test]
fn voice_pack_lookup_install_check_and_sha256() {
    let ru = pack_for("ru-RU").unwrap();
    assert_eq!(ru.engine, VoiceEngine::SileroV5Cis);
    let en = pack_for("EN_us").unwrap();
    assert_eq!(en.engine, VoiceEngine::Kokoro82mInt8);
    assert!(pack_for("ja").is_none());

    let dir = std::env::temp_dir().join(format!("forzac-tts-voices-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!is_installed(&dir, ru));

    let ru_dir = pack_dir(&dir, "ru");
    std::fs::create_dir_all(&ru_dir).unwrap();
    for f in ru.required_files {
        std::fs::write(ru_dir.join(f), b"test").unwrap();
    }
    assert!(is_installed(&dir, ru));

    let archive = dir.join("pack.tar.gz");
    std::fs::write(&archive, b"hello").unwrap();
    let expected = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    assert_eq!(file_sha256(&archive).unwrap(), expected);
    assert!(verify_sha256(&archive, expected).unwrap());
    assert!(!verify_sha256(&archive, "0000").unwrap());
    assert!(!verify_sha256(&archive, "").unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn russian_stress_dictionary_rules_and_numbers() {
    let dict = stress_ru::StressDict::parse("# comment\nк+ошка\nмолок+о\nприв+ет\nстр+аница\n");
    assert_eq!(dict.len(), 4);
    assert_eq!(dict.stress_word("кошка"), "к+ошка");
    assert_eq!(dict.stress_word("Молоко"), "Молок+о", "preserves original capitalisation");
    assert_eq!(dict.stress_word("пришёл"), "приш+ёл", "ё is always stressed");
    assert_eq!(dict.stress_word("ёлка"), "+ёлка");
    assert_eq!(dict.stress_word("дом"), "д+ом", "single-syllable content word");
    assert_eq!(dict.stress_word("в"), "в", "no vowel");
    assert_eq!(dict.stress_word("на"), "на", "unstressed preposition");
    assert_eq!(dict.stress_word("з+амок"), "з+амок", "keeps explicit stress");
    assert_eq!(dict.stress_word("абракадабра"), "абракад+абра", "OOV penultimate vowel fallback");

    assert_eq!(stress_ru::number_to_russian(0), "ноль");
    assert_eq!(stress_ru::number_to_russian(42), "сорок два");
    assert_eq!(stress_ru::number_to_russian(1799), "одна тысяча семьсот девяносто девять");
    assert_eq!(stress_ru::number_to_russian(2026), "две тысячи двадцать шесть");

    let prepared = dict.prepare("Привет, кошка! См. стр. 42, т. е. молоко.");
    assert!(prepared.contains("Прив+ет"));
    assert!(prepared.contains("к+ошка"));
    assert!(prepared.contains("молок+о"));
    assert!(prepared.contains("то"));
    assert!(!prepared.contains("42"));
}

#[test]
fn silero_tokenizer_and_speed_resampling() {
    let dict = stress_ru::StressDict::parse("прив+ет\n");
    let tok = silero::SileroTokenizer::from_symbols(silero::DEFAULT_SYMBOLS);
    let ids = silero::prepare_and_encode(&dict, &tok, "Привет!");
    assert_eq!(*ids.first().unwrap(), 0);
    assert_eq!(*ids.last().unwrap(), 0);
    assert!(ids.len() > 4);

    let pcm = vec![0.0, 0.25, 0.5, 0.75, 1.0, 0.75, 0.5, 0.25];
    assert_eq!(silero::resample_speed(&pcm, 1.0), pcm);
    assert_eq!(silero::resample_speed(&pcm, 2.0).len(), 4);
    assert_eq!(silero::resample_speed(&pcm, 0.8).len(), 10);
}

#[test]
fn kokoro_lexicon_ipa_tokens_and_style_vector() {
    let lex = kokoro::EnglishLexicon::parse("hello\thəˈloʊ\nworld\twˈɜːld\n");
    let ipa = lex.phonemize("Hello, world! Station.");
    assert!(ipa.contains("həˈloʊ"));
    assert!(ipa.contains("ʃən"), "OOV rule fallback handles -tion");

    let misaki =
        kokoro::EnglishLexicon::parse("{\n  \"the\": \"ðə\",\n  \"read\": {\n    \"DEFAULT\": \"ɹˈid\",\n    \"VBD\": \"ɹˈɛd\"\n  }\n}\n");
    assert_eq!(misaki.phonemize("The read"), "ðə ɹˈid");

    let ids = kokoro::encode_kokoro_ipa(&ipa);
    assert_eq!(*ids.first().unwrap(), 0);
    assert_eq!(*ids.last().unwrap(), 0);
    assert!(ids.len() > 6);

    let mut voices = Vec::new();
    for row in 0..3 {
        for _ in 0..kokoro::STYLE_DIM {
            voices.extend_from_slice(&(row as f32).to_le_bytes());
        }
    }
    let s1 = kokoro::style_vector(&voices, 1);
    assert_eq!(s1.len(), kokoro::STYLE_DIM);
    assert_eq!(s1[0], 1.0);
    let s_clamped = kokoro::style_vector(&voices, 99);
    assert_eq!(s_clamped[0], 2.0);
}

#[test]
fn wsola_scales_duration_and_preserves_pitch() {
    let sr = 24_000u32;
    let freq = 200.0f32;
    // 0.5 s of 200 Hz sine wave (100 cycles).
    let pcm: Vec<f32> = (0..12_000).map(|i| (std::f32::consts::TAU * freq * i as f32 / sr as f32).sin()).collect();

    assert_eq!(time_stretch_wsola(&pcm, sr, 1.0), pcm);

    let faster = time_stretch_wsola(&pcm, sr, 1.5);
    assert_eq!(faster.len(), 8_000);
    // Count upward zero crossings in the middle 50% to verify pitch stays ~200 Hz (~33 cycles in 0.167 s).
    let mid = &faster[2000..6000];
    let crossings = mid.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    let measured_hz = crossings as f32 / (mid.len() as f32 / sr as f32);
    assert!((measured_hz - freq).abs() < 15.0, "expected ~{freq} Hz, got {measured_hz} Hz");

    let slower = time_stretch_wsola(&pcm, sr, 0.8);
    assert_eq!(slower.len(), 15_000);
}
