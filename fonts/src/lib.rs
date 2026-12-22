//! Noto Sans, a proportional font, as ready-made glyph bitmaps in the
//! sizes the desktop and apps use. `build.rs` makes them from the font
//! files while building.
//!
//! Each glyph's bitmap holds coverage: 0 where the glyph doesn't touch a
//! pixel, 255 where it covers it completely. Drawing blends the text colour
//! over the background by that amount, which smooths the edges.

#![no_std]

/// One character's picture and how it sits on the line.
#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    pub width: u8,
    pub height: u8,
    /// From the pen position to the bitmap's left edge.
    pub left: i8,
    /// From the baseline up to the bitmap's top edge.
    pub top: i8,
    /// How far the pen moves on, in 1/64ths of a pixel.
    pub advance: u16,
    offset: u32,
}

/// The font in one weight and size.
pub struct Face {
    /// Pixels from the top of a line to the baseline.
    pub ascent: u8,
    /// Pixels below the baseline.
    pub descent: u8,
    /// Pixels from one line to the next.
    pub line_height: u8,
    /// How tall capital letters are.
    pub cap_height: usize,
    /// Pixels per em, and bold or not: for drawing other scripts to match.
    pub size: u8,
    pub bold: bool,
    /// The characters beyond printable ASCII, in the order of `glyphs`.
    extra: &'static str,
    glyphs: &'static [Glyph],
    bitmaps: &'static [u8],
    /// (left << 16 | right, adjustment in 1/64ths of a pixel), sorted.
    kerning: &'static [(u32, i16)],
}

impl Face {
    /// Whether the face has `c` (otherwise it draws a question mark).
    pub fn has(&self, c: char) -> bool {
        matches!(c, ' '..='~') || self.extra.contains(c)
    }

    pub fn glyph(&self, c: char) -> &Glyph {
        let index = match c {
            ' '..='~' => c as usize - ' ' as usize,
            _ => match self.extra.chars().position(|e| e == c) {
                Some(i) => 95 + i,
                None => '?' as usize - ' ' as usize,
            },
        };
        &self.glyphs[index]
    }

    /// The glyph's coverage, `width` values per row.
    pub fn bitmap(&self, glyph: &Glyph) -> &'static [u8] {
        let start = glyph.offset as usize;
        &self.bitmaps[start..start + glyph.width as usize * glyph.height as usize]
    }

    /// How much closer (negative) or further apart two characters sit, in
    /// 1/64ths of a pixel.
    pub fn kerning(&self, left: char, right: char) -> i32 {
        let key = (left as u32) << 16 | right as u32;
        self.kerning.binary_search_by_key(&key, |&(k, _)| k).map_or(0, |i| self.kerning[i].1 as i32)
    }

    /// Calls `draw` with each character's glyph and its x position, in
    /// pixels from the start of the text. Returns the text's width.
    pub fn layout(&self, text: &str, mut draw: impl FnMut(i32, &Glyph, char)) -> i32 {
        let mut pen = 0; // in 1/64ths of a pixel
        let mut previous = None;
        for c in text.chars() {
            if let Some(previous) = previous {
                pen += self.kerning(previous, c);
            }
            let glyph = self.glyph(c);
            draw((pen + 32) >> 6, glyph, c);
            pen += glyph.advance as i32;
            previous = Some(c);
        }
        (pen + 32) >> 6
    }

    /// How wide `text` is, in pixels.
    pub fn width(&self, text: &str) -> usize {
        self.layout(text, |_, _, _| {}).max(0) as usize
    }

    /// The top of a line whose capital letters sit centred in a box
    /// `height` tall starting at `top`.
    pub fn centered_top(&self, top: i32, height: i32) -> i32 {
        top + (height - self.cap_height as i32) / 2 - (self.ascent as i32 - self.cap_height as i32)
    }
}

include!(concat!(env!("OUT_DIR"), "/faces.rs"));
