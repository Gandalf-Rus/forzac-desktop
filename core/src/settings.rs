//! The reader's settings: the agreed presets (shared with the Android app), their defaults, how they are stored in the
//! reading state, and the page style they make for a window. Shells keep only the themes' colours.

use std::io;

use crate::fonts::Family;
use crate::layout::PageStyle;
use crate::state::Store;

/// Theme names, in the order of the shells' palettes.
pub const THEMES: [&str; 6] = ["Light", "Sepia", "Dark", "Dawn", "Wave", "Forest"];
const LIGHT: usize = 0;
const DARK: usize = 2;

/// Text sizes in logical pixels: steps, not a slider. A computer's and a tablet's.
pub const TEXT_SIZES: [f32; 7] = [16.0, 18.0, 20.0, 22.0, 24.0, 27.0, 30.0];
pub const DEFAULT_SIZE: usize = 2;
/// Playback speed presets for text-to-speech (`tts`): steps, not a slider.
pub const TTS_SPEEDS: [f32; 5] = [0.8, 1.0, 1.25, 1.5, 2.0];
pub const DEFAULT_TTS_SPEED: usize = 1;
/// A phone's text sizes, Android's (sp there, points on an iPhone): a phone is read closer to the eyes.
pub const PHONE_TEXT_SIZES: [f32; 7] = [15.0, 16.0, 17.0, 18.0, 20.0, 22.0, 24.0];
pub const PHONE_DEFAULT_SIZE: usize = 3;

/// The steps of text size a device has: a property of the device, not the reader's choice, so never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sizes {
    /// A computer's and a tablet's.
    #[default]
    Computer,
    /// A phone's, Android's.
    Phone,
}

impl Sizes {
    pub const ALL: [Sizes; 2] = [Sizes::Computer, Sizes::Phone];

    pub fn table(self) -> &'static [f32] {
        match self {
            Sizes::Computer => &TEXT_SIZES,
            Sizes::Phone => &PHONE_TEXT_SIZES,
        }
    }

    pub fn default_index(self) -> usize {
        match self {
            Sizes::Computer => DEFAULT_SIZE,
            Sizes::Phone => PHONE_DEFAULT_SIZE,
        }
    }

    /// The step for a stored size: the same size, or the nearest one (the smaller of two) when it is a size of the other
    /// scale, so that a reader's size does not jump when the scale changes; `None` for any other value.
    fn index_of(self, stored: &str) -> Option<usize> {
        let px = Sizes::ALL.iter().flat_map(|s| s.table()).copied().find(|s| s.to_string() == stored)?;
        let table = self.table();
        (0..table.len()).min_by(|&a, &b| (table[a] - px).abs().total_cmp(&(table[b] - px).abs()))
    }
}

/// The narrowest text column, in em, of a page in a two-page spread (~55–60 characters): a full-screen 13" MacBook
/// (1440 px) holds two at the default size.
pub const MIN_SPREAD_COLUMN: f32 = 28.0;

/// Line spacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Spacing {
    Compact,
    #[default]
    Normal,
    Loose,
}

impl Spacing {
    pub const ALL: [Spacing; 3] = [Spacing::Compact, Spacing::Normal, Spacing::Loose];

    /// Line height in em.
    pub fn em(self) -> f32 {
        match self {
            Spacing::Compact => 1.45,
            Spacing::Normal => 1.62,
            Spacing::Loose => 1.85,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Spacing::Compact => "compact",
            Spacing::Normal => "normal",
            Spacing::Loose => "loose",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Justified,
    Left,
}

impl Align {
    pub const ALL: [Align; 2] = [Align::Justified, Align::Left];

    fn key(self) -> &'static str {
        match self {
            Align::Justified => "justified",
            Align::Left => "left",
        }
    }
}

/// The side margins: a share of the page's width and, on a wide page, the widest text column (`aa-panel`, as on
/// Android): a page's margin is at least the share and at least what keeps the line within the measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Margins {
    Narrow,
    #[default]
    Medium,
    Wide,
}

impl Margins {
    pub const ALL: [Margins; 3] = [Margins::Narrow, Margins::Medium, Margins::Wide];

    /// The widest column in em and the least side margin as a share of the page's width.
    fn column(self) -> (f32, f32) {
        match self {
            Margins::Narrow => (38.0, 0.04),
            Margins::Medium => (34.0, 0.07),
            Margins::Wide => (30.0, 0.13),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Margins::Narrow => "narrow",
            Margins::Medium => "medium",
            Margins::Wide => "wide",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Turning {
    #[default]
    Slide,
    Scroll,
    /// The top page leaves over the still one under it. Pages as in "Slide"; only the phone and tablet shells have it.
    Cover,
    /// The page curls away. Pages as in "Slide"; only the phone and tablet shells have it.
    Curl,
}

impl Turning {
    /// The order of `ForzacSettings.turning`.
    pub const ALL: [Turning; 4] = [Turning::Slide, Turning::Scroll, Turning::Cover, Turning::Curl];
    /// What the settings panel goes through on a computer.
    const ON_COMPUTER: [Turning; 2] = [Turning::Slide, Turning::Scroll];

    fn key(self) -> &'static str {
        match self {
            Turning::Slide => "slide",
            Turning::Scroll => "scroll",
            Turning::Cover => "cover",
            Turning::Curl => "curl",
        }
    }
}

/// One setting, a control of the settings panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Theme,
    Font,
    Size,
    Spacing,
    Align,
    Margins,
    Turning,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// An index in `THEMES`; `None` follows the system's light or dark appearance.
    pub theme: Option<usize>,
    /// An index in `sizes`' table.
    pub size: usize,
    pub sizes: Sizes,
    pub family: Family,
    pub spacing: Spacing,
    pub align: Align,
    pub margins: Margins,
    pub turning: Turning,
    /// An index in `TTS_SPEEDS`.
    pub tts_speed: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: None,
            size: DEFAULT_SIZE,
            sizes: Sizes::Computer,
            family: Family::default(),
            spacing: Spacing::default(),
            align: Align::default(),
            margins: Margins::default(),
            turning: Turning::default(),
            tts_speed: DEFAULT_TTS_SPEED,
        }
    }
}

/// The value of `key` among `all`, by its stored key; `None` for an unknown or missing value.
fn find<T: Copy>(all: &[T], key: Option<&str>, key_of: impl Fn(T) -> &'static str) -> Option<T> {
    let key = key?;
    all.iter().copied().find(|v| key_of(*v) == key)
}

impl Settings {
    /// The defaults of a device with `sizes`.
    pub fn defaults(sizes: Sizes) -> Settings {
        Settings { size: sizes.default_index(), sizes, ..Settings::default() }
    }

    /// The settings remembered in `store`, with a computer's sizes; defaults for anything missing or unknown.
    pub fn load(store: &Store) -> Settings {
        Settings::load_with(store, Sizes::Computer)
    }

    /// The settings remembered in `store` on a device with `sizes`; defaults for anything missing or unknown.
    pub fn load_with(store: &Store, sizes: Sizes) -> Settings {
        let d = Settings::defaults(sizes);
        Settings {
            theme: store.setting("theme").and_then(|t| THEMES.iter().position(|n| *n == t)),
            size: store.setting("text-size").and_then(|px| sizes.index_of(px)).unwrap_or(d.size),
            sizes,
            family: store.setting("font").and_then(Family::from_key).unwrap_or(d.family),
            spacing: find(&Spacing::ALL, store.setting("spacing"), Spacing::key).unwrap_or(d.spacing),
            align: find(&Align::ALL, store.setting("align"), Align::key).unwrap_or(d.align),
            margins: find(&Margins::ALL, store.setting("margins"), Margins::key).unwrap_or(d.margins),
            turning: find(&Turning::ALL, store.setting("turning"), Turning::key).unwrap_or(d.turning),
            tts_speed: store.setting("tts-speed").and_then(|s| TTS_SPEEDS.iter().position(|v| v.to_string() == s)).unwrap_or(d.tts_speed),
        }
    }

    /// Remembers the settings in `store` (one write). A theme following the system is not written.
    pub fn save(&self, store: &mut Store) -> io::Result<()> {
        let mut values = vec![
            ("text-size", self.text_size().to_string()),
            ("font", self.family.key().to_owned()),
            ("spacing", self.spacing.key().to_owned()),
            ("align", self.align.key().to_owned()),
            ("margins", self.margins.key().to_owned()),
            ("turning", self.turning.key().to_owned()),
            ("tts-speed", self.tts_speed().to_string()),
        ];
        if let Some(t) = self.theme {
            values.push(("theme", THEMES[t].to_owned()));
        }
        store.set_settings(&values)
    }

    /// The theme shown: the chosen one, else Light or Dark as the system prefers.
    pub fn theme_index(&self, system_dark: bool) -> usize {
        self.theme.unwrap_or(if system_dark { DARK } else { LIGHT })
    }

    pub fn text_size(&self) -> f32 {
        let table = self.sizes.table();
        table[self.size.min(table.len() - 1)]
    }

    /// Text-to-speech playback speed multiplier (`TTS_SPEEDS`).
    pub fn tts_speed(&self) -> f32 {
        TTS_SPEEDS[self.tts_speed.min(TTS_SPEEDS.len() - 1)]
    }

    /// Steps the TTS playback speed preset by `delta`, stopping at the ends.
    pub fn step_tts_speed(&mut self, delta: i32) {
        self.tts_speed = (self.tts_speed as i32 + delta).clamp(0, TTS_SPEEDS.len() as i32 - 1) as usize;
    }

    /// Display label for the current TTS speed preset (e.g. `"1.0×"`, `"1.25×"`).
    pub fn tts_speed_label(&self) -> &'static str {
        const LABELS: [&str; 5] = ["0.8×", "1.0×", "1.25×", "1.5×", "2.0×"];
        LABELS[self.tts_speed.min(LABELS.len() - 1)]
    }

    /// Whether a window of `width` × `height` logical pixels shows two pages side by side: pages, not "Scroll", wider than tall,
    /// and each half holds a column of `MIN_SPREAD_COLUMN` with the least side margins.
    pub fn spread(&self, width: f32, height: f32) -> bool {
        let (_, share) = self.margins.column();
        let half = width / 2.0;
        self.turning != Turning::Scroll && width > height && half - 2.0 * share * half >= MIN_SPREAD_COLUMN * self.text_size()
    }

    /// How far a spread's pages are drawn towards the gutter (the left page right, the right page left), so the gutter
    /// between the columns is as wide as each outer margin, as in a printed book: a third of the side margin, keeping
    /// the least margin at the gutter. 0 when the window is not a spread.
    pub fn spread_inset(&self, width: f32, height: f32) -> f32 {
        if !self.spread(width, height) {
            return 0.0;
        }
        let (_, share) = self.margins.column();
        let margin = self.page_style(width, height).margin_h;
        (margin / 3.0).min(margin - share * width / 2.0)
    }

    /// The page for a window of `width` × `height` logical pixels: half the window in a spread.
    pub fn page_style(&self, width: f32, height: f32) -> PageStyle {
        let (measure, share) = self.margins.column();
        let spread = self.spread(width, height);
        let width = if spread { width / 2.0 } else { width };
        PageStyle {
            line_height: self.spacing.em(),
            justify: self.align == Align::Justified,
            family: self.family,
            spread,
            ..PageStyle::column(width, height, self.text_size(), measure, share)
        }
    }

    /// A note in a panel `width` wide: the design's 17 px with 27 px lines next to an 18 px page, no margins (the
    /// panel has its own).
    pub fn note_style(&self, width: f32) -> PageStyle {
        let base = self.page_style(width, 100_000.0);
        PageStyle {
            text_size: base.text_size * 17.0 / 18.0,
            line_height: 27.0 / 17.0,
            margin_h: 0.0,
            margin_top: 0.0,
            margin_bottom: 4.0,
            ..base
        }
    }

    /// A table in the view at `zoom` times the text size: the page's family and line spacing, no margins.
    pub fn table_style(&self, zoom: f32) -> PageStyle {
        let base = self.page_style(100_000.0, 100_000.0);
        PageStyle { text_size: base.text_size * zoom, margin_h: 0.0, margin_top: 0.0, margin_bottom: 0.0, ..base }
    }

    /// Switches `setting` to the next (`delta` 1) or previous (−1) value. Sizes stop at the ends; the others go round.
    pub fn step(&mut self, setting: Setting, delta: i32, system_dark: bool) {
        fn round<T: Copy + PartialEq>(all: &[T], value: T, delta: i32) -> T {
            let i = all.iter().position(|v| *v == value).unwrap_or(0) as i32;
            all[(i + delta).rem_euclid(all.len() as i32) as usize]
        }
        match setting {
            Setting::Theme => {
                let i = self.theme_index(system_dark) as i32;
                self.theme = Some((i + delta).rem_euclid(THEMES.len() as i32) as usize);
            }
            Setting::Font => self.family = round(&Family::ALL, self.family, delta),
            Setting::Size => self.size = (self.size as i32 + delta).clamp(0, self.sizes.table().len() as i32 - 1) as usize,
            Setting::Spacing => self.spacing = round(&Spacing::ALL, self.spacing, delta),
            Setting::Align => self.align = round(&Align::ALL, self.align, delta),
            Setting::Margins => self.margins = round(&Margins::ALL, self.margins, delta),
            Setting::Turning => self.turning = round(&Turning::ON_COMPUTER, self.turning, delta),
        }
    }
}

#[cfg(test)]
mod tests;
