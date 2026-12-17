//! Extracting speakable sentences from a [`Book`] with exact [`Locator`] spans.
//!
//! Prose blocks (paragraphs, headings, citations, epigraphs, verse, list items) are split into sentences with inline
//! footnote markers (`Style::NoteRef`) and soft hyphens stripped. Non-prose blocks (tables, code blocks, display
//! formulas, images) emit a single localized announcement and advance past the block.

use crate::i18n::{Language, tr_in};
use crate::math::PLACEHOLDER;
use crate::model::{Block, Book, Kind, Locator, Style, StyledText};

/// What kind of narration unit an [`Utterance`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtteranceKind {
    /// A sentence (or fragment) of prose or heading text.
    Text,
    /// A short localized announcement for a non-prose block (table, code, formula, image).
    Announcement,
}

/// One speakable unit with its exact byte range in the book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utterance {
    pub start: Locator,
    pub end: Locator,
    pub text: String,
    pub kind: UtteranceKind,
}

/// Normalised language code (`"ru"`, `"en"`, …) for voice selection from [`Book::language`].
pub fn book_language(book: &Book) -> String {
    book.language
        .as_deref()
        .and_then(|l| l.split(['-', '_']).next())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "en".to_owned())
}

/// Interface language used for non-prose announcements, matching the book's language when supported.
pub fn announcement_language(book_lang: &str) -> Language {
    if book_lang == "ru" { Language::Russian } else { Language::English }
}

/// All speakable utterances in `chapter` of `book`, in reading order.
pub fn chapter_utterances(book: &Book, chapter: usize) -> Vec<Utterance> {
    let Some(ch) = book.chapters.get(chapter) else { return Vec::new() };
    let ann_lang = announcement_language(&book_language(book));
    let tr = |english| tr_in(ann_lang, english);
    let mut out = Vec::new();
    for (block_idx, block) in ch.blocks.iter().enumerate() {
        let loc = |offset| Locator { chapter, block: block_idx, offset };
        match block {
            Block::EmptyLine => {}
            Block::Heading { text, .. } => split_styled(text, chapter, block_idx, false, &mut out),
            Block::Paragraph { text, kind } => {
                if *kind == Kind::Code {
                    out.push(Utterance {
                        start: loc(0),
                        end: loc(text.text.len()),
                        text: tr("Code").to_owned(),
                        kind: UtteranceKind::Announcement,
                    });
                } else {
                    let is_list = matches!(kind, Kind::ListItem(_));
                    split_styled(text, chapter, block_idx, is_list, &mut out);
                }
            }
            Block::TableRow { table, row } => {
                if *row == 0 {
                    let end_offset = block.text_len();
                    // Span the table's first row so highlighting marks the table top cleanly.
                    let _ = table;
                    out.push(Utterance {
                        start: loc(0),
                        end: loc(end_offset),
                        text: tr("Table").to_owned(),
                        kind: UtteranceKind::Announcement,
                    });
                }
            }
            Block::Formula { .. } => {
                out.push(Utterance { start: loc(0), end: loc(0), text: tr("Formula").to_owned(), kind: UtteranceKind::Announcement });
            }
            Block::Image { .. } => {
                out.push(Utterance { start: loc(0), end: loc(0), text: tr("Image").to_owned(), kind: UtteranceKind::Announcement });
            }
        }
    }
    out
}

/// Index of the utterance containing `at`, or the first utterance starting at or after `at`.
pub fn utterance_at(utterances: &[Utterance], at: Locator) -> Option<usize> {
    utterances.iter().position(|u| at >= u.start && at < u.end).or_else(|| utterances.iter().position(|u| u.start >= at))
}

/// Cleans `styled` (dropping note markers, soft hyphens, and formula placeholders) while recording each output
/// character's byte span in `styled.text`, then splits it into sentences.
fn split_styled(styled: &StyledText, chapter: usize, block: usize, strip_list_bullet: bool, out: &mut Vec<Utterance>) {
    let raw = styled.text.as_str();
    if raw.is_empty() {
        return;
    }

    let note_ranges: Vec<(usize, usize)> = styled.styles.iter().filter(|s| s.style == Style::NoteRef).map(|s| (s.start, s.end)).collect();

    // Optionally skip decorative Markdown list bullet ("• ", "☐ ", "☑ ") at the start of a list item.
    let start_byte = if strip_list_bullet {
        ["• ", "☐ ", "☑ "].iter().find_map(|p| raw.starts_with(p).then_some(p.len())).unwrap_or(0)
    } else {
        0
    };

    // Build cleaned string plus original byte start/end for every char in `clean`.
    let mut clean = String::with_capacity(raw.len());
    let mut map: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    let mut prev_space = false;

    for (i, ch) in raw[start_byte..].char_indices() {
        let orig_start = start_byte + i;
        let orig_end = orig_start + ch.len_utf8();
        if note_ranges.iter().any(|&(s, e)| orig_start >= s && orig_start < e) {
            continue;
        }
        if ch == '\u{AD}' || ch == PLACEHOLDER {
            continue;
        }
        let mapped = match ch {
            '\u{A0}' | '\t' | '\n' | '\r' => ' ',
            c => c,
        };
        if mapped == ' ' {
            if prev_space || clean.is_empty() {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        clean.push(mapped);
        map.push((orig_start, orig_end));
    }

    while clean.ends_with(' ') {
        clean.pop();
        map.pop();
    }
    if clean.is_empty() {
        return;
    }

    let chars: Vec<(usize, char)> = clean.char_indices().collect();
    let mut seg_start_idx = 0usize;
    let mut idx = 0usize;

    while idx < chars.len() {
        let (byte_pos, ch) = chars[idx];
        if is_sentence_end(ch) {
            // Consume repeated terminal punctuation (e.g. "...", "?!").
            let mut end_idx = idx;
            while end_idx + 1 < chars.len() && is_sentence_end(chars[end_idx + 1].1) {
                end_idx += 1;
            }
            // Consume closing quotes / brackets attached to the sentence end.
            while end_idx + 1 < chars.len() && is_closing_punct(chars[end_idx + 1].1) {
                end_idx += 1;
            }

            let at_end = end_idx + 1 >= chars.len();
            let followed_by_space = !at_end && chars[end_idx + 1].1.is_whitespace();
            let is_period = ch == '.' && end_idx == idx;

            if (at_end || followed_by_space) && !(is_period && is_non_breaking_period(&clean, byte_pos)) {
                push_segment(&clean, &chars, &map, seg_start_idx, end_idx, chapter, block, out);
                idx = end_idx + 1;
                while idx < chars.len() && chars[idx].1.is_whitespace() {
                    idx += 1;
                }
                seg_start_idx = idx;
                continue;
            }
            idx = end_idx + 1;
            continue;
        }
        idx += 1;
    }

    if seg_start_idx < chars.len() {
        push_segment(&clean, &chars, &map, seg_start_idx, chars.len() - 1, chapter, block, out);
    }
}

/// Soft target length (in characters) before a long sentence is split at clause punctuation (`;`, `:`, `—`, `,`)
/// so Kokoro's quadratic attention never stalls the lookahead buffer on long sentences.
const MAX_CLAUSE_CHARS: usize = 130;

#[allow(clippy::too_many_arguments)]
fn push_segment(
    clean: &str,
    chars: &[(usize, char)],
    map: &[(usize, usize)],
    mut start_idx: usize,
    mut end_idx: usize,
    chapter: usize,
    block: usize,
    out: &mut Vec<Utterance>,
) {
    while start_idx <= end_idx && chars[start_idx].1.is_whitespace() {
        start_idx += 1;
    }
    while end_idx > start_idx && chars[end_idx].1.is_whitespace() {
        end_idx -= 1;
    }
    if start_idx > end_idx {
        return;
    }
    if end_idx - start_idx + 1 > MAX_CLAUSE_CHARS {
        let mid = start_idx + (end_idx - start_idx) / 2;
        let split = (start_idx + 30..end_idx.saturating_sub(20))
            .filter(|&i| matches!(chars[i].1, ';' | ':' | '—' | ',') && chars.get(i + 1).is_some_and(|c| c.1.is_whitespace()))
            .min_by_key(|&i| i.abs_diff(mid));
        if let Some(at) = split {
            push_segment(clean, chars, map, start_idx, at, chapter, block, out);
            push_segment(clean, chars, map, at + 1, end_idx, chapter, block, out);
            return;
        }
    }
    let byte_start = chars[start_idx].0;
    let byte_end = chars[end_idx].0 + chars[end_idx].1.len_utf8();
    let text = clean[byte_start..byte_end].trim();
    if !text.chars().any(|c| c.is_alphanumeric()) {
        return;
    }
    out.push(Utterance {
        start: Locator { chapter, block, offset: map[start_idx].0 },
        end: Locator { chapter, block, offset: map[end_idx].1 },
        text: text.to_owned(),
        kind: UtteranceKind::Text,
    });
}

fn is_sentence_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…')
}

fn is_closing_punct(c: char) -> bool {
    matches!(c, '"' | '\'' | '»' | '”' | '’' | ')' | ']' | '}')
}

/// True when the `.` at `dot_byte` in `text` is an abbreviation, initial, or decimal number rather than a sentence end.
fn is_non_breaking_period(text: &str, dot_byte: usize) -> bool {
    let before = &text[..dot_byte];
    let after = &text[dot_byte + 1..];

    // Decimal number (e.g. "3.14") — no space after, already filtered, but guard anyway.
    if before.chars().next_back().is_some_and(|c| c.is_ascii_digit()) && after.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return true;
    }

    // Extract the word immediately preceding the period.
    let word = before.rsplit(|c: char| !c.is_alphabetic()).next().unwrap_or("");
    if word.is_empty() {
        return false;
    }

    // Single-letter initial (e.g. "А. С. Пушкин", "J. R. R. Tolkien", "т. е.", "г. Москва").
    if word.chars().count() == 1 {
        return true;
    }

    let lower = word.to_lowercase();
    const ABBREVIATIONS: &[&str] = &[
        // English
        "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "vs", "etc", "fig", "no", "vol", "pp", "ed", "inc", "ltd", // Russian
        "гг", "см", "стр", "рис", "табл", "др", "пр", "руб", "коп", "ул", "кв", "обл", "им", "тыс", "млн", "млрд",
    ];
    ABBREVIATIONS.contains(&lower.as_str())
}
