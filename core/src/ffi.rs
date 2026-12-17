//! C ABI for the macOS shell (Swift): plain functions over a document, the reading state and the settings.
//!
//! A document owns the book, the typesetter and the layouts of the chapters typeset for the current style (the current
//! one and a few around it, for "Scroll"). Pointers in a [`ForzacPage`] stay valid until the next call on the same
//! document; strings and lists a function returns stay valid as long as the function says.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::fonts::{self, Family, FontId, FontSource};
use crate::hyphen::Hyphenator;
use crate::layout::{
    BookPages, ChapterLayout, CountControl, PageContent, PageStyle, Rect, TableView, Target, Typesetter, end_page, layout_note,
    layout_preview, layout_table, paginate,
};
use crate::model::{Block, Book, LinkTarget, Locator};
use crate::settings::{Align, Margins, Setting, Settings, Sizes, Spacing, TEXT_SIZES, THEMES, Turning};

#[repr(C)]
pub struct ForzacRun {
    /// Font id: 0–3 the bundled faces (regular, italic, bold, bold italic), later ids other families and fallbacks.
    pub font: u16,
    /// 0 text, 1 link, 2 secondary.
    pub ink: u8,
    pub size: f32,
    pub count: u32,
    pub glyphs: *const u16,
    /// `count` pairs of x, y: glyph origins on the baseline, y down, in logical pixels.
    pub positions: *const f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl From<Rect> for ForzacRect {
    fn from(r: Rect) -> Self {
        ForzacRect { x: r.x, y: r.y, w: r.w, h: r.h }
    }
}

/// An image: the file's bytes (owned by the document, the same pointer for the same image) and where to draw it.
#[repr(C)]
pub struct ForzacImage {
    pub bytes: *const u8,
    pub len: usize,
    pub rect: ForzacRect,
}

/// A table rule; `strength` 1 light, 2 medium, 3 heavy.
#[repr(C)]
pub struct ForzacRule {
    pub rect: ForzacRect,
    pub strength: u8,
}

/// A line through struck-out text, in an ink (0 text, 1 link, 2 secondary), or a list task's box (`shape` 1, 2 with a
/// check mark; 0 a filled rectangle).
#[repr(C)]
pub struct ForzacStroke {
    pub rect: ForzacRect,
    pub ink: u8,
    pub shape: u8,
}

/// A note marker (`kind` 0, `target` the note id), a link (`kind` 1, `target` the link key), an image that opens in the
/// view (`kind` 2, `target` the image id) or a table (`kind` 3, `at` its first row, `target` empty).
#[repr(C)]
pub struct ForzacArea {
    pub rect: ForzacRect,
    pub kind: u8,
    pub target: *const c_char,
    pub at: ForzacLocator,
}

/// A polyline of a formula (a root sign, a stretched fence): `count` points, x and y in turn.
#[repr(C)]
pub struct ForzacPath {
    pub points: *const f32,
    pub count: u32,
    pub width: f32,
    /// 0 text, 1 link, 2 secondary.
    pub ink: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacPage {
    pub runs: *const ForzacRun,
    pub run_count: u32,
    pub images: *const ForzacImage,
    pub image_count: u32,
    pub rules: *const ForzacRule,
    pub rule_count: u32,
    pub areas: *const ForzacArea,
    pub area_count: u32,
    pub strokes: *const ForzacStroke,
    pub stroke_count: u32,
    pub paths: *const ForzacPath,
    pub path_count: u32,
}

/// Reading position: chapter, block, byte offset in the block. Pages are derived from it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacLocator {
    pub chapter: u32,
    pub block: u32,
    pub offset: u32,
}

impl From<Locator> for ForzacLocator {
    fn from(l: Locator) -> Self {
        ForzacLocator { chapter: l.chapter as u32, block: l.block as u32, offset: l.offset as u32 }
    }
}

impl From<ForzacLocator> for Locator {
    fn from(l: ForzacLocator) -> Self {
        Locator { chapter: l.chapter as usize, block: l.block as usize, offset: l.offset as usize }
    }
}

/// The reader's settings as indices into the presets (`settings`): `theme` −1 follows the system's light or dark.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacSettings {
    pub theme: i32,
    pub size: u32,
    pub family: u32,
    pub spacing: u32,
    pub align: u32,
    pub margins: u32,
    pub turning: u32,
    /// The device's text sizes: 0 a computer's and a tablet's, 1 a phone's (Android's).
    pub sizes: u32,
}

fn pick<T: Copy + Default>(all: &[T], i: u32) -> T {
    all.get(i as usize).copied().unwrap_or_default()
}

fn index<T: PartialEq>(all: &[T], value: T) -> u32 {
    all.iter().position(|v| *v == value).unwrap_or(0) as u32
}

impl From<ForzacSettings> for Settings {
    fn from(s: ForzacSettings) -> Self {
        let sizes = pick(&Sizes::ALL, s.sizes);
        Settings {
            theme: usize::try_from(s.theme).ok().map(|t| t.min(THEMES.len() - 1)),
            size: (s.size as usize).min(sizes.table().len() - 1),
            sizes,
            family: pick(&Family::ALL, s.family),
            spacing: pick(&Spacing::ALL, s.spacing),
            align: pick(&Align::ALL, s.align),
            margins: pick(&Margins::ALL, s.margins),
            turning: pick(&Turning::ALL, s.turning),
            tts_speed: crate::settings::DEFAULT_TTS_SPEED,
        }
    }
}

impl From<Settings> for ForzacSettings {
    fn from(s: Settings) -> Self {
        ForzacSettings {
            theme: s.theme.map_or(-1, |t| t as i32),
            size: s.size as u32,
            family: index(&Family::ALL, s.family),
            spacing: index(&Spacing::ALL, s.spacing),
            align: index(&Align::ALL, s.align),
            margins: index(&Margins::ALL, s.margins),
            turning: index(&Turning::ALL, s.turning),
            sizes: index(&Sizes::ALL, s.sizes),
        }
    }
}

/// A contents entry: its title, nesting (1 top level), place and share of the book before it.
#[repr(C)]
pub struct ForzacTocEntry {
    pub title: *const c_char,
    pub level: u32,
    pub at: ForzacLocator,
    pub position: f32,
}

/// How many chapter layouts a document keeps: the current chapter and its neighbours.
const KEPT_LAYOUTS: usize = 5;

pub struct Document {
    /// Shared with searches running on other threads.
    book: Arc<Book>,
    path: PathBuf,
    id: CString,
    title: CString,
    authors: CString,
    hyphenator: Option<Arc<Hyphenator>>,
    style: Option<PageStyle>,
    typesetter: Option<Typesetter>,
    /// Layouts for `style`, by chapter.
    layouts: Vec<ChapterLayout>,
    /// The chapter of the last [`forzac_paginate`].
    current: usize,
    /// What the screen takes from the top and bottom of the page, and whether it has the running head
    /// ([`forzac_set_frame`]).
    frame: (f32, f32, bool),
    page: PageContent,
    published: Published,
    contents: Vec<ForzacTocEntry>,
    contents_titles: Vec<CString>,
    /// The last string returned (a note title, a link's address), kept alive for the caller.
    text: CString,
    /// The book's bookmarks in reading order, and what [`forzac_bookmark_places`] and [`forzac_bookmarks`] last
    /// returned.
    bookmarks: Vec<Locator>,
    /// The bookmarks as last loaded or saved: a save changes only what differs from them (`Store::change_bookmarks_of`).
    bookmarks_saved: Vec<Locator>,
    bookmark_places: Vec<ForzacLocator>,
    bookmark_list: Vec<ForzacBookmark>,
    bookmark_strings: Vec<CString>,
    /// The words last returned by [`forzac_page_words`] or [`forzac_flow_words`].
    words: Vec<ForzacWord>,
    /// The book's highlights in reading order, and what [`forzac_quote_places`] and [`forzac_quotes`] last returned.
    quotes: Vec<(Locator, Locator)>,
    /// The highlights as last loaded or saved.
    quotes_saved: Vec<(Locator, Locator)>,
    quote_places: Vec<ForzacRange>,
    quote_list: Vec<ForzacQuote>,
    quote_strings: Vec<CString>,
    /// The book's pages counted for a style ([`forzac_count_install`]), and what [`forzac_chapter_starts`] returned.
    pages: Option<BookPages>,
    chapter_starts: Vec<u32>,
    /// The reading being logged (`reading-log`).
    reading: crate::log::Reading,
    /// The end page's totals ([`forzac_state_end_lines`]).
    end_lines: crate::layout::EndLines,
    /// An SVG cover as a PNG of a thumbnail's size, made when first asked for ([`forzac_cover`]).
    cover_png: OnceLock<Option<Vec<u8>>>,
}

/// A page's contents as the C arrays a [`ForzacPage`] points to.
#[derive(Default)]
struct Published {
    runs: Vec<ForzacRun>,
    images: Vec<ForzacImage>,
    rules: Vec<ForzacRule>,
    strokes: Vec<ForzacStroke>,
    paths: Vec<ForzacPath>,
    areas: Vec<ForzacArea>,
    targets: Vec<CString>,
}

impl Published {
    /// `p` as pointers into `p` and these arrays, valid until the next call; images are `book`'s.
    fn publish(&mut self, p: &PageContent, book: &Book) -> ForzacPage {
        self.runs = p
            .runs
            .iter()
            .map(|r| ForzacRun {
                font: r.font.0,
                ink: r.ink as u8,
                size: r.size,
                count: r.glyphs.len() as u32,
                glyphs: r.glyphs.as_ptr(),
                positions: r.positions.as_ptr().cast(),
            })
            .collect();
        self.images = p
            .images
            .iter()
            .filter_map(|i| {
                book.images.get(&i.id).map(|b| ForzacImage { bytes: b.bytes.as_ptr(), len: b.bytes.len(), rect: i.rect.into() })
            })
            .collect();
        self.rules = p.rules.iter().map(|r| ForzacRule { rect: r.rect.into(), strength: r.strength }).collect();
        self.strokes = p.strokes.iter().map(|s| ForzacStroke { rect: s.rect.into(), ink: s.ink as u8, shape: s.shape as u8 }).collect();
        self.paths = p
            .paths
            .iter()
            .map(|l| ForzacPath { points: l.points.as_ptr().cast(), count: l.points.len() as u32, width: l.width, ink: l.ink as u8 })
            .collect();
        let none = Locator::default().into();
        let (kinds, targets): (Vec<(u8, ForzacLocator)>, Vec<CString>) = p
            .areas
            .iter()
            .map(|a| match &a.target {
                Target::Note(id) => ((0, none), cstring(id)),
                Target::Link(key) => ((1, none), cstring(key)),
                Target::Image(id) => ((2, none), cstring(id)),
                Target::Table(at) => ((3, (*at).into()), CString::default()),
                Target::Highlight(at) => ((4, (*at).into()), CString::default()),
                Target::Stats => ((5, none), CString::default()),
            })
            .unzip();
        self.targets = targets;
        self.areas = p
            .areas
            .iter()
            .zip(kinds)
            .zip(&self.targets)
            .map(|((a, (kind, at)), target)| ForzacArea { rect: a.rect.into(), kind, target: target.as_ptr(), at })
            .collect();
        ForzacPage {
            runs: self.runs.as_ptr(),
            run_count: self.runs.len() as u32,
            images: self.images.as_ptr(),
            image_count: self.images.len() as u32,
            rules: self.rules.as_ptr(),
            rule_count: self.rules.len() as u32,
            areas: self.areas.as_ptr(),
            area_count: self.areas.len() as u32,
            strokes: self.strokes.as_ptr(),
            stroke_count: self.strokes.len() as u32,
            paths: self.paths.as_ptr(),
            path_count: self.paths.len() as u32,
        }
    }
}

impl Document {
    /// The layout of `chapter` for the current style, typeset now if it is not kept.
    fn layout(&mut self, chapter: usize) -> Option<&ChapterLayout> {
        let style = self.style?;
        let chapter = chapter.min(self.book.chapters.len().checked_sub(1)?);
        if !self.layouts.iter().any(|l| l.chapter == chapter) {
            let layout = paginate(&self.book, chapter, &style, self.typesetter.as_mut()?);
            if self.layouts.len() >= KEPT_LAYOUTS {
                let current = self.current;
                if let Some(far) = (0..self.layouts.len()).max_by_key(|&i| self.layouts[i].chapter.abs_diff(current)) {
                    self.layouts.swap_remove(far);
                }
            }
            self.layouts.push(layout);
        }
        self.layouts.iter().find(|l| l.chapter == chapter)
    }

    /// The book's pages, when they were counted for the current style.
    fn book_pages(&self) -> Option<&BookPages> {
        self.pages.as_ref().filter(|p| Some(*p.style()) == self.style)
    }

    /// `self.page` as pointers for the caller.
    fn publish(&mut self) -> ForzacPage {
        self.published.publish(&self.page, &self.book)
    }

    /// Keeps `s` alive until the next string and returns it; null for `None`.
    fn text(&mut self, s: Option<&str>) -> *const c_char {
        let Some(s) = s else { return std::ptr::null() };
        self.text = cstring(s);
        self.text.as_ptr()
    }
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// # Safety
/// `s` must be a valid NUL-terminated string.
unsafe fn str<'a>(s: *const c_char) -> std::borrow::Cow<'a, str> {
    unsafe { CStr::from_ptr(s) }.to_string_lossy()
}

/// The code of `e` in `*error`.
fn error_code(e: crate::Error) -> u32 {
    match e {
        crate::Error::NotABook => 1,
        crate::Error::NoText => 2,
        crate::Error::Protected => 3,
        crate::Error::Damaged => 4,
        crate::Error::Unavailable => 5,
        crate::Error::Password => 6,
    }
}

/// Whether the file at `path` is a PDF by its content (`crate::is_pdf`); false when it cannot be read.
///
/// # Safety
/// `path` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_path_is_pdf(path: *const c_char) -> bool {
    std::fs::read(unsafe { str(path) }.as_ref()).is_ok_and(|bytes| crate::is_pdf(&bytes))
}

/// Whether the document is a PDF: no chapters, and the shell renders it (`pdf-reading`).
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_is_pdf(doc: *const Document) -> bool {
    unsafe { &*doc }.book.pdf.is_some()
}

/// How many picture pages the document has: 0 when it is not a book of picture pages (`fixed-layout`).
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pictures(doc: *const Document) -> u32 {
    unsafe { &*doc }.book.pictures.as_ref().map_or(0, |p| p.pages.len() as u32)
}

/// Whether the document's picture pages turn right to left.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pictures_rtl(doc: *const Document) -> bool {
    unsafe { &*doc }.book.pictures.as_ref().is_some_and(|p| p.rtl)
}

/// The bytes of picture page `i`, owned by the document, and its size in `w`, `h`; null for an empty page (or a size
/// that cannot be read: then `w` and `h` stay).
///
/// # Safety
/// `doc` from [`forzac_open`]; `len`, `w` and `h` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_picture(doc: *const Document, i: u32, len: *mut usize, w: *mut f32, h: *mut f32) -> *const u8 {
    let book = &unsafe { &*doc }.book;
    let page = book.pictures.as_ref().and_then(|p| p.pages.get(i as usize)).and_then(|id| id.as_ref());
    let Some(image) = page.and_then(|id| book.images.get(id)) else { return std::ptr::null() };
    if let Some((width, height)) = crate::images::size(&image.bytes) {
        unsafe { (*w, *h) = (width, height) };
    }
    unsafe { *len = image.bytes.len() };
    image.bytes.as_ptr()
}

/// Tells the document of a PDF what its shell read from the file: the page count and, when not empty, the title.
///
/// # Safety
/// `doc` from [`forzac_open`]; `title` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pdf_set(doc: *mut Document, pages: u32, title: *const c_char) {
    let doc = unsafe { &mut *doc };
    let title = unsafe { str(title) };
    let book = Arc::make_mut(&mut doc.book);
    book.pdf = Some(pages as usize);
    if let Some(title) = crate::library::pdf_title(&title) {
        book.title = title.to_owned();
        doc.title = cstring(&book.title);
    }
}

/// Tells the document of a PDF its author as the shell read it from the file, with the title beside it.
///
/// # Safety
/// `doc` from [`forzac_open`]; `title` and `author` valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pdf_set_author(doc: *mut Document, title: *const c_char, author: *const c_char) {
    let (title, author) = unsafe { (str(title), str(author)) };
    if let Some(author) = crate::library::pdf_author(&title, &author) {
        Arc::make_mut(&mut unsafe { &mut *doc }.book).authors = vec![author.to_owned()];
    }
}

/// A match in a PDF page's text ([`forzac_pdf_search`]): the snippet, the match's byte range in it, and its range in
/// the page's text in UTF-16 units.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacPdfHit {
    pub snippet: *const c_char,
    pub start: u32,
    pub end: u32,
    pub place_start: u32,
    pub place_end: u32,
}

/// The matches of a PDF page.
pub struct PdfHits {
    _snippets: Vec<CString>,
    hits: Vec<ForzacPdfHit>,
}

/// The matches of `query` in `text`, a PDF page's text, by the book search's rules; free with [`forzac_pdf_hits_free`].
///
/// # Safety
/// `text` and `query` valid NUL-terminated strings; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pdf_search(text: *const c_char, query: *const c_char, count: *mut u32) -> *mut PdfHits {
    let found = crate::search::search_page(&unsafe { str(text) }, &unsafe { str(query) });
    let snippets: Vec<CString> = found.iter().map(|h| cstring(&h.snippet)).collect();
    let hits: Vec<ForzacPdfHit> = snippets
        .iter()
        .zip(&found)
        .map(|(s, h)| ForzacPdfHit {
            snippet: s.as_ptr(),
            start: h.matched.start as u32,
            end: h.matched.end as u32,
            place_start: h.place.start as u32,
            place_end: h.place.end as u32,
        })
        .collect();
    unsafe { *count = hits.len() as u32 };
    Box::into_raw(Box::new(PdfHits { _snippets: snippets, hits }))
}

/// The `i`-th match.
///
/// # Safety
/// `hits` from [`forzac_pdf_search`]; `i` below its count.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pdf_hit(hits: *const PdfHits, i: u32) -> ForzacPdfHit {
    unsafe { &*hits }.hits[i as usize]
}

/// # Safety
/// `hits` from [`forzac_pdf_search`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_pdf_hits_free(hits: *mut PdfHits) {
    drop(unsafe { Box::from_raw(hits) });
}

/// Gives the book `id` the title its shell read from its file, in the library's cache and the remembered book.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `id` and `title` valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_set_title(state: *mut State, id: *const c_char, title: *const c_char) -> bool {
    let (state, id, title) = unsafe { (&mut *state, str(id), str(title)) };
    crate::library::pdf_title(&title).is_none_or(|title| state.store.set_title(&id, title).is_ok())
}

/// Gives the book `id` the author its shell read from its file, with the title beside it, in the library's cache and
/// the remembered book.
///
/// # Safety
/// `state` from [`forzac_state_open`]; the strings valid and NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_set_author(
    state: *mut State,
    id: *const c_char,
    title: *const c_char,
    author: *const c_char,
) -> bool {
    let (state, id, title, author) = unsafe { (&mut *state, str(id), str(title), str(author)) };
    crate::library::pdf_author(&title, &author).is_none_or(|author| state.store.set_author(&id, author).is_ok())
}

/// Opens a book; null when the file is not a readable book, with the reason in `*error` (when not null): 1 not a
/// book, 2 no text, 3 protected (DRM), 4 a damaged archive, 5 the file cannot be read.
///
/// # Safety
/// `path` must be a valid NUL-terminated string; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_open(path: *const c_char, error: *mut u32) -> *mut Document {
    let fail = |e: crate::Error| {
        if !error.is_null() {
            unsafe { *error = error_code(e) };
        }
        std::ptr::null_mut()
    };
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else { return fail(crate::Error::Unavailable) };
    let book = match crate::open(Path::new(path)) {
        Ok(book) => book,
        Err(e) => return fail(e),
    };
    let (id, title) = (cstring(&book.id), cstring(&book.title));
    let authors = cstring(&book.authors.join(", "));
    let hyphenator = Hyphenator::for_language(book.language.as_deref()).map(Arc::new);
    Box::into_raw(Box::new(Document {
        book: Arc::new(book),
        path: PathBuf::from(path),
        id,
        title,
        authors,
        hyphenator,
        style: None,
        typesetter: None,
        layouts: Vec::new(),
        current: 0,
        frame: (0.0, 0.0, true),
        page: PageContent::default(),
        published: Published::default(),
        contents: Vec::new(),
        contents_titles: Vec::new(),
        text: CString::default(),
        bookmarks: Vec::new(),
        bookmarks_saved: Vec::new(),
        bookmark_places: Vec::new(),
        bookmark_list: Vec::new(),
        bookmark_strings: Vec::new(),
        words: Vec::new(),
        quotes: Vec::new(),
        quotes_saved: Vec::new(),
        quote_places: Vec::new(),
        quote_list: Vec::new(),
        quote_strings: Vec::new(),
        pages: None,
        chapter_starts: Vec::new(),
        reading: crate::log::Reading::new(crate::sync::now()),
        end_lines: crate::layout::EndLines::default(),
        cover_png: OnceLock::new(),
    }))
}

/// The book's identity (`state::book_id`): the key of its cached cover.
///
/// # Safety
/// `doc` must come from [`forzac_open`] and not be closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_id(doc: *const Document) -> *const c_char {
    unsafe { &*doc }.id.as_ptr()
}

/// # Safety
/// `doc` must come from [`forzac_open`] and not be closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_title(doc: *const Document) -> *const c_char {
    unsafe { &*doc }.title.as_ptr()
}

/// The authors, comma separated; empty when unknown.
///
/// # Safety
/// `doc` must come from [`forzac_open`] and not be closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_authors(doc: *const Document) -> *const c_char {
    unsafe { &*doc }.authors.as_ptr()
}

/// # Safety
/// `doc` must come from [`forzac_open`] and not be closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_chapter_count(doc: *const Document) -> u32 {
    unsafe { &*doc }.book.chapters.len() as u32
}

/// What the screen takes from the top and bottom of the page (a phone's notch or Dynamic Island, its home indicator) and
/// whether pages have the running head, for the next [`forzac_paginate`] and [`forzac_count_new`]. Until it is called:
/// nothing taken, with the head (the desktop's pages).
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_frame(doc: *mut Document, top: f32, bottom: f32, running_head: bool) {
    unsafe { &mut *doc }.frame = (top, bottom, running_head);
}

/// Typesets `chapter` (or takes its kept layout) for a window of `width` × `height` with `settings`, makes it the
/// current chapter and returns its page count.
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_paginate(
    doc: *mut Document,
    chapter: u32,
    width: f32,
    height: f32,
    settings: *const ForzacSettings,
) -> u32 {
    let doc = unsafe { &mut *doc };
    let (top, bottom, head) = doc.frame;
    let style = Settings::from(unsafe { *settings }).page_style(width, height).framed(top, bottom, head);
    if doc.style != Some(style) {
        doc.typesetter = Some(Typesetter::new(style, doc.hyphenator.clone()));
        doc.style = Some(style);
        doc.layouts.clear();
        doc.pages = None;
    }
    doc.current = (chapter as usize).min(doc.book.chapters.len().saturating_sub(1));
    doc.layout(doc.current).map_or(0, |l| l.pages.len() as u32)
}

/// What to draw on `page` of the current chapter.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_page(doc: *mut Document, page: u32) -> ForzacPage {
    let doc = unsafe { &mut *doc };
    let current = doc.current;
    if let (Some(style), Some(t)) = (doc.style, doc.typesetter.as_mut())
        && let Some(layout) = doc.layouts.iter().find(|l| l.chapter == current)
    {
        let pages = doc.pages.as_ref();
        doc.page = layout.render_numbered((page as usize).min(layout.pages.len() - 1), &style, t, pages);
    }
    doc.publish()
}

/// Where `page` of the current chapter ends: the next page's start, or the next chapter's start after the last page.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_page_end(doc: *mut Document, page: u32) -> ForzacLocator {
    let doc = unsafe { &mut *doc };
    let Some(layout) = doc.layout(doc.current) else { return Locator::default().into() };
    layout.page_end((page as usize).min(layout.pages.len() - 1)).into()
}

/// Where `page` of the current chapter starts.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_page_start(doc: *mut Document, page: u32) -> ForzacLocator {
    let doc = unsafe { &mut *doc };
    let Some(layout) = doc.layout(doc.current) else { return Locator::default().into() };
    layout.page_start((page as usize).min(layout.pages.len() - 1)).into()
}

/// The page of the current chapter that holds `at`.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_page_of(doc: *mut Document, at: ForzacLocator) -> u32 {
    let doc = unsafe { &mut *doc };
    doc.layout(doc.current).map_or(0, |l| l.page_of(at.into()) as u32)
}

/// The current style's text top margin and line height (logical pixels): the column's top line is at its offset plus
/// the margin; chapters in "Scroll" are four lines apart.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`]; `margin_top` and `line_height` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_metrics(doc: *const Document, margin_top: *mut f32, line_height: *mut f32) {
    let doc = unsafe { &*doc };
    unsafe {
        *margin_top = doc.style.map_or(0.0, |s| s.margin_top);
        *line_height = doc.typesetter.as_ref().map_or(0.0, |t| t.line_height);
    }
}

/// Where the bookmark ribbon hangs: its centre, and the left edge of the corner (in the top margin, to the window's
/// right edge) where a click sets or removes a bookmark.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`]; `centre` and `corner` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_ribbon(doc: *const Document, centre: *mut f32, corner: *mut f32) {
    let (c, k) = unsafe { &*doc }.style.map_or((0.0, f32::MAX), |s| s.ribbon());
    unsafe {
        *centre = c;
        *corner = k;
    }
}

/// The height of `chapter` as one continuous column ("Scroll"), without the page margins.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_flow_height(doc: *mut Document, chapter: u32) -> f32 {
    unsafe { &mut *doc }.layout(chapter as usize).map_or(0.0, |l| l.flow_height())
}

/// What to draw of `chapter`'s column between `y0` and `y1` (column coordinates; the text's top margin is added).
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_flow(doc: *mut Document, chapter: u32, y0: f32, y1: f32) -> ForzacPage {
    let doc = unsafe { &mut *doc };
    if let Some(style) = doc.style {
        doc.page = doc.layout(chapter as usize).map(|l| l.render_flow(y0, y1, &style)).unwrap_or_default();
    }
    doc.publish()
}

/// Where `at` is in its chapter's column.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_flow_y(doc: *mut Document, at: ForzacLocator) -> f32 {
    unsafe { &mut *doc }.layout(at.chapter as usize).map_or(0.0, |l| l.flow_y(at.into()))
}

/// The place at `y` of `chapter`'s column.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_flow_locator(doc: *mut Document, chapter: u32, y: f32) -> ForzacLocator {
    let doc = unsafe { &mut *doc };
    doc.layout(chapter as usize).map_or(ForzacLocator { chapter, block: 0, offset: 0 }, |l| l.flow_locator(y).into())
}

/// The contents: the book's titled sections, else its titled chapters. Valid until the document is closed.
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `count` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_contents(doc: *mut Document, count: *mut u32) -> *const ForzacTocEntry {
    let doc = unsafe { &mut *doc };
    if doc.contents.is_empty() {
        let entries = doc.book.contents();
        let places: Vec<Locator> = entries.iter().map(|e| e.target).collect();
        let positions = crate::state::progress_of(&doc.book, &places);
        doc.contents_titles = entries.iter().map(|e| cstring(&e.title)).collect();
        doc.contents = entries
            .iter()
            .zip(&doc.contents_titles)
            .zip(positions)
            .map(|((e, title), position)| ForzacTocEntry { title: title.as_ptr(), level: e.level, at: e.target.into(), position })
            .collect();
    }
    unsafe { *count = doc.contents.len() as u32 };
    doc.contents.as_ptr()
}

/// Where a book opened for the first time opens: where its text begins when it says (`Book::start`), else its start.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_start(doc: *const Document) -> ForzacLocator {
    unsafe { &*doc }.book.start.unwrap_or_default().into()
}

/// The share of the book's text before `at`, 0 to 1.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_progress(doc: *const Document, at: ForzacLocator) -> f32 {
    crate::state::progress(&unsafe { &*doc }.book, at.into())
}

/// The cover image's file bytes (owned by the document): a raster image's own, an SVG drawn into a PNG of at most
/// 352 × 528 (a thumbnail's size); null when the book has none.
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_cover(doc: *const Document, len: *mut usize) -> *const u8 {
    let doc = unsafe { &*doc };
    let book = &doc.book;
    let Some(image) = book.cover.as_ref().and_then(|id| book.images.get(id)) else { return std::ptr::null() };
    let bytes = if image.content_type == "image/svg+xml" {
        let Some(png) = doc.cover_png.get_or_init(|| crate::images::png(&image.bytes, 352, 528)) else { return std::ptr::null() };
        png
    } else {
        &image.bytes
    };
    unsafe { *len = bytes.len() };
    bytes.as_ptr()
}

/// Note `id` typeset for a panel `width` wide (the design's note style for `settings`) into `*out`; returns its
/// height, or a negative number when the book has no such note.
///
/// # Safety
/// `doc` from [`forzac_open`]; `id` a valid NUL-terminated string; `settings` valid; `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_note(
    doc: *mut Document,
    id: *const c_char,
    width: f32,
    settings: *const ForzacSettings,
    out: *mut ForzacPage,
) -> f32 {
    let doc = unsafe { &mut *doc };
    let id = unsafe { str(id) };
    let style = Settings::from(unsafe { *settings }).note_style(width);
    let mut typesetter = Typesetter::new(style, doc.hyphenator.clone());
    let Some(layout) = layout_note(&doc.book, &id, &style, &mut typesetter) else { return -1.0 };
    doc.page = layout.render_body(0, &style);
    unsafe { *out = doc.publish() };
    style.margin_top + layout.height(0) + style.margin_bottom
}

/// The short target of link `key` (`Book::preview`) typeset like a note into `*out`; returns its height, or a negative
/// number when the link has no short target.
///
/// # Safety
/// `doc` from [`forzac_open`]; `key` a valid NUL-terminated string; `settings` valid; `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_link_preview(
    doc: *mut Document,
    key: *const c_char,
    width: f32,
    settings: *const ForzacSettings,
    out: *mut ForzacPage,
) -> f32 {
    let doc = unsafe { &mut *doc };
    let key = unsafe { str(key) };
    let style = Settings::from(unsafe { *settings }).note_style(width);
    let mut typesetter = Typesetter::new(style, doc.hyphenator.clone());
    let Some(layout) = layout_preview(&doc.book, &key, &style, &mut typesetter) else { return -1.0 };
    doc.page = layout.render_body(0, &style);
    unsafe { *out = doc.publish() };
    style.margin_top + layout.height(0) + style.margin_bottom
}

/// The end page after the book's last page, for the current style.
///
/// # Safety
/// `doc` must come from [`forzac_open`] after [`forzac_paginate`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_end_page(doc: *mut Document) -> ForzacPage {
    let doc = unsafe { &mut *doc };
    if let (Some(style), Some(t)) = (doc.style, doc.typesetter.as_mut()) {
        doc.page = end_page(&doc.book, &style, t, &doc.end_lines);
    }
    doc.publish()
}

/// Image `id`'s file bytes (owned by the document, the same pointer pages give); null when the book has no such image.
///
/// # Safety
/// `doc` from [`forzac_open`]; `id` a valid NUL-terminated string; `len` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_image(doc: *const Document, id: *const c_char, len: *mut usize) -> *const u8 {
    let book = &unsafe { &*doc }.book;
    let Some(image) = book.images.get(unsafe { str(id) }.as_ref()) else { return std::ptr::null() };
    unsafe { *len = image.bytes.len() };
    image.bytes.as_ptr()
}

/// An SVG drawn into pixels ([`forzac_svg_raster`]): premultiplied RGBA, rows `width * 4` bytes apart.
#[repr(C)]
pub struct ForzacRaster {
    pub pixels: *const u8,
    pub width: u32,
    pub height: u32,
    /// A line drawing, to draw in the theme's ink.
    pub ink: bool,
}

/// SVG `bytes` drawn to fit `max_w` × `max_h` pixels (the screen; see `images::raster`); null when they are not an
/// SVG or cannot be read. Kept by the core, so drawing it again is quick; slow the first time for a heavy drawing.
/// Free it with [`forzac_raster_free`].
///
/// # Safety
/// `bytes` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_svg_raster(bytes: *const u8, len: usize, max_w: u32, max_h: u32) -> *mut ForzacRaster {
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let Some(raster) = crate::images::raster(bytes, max_w, max_h) else { return std::ptr::null_mut() };
    let c = ForzacRaster { pixels: raster.pixels.as_ptr(), width: raster.width, height: raster.height, ink: raster.ink };
    Box::into_raw(Box::new(OwnedRaster { c, raster })).cast()
}

/// What [`forzac_svg_raster`] returns: the struct first, so its pointer is the box's, and the raster it points into.
#[repr(C)]
struct OwnedRaster {
    c: ForzacRaster,
    raster: Arc<crate::images::Raster>,
}

/// # Safety
/// `raster` must come from [`forzac_svg_raster`] (or be null) and not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_raster_free(raster: *mut ForzacRaster) {
    if !raster.is_null() {
        drop(unsafe { Box::from_raw(raster.cast::<OwnedRaster>()) });
    }
}

/// Whether decoded pixels (premultiplied RGBA, rows `stride` bytes apart) are line art, to draw in the theme's ink.
///
/// # Safety
/// `pixels` must point to `height * stride` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_is_ink(pixels: *const u8, width: u32, height: u32, stride: usize) -> bool {
    crate::images::is_ink(unsafe { std::slice::from_raw_parts(pixels, height as usize * stride) }, width, height, stride)
}

/// Draws the SVG images of chapter `chapter` and its neighbours to fit `max_w` × `max_h` on a thread of their own, so
/// that turning to them finds them drawn ([`forzac_svg_raster`]).
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_warm_images(doc: *const Document, chapter: u32, max_w: u32, max_h: u32) {
    let book = unsafe { &*doc }.book.clone();
    // The chapter's own first, then the next, then the one before.
    let near = [Some(chapter as usize), Some(chapter as usize + 1), (chapter as usize).checked_sub(1)];
    let ids: Vec<String> = near
        .into_iter()
        .flatten()
        .filter_map(|c| book.chapters.get(c))
        .flat_map(|c| &c.blocks)
        .filter_map(|b| if let Block::Image { id } = b { Some(id.clone()) } else { None })
        .filter(|id| book.images.get(id).is_some_and(|i| i.content_type == "image/svg+xml"))
        .collect();
    if !ids.is_empty() {
        std::thread::spawn(move || ids.iter().for_each(|id| drop(crate::images::raster(&book.images[id].bytes, max_w, max_h))));
    }
}

/// A table typeset for the view, owning what its page points to.
pub struct Table {
    view: TableView,
    /// The arrays `page` points to, kept alive with it.
    _arrays: Published,
    page: ForzacPage,
}

/// The table whose first row is `at` typeset for the view at `zoom` times the text size of `settings`; null when `at`
/// is not a table's first row. Free it with [`forzac_table_free`].
///
/// # Safety
/// `doc` from [`forzac_open`]; `settings` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_table(doc: *const Document, at: ForzacLocator, zoom: f32, settings: *const ForzacSettings) -> *mut Table {
    let doc = unsafe { &*doc };
    let style = Settings::from(unsafe { *settings }).table_style(zoom);
    let mut typesetter = Typesetter::new(style, doc.hyphenator.clone());
    let Some(view) = layout_table(&doc.book, at.into(), &mut typesetter) else { return std::ptr::null_mut() };
    // The page points into the heap buffers of `view` and `published`, which moving them into the box keeps.
    let mut published = Published::default();
    let page = published.publish(&view.content, &doc.book);
    Box::into_raw(Box::new(Table { view, _arrays: published, page }))
}

/// What to draw of a table for the view, from the origin, and its size; valid until the table is freed.
///
/// # Safety
/// `table` from [`forzac_table`]; `width` and `height` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_table_page(table: *const Table, width: *mut f32, height: *mut f32) -> ForzacPage {
    let table = unsafe { &*table };
    unsafe {
        *width = table.view.width;
        *height = table.view.height;
    }
    table.page
}

/// # Safety
/// `table` from [`forzac_table`], or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_table_free(table: *mut Table) {
    if !table.is_null() {
        drop(unsafe { Box::from_raw(table) });
    }
}

/// Note `id`'s title (its number, as a rule); null when it has none. Valid until the next string from `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`]; `id` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_note_title(doc: *mut Document, id: *const c_char) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let title = doc.book.notes.get(unsafe { str(id) }.as_ref()).and_then(|n| n.title.clone()).filter(|t| !t.trim().is_empty());
    doc.text(title.as_deref())
}

/// The plain text of note `id`, for a screen reader; NULL when the book has no such note. Valid until the next string.
///
/// # Safety
/// `doc` from [`forzac_open`]; `id` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_note_text(doc: *mut Document, id: *const c_char) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let text = doc.book.notes.get(unsafe { str(id) }.as_ref()).map(|n| blocks_text(&doc.book, &n.blocks));
    doc.text(text.as_deref())
}

/// The plain text of the short target of link `key` (`forzac_link_preview`), for a screen reader; NULL when it has none.
/// Valid until the next string.
///
/// # Safety
/// `doc` from [`forzac_open`]; `key` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_link_preview_text(doc: *mut Document, key: *const c_char) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let text = doc.book.preview(unsafe { str(key) }.as_ref()).map(|b| blocks_text(&doc.book, b));
    doc.text(text.as_deref())
}

/// Blocks' texts joined by line breaks, as `Book::text`: without soft hyphens, no-break spaces as spaces.
fn blocks_text(book: &Book, blocks: &[Block]) -> String {
    let texts: Vec<String> = blocks
        .iter()
        .flat_map(|b| match b {
            Block::Formula { key } => book.math.get(key).map(|f| f.text.clone()).into_iter().collect(),
            b => b.texts().into_iter().map(|t| book.linear_text(t)).collect::<Vec<_>>(),
        })
        .collect();
    texts.join("\n").replace('\u{AD}', "").replace(['\u{A0}', '\u{202F}'], " ")
}

/// Where link `key` leads: 1 a place in the book (`*at`), 2 a note (`*text` its id), 3 an address outside the book
/// (`*text`), 4 a short place to show in the note sheet (`forzac_link_preview`; `*at` its start); 0 for an unknown key. `*text` is valid until the next string from `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`]; `key` a valid NUL-terminated string; `at` and `text` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_link(doc: *mut Document, key: *const c_char, at: *mut ForzacLocator, text: *mut *const c_char) -> u8 {
    let doc = unsafe { &mut *doc };
    let key = unsafe { str(key) };
    let (kind, place, s) = match doc.book.links.get(key.as_ref()) {
        Some(LinkTarget::Place { start, .. }) => (if doc.book.preview(&key).is_some() { 4 } else { 1 }, Some(*start), None),
        Some(LinkTarget::Note(id)) => (2, None, Some(id.clone())),
        Some(LinkTarget::External(url)) => (3, None, Some(url.clone())),
        None => return 0,
    };
    unsafe {
        if let Some(place) = place {
            *at = place.into();
        }
        *text = doc.text(s.as_deref());
    }
    kind
}

/// Rectangles over the text `[from, to)` (a search match) on `page` of the current chapter: up to `capacity` into
/// `out`, one per line; returns how many.
///
/// # Safety
/// `doc` from [`forzac_open`] after [`forzac_paginate`]; `out` writable for `capacity` rectangles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_marks(
    doc: *mut Document,
    page: u32,
    from: ForzacLocator,
    to: ForzacLocator,
    out: *mut ForzacRect,
    capacity: u32,
) -> u32 {
    let doc = unsafe { &mut *doc };
    let (Some(style), current) = (doc.style, doc.current) else { return 0 };
    let Some(layout) = doc.layout(current) else { return 0 };
    let marks = layout.marks((page as usize).min(layout.pages.len() - 1), &style, from.into(), to.into());
    unsafe { copy_rects(&marks, out, capacity) }
}

/// The same between heights `y0` and `y1` of `chapter`'s column, in the coordinates [`forzac_flow`] draws in.
///
/// # Safety
/// `doc` from [`forzac_open`] after [`forzac_paginate`]; `out` writable for `capacity` rectangles.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn forzac_flow_marks(
    doc: *mut Document,
    chapter: u32,
    y0: f32,
    y1: f32,
    from: ForzacLocator,
    to: ForzacLocator,
    out: *mut ForzacRect,
    capacity: u32,
) -> u32 {
    let doc = unsafe { &mut *doc };
    let Some(style) = doc.style else { return 0 };
    let Some(layout) = doc.layout(chapter as usize) else { return 0 };
    let marks = layout.flow_marks(y0, y1, &style, from.into(), to.into());
    unsafe { copy_rects(&marks, out, capacity) }
}

/// # Safety
/// `out` writable for `capacity` rectangles.
unsafe fn copy_rects(rects: &[Rect], out: *mut ForzacRect, capacity: u32) -> u32 {
    let n = rects.len().min(capacity as usize);
    for (i, r) in rects.iter().take(n).enumerate() {
        unsafe { *out.add(i) = (*r).into() };
    }
    n as u32
}

/// A bookmark as the list shows it: its place, the section it is in (null when there is none), the text from it and
/// the share of the book before it.
#[repr(C)]
pub struct ForzacBookmark {
    pub at: ForzacLocator,
    pub section: *const c_char,
    pub snippet: *const c_char,
    pub position: f32,
}

/// Sets a bookmark at `from` when none lies in `[from, to)` (a page, a screen), else removes those that do; true when
/// it set one. Save with [`forzac_state_save_bookmarks`].
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_bookmark_toggle(doc: *mut Document, from: ForzacLocator, to: ForzacLocator) -> bool {
    crate::bookmarks::toggle(&mut unsafe { &mut *doc }.bookmarks, from.into(), to.into())
}

/// Removes the bookmark at `at`.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_bookmark_remove(doc: *mut Document, at: ForzacLocator) {
    let at = Locator::from(at);
    unsafe { &mut *doc }.bookmarks.retain(|m| *m != at);
}

/// Whether a bookmark lies in `[from, to)`.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_bookmarked(doc: *const Document, from: ForzacLocator, to: ForzacLocator) -> bool {
    crate::bookmarks::marked(&unsafe { &*doc }.bookmarks, from.into(), to.into())
}

/// The bookmarks' places in reading order (`*count` of them), valid until the next call of this function on `doc`.
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_bookmark_places(doc: *mut Document, count: *mut u32) -> *const ForzacLocator {
    let doc = unsafe { &mut *doc };
    doc.bookmark_places = doc.bookmarks.iter().map(|&l| l.into()).collect();
    unsafe { *count = doc.bookmark_places.len() as u32 };
    doc.bookmark_places.as_ptr()
}

/// The bookmarks as the list shows them, in reading order; valid until the next call of this function on `doc`.
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_bookmarks(doc: *mut Document, count: *mut u32) -> *const ForzacBookmark {
    let doc = unsafe { &mut *doc };
    let entries = crate::bookmarks::entries(&doc.book, &doc.bookmarks);
    doc.bookmark_strings = entries.iter().flat_map(|e| [cstring(e.section.as_deref().unwrap_or("")), cstring(&e.snippet)]).collect();
    doc.bookmark_list = entries
        .iter()
        .zip(doc.bookmark_strings.chunks(2))
        .map(|(e, s)| ForzacBookmark {
            at: e.at.into(),
            section: if e.section.is_some() { s[0].as_ptr() } else { std::ptr::null() },
            snippet: s[1].as_ptr(),
            position: e.position,
        })
        .collect();
    unsafe { *count = doc.bookmark_list.len() as u32 };
    doc.bookmark_list.as_ptr()
}

/// A word drawn on a line (`ChapterLayout::words`): the whole word's text `[start, end)` and the piece's rectangle.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacWord {
    pub start: ForzacLocator,
    pub end: ForzacLocator,
    pub rect: ForzacRect,
}

impl From<crate::Word> for ForzacWord {
    fn from(w: crate::Word) -> Self {
        ForzacWord { start: w.start.into(), end: w.end.into(), rect: w.rect.into() }
    }
}

impl From<ForzacWord> for crate::Word {
    fn from(w: ForzacWord) -> Self {
        let r = w.rect;
        crate::Word { start: w.start.into(), end: w.end.into(), rect: Rect { x: r.x, y: r.y, w: r.w, h: r.h } }
    }
}

/// A text range `[start, end)`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacRange {
    pub start: ForzacLocator,
    pub end: ForzacLocator,
}

/// The words drawn on `page` of the current chapter, in reading order; valid until the next words from `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`] after [`forzac_paginate`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_page_words(doc: *mut Document, page: u32, count: *mut u32) -> *const ForzacWord {
    let doc = unsafe { &mut *doc };
    let (style, current, book) = (doc.style, doc.current, doc.book.clone());
    let words = match (style, doc.layout(current)) {
        (Some(style), Some(l)) => l.words((page as usize).min(l.pages.len() - 1), &style, &book),
        _ => Vec::new(),
    };
    doc.words = words.into_iter().map(Into::into).collect();
    unsafe { *count = doc.words.len() as u32 };
    doc.words.as_ptr()
}

/// The words between heights `y0` and `y1` of `chapter`'s column, in the coordinates [`forzac_flow`] draws in.
///
/// # Safety
/// `doc` from [`forzac_open`] after [`forzac_paginate`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_flow_words(doc: *mut Document, chapter: u32, y0: f32, y1: f32, count: *mut u32) -> *const ForzacWord {
    let doc = unsafe { &mut *doc };
    let (style, book) = (doc.style, doc.book.clone());
    let words = match (style, doc.layout(chapter as usize)) {
        (Some(style), Some(l)) => l.flow_words(y0, y1, &style, &book),
        _ => Vec::new(),
    };
    doc.words = words.into_iter().map(Into::into).collect();
    unsafe { *count = doc.words.len() as u32 };
    doc.words.as_ptr()
}

/// # Safety
/// `words` must point to `count` words.
unsafe fn words(words: *const ForzacWord, count: u32) -> Vec<crate::Word> {
    if words.is_null() {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(words, count as usize) }.iter().map(|&w| w.into()).collect()
}

fn word_index(i: Option<usize>) -> i32 {
    i.map_or(-1, |i| i as i32)
}

/// The word under `(x, y)` (else the nearest on the nearest line): its index, or −1 when there are no words.
///
/// # Safety
/// `list` must point to `count` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_word_at(list: *const ForzacWord, count: u32, x: f32, y: f32) -> i32 {
    word_index(crate::selection::word_at(&unsafe { words(list, count) }, x, y))
}

/// The next (`delta` 1) or previous (−1) word after word `i` (the other pieces of a hyphenated word skipped); −1 past
/// the ends.
///
/// # Safety
/// `list` must point to `count` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_word_step(list: *const ForzacWord, count: u32, i: u32, delta: i32) -> i32 {
    word_index(crate::selection::step(&unsafe { words(list, count) }, i as usize, delta))
}

/// The word on the next (`delta` 1) or previous (−1) line nearest word `i`'s middle; −1 past the ends.
///
/// # Safety
/// `list` must point to `count` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_word_line(list: *const ForzacWord, count: u32, i: u32, delta: i32) -> i32 {
    word_index(crate::selection::line_step(&unsafe { words(list, count) }, i as usize, delta))
}

/// The first piece of the word starting at `at`, else of the first word after it; −1 when there is none.
///
/// # Safety
/// `list` must point to `count` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_word_find(list: *const ForzacWord, count: u32, at: ForzacLocator) -> i32 {
    word_index(crate::selection::find(&unsafe { words(list, count) }, at.into()))
}

/// The block holding `at` (a paragraph, a heading, a table row) as a range.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_block_range(doc: *const Document, at: ForzacLocator) -> ForzacRange {
    let (start, end) = unsafe { &*doc }.book.block_range(at.into());
    ForzacRange { start: start.into(), end: end.into() }
}

/// The text of `[from, to)` as it is copied: blocks on lines of their own, without soft hyphens and note markers. Valid
/// until the next string from `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_text(doc: *mut Document, from: ForzacLocator, to: ForzacLocator) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let text = doc.book.text(from.into(), to.into(), usize::MAX);
    doc.text(Some(&text))
}

/// The text of `[from, to)` signed to share: «text», a blank line, "— Author, «Title»". Valid until the next string.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_share_text(doc: *mut Document, from: ForzacLocator, to: ForzacLocator) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let text = crate::quotes::share_text(&doc.book, &doc.book.text(from.into(), to.into(), usize::MAX));
    doc.text(Some(&text))
}

/// Keeps `[from, to)` as a highlight. Save with [`forzac_state_save_quotes`].
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_quote_add(doc: *mut Document, from: ForzacLocator, to: ForzacLocator) {
    let quotes = &mut unsafe { &mut *doc }.quotes;
    let q = (Locator::from(from), Locator::from(to));
    if q.0 < q.1 && !quotes.contains(&q) {
        let i = quotes.partition_point(|x| *x < q);
        quotes.insert(i, q);
    }
}

/// Deletes the highlight `[from, to)`.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_quote_remove(doc: *mut Document, from: ForzacLocator, to: ForzacLocator) {
    let q = (Locator::from(from), Locator::from(to));
    unsafe { &mut *doc }.quotes.retain(|x| *x != q);
}

/// The highlights' ranges in reading order, valid until the next call of this function on `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_quote_places(doc: *mut Document, count: *mut u32) -> *const ForzacRange {
    let doc = unsafe { &mut *doc };
    doc.quote_places = doc.quotes.iter().map(|&(a, b)| ForzacRange { start: a.into(), end: b.into() }).collect();
    unsafe { *count = doc.quote_places.len() as u32 };
    doc.quote_places.as_ptr()
}

/// A highlight as the list shows it: its range, its text, the section it starts in (null when none) and the share of
/// the book before it.
#[repr(C)]
pub struct ForzacQuote {
    pub start: ForzacLocator,
    pub end: ForzacLocator,
    pub text: *const c_char,
    pub section: *const c_char,
    pub position: f32,
}

/// The highlights as the list shows them, in reading order; valid until the next call of this function on `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_quotes(doc: *mut Document, count: *mut u32) -> *const ForzacQuote {
    let doc = unsafe { &mut *doc };
    let entries = crate::quotes::entries(&doc.book, &doc.quotes);
    doc.quote_strings = entries.iter().flat_map(|e| [cstring(&e.text), cstring(e.section.as_deref().unwrap_or(""))]).collect();
    doc.quote_list = entries
        .iter()
        .zip(doc.quote_strings.chunks(2))
        .map(|(e, s)| ForzacQuote {
            start: e.start.into(),
            end: e.end.into(),
            text: s[0].as_ptr(),
            section: if e.section.is_some() { s[1].as_ptr() } else { std::ptr::null() },
            position: e.position,
        })
        .collect();
    unsafe { *count = doc.quote_list.len() as u32 };
    doc.quote_list.as_ptr()
}

/// All highlights as one text (Android's export); valid until the next string from `doc`.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_quotes_export(doc: *mut Document) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let text = crate::quotes::export(&doc.book, &crate::quotes::entries(&doc.book, &doc.quotes));
    doc.text(Some(&text))
}

/// The document's book, for searching on another thread; release it with [`forzac_book_release`].
pub struct BookRef(Arc<Book>);

/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book(doc: *const Document) -> *mut BookRef {
    Box::into_raw(Box::new(BookRef(unsafe { &*doc }.book.clone())))
}

/// # Safety
/// `book` must come from [`forzac_book`]; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_release(book: *mut BookRef) {
    if !book.is_null() {
        drop(unsafe { Box::from_raw(book) });
    }
}

/// A search match: the text `[start, end)`, a snippet with the match at bytes `[match_start, match_end)`, the section
/// (null when there is none) and the share of the book before it.
#[repr(C)]
pub struct ForzacHit {
    pub start: ForzacLocator,
    pub end: ForzacLocator,
    pub snippet: *const c_char,
    pub match_start: u32,
    pub match_end: u32,
    pub section: *const c_char,
    pub position: f32,
}

/// A search's matches, owned by the caller until [`forzac_search_free`].
pub struct Search {
    hits: Vec<ForzacHit>,
    _strings: Vec<CString>,
}

/// Searches `book` for `query` (the rules of [`crate::search`]); any thread. The matches are read with
/// [`forzac_search_hits`] and freed with [`forzac_search_free`].
///
/// # Safety
/// `book` from [`forzac_book`]; `query` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_search(book: *const BookRef, query: *const c_char) -> *mut Search {
    let hits = crate::search::search(&unsafe { &*book }.0, &unsafe { str(query) });
    let mut strings = Vec::with_capacity(hits.len() * 2);
    let mut out = Vec::with_capacity(hits.len());
    for h in &hits {
        let snippet = cstring(&h.snippet);
        let section = h.section.as_deref().map(cstring);
        out.push(ForzacHit {
            start: h.start.into(),
            end: h.end.into(),
            snippet: snippet.as_ptr(),
            match_start: h.matched.start as u32,
            match_end: h.matched.end as u32,
            section: section.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            position: h.position,
        });
        strings.push(snippet);
        strings.extend(section);
    }
    Box::into_raw(Box::new(Search { hits: out, _strings: strings }))
}

/// The matches of `search`, valid until it is freed.
///
/// # Safety
/// `search` from [`forzac_search`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_search_hits(search: *const Search, count: *mut u32) -> *const ForzacHit {
    let s = unsafe { &*search };
    unsafe { *count = s.hits.len() as u32 };
    s.hits.as_ptr()
}

/// # Safety
/// `search` from [`forzac_search`]; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_search_free(search: *mut Search) {
    if !search.is_null() {
        drop(unsafe { Box::from_raw(search) });
    }
}

/// A count of the book's pages for one style, made on the main thread and run on another ([`forzac_count_run`]).
pub struct Count {
    book: Arc<Book>,
    style: PageStyle,
    hyphenator: Option<Arc<Hyphenator>>,
    control: CountControl,
    pages: std::sync::Mutex<Option<BookPages>>,
}

/// A count of the book's pages for a window of `width` × `height` with `settings` (the style [`forzac_paginate`] would
/// use). Free it with [`forzac_count_free`].
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_count_new(doc: *const Document, width: f32, height: f32, settings: *const ForzacSettings) -> *mut Count {
    let doc = unsafe { &*doc };
    let (top, bottom, head) = doc.frame;
    let style = Settings::from(unsafe { *settings }).page_style(width, height).framed(top, bottom, head);
    Box::into_raw(Box::new(Count {
        book: doc.book.clone(),
        style,
        hyphenator: doc.hyphenator.clone(),
        control: CountControl::default(),
        pages: std::sync::Mutex::new(None),
    }))
}

/// Counts the pages: typesets the whole book, so call it on a background thread. Returns early after
/// [`forzac_count_stop`].
///
/// # Safety
/// `count` from [`forzac_count_new`], not freed while this runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_count_run(count: *const Count) {
    let count = unsafe { &*count };
    let pages = BookPages::count(&count.book, count.style, count.hyphenator.clone(), &count.control);
    *count.pages.lock().unwrap_or_else(|e| e.into_inner()) = pages;
}

/// Asks a running count to stop (between chapters); any thread.
///
/// # Safety
/// `count` from [`forzac_count_new`], not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_count_stop(count: *const Count) {
    unsafe { &*count }.control.stop();
}

/// The reader moved (a turn, a scroll): the count waits before its next chapter until the reader has not moved for half
/// a second; any thread.
///
/// # Safety
/// `count` from [`forzac_count_new`], not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_count_moved(count: *const Count) {
    unsafe { &*count }.control.moved();
}

/// Moves a finished count's pages into `doc` when they were counted for its current style; true when it did (the
/// pages' feet change: draw them again).
///
/// # Safety
/// `doc` from [`forzac_open`]; `count` from [`forzac_count_new`] for it, after [`forzac_count_run`] returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_count_install(doc: *mut Document, count: *const Count) -> bool {
    let (doc, count) = unsafe { (&mut *doc, &*count) };
    let Some(pages) = count.pages.lock().unwrap_or_else(|e| e.into_inner()).take() else { return false };
    if doc.style != Some(*pages.style()) {
        return false;
    }
    doc.pages = Some(pages);
    true
}

/// # Safety
/// `count` from [`forzac_count_new`], not running; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_count_free(count: *mut Count) {
    if !count.is_null() {
        drop(unsafe { Box::from_raw(count) });
    }
}

/// The book's pages for the current style; 0 while they are not counted.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_pages(doc: *const Document) -> u32 {
    unsafe { &*doc }.book_pages().map_or(0, |p| p.total() as u32)
}

/// The book page (from 0) holding `at`; 0 while the pages are not counted.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_page_of(doc: *const Document, at: ForzacLocator) -> u32 {
    unsafe { &*doc }.book_pages().map_or(0, |p| p.page_of(at.into()) as u32)
}

/// Where book page `page` (from 0) starts.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_page_start(doc: *const Document, page: u32) -> ForzacLocator {
    unsafe { &*doc }.book_pages().map_or(Locator::default(), |p| p.start(page as usize)).into()
}

/// The book page (from 0) of each chapter's first page, valid until the next call; none while the pages are not
/// counted.
///
/// # Safety
/// `doc` must come from [`forzac_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_chapter_starts(doc: *mut Document, count: *mut u32) -> *const u32 {
    let doc = unsafe { &mut *doc };
    doc.chapter_starts = doc.book_pages().map_or(Vec::new(), |p| p.chapter_starts().iter().map(|&s| s as u32).collect());
    unsafe { *count = doc.chapter_starts.len() as u32 };
    doc.chapter_starts.as_ptr()
}

/// The title of the section `at` is in, else the book's title; valid until the next string.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_section(doc: *mut Document, at: ForzacLocator) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let section = doc.book.section_at(at.into());
    doc.text(Some(&section))
}

/// Minutes of reading from `at` to the end of its chapter (1000 characters a minute, rounded).
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_minutes_left(doc: *const Document, at: ForzacLocator) -> u32 {
    unsafe { &*doc }.book.minutes_left(at.into()) as u32
}

/// The menu's line of time left from `at` to the end of its chapter, or of the book with `book`, in the interface
/// language ("7 min left in chapter", "3 h 25 min left in book"); valid until the next string from the document.
///
/// # Safety
/// `doc` must come from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_time_left(doc: *mut Document, at: ForzacLocator, book: bool) -> *const c_char {
    let doc = unsafe { &mut *doc };
    let minutes = if book { doc.book.book_minutes_left(at.into()) } else { doc.book.minutes_left(at.into()) };
    doc.text(Some(&crate::model::time_left(minutes, book)))
}

/// Sets the interface language from the preferred languages, comma separated, preferred first (`ru-RU,en`).
///
/// # Safety
/// `locales` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_language(locales: *const c_char) {
    let locales = unsafe { str(locales) };
    crate::i18n::set_language(crate::i18n::Language::from_locales(locales.split(',').map(str::trim)));
}

/// Sets the interface language: the reader's choice kept in `state`, else the first of the preferred languages, comma
/// separated, preferred first (`ru-RU,en`).
///
/// # Safety
/// `state` from [`forzac_state_open`]; `locales` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_choose_language(state: *const State, locales: *const c_char) {
    let (state, locales) = (unsafe { &*state }, unsafe { str(locales) });
    let setting = state.store.setting(crate::i18n::SETTING);
    crate::i18n::set_language(crate::i18n::Language::choose(setting, locales.split(',').map(str::trim)));
}

/// The reader's choice of language in the settings: 0 as the system, 1 English, 2 Russian.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_language_choice(state: *const State) -> u32 {
    match unsafe { &*state }.store.setting(crate::i18n::SETTING) {
        Some("en") => 1,
        Some("ru") => 2,
        _ => 0,
    }
}

/// Keeps the reader's choice of language (as [`forzac_language_choice`] returns it); false when the state cannot be
/// written. It takes effect at the next start.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_language_choice(state: *mut State, choice: u32) -> bool {
    let code = match choice {
        1 => crate::i18n::Language::English.code(),
        2 => crate::i18n::Language::Russian.code(),
        _ => "",
    };
    unsafe { &mut *state }.store.set_setting(crate::i18n::SETTING, code).is_ok()
}

/// A static string as a C string, made once.
fn c_static(s: &'static str) -> *const c_char {
    static STRINGS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<&'static str, CString>>> = std::sync::OnceLock::new();
    let mut map = STRINGS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    map.entry(s).or_insert_with(|| cstring(s)).as_ptr()
}

/// `english` in the interface language; null when it stays English (the caller keeps its own). Valid for good.
///
/// # Safety
/// `english` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_tr(english: *const c_char) -> *const c_char {
    if crate::i18n::language() == crate::i18n::Language::English {
        return std::ptr::null();
    }
    match crate::i18n::russian(&unsafe { str(english) }) {
        Some(russian) => c_static(russian),
        None => std::ptr::null(),
    }
}

/// A count with its noun (`one` and `other` the English forms with `{n}`) in the interface language; valid until the
/// next call on this thread.
///
/// # Safety
/// `one` and `other` must be valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_tr_count(n: u32, one: *const c_char, other: *const c_char) -> *const c_char {
    thread_local!(static LAST: std::cell::RefCell<CString> = std::cell::RefCell::default());
    let text = crate::i18n::tr_count(n as usize, &unsafe { str(one) }, &unsafe { str(other) });
    LAST.with(|l| {
        *l.borrow_mut() = cstring(&text);
        l.borrow().as_ptr()
    })
}

/// The keys and the support line in the interface language (`platform` 0 Linux, 1 macOS), as `i18n::help_text`;
/// valid for good.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_help(platform: u32) -> *const c_char {
    keys_text(crate::i18n::help_text(help_platform(platform)))
}

/// The library window's keys, as `forzac_help` (`i18n::library_help_text`); valid for good.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_library_help(platform: u32) -> *const c_char {
    keys_text(crate::i18n::library_help_text(help_platform(platform)))
}

fn help_platform(platform: u32) -> crate::i18n::Platform {
    if platform == 1 { crate::i18n::Platform::Mac } else { crate::i18n::Platform::Linux }
}

/// A help text kept for good: one copy per distinct text (the language may change between calls).
fn keys_text(text: String) -> *const c_char {
    static TEXTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, &'static str>>> = std::sync::OnceLock::new();
    let mut texts = TEXTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let text: &'static str = texts.entry(text.clone()).or_insert_with(|| Box::leak(text.into_boxed_str()));
    c_static(text)
}

/// Where the bundled assets are (`fonts/<family>/…`): the families other than PT Serif are read from there.
///
/// # Safety
/// `dir` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_assets(dir: *const c_char) {
    fonts::set_assets(PathBuf::from(unsafe { str(dir) }.into_owned()));
}

/// The bundled font file of `font`, so the shell rasterises exactly what was shaped; null for a font read from a file.
///
/// # Safety
/// `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_font_data(font: u16, len: *mut usize) -> *const u8 {
    let Some(face) = FontId(font).face() else { return std::ptr::null() };
    let data = face.data();
    unsafe { *len = data.len() };
    data.as_ptr()
}

/// The file of `font` (another family's face or a fallback font): copies its path (NUL-terminated) into `path` and
/// sets `*index` to the face index in a collection. False for a bundled face, an unknown id or a path longer than
/// `capacity`.
///
/// # Safety
/// `path` must be writable for `capacity` bytes and `index` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_font_file(font: u16, path: *mut c_char, capacity: usize, index: *mut u32) -> bool {
    let Some(FontSource::File { path: file, index: i, .. }) = fonts::font_source(FontId(font)) else { return false };
    let bytes = file.as_os_str().as_encoded_bytes();
    if bytes.len() >= capacity {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), path.cast(), bytes.len());
        *path.add(bytes.len()) = 0;
        *index = i;
    }
    true
}

/// The variation-axis values `font` was shaped at (a variable family's face): up to `capacity` tags (the four letters
/// big-endian, as Core Text's axis identifiers) and values; returns how many. Zero for a font without variations.
///
/// # Safety
/// `tags` and `values` must be writable for `capacity` items.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_font_variations(font: u16, tags: *mut u32, values: *mut f32, capacity: u32) -> u32 {
    let Some(FontSource::File { variations, .. }) = fonts::font_source(FontId(font)) else { return 0 };
    let n = variations.len().min(capacity as usize);
    for (i, (tag, value)) in variations.iter().take(n).enumerate() {
        let tag = tag.bytes().chain(std::iter::repeat(b' ')).take(4).fold(0u32, |acc, b| acc << 8 | b as u32);
        unsafe {
            *tags.add(i) = tag;
            *values.add(i) = *value;
        }
    }
    n as u32
}

/// Whether `font` has colour glyphs (emoji), to be drawn in their own colours.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_font_is_color(font: u16) -> bool {
    fonts::font_is_color(FontId(font))
}

/// Finds a font file with character `ch`: writes its NUL-terminated path into `path` (`capacity` bytes) and its face
/// index into `*index`; returns false when there is none.
pub type ForzacFallback = extern "C" fn(ch: u32, path: *mut c_char, capacity: usize, index: *mut u32) -> bool;

/// Sets where fallback fonts come from, before the first paginate.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_set_fallback(provider: ForzacFallback) {
    fonts::set_fallback_provider(Box::new(move |ch| {
        let mut buf = vec![0u8; 4096];
        let mut index = 0;
        if !provider(ch as u32, buf.as_mut_ptr().cast(), buf.len(), &mut index) {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok()?;
        Some((PathBuf::from(path), index))
    }));
}

/// # Safety
/// `doc` must come from [`forzac_open`]; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_close(doc: *mut Document) {
    if !doc.is_null() {
        drop(unsafe { Box::from_raw(doc) });
    }
}

/// The default settings, with a computer's text sizes.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_settings_default() -> ForzacSettings {
    Settings::default().into()
}

/// The default settings of a device with `sizes` (0 a computer's and a tablet's, 1 a phone's).
#[unsafe(no_mangle)]
pub extern "C" fn forzac_settings_default_for(sizes: u32) -> ForzacSettings {
    Settings::defaults(pick(&Sizes::ALL, sizes)).into()
}

/// The theme shown for `settings`: the chosen one, else Light or Dark as the system prefers (an index into the
/// themes: Light, Sepia, Dark, Dawn, Wave, Forest).
///
/// # Safety
/// `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_settings_theme(settings: *const ForzacSettings, system_dark: bool) -> u32 {
    Settings::from(unsafe { *settings }).theme_index(system_dark) as u32
}

/// The text size of `settings` in logical pixels.
///
/// # Safety
/// `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_settings_text_size(settings: *const ForzacSettings) -> f32 {
    Settings::from(unsafe { *settings }).text_size()
}

/// Whether a window of `width` × `height` with `settings` shows two pages side by side; [`forzac_paginate`] then
/// typesets pages half its width.
///
/// # Safety
/// `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_settings_spread(settings: *const ForzacSettings, width: f32, height: f32) -> bool {
    Settings::from(unsafe { *settings }).spread(width, height)
}

/// How far a spread's pages are drawn towards the gutter ([`Settings::spread_inset`]); 0 when not a spread.
///
/// # Safety
/// `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_settings_spread_inset(settings: *const ForzacSettings, width: f32, height: f32) -> f32 {
    Settings::from(unsafe { *settings }).spread_inset(width, height)
}

/// How many text sizes a computer has (`ForzacSettings::size` is below it).
#[unsafe(no_mangle)]
pub extern "C" fn forzac_settings_size_count() -> u32 {
    TEXT_SIZES.len() as u32
}

/// How many text sizes the device of `settings` has (`ForzacSettings::size` is below it).
///
/// # Safety
/// `settings` must point to valid settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_settings_size_steps(settings: *const ForzacSettings) -> u32 {
    Settings::from(unsafe { *settings }).sizes.table().len() as u32
}

/// Switches `setting` (0 theme, 1 font, 2 size, 3 spacing, 4 alignment, 5 margins, 6 pages) to its next (`delta` 1)
/// or previous (−1) value: sizes stop at the ends, the others go round; a theme starts from the one shown.
///
/// # Safety
/// `settings` must point to valid, writable settings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_settings_step(settings: *mut ForzacSettings, setting: u32, delta: i32, system_dark: bool) {
    const SETTINGS: [Setting; 7] =
        [Setting::Theme, Setting::Font, Setting::Size, Setting::Spacing, Setting::Align, Setting::Margins, Setting::Turning];
    let Some(&setting) = SETTINGS.get(setting as usize) else { return };
    let mut s = Settings::from(unsafe { *settings });
    s.step(setting, delta, system_dark);
    unsafe { *settings = s.into() };
}

/// The reading state (positions, the library's books, settings) in the file at a path the shell chooses.
pub struct State {
    store: crate::state::Store,
    recent: Vec<ForzacRecent>,
    recent_strings: Vec<CString>,
    notice: CString,
    /// The Books folder or an imported book's path, as last returned.
    path: CString,
    /// The message after adding a folder, as last returned.
    message: CString,
    /// The shelf names, as last returned.
    shelf_names: CString,
    /// The books whose position the last sync set, one id a line.
    synced: CString,
    /// The settings' sync status, as last returned.
    status: CString,
    /// The stats window's period as last returned ([`forzac_stats`]).
    stats: Option<StatsOut>,
}

/// A book of the library.
#[repr(C)]
pub struct ForzacRecent {
    pub path: *const c_char,
    pub title: *const c_char,
    pub authors: *const c_char,
    pub progress: f32,
    pub id: *const c_char,
    /// False for a book in the Books folder that was never opened.
    pub opened: bool,
    /// The series' name, empty when none.
    pub series: *const c_char,
    /// The number in the series; negative when none.
    pub number: f32,
    /// The reader's shelves it is on, one per line.
    pub shelves: *const c_char,
}

impl State {
    /// Publishes `books` for the shell until the next call.
    fn publish(&mut self, books: Vec<crate::state::Entry>, count: *mut u32) -> *const ForzacRecent {
        self.recent_strings = books
            .iter()
            .flat_map(|e| {
                let series = e.series.as_ref().map_or("", |s| s.name.as_str());
                let shelves = e.shelves.join("\n");
                [
                    cstring(&e.path.to_string_lossy()),
                    cstring(&e.title),
                    cstring(&e.authors),
                    cstring(&e.id),
                    cstring(series),
                    cstring(&shelves),
                ]
            })
            .collect();
        self.recent = books
            .iter()
            .zip(self.recent_strings.chunks(6))
            .map(|(e, s)| ForzacRecent {
                path: s[0].as_ptr(),
                title: s[1].as_ptr(),
                authors: s[2].as_ptr(),
                progress: e.progress,
                id: s[3].as_ptr(),
                opened: e.opened > 0,
                series: s[4].as_ptr(),
                number: e.series.as_ref().and_then(|s| s.number).unwrap_or(-1.0),
                shelves: s[5].as_ptr(),
            })
            .collect();
        unsafe { *count = self.recent.len() as u32 };
        self.recent.as_ptr()
    }
}

/// Opens the state file at `path` (it need not exist yet).
///
/// # Safety
/// `path` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_open(path: *const c_char) -> *mut State {
    let path = unsafe { str(path) }.into_owned();
    Box::into_raw(Box::new(State {
        store: crate::state::Store::open(path),
        recent: Vec::new(),
        recent_strings: Vec::new(),
        notice: CString::default(),
        message: CString::default(),
        synced: CString::default(),
        status: CString::default(),
        shelf_names: CString::default(),
        path: CString::default(),
        stats: None,
    }))
}

/// Where the document's book was left; false when it is not remembered.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`]; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_position(state: *const State, doc: *const Document, out: *mut ForzacLocator) -> bool {
    let (state, doc) = unsafe { (&*state, &*doc) };
    let Some(l) = state.store.position(&doc.book, &doc.path) else { return false };
    unsafe { *out = l.into() };
    true
}

/// Remembers that the document's book is read at `at`; false when the file cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_save_position(state: *mut State, doc: *const Document, at: ForzacLocator, finished: bool) -> bool {
    let (state, doc) = unsafe { (&mut *state, &*doc) };
    let saved = state.store.save_position(&doc.book, &doc.path, at.into(), finished).is_ok();
    // A finished book is in the log (`reading-log`).
    saved && (!finished || crate::log::finish(&state.store, &doc.book, crate::sync::now()).is_ok())
}

/// Up to `n` books whose files still exist, the last read first; valid until the next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_recent(state: *mut State, n: u32, count: *mut u32) -> *const ForzacRecent {
    let state = unsafe { &mut *state };
    let books = state.store.recent(n as usize).into_iter().cloned().collect();
    state.publish(books, count)
}

/// Reads the state file again, after another handle (a background import) wrote it.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_reload(state: *mut State) {
    unsafe { &mut *state }.store.reload();
}

/// The Books folder (`library::books_folder`) in `home`, made when missing; the first time, the remembered books are
/// copied into it, which may take a while: call it off the main thread. Null when it cannot be made; valid until the
/// next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `home` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_books_folder(state: *mut State, home: *const c_char) -> *const c_char {
    let state = unsafe { &mut *state };
    let home = PathBuf::from(unsafe { str(home) }.into_owned());
    let Ok(folder) = crate::library::books_folder(&home, crate::i18n::language(), &mut state.store) else { return std::ptr::null() };
    state.path = cstring(&folder.to_string_lossy());
    state.path.as_ptr()
}

/// Copies the book at `path` into the Books folder (`library::import`; [`forzac_books_folder`] first) and returns the
/// path to open: the copy, the copy already there, or `path` itself inside the folder. Null when it cannot be read or
/// copied, with the reason in `*error` as [`forzac_open`] gives it. Off the main thread; valid until the next call on
/// `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `path` a valid NUL-terminated string; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_import(state: *mut State, path: *const c_char, error: *mut u32) -> *const c_char {
    let state = unsafe { &mut *state };
    let src = PathBuf::from(unsafe { str(path) }.into_owned());
    let result = match crate::library::remembered_folder(&state.store) {
        Some(folder) => crate::library::import(&src, &folder, &mut state.store),
        None => Err(crate::Error::Unavailable),
    };
    match result {
        Ok(copy) => {
            state.path = cstring(&copy.to_string_lossy());
            state.path.as_ptr()
        }
        Err(e) => {
            if !error.is_null() {
                unsafe { *error = error_code(e) };
            }
            std::ptr::null()
        }
    }
}

/// What adding a folder did (`library::Added`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ForzacAdded {
    pub added: u32,
    pub known: u32,
    pub failed: u32,
}

/// Adds the folder `src` to the Books folder (`library::import_folder`): `progress(ctx, done, found)` hears the count
/// on the calling thread before each file and at the end. Nothing is added before [`forzac_books_folder`] made the
/// folder. Off the main thread, with a state handle of its own.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `src` a valid NUL-terminated string; `ctx` whatever `progress` expects.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_import_folder(
    state: *mut State,
    src: *const c_char,
    progress: Option<extern "C" fn(*mut c_void, u32, u32)>,
    ctx: *mut c_void,
) -> ForzacAdded {
    let state = unsafe { &mut *state };
    let src = PathBuf::from(unsafe { str(src) }.into_owned());
    let Some(folder) = crate::library::remembered_folder(&state.store) else { return ForzacAdded { added: 0, known: 0, failed: 0 } };
    let added = crate::library::import_folder(&src, &folder, &mut state.store, |done, found| {
        if let Some(progress) = progress {
            progress(ctx, done as u32, found as u32);
        }
    });
    ForzacAdded { added: added.added as u32, known: added.known as u32, failed: added.failed as u32 }
}

/// Makes `path` the Books folder, moving the books there when `move_books` (`library::change_folder`); off the main
/// thread with a state handle of its own. False when `path` is not a folder Forzac can write to. `*message` is the
/// message for the reader or null, valid until the next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `path` a valid NUL-terminated string; `message` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_change_books_folder(
    state: *mut State,
    path: *const c_char,
    move_books: bool,
    message: *mut *const c_char,
) -> bool {
    let state = unsafe { &mut *state };
    let path = PathBuf::from(unsafe { str(path) }.into_owned());
    unsafe { *message = std::ptr::null() };
    let Ok(moved) = crate::library::change_folder(&path, &mut state.store, move_books) else { return false };
    if let Some(text) = moved.message() {
        state.message = cstring(&text);
        unsafe { *message = state.message.as_ptr() };
    }
    true
}

/// "Send to Kindle" (`kindle::send_to_kindle`) for the book at `path` titled `title`, with the reader's edits from
/// `state`; the message for the reader, valid until the next call on `state`. Off the main thread, with a state handle
/// of its own.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `path` and `title` valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_send_to_kindle(state: *mut State, path: *const c_char, title: *const c_char) -> *const c_char {
    let state = unsafe { &mut *state };
    let path = PathBuf::from(unsafe { str(path) }.into_owned());
    let edits = std::fs::read(&path).map(|b| state.store.edits_of(&crate::state::book_id(&b))).unwrap_or_default();
    let message = crate::kindle::send_to_kindle(&path, &edits, &unsafe { str(title) });
    state.message = cstring(&message);
    state.message.as_ptr()
}

/// Syncs the reading data with the other devices through the Books folder's sync folder (`sync::sync`); false when it
/// cannot be read or written. Off the main thread, with a state handle of its own, after [`forzac_books_folder`].
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_sync(state: *mut State) -> bool {
    let state = unsafe { &mut *state };
    let moved = crate::library::remembered_folder(&state.store).map(|folder| crate::sync::sync(&folder, &mut state.store));
    state.synced = cstring(&moved.as_ref().and_then(|m| m.as_ref().ok()).map(|ids| ids.join("\n")).unwrap_or_default());
    matches!(moved, Some(Ok(_)))
}

/// Names this computer in its sync file (`sync::set_device_name`), at start.
///
/// # Safety
/// `name` must be a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_device_name(name: *const c_char) {
    crate::sync::set_device_name(&unsafe { str(name) });
}

/// The settings' sync status (`sync::status`), the times in the time zone `offset` seconds east of UTC, as lines: the
/// Books folder (empty when none), the state line, then each other device as `name\twhen`, the latest first. Valid
/// until the next call on `state`; reads the other devices' files, so off the main thread.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_sync_status(state: *mut State, offset: i32) -> *const c_char {
    let state = unsafe { &mut *state };
    let status = crate::sync::status(&state.store, offset.into());
    let line = |s: &str| s.replace(['\n', '\t'], " ");
    let mut text = format!("{}\n{}", line(&status.folder.unwrap_or_default().to_string_lossy()), line(&status.state));
    for (name, when) in &status.devices {
        text.push_str(&format!("\n{}\t{}", line(name), when));
    }
    state.status = cstring(&text);
    state.status.as_ptr()
}

/// The books whose position the last [`forzac_sync`] on `state` set, one id a line; valid until the next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_synced(state: *const State) -> *const c_char {
    unsafe { &*state }.synced.as_ptr()
}

/// The message after adding the folder named `name` (`library::Added::message`), or null when every book found was
/// added; valid until the next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `name` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_added_message(state: *mut State, added: ForzacAdded, name: *const c_char) -> *const c_char {
    let state = unsafe { &mut *state };
    let added = crate::library::Added { added: added.added as usize, known: added.known as usize, failed: added.failed as usize };
    match added.message(&unsafe { str(name) }) {
        Some(message) => {
            state.message = cstring(&message);
            state.message.as_ptr()
        }
        None => std::ptr::null(),
    }
}

/// The library (`library::scan`): the remembered books whose files exist, the last opened first, then the Books
/// folder's books never opened; valid until the next call on `state`. Reads the folder: off the main thread when it
/// may hold new files.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `count` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_library_books(state: *mut State, count: *mut u32) -> *const ForzacRecent {
    let state = unsafe { &mut *state };
    let books = match crate::library::remembered_folder(&state.store) {
        Some(folder) => crate::library::scan(&folder, &mut state.store),
        None => state.store.books().into_iter().cloned().collect(),
    };
    state.publish(books, count)
}

/// Forgets the book `id` (removed from the library); false when the file cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `id` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_forget(state: *mut State, id: *const c_char) -> bool {
    let state = unsafe { &mut *state };
    state.store.forget(&unsafe { str(id) }).is_ok()
}

/// Where the latest release is asked for (`update::RELEASES`); valid for good.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_update_releases() -> *const c_char {
    c_static(crate::update::RELEASES)
}

/// Where a newer version is downloaded (`update::PAGE`); valid for good.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_update_page() -> *const c_char {
    c_static(crate::update::PAGE)
}

/// Whether the library should ask for the latest release now.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_update_due(state: *const State) -> bool {
    crate::update::due(&unsafe { &*state }.store)
}

/// Remembers the releases URL's `answer`; false when it names no release version.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `answer` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_update_record(state: *mut State, answer: *const c_char) -> bool {
    crate::update::record(&mut unsafe { &mut *state }.store, &unsafe { str(answer) })
}

/// The newer version the library offers, null when none; valid until the next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_update_notice(state: *mut State) -> *const c_char {
    let state = unsafe { &mut *state };
    let Some(version) = crate::update::notice(&state.store) else { return std::ptr::null() };
    state.notice = cstring(version);
    state.notice.as_ptr()
}

/// Remembers the answer to a check the reader asked for: 1 a newer version is out (`forzac_update_notice` names it, even
/// if it was dismissed), 0 this build is the latest, -1 the answer names no release or the state cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `answer` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_update_asked(state: *mut State, answer: *const c_char) -> i32 {
    match crate::update::record_asked(&mut unsafe { &mut *state }.store, Some(&unsafe { str(answer) })) {
        crate::update::Checked::Newer(_) => 1,
        crate::update::Checked::Latest => 0,
        crate::update::Checked::Failed => -1,
    }
}

/// This build's version (`update::VERSION`); valid for good.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_update_version() -> *const c_char {
    c_static(crate::update::VERSION)
}

/// Hides the offered version until a newer one is released; false when the file cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_update_dismiss(state: *mut State) -> bool {
    crate::update::dismiss(&mut unsafe { &mut *state }.store).is_ok()
}

/// How a book matches the library's search `query` (lower first); -1 when it does not.
///
/// # Safety
/// The four must be valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_library_rank(
    query: *const c_char,
    title: *const c_char,
    authors: *const c_char,
    series: *const c_char,
) -> i32 {
    let (query, title, authors) = unsafe { (str(query), str(title), str(authors)) };
    let series = unsafe { str(series) };
    crate::library::rank(&query, &title, &authors, &series).map_or(-1, |r| r as i32)
}

/// A book as the library's views sort it (`library::arrange`).
#[repr(C)]
pub struct ForzacBookKey {
    pub title: *const c_char,
    pub authors: *const c_char,
    /// Empty when none.
    pub series: *const c_char,
    /// Negative when none.
    pub number: f32,
    pub progress: f32,
    pub opened: bool,
    /// The reader's shelves it is on, one per line.
    pub shelves: *const c_char,
}

/// The groups of a view: `count` groups, group `i` holds `books[starts[i]..starts[i + 1]]` (indices into the books
/// given) under `headings[i]` (null for none); `starts` has `count + 1` entries.
#[repr(C)]
pub struct ForzacGroups {
    pub count: u32,
    pub starts: *const u32,
    pub headings: *const *const c_char,
    pub books: *const u32,
}

/// What [`forzac_library_arrange`] returned, alive until [`forzac_groups_free`].
pub struct Groups {
    view: ForzacGroups,
    _starts: Vec<u32>,
    _headings: Vec<*const c_char>,
    _strings: Vec<CString>,
    _books: Vec<u32>,
}

/// The `n` `books` in `view` (0 Recent, 1 Title, 2 Author, 3 Series, 4 Shelves; `library::arrange`); free with
/// [`forzac_groups_free`].
///
/// # Safety
/// `books` points at `n` keys with valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_library_arrange(books: *const ForzacBookKey, n: u32, view: u32) -> *mut Groups {
    let keys = if n == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(books, n as usize) } };
    let entries: Vec<crate::state::Entry> = keys
        .iter()
        .map(|k| crate::state::Entry {
            title: unsafe { str(k.title) }.into_owned(),
            authors: unsafe { str(k.authors) }.into_owned(),
            series: crate::model::Series::parse(&unsafe { str(k.series) }, (k.number >= 0.0).then(|| k.number.to_string()).as_deref()),
            progress: k.progress,
            opened: u64::from(k.opened),
            shelves: unsafe { str(k.shelves) }.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect(),
            ..Default::default()
        })
        .collect();
    let view = crate::library::View::ALL.get(view as usize).copied().unwrap_or_default();
    let groups = crate::library::arrange(&entries, view);
    let strings: Vec<CString> = groups.iter().map(|g| cstring(g.heading.as_deref().unwrap_or(""))).collect();
    let headings: Vec<*const c_char> =
        groups.iter().zip(&strings).map(|(g, s)| if g.heading.is_some() { s.as_ptr() } else { std::ptr::null() }).collect();
    let mut starts = vec![0u32];
    let mut ordered = Vec::new();
    for g in &groups {
        ordered.extend(g.books.iter().map(|&i| i as u32));
        starts.push(ordered.len() as u32);
    }
    let view = ForzacGroups { count: groups.len() as u32, starts: starts.as_ptr(), headings: headings.as_ptr(), books: ordered.as_ptr() };
    Box::into_raw(Box::new(Groups { view, _starts: starts, _headings: headings, _strings: strings, _books: ordered }))
}

/// The groups' view of `groups`.
///
/// # Safety
/// `groups` from [`forzac_library_arrange`], not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_groups(groups: *const Groups) -> *const ForzacGroups {
    &unsafe { &*groups }.view
}

/// # Safety
/// `groups` from [`forzac_library_arrange`], or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_groups_free(groups: *mut Groups) {
    if !groups.is_null() {
        drop(unsafe { Box::from_raw(groups) });
    }
}

/// Every shelf with a book on it, A to Z, one per line (`Store::shelf_names`); valid until the next call on `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_shelf_names(state: *mut State) -> *const c_char {
    let state = unsafe { &mut *state };
    state.shelf_names = cstring(&state.store.shelf_names().join("\n"));
    state.shelf_names.as_ptr()
}

/// Puts the book `id` on the shelf `name` or takes it off (`Store::set_shelf`); false when the state cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `id` and `name` valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_shelf(state: *mut State, id: *const c_char, name: *const c_char, on: bool) -> bool {
    let (id, name) = unsafe { (str(id), str(name)) };
    unsafe { &mut *state }.store.set_shelf(&id, &name, on).is_ok()
}

/// The library's remembered view (0 Recent, 1 Title, 2 Author, 3 Series, 4 Shelves).
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_library_view(state: *const State) -> u32 {
    crate::library::View::from_key(unsafe { &*state }.store.setting(crate::library::VIEW)) as u32
}

/// Remembers the library's view; false when the state cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_set_library_view(state: *mut State, view: u32) -> bool {
    let view = crate::library::View::ALL.get(view as usize).copied().unwrap_or_default();
    unsafe { &mut *state }.store.set_setting(crate::library::VIEW, view.key()).is_ok()
}

/// The selection moved through `n` laid-out groups, `sizes` holding (books, columns) pairs (`library::step`).
///
/// # Safety
/// `sizes` points at `2 * n` numbers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_library_step(sizes: *const u32, n: u32, at: u32, dx: i32, dy: i32) -> u32 {
    let sizes = if n == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(sizes, 2 * n as usize) } };
    let groups: Vec<(usize, usize)> = sizes.chunks(2).map(|p| (p[0] as usize, p[1] as usize)).collect();
    crate::library::step(&groups, at as usize, dx, dy) as u32
}

/// "About the book" (`library::BookInfo`); strings valid until [`forzac_book_info_free`].
#[repr(C)]
pub struct ForzacBookInfo {
    pub title: *const c_char,
    pub authors: *const c_char,
    pub series: *const c_char,
    pub details: *const c_char,
    pub annotation: *const c_char,
}

pub struct BookInfo {
    view: ForzacBookInfo,
    _strings: [CString; 5],
}

/// The information on `doc` for "About the book", with the reader's edits from `state`; free with
/// [`forzac_book_info_free`].
///
/// # Safety
/// `state` from [`forzac_state_open`]; `doc` from [`forzac_open`], not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_info(state: *const State, doc: *const Document) -> *mut BookInfo {
    let book = &unsafe { &*doc }.book;
    let info = crate::library::book_info(book, &unsafe { &*state }.store.edits_of(&book.id));
    let strings = [info.title, info.authors, info.series, info.details, info.annotation].map(|s| cstring(&s));
    let view = ForzacBookInfo {
        title: strings[0].as_ptr(),
        authors: strings[1].as_ptr(),
        series: strings[2].as_ptr(),
        details: strings[3].as_ptr(),
        annotation: strings[4].as_ptr(),
    };
    Box::into_raw(Box::new(BookInfo { view, _strings: strings }))
}

/// # Safety
/// `info` from [`forzac_book_info`], not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_info_view(info: *const BookInfo) -> *const ForzacBookInfo {
    &unsafe { &*info }.view
}

/// # Safety
/// `info` from [`forzac_book_info`], or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_book_info_free(info: *mut BookInfo) {
    if !info.is_null() {
        drop(unsafe { Box::from_raw(info) });
    }
}

/// The "Edit…" form's text (`library::Fields`); strings valid until [`forzac_fields_free`].
#[repr(C)]
pub struct ForzacFields {
    pub title: *const c_char,
    pub authors: *const c_char,
    pub series: *const c_char,
    pub number: *const c_char,
    pub genres: *const c_char,
}

pub struct Fields {
    view: ForzacFields,
    _strings: [CString; 5],
}

/// The form for `doc` filled with its details as the library shows them (`library::fields`); free with
/// [`forzac_fields_free`].
///
/// # Safety
/// `state` from [`forzac_state_open`]; `doc` from [`forzac_open`], not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_edit_fields(state: *const State, doc: *const Document) -> *mut Fields {
    let book = &unsafe { &*doc }.book;
    let f = crate::library::fields(book, &unsafe { &*state }.store.edits_of(&book.id));
    let strings = [f.title, f.authors, f.series, f.number, f.genres].map(|s| cstring(&s));
    let view = ForzacFields {
        title: strings[0].as_ptr(),
        authors: strings[1].as_ptr(),
        series: strings[2].as_ptr(),
        number: strings[3].as_ptr(),
        genres: strings[4].as_ptr(),
    };
    Box::into_raw(Box::new(Fields { view, _strings: strings }))
}

/// # Safety
/// `fields` from [`forzac_edit_fields`], not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_fields_view(fields: *const Fields) -> *const ForzacFields {
    &unsafe { &*fields }.view
}

/// # Safety
/// `fields` from [`forzac_edit_fields`], or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_fields_free(fields: *mut Fields) {
    if !fields.is_null() {
        drop(unsafe { Box::from_raw(fields) });
    }
}

/// Keeps the edits the form `fields` makes to `doc` (`library::edits_from`); false when the state cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `doc` from [`forzac_open`], not closed; `fields`' strings valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_save_edits(state: *mut State, doc: *const Document, fields: ForzacFields) -> bool {
    let book = &unsafe { &*doc }.book;
    let s = |p: *const c_char| unsafe { str(p) }.into_owned();
    let form = crate::library::Fields {
        title: s(fields.title),
        authors: s(fields.authors),
        series: s(fields.series),
        number: s(fields.number),
        genres: s(fields.genres),
    };
    let edits = crate::library::edits_from(book, &form);
    unsafe { &mut *state }.store.set_edits(&book.id, edits).is_ok()
}

/// Drops the reader's edits of the book `id`; false when the state cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `id` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_reset_edits(state: *mut State, id: *const c_char) -> bool {
    let id = unsafe { str(id) };
    unsafe { &mut *state }.store.set_edits(&id, crate::state::Edits::default()).is_ok()
}

/// A generated cover's look (`library::CoverStyle`).
#[repr(C)]
pub struct ForzacCoverStyle {
    pub marble: bool,
    pub cloth: u32,
    pub spine: u32,
    pub seed: i32,
    pub title_scale: f32,
    pub title_lines: u32,
}

/// The generated cover of the book `id` titled `title`.
///
/// # Safety
/// Both must be valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_cover_style(id: *const c_char, title: *const c_char) -> ForzacCoverStyle {
    let s = crate::library::cover_style(&unsafe { str(id) }, &unsafe { str(title) });
    ForzacCoverStyle {
        marble: s.marble,
        cloth: s.cloth,
        spine: s.spine,
        seed: s.seed,
        title_scale: s.title_scale,
        title_lines: s.title_lines,
    }
}

/// Marbled paper `width` × `height` as opaque RGBA into `out`.
///
/// # Safety
/// `out` must hold `width * height * 4` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_marble(seed: i32, width: u32, height: u32, out: *mut u8) {
    let pixels = crate::library::marble(seed, width as usize, height as usize);
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), out, pixels.len()) };
}

/// The empty library's sample page in the interface language: lines of the running head, the chapter title, its
/// subtitle (may be empty), the folio, then one line per paragraph (with soft hyphens). Valid for good.
#[unsafe(no_mangle)]
pub extern "C" fn forzac_sample_page() -> *const c_char {
    static PAGES: [std::sync::OnceLock<CString>; 2] = [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
    PAGES[crate::i18n::language() as usize]
        .get_or_init(|| {
            let p = crate::library::sample_page();
            let mut lines: Vec<String> = [p.head, p.title, p.subtitle, p.folio].map(str::to_owned).to_vec();
            lines.extend(p.paragraphs.iter().map(|t| crate::library::soft_hyphens(t, p.language)));
            cstring(&lines.join("\n"))
        })
        .as_ptr()
}

/// Takes the document's bookmarks from `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_load_bookmarks(state: *const State, doc: *mut Document) {
    let (state, doc) = unsafe { (&*state, &mut *doc) };
    doc.bookmarks = state.store.bookmarks(&doc.book);
    doc.bookmarks_saved = doc.bookmarks.clone();
}

/// Remembers in `state` what changed in the document's bookmarks since they were loaded or saved, over what the state
/// holds now (a sync or another window may have changed it); the document then has them all. False when the file cannot
/// be written.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_save_bookmarks(state: *mut State, doc: *mut Document) -> bool {
    let (state, doc) = unsafe { (&mut *state, &mut *doc) };
    match state.store.change_bookmarks_of(&doc.book.id, &doc.bookmarks_saved, &doc.bookmarks) {
        Ok(held) => {
            doc.bookmarks_saved = held.clone();
            doc.bookmarks = held;
            true
        }
        Err(_) => false,
    }
}

/// Takes the document's highlights from `state`.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_load_quotes(state: *const State, doc: *mut Document) {
    let (state, doc) = unsafe { (&*state, &mut *doc) };
    doc.quotes = state.store.quotes(&doc.book);
    doc.quotes_saved = doc.quotes.clone();
}

/// Remembers the document's highlights as [`forzac_state_save_bookmarks`] does its bookmarks.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_save_quotes(state: *mut State, doc: *mut Document) -> bool {
    let (state, doc) = unsafe { (&mut *state, &mut *doc) };
    match state.store.change_quotes_of(&doc.book.id, &doc.quotes_saved, &doc.quotes) {
        Ok(held) => {
            doc.quotes_saved = held.clone();
            doc.quotes = held;
            true
        }
        Err(_) => false,
    }
}

/// The settings remembered in `state` (defaults for anything missing or unknown); the defaults for a null `state`.
///
/// # Safety
/// `state` null or from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_settings(state: *const State) -> ForzacSettings {
    unsafe { forzac_state_settings_for(state, 0) }
}

/// The settings remembered in `state` on a device with `sizes` (0 a computer's and a tablet's, 1 a phone's): a size
/// remembered from the other scale becomes the nearest of this one; defaults when `state` is null.
///
/// # Safety
/// `state` from [`forzac_state_open`] or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_settings_for(state: *const State, sizes: u32) -> ForzacSettings {
    let sizes = pick(&Sizes::ALL, sizes);
    match unsafe { state.as_ref() } {
        Some(state) => Settings::load_with(&state.store, sizes).into(),
        None => Settings::defaults(sizes).into(),
    }
}

/// Remembers `settings` in `state`; false when the file cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`]; `settings` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_save_settings(state: *mut State, settings: *const ForzacSettings) -> bool {
    let state = unsafe { &mut *state };
    Settings::from(unsafe { *settings }).save(&mut state.store).is_ok()
}

/// # Safety
/// `state` must come from [`forzac_state_open`]; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_close(state: *mut State) {
    if !state.is_null() {
        drop(unsafe { Box::from_raw(state) });
    }
}

// region The reading log and the stats (`reading-log`, `reading-stats`)

/// Counts a reader's event at `at`: 0 a key, click or scroll, 1 a move by turning or scrolling, 2 a jump, 3 leaving;
/// `offset`: the local time zone, seconds east of UTC.
///
/// # Safety
/// `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_reading_event(doc: *mut Document, kind: u32, at: ForzacLocator, offset: i32) {
    use crate::log::Event;
    let doc = unsafe { &mut *doc };
    let event = match kind {
        1 => Event::Moved,
        2 => Event::Jumped,
        3 => Event::Paused,
        _ => Event::Active,
    };
    doc.reading.event(&doc.book, event, at.into(), crate::sync::now(), offset.into());
}

/// Appends the document's reading to the log: when `leaving`, everything; else only once a minute. On `opened`, also
/// remembers the book's first opening. False when the log cannot be written.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_log(state: *mut State, doc: *mut Document, leaving: bool, opened: bool) -> bool {
    let (state, doc) = unsafe { (&mut *state, &mut *doc) };
    let now = crate::sync::now();
    if opened && crate::log::opened(&state.store, &doc.book.id, now).is_err() {
        return false;
    }
    let sums = doc.reading.due(now, leaving);
    crate::log::append(&mut state.store, &doc.book.id, &sums, now).is_ok()
}

/// Fills the document's end page totals (the book's line and the month's) from the log, as of now in the zone
/// `offset`; the next [`forzac_end_page`] shows them.
///
/// # Safety
/// `state` from [`forzac_state_open`], `doc` from [`forzac_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_state_end_lines(state: *const State, doc: *mut Document, offset: i32) {
    let (state, doc) = unsafe { (&*state, &mut *doc) };
    let (now, offset) = (crate::sync::now(), i64::from(offset));
    let log = crate::log::load(&state.store).unwrap_or_default().as_if_finished(&doc.book, now);
    doc.end_lines = crate::layout::EndLines {
        book: crate::stats::book_line(&log, &doc.book.id, doc.quotes.len(), doc.bookmarks.len(), now, offset),
        month: crate::stats::month_line(&log, now, offset),
    };
}

/// A day of the stats window's calendar.
#[repr(C)]
pub struct ForzacStatsCell {
    /// Days since 1970-01-01.
    pub day: i64,
    pub rect: ForzacRect,
    /// 0–4.
    pub level: u8,
    pub today: bool,
    pub future: bool,
    /// The day of the month; 0 when the calendar shows no numbers (a year).
    pub number: u32,
    pub minutes: u32,
}

/// A weekday's or month's name over the calendar.
#[repr(C)]
pub struct ForzacStatsLabel {
    pub text: *const c_char,
    pub rect: ForzacRect,
    pub centered: bool,
}

/// A finished book: its title and "authors · date".
#[repr(C)]
pub struct ForzacStatsBook {
    pub title: *const c_char,
    pub caption: *const c_char,
}

/// What the stats window shows for a period ([`forzac_stats`]); valid until the next call on the state.
#[repr(C)]
pub struct ForzacStats {
    pub year: i32,
    /// 1–12; 0 for a year.
    pub month: u32,
    /// "October 2026" or "2026".
    pub title: *const c_char,
    /// For the picture: "October" and "2026", or "2026" and "".
    pub big: *const c_char,
    pub small: *const c_char,
    /// "forzac-2026-10.png".
    pub file_name: *const c_char,
    /// Time, books, days: the figures and their captions.
    pub figures: [*const c_char; 3],
    pub captions: [*const c_char; 3],
    pub can_previous: bool,
    pub can_next: bool,
    pub height: f32,
    pub radius: f32,
    pub cells: *const ForzacStatsCell,
    pub cell_count: u32,
    pub labels: *const ForzacStatsLabel,
    pub label_count: u32,
    pub books: *const ForzacStatsBook,
    pub book_count: u32,
}

/// The owned data behind a [`ForzacStats`].
struct StatsOut {
    strings: Vec<CString>,
    cells: Vec<ForzacStatsCell>,
    labels: Vec<ForzacStatsLabel>,
    books: Vec<ForzacStatsBook>,
    day: CString,
}

/// The stats of a period as of now in the zone `offset` (seconds east of UTC): `month` 1–12 of `year`, 0 for the
/// year, or the current month when `year` is 0; the calendar laid out `width` points wide at `scale`, a year `columns`
/// months a row. Reads the log.
///
/// # Safety
/// `state` from [`forzac_state_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_stats(
    state: *mut State,
    year: i32,
    month: u32,
    width: f32,
    scale: f32,
    columns: u32,
    offset: i32,
) -> ForzacStats {
    use crate::stats::{Period, view};
    let state = unsafe { &mut *state };
    let (now, offset) = (crate::sync::now(), i64::from(offset));
    let period = match (year, month) {
        (0, _) => Period::month_of(crate::log::day_number(now, offset)),
        (y, 0) => Period::Year(y.into()),
        (y, m) => Period::Month { year: y.into(), month: m.clamp(1, 12) },
    };
    let log = crate::log::load(&state.store).unwrap_or_default();
    let v = view(&log, period, now, offset, width, scale, columns as usize);
    let (big, small) = period.big_and_small();
    let mut strings: Vec<CString> = [v.title.clone(), big, small, period.file_name()].iter().map(|s| cstring(s)).collect();
    strings.extend(v.figures.iter().flat_map(|(f, c)| [cstring(f), cstring(c)]));
    let cells = v
        .cells
        .iter()
        .map(|c| ForzacStatsCell {
            day: c.day,
            rect: c.rect.into(),
            level: c.level,
            today: c.today,
            future: c.future,
            number: c.number.unwrap_or(0),
            minutes: c.minutes as u32,
        })
        .collect();
    let label_texts: Vec<CString> = v.labels.iter().map(|l| cstring(&l.text)).collect();
    let book_texts: Vec<(CString, CString)> = v.books.iter().map(|(t, c)| (cstring(t), cstring(c))).collect();
    let labels = v
        .labels
        .iter()
        .zip(&label_texts)
        .map(|(l, t)| ForzacStatsLabel { text: t.as_ptr(), rect: l.rect.into(), centered: l.centered })
        .collect();
    let books = book_texts.iter().map(|(t, c)| ForzacStatsBook { title: t.as_ptr(), caption: c.as_ptr() }).collect();
    strings.extend(label_texts);
    strings.extend(book_texts.into_iter().flat_map(|(t, c)| [t, c]));
    let out = state.stats.insert(StatsOut { strings, cells, labels, books, day: CString::default() });
    let s = &out.strings;
    let (y, m) = match period {
        Period::Month { year, month } => (year as i32, month),
        Period::Year(year) => (year as i32, 0),
    };
    ForzacStats {
        year: y,
        month: m,
        title: s[0].as_ptr(),
        big: s[1].as_ptr(),
        small: s[2].as_ptr(),
        file_name: s[3].as_ptr(),
        figures: [s[4].as_ptr(), s[6].as_ptr(), s[8].as_ptr()],
        captions: [s[5].as_ptr(), s[7].as_ptr(), s[9].as_ptr()],
        can_previous: v.can_previous,
        can_next: v.can_next,
        height: v.height,
        radius: v.radius,
        cells: out.cells.as_ptr(),
        cell_count: out.cells.len() as u32,
        labels: out.labels.as_ptr(),
        label_count: out.labels.len() as u32,
        books: out.books.as_ptr(),
        book_count: out.books.len() as u32,
    }
}

/// The line under the calendar for a clicked day ("18 October · 52 min"); valid until the next call on the state.
///
/// # Safety
/// `state` from [`forzac_state_open`], after [`forzac_stats`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forzac_stats_day(state: *mut State, day: i64, minutes: u32) -> *const c_char {
    let state = unsafe { &mut *state };
    let Some(out) = state.stats.as_mut() else { return c"".as_ptr() };
    out.day = cstring(&crate::stats::day_line(day, minutes.into()));
    out.day.as_ptr()
}

// endregion

#[cfg(test)]
mod tests;
