//! Measuring text, for laying it out: how wide a run of text is in a font
//! (a size, a weight, upright or italic), how tall its lines are, and where
//! lines may break in it.
//!
//! Layout asks a [`Measure`] for all of it, so a font engine that draws
//! text at any size can plug in by implementing the trait. Until then
//! [`Bitmap`] answers with the desktop's ready-made faces (Noto Sans in a
//! few sizes): each size is measured, and drawn, in the nearest face.

use alloc::vec::Vec;
use core::cell::Cell;

use genesis_fonts::Face;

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

impl Measure for Remembered<'_> {
    fn width(&self, text: &str, font: &FontSpec) -> f32 {
        // FNV-1a over the text, then the font.
        let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
        for &b in text.as_bytes() {
            hash = (hash ^ b as u64).wrapping_mul(0x0100_0000_01B3);
        }
        for part in [font.size.to_bits() as u64, font.weight as u64, font.italic as u64 | (font.mono as u64) << 1, text.len() as u64] {
            hash = (hash ^ part).wrapping_mul(0x0100_0000_01B3);
        }
        let hash = mix(hash).max(1);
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

    fn face(&self, font: &FontSpec) -> Font {
        self.inner.face(font)
    }

    fn breaks(&self, word: &str) -> Vec<usize> {
        self.inner.breaks(word)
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
mod tests {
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
}
