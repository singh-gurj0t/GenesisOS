//! Measuring text, for laying it out: how wide a run of text is in a font
//! (a size, a weight, upright or italic), how tall its lines are, and where
//! lines may break in it.
//!
//! Layout asks a [`Measure`] for all of it. [`TextMeasure`] answers with
//! Genesis's fonts (genesis-text): any size and weight, italic and
//! monospace, every script the fonts cover, shaped as it's drawn.
//! [`Bitmap`] answers with the desktop's ready-made faces (Noto Sans in a
//! few sizes, Latin only), each size in the nearest face: for when the
//! fonts can't be read, and for the tests recorded against them.

use alloc::vec::Vec;
use core::cell::{Cell, RefCell, RefMut};

use genesis_fonts::Face;
use genesis_text::Fonts;

use crate::layout::Font;

/// A font as CSS asks for it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FontSpec {
    /// In CSS pixels.
    pub size: f32,
    /// 100 to 900 (400 is normal, 700 bold).
    pub weight: u16,
    pub italic: bool,
    /// A monospaced family was asked for.
    pub mono: bool,
}

impl Default for FontSpec {
    fn default() -> FontSpec {
        FontSpec { size: 16.0, weight: 400, italic: false, mono: false }
    }
}

// (Sizes are never NaN.)
impl Eq for FontSpec {}

impl FontSpec {
    pub fn bold(&self) -> bool {
        self.weight >= 600
    }
}

/// How a font sits on its lines, in CSS pixels.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Metrics {
    /// From the top of the glyphs' box to the baseline.
    pub ascent: f32,
    /// From the baseline to the bottom of the glyphs' box.
    pub descent: f32,
    /// The height of a line when CSS says `line-height: normal`.
    pub line_height: f32,
}

/// What layout needs to know of text.
pub trait Measure {
    /// How wide `text` is in `font` (with no spacing added).
    fn width(&self, text: &str, font: &FontSpec) -> f32;

    fn metrics(&self, font: &FontSpec) -> Metrics;

    /// How `text` sits on its lines: the font's [`Measure::metrics`], or
    /// taller where the text is in fonts that are (other scripts', which
    /// the font falls back to).
    fn text_metrics(&self, text: &str, font: &FontSpec) -> Metrics {
        let _ = text;
        self.metrics(font)
    }

    /// The desktop face this font is drawn in today (the nearest there
    /// is); a font engine drawing any size can ignore it.
    fn face(&self, font: &FontSpec) -> Font {
        Font::nearest(font)
    }

    /// Where lines may break inside a run of text that has no spaces in it
    /// (byte offsets, each the start of a piece that may begin a line).
    /// By default: before each ideograph or kana (Chinese and Japanese are
    /// written without spaces), after hyphens and slashes in long words.
    fn breaks(&self, word: &str) -> Vec<usize> {
        let mut out = Vec::new();
        // (Most words: plain letters, too short to break at a hyphen.)
        if word.is_ascii() && (word.len() <= 12 || !word.bytes().any(|b| b == b'-' || b == b'/')) {
            return out;
        }
        let mut previous: Option<char> = None;
        for (at, c) in word.char_indices() {
            if at > 0 && (wide(c) || previous.is_some_and(wide) || previous.is_some_and(|p| matches!(p, '-' | '/' | '\u{2014}' | '\u{2013}') && word.len() > 12 && c.is_alphanumeric())) {
                out.push(at);
            }
            previous = Some(c);
        }
        out
    }
}

/// Ideographs, kana and the like, between which lines may break.
fn wide(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FFFF)
}

/// Spreads a hash's bits (a multiply only carries low bits upwards, so
/// FNV's low bits miss what changed in a float's high ones): MurmurHash3's
/// finish.
pub(crate) fn mix(mut hash: u64) -> u64 {
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    hash ^ hash >> 33
}

/// How many words' widths [`Remembered`] keeps (a power of two).
const REMEMBERED: usize = 4096;

/// Another [`Measure`] that remembers the widths it gave: a page uses most
/// of its words many times over, and laying it out measures each word
/// again where it's placed, measured for its box's least and most width,
/// and laid out again beside floats.
pub struct Remembered<'m> {
    inner: &'m dyn Measure,
    /// Each word's place is by a hash of it and its font: what's there is
    /// that hash (0 for nothing yet) and the width.
    slots: Vec<Cell<(u64, f32)>>,
}

impl<'m> Remembered<'m> {
    pub fn new(inner: &'m dyn Measure) -> Remembered<'m> {
        Remembered { inner, slots: alloc::vec![Cell::new((0, 0.0)); REMEMBERED] }
    }
}

/// A hash of a run of text and its font (never 0).
fn text_key(text: &str, font: &FontSpec) -> u64 {
    // FNV-1a over the text, then the font.
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in text.as_bytes() {
        hash = (hash ^ b as u64).wrapping_mul(0x0100_0000_01B3);
    }
    for part in [font.size.to_bits() as u64, font.weight as u64, font.italic as u64 | (font.mono as u64) << 1, text.len() as u64] {
        hash = (hash ^ part).wrapping_mul(0x0100_0000_01B3);
    }
    mix(hash).max(1)
}

impl Measure for Remembered<'_> {
    fn width(&self, text: &str, font: &FontSpec) -> f32 {
        let hash = text_key(text, font);
        let slot = &self.slots[hash as usize & (REMEMBERED - 1)];
        let (kept, width) = slot.get();
        if kept == hash {
            return width;
        }
        let width = self.inner.width(text, font);
        slot.set((hash, width));
        width
    }

    fn metrics(&self, font: &FontSpec) -> Metrics {
        self.inner.metrics(font)
    }

    fn text_metrics(&self, text: &str, font: &FontSpec) -> Metrics {
        self.inner.text_metrics(text, font)
    }

    fn face(&self, font: &FontSpec) -> Font {
        self.inner.face(font)
    }

    fn breaks(&self, word: &str) -> Vec<usize> {
        self.inner.breaks(word)
    }
}

/// 1/64 px to whole pixels, as Chrome rounds fonts' ascents and descents
/// for lines (to the nearest; they're never negative).
fn whole(v: i32) -> f32 {
    ((v.max(0) + 32) / 64) as f32
}

/// A line's metrics from genesis-text's (1/64 px), in whole pixels.
fn line_metrics(ascent: i32, descent: i32, gap: i32) -> Metrics {
    let (ascent, descent) = (whole(ascent), whole(descent));
    Metrics { ascent, descent, line_height: ascent + descent + whole(gap) }
}

/// The genesis-text style for a font as CSS asks for it.
pub fn text_style(font: &FontSpec) -> genesis_text::Style {
    genesis_text::Style {
        // (Rounded; sizes are positive.)
        size: ((font.size * 64.0).clamp(64.0, 1024.0 * 64.0) + 0.5) as u32,
        weight: font.weight.clamp(100, 900),
        italic: font.italic,
        family: if font.mono { genesis_text::Family::Mono } else { genesis_text::Family::Sans },
        language: 0,
    }
}

/// How many widths [`TextMeasure`] keeps (a power of two).
const TEXT_WIDTHS: usize = 16384;

/// How many shaped runs of text [`TextMeasure`] keeps to draw (a power of
/// two): a screenful's, and some.
const SHAPED: usize = 2048;

/// Text measured with Genesis's fonts, as genesis-text lays it out and
/// draws it: shaped (ligatures, kerning, Devanagari conjuncts, joined
/// Arabic), each character in the first font that has it.
pub struct TextMeasure {
    fonts: RefCell<Fonts>,
    /// Words measured already, by [`text_key`] (shaping a word takes a
    /// while, and pages are laid out again as they change): what's there
    /// is that hash (0 for nothing yet), the width, and how far above and
    /// below the baseline its fonts reach and the gap they want between
    /// lines (whole pixels).
    widths: Vec<Cell<(u64, f32, [u8; 3])>>,
    /// Runs of text shaped to draw, by [`text_key`] (a page is drawn again
    /// for each step of a scroll).
    shaped: RefCell<Vec<Option<(u64, genesis_text::Line)>>>,
}

impl TextMeasure {
    /// With these fonts (`None` if there are none).
    pub fn new(fonts: Fonts) -> Option<TextMeasure> {
        if fonts.is_empty() {
            return None;
        }
        Some(TextMeasure { fonts: RefCell::new(fonts), widths: alloc::vec![Cell::new((0, 0.0, [0; 3])); TEXT_WIDTHS], shaped: RefCell::new(alloc::vec![None; SHAPED]) })
    }

    /// A word's width, and its fonts' reach above and below the baseline
    /// and gap (from the cache, or shaped now).
    fn word(&self, text: &str, font: &FontSpec) -> (f32, [u8; 3]) {
        let hash = text_key(text, font);
        let slot = &self.widths[hash as usize & (TEXT_WIDTHS - 1)];
        let (kept, width, reach) = slot.get();
        if kept == hash {
            return (width, reach);
        }
        // (All its glyphs' advances: a line's own width leaves out spaces
        // at its end, and a space on its own is such a line.)
        let paragraph = self.fonts.borrow_mut().layout(text, &[(0..text.len(), text_style(font))], None, genesis_text::Direction::Auto);
        let advances: i32 = paragraph.lines.iter().flat_map(|line| line.glyphs.iter()).map(|glyph| glyph.advance).sum();
        let tallest = |f: fn(&genesis_text::Line) -> i32| whole(paragraph.lines.iter().map(f).max().unwrap_or(0)).min(255.0) as u8;
        let reach = [tallest(|l| l.ascent), tallest(|l| l.descent), tallest(|l| l.line_gap)];
        let width = advances as f32 / 64.0;
        slot.set((hash, width, reach));
        (width, reach)
    }

    /// The fonts, to draw with (their glyph cache is shared).
    pub fn fonts(&self) -> RefMut<'_, Fonts> {
        self.fonts.borrow_mut()
    }

    /// Draws a run of text on one line, its start at `x` and its baseline
    /// at `baseline` (1/64 px); `plot(x, y, coverage)` blends a pixel.
    pub fn draw(&self, text: &str, font: &FontSpec, x: i32, baseline: i32, mut plot: impl FnMut(i32, i32, u8)) {
        let hash = text_key(text, font);
        let mut shaped = self.shaped.borrow_mut();
        let slot = &mut shaped[hash as usize & (SHAPED - 1)];
        if !matches!(slot, Some((kept, _)) if *kept == hash) {
            let paragraph = self.fonts.borrow_mut().layout(text, &[(0..text.len(), text_style(font))], None, genesis_text::Direction::Auto);
            *slot = paragraph.lines.into_iter().next().map(|line| (hash, line));
        }
        if let Some((_, line)) = slot {
            self.fonts.borrow_mut().draw_line(line, x, baseline, |_, px, py, c| plot(px, py, c));
        }
    }
}

impl Measure for TextMeasure {
    fn width(&self, text: &str, font: &FontSpec) -> f32 {
        self.word(text, font).0
    }

    /// The font's own, rounded to whole pixels as Chrome has them (so
    /// `line-height: normal` lines are as tall as there).
    fn metrics(&self, font: &FontSpec) -> Metrics {
        let m = self.fonts.borrow().metrics(&text_style(font));
        line_metrics(m.ascent, m.descent, m.line_gap)
    }

    fn text_metrics(&self, text: &str, font: &FontSpec) -> Metrics {
        let own = self.metrics(font);
        let [ascent, descent, gap] = self.word(text, font).1;
        let (ascent, descent) = (own.ascent.max(ascent as f32), own.descent.max(descent as f32));
        let gap = (own.line_height - own.ascent - own.descent).max(gap as f32);
        Metrics { ascent, descent, line_height: ascent + descent + gap }
    }

    /// Where Unicode's line breaking rules (UAX #14) allow a break.
    fn breaks(&self, word: &str) -> Vec<usize> {
        if word.is_ascii() && (word.len() <= 12 || !word.bytes().any(|b| b == b'-' || b == b'/')) {
            return Vec::new();
        }
        let allowed = genesis_text::linebreak::breaks(word);
        word.char_indices()
            .zip(&allowed)
            .filter(|(_, b)| **b != genesis_text::linebreak::Break::Never)
            .map(|((at, c), _)| at + c.len_utf8())
            .filter(|&at| at < word.len())
            .collect()
    }
}

/// Text measured in the desktop's ready-made faces: each size in the
/// nearest one (13, 14 and 15 pixels, 15 bold, 20 bold and 30 bold).
pub struct Bitmap;

impl Measure for Bitmap {
    fn width(&self, text: &str, font: &FontSpec) -> f32 {
        Font::nearest(font).face().width(text) as f32
    }

    fn metrics(&self, font: &FontSpec) -> Metrics {
        let face: &Face = Font::nearest(font).face();
        Metrics { ascent: face.ascent as f32, descent: face.descent as f32, line_height: face.line_height as f32 }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn faces_and_breaks() {
        let body = FontSpec::default();
        assert_eq!(Bitmap.face(&body), Font::Body);
        assert_eq!(Bitmap.face(&FontSpec { size: 32.0, weight: 700, ..body }), Font::Title);
        assert_eq!(Bitmap.face(&FontSpec { size: 12.0, ..body }), Font::Small);
        assert_eq!(Bitmap.face(&FontSpec { size: 14.0, ..body }), Font::Ui);
        assert_eq!(Bitmap.face(&FontSpec { weight: 700, ..body }), Font::Bold);
        assert!(Bitmap.width("Hello", &body) > 20.0);
        let m = Bitmap.metrics(&body);
        assert!(m.ascent > 10.0 && m.descent > 2.0 && m.line_height + 1.0 >= m.ascent + m.descent, "{m:?}");
        assert_eq!(Bitmap.breaks("日本語"), [3, 6]);
        assert!(Bitmap.breaks("plain").is_empty());
    }

    /// Genesis's fonts, from the repository's `fonts/noto`.
    pub(crate) fn noto() -> TextMeasure {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../fonts/noto/");
        let mut fonts = Fonts::new();
        assert_eq!(fonts.load_standard(|name| std::fs::read(alloc::format!("{dir}{name}")).ok()), 6);
        TextMeasure::new(fonts).unwrap()
    }

    #[test]
    fn genesis_fonts_measure_any_size_and_script() {
        let m = noto();
        let body = FontSpec::default();
        let hello = m.width("Hello", &body);
        // (Noto Sans: as wide as Chrome draws it.)
        assert!((35.0..41.0).contains(&hello), "{hello}");
        // A space has its width (a line's own width leaves it out).
        assert!((4.0..5.0).contains(&m.width(" ", &body)), "{}", m.width(" ", &body));
        assert!((m.width("Hello", &FontSpec { size: 32.0, ..body }) - 2.0 * hello).abs() < 1.0);
        assert!(m.width("Hello", &FontSpec { weight: 700, ..body }) > hello);
        assert!(m.width("Hello", &FontSpec { mono: true, ..body }) > hello);
        // Hindi, Punjabi and Arabic are shaped (not "?"): wider than nothing,
        // and a conjunct narrower than its letters apart.
        for word in ["हिन्दी", "ਪੰਜਾਬੀ", "العربية"] {
            assert!(m.width(word, &body) > 20.0, "{word}");
        }
        assert!(m.width("क्ष", &body) < m.width("क", &body) + m.width("ष", &body));
        // Line metrics as CSS's `normal` has them in Chrome: Noto Sans's
        // ascender and descender (17.1 and 4.7), each rounded; taller for
        // text in fonts that reach further (Devanagari, Arabic).
        let metrics = m.metrics(&body);
        assert_eq!((metrics.ascent, metrics.descent, metrics.line_height), (17.0, 5.0, 22.0));
        assert_eq!(m.text_metrics("Hello", &body), metrics);
        assert_eq!(m.text_metrics("हिन्दी", &body).line_height, 24.0);
        assert_eq!(m.text_metrics("العربية", &body).line_height, 34.0);
        // Breaks as Unicode's rules allow: between ideographs, not inside a
        // Hindi word.
        assert_eq!(m.breaks("日本語"), [3, 6]);
        assert!(m.breaks("विश्वविद्यालय").is_empty());
        // Drawing leaves ink.
        let mut ink = 0u32;
        m.draw("हिन्दी", &body, 0, 20 * 64, |_, _, c| ink += c as u32);
        assert!(ink > 1000);
    }
}
