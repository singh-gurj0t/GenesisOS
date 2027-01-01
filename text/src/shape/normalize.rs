//! Normalization as shaping needs it (HarfBuzz's way): decompose
//! characters the font has no glyph for (or, for some shapers, whenever the
//! font has the parts), put marks in canonical order, and compose again
//! where the font has the composite.

use alloc::vec::Vec;

use super::buffer::{Buffer, Info};
use super::Shaper;
use crate::font::Font;
use crate::unicode;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Prefer what the text has; compose marks onto bases the font has.
    ComposedDiacritics,
    /// The same, but always try decomposing first (Indic).
    ComposedDiacriticsNoShortCircuit,
}

const MAX_COMBINING_MARKS: usize = 32;

fn cc(info: &Info) -> u8 {
    if info.is_unicode_mark() { info.ccc } else { 0 }
}

fn decompose_char(shaper: &Shaper, c: char) -> Option<(char, Option<char>)> {
    if let Shaper::Indic(_) = shaper {
        if super::indic::blocks_decomposition(c) {
            return None;
        }
    }
    shaper.decompose(c).or_else(|| unicode::decompose(c))
}

/// Writes the decomposition of `ab` (as far as the font has glyphs) to
/// `out`; returns how many characters it wrote (0: couldn't).
fn decompose(font: &Font, shaper: &Shaper, shortest: bool, ab: char, template: &Info, out: &mut Vec<Info>) -> usize {
    let Some((a, b)) = decompose_char(shaper, ab) else { return 0 };
    let b_glyph = match b {
        Some(b) => match font.glyph_id(b) {
            0 => return 0,
            g => Some((b, g)),
        },
        None => None,
    };
    let a_glyph = font.glyph_id(a);
    let push = |out: &mut Vec<Info>, c: char, g: u16| {
        let mut i = *template;
        super::set_unicode_props(&mut i, c);
        i.glyph = g;
        out.push(i);
    };
    if shortest && a_glyph != 0 {
        push(out, a, a_glyph);
        if let Some((b, g)) = b_glyph {
            push(out, b, g);
            return 2;
        }
        return 1;
    }
    let mark = out.len();
    let n = decompose(font, shaper, shortest, a, template, out);
    if n > 0 {
        if let Some((b, g)) = b_glyph {
            push(out, b, g);
            return n + 1;
        }
        return n;
    }
    out.truncate(mark);
    if a_glyph != 0 {
        push(out, a, a_glyph);
        if let Some((b, g)) = b_glyph {
            push(out, b, g);
            return 2;
        }
        return 1;
    }
    0
}

fn decompose_current(font: &Font, shaper: &Shaper, shortest: bool, info: &Info, out: &mut Vec<Info>) {
    let c = char::from_u32(info.codepoint).unwrap_or('\u{FFFD}');
    let glyph = font.glyph_id(c);
    if shortest && glyph != 0 {
        let mut i = *info;
        i.glyph = glyph;
        out.push(i);
        return;
    }
    if decompose(font, shaper, shortest, c, info, out) > 0 {
        return;
    }
    if !shortest && glyph != 0 {
        let mut i = *info;
        i.glyph = glyph;
        out.push(i);
        return;
    }
    let mut i = *info;
    // Spaces the font lacks become its plain space (sized later).
    if info.general_category() == unicode::GeneralCategory::Zs {
        let space = font.glyph_id(' ');
        if space != 0 {
            i.glyph = space;
            out.push(i);
            return;
        }
    }
    if c == '\u{2011}' {
        let hyphen = font.glyph_id('\u{2010}');
        if hyphen != 0 {
            i.glyph = hyphen;
            out.push(i);
            return;
        }
    }
    i.glyph = glyph;
    out.push(i);
}

pub fn normalize(font: &Font, shaper: &Shaper, buf: &mut Buffer) {
    if buf.is_empty() {
        return;
    }
    let mode = shaper.normalization();
    let might_short_circuit = mode != Mode::ComposedDiacriticsNoShortCircuit;
    // 1. Decompose.
    let input = core::mem::take(&mut buf.info);
    let mut out: Vec<Info> = Vec::with_capacity(input.len() + 8);
    let count = input.len();
    let mut idx = 0;
    let mut all_simple = true;
    while idx < count {
        let mut end = idx + 1;
        while end < count && !input[end].is_unicode_mark() {
            end += 1;
        }
        if end < count {
            end -= 1; // Leave a base for the marks.
        }
        while idx < end {
            decompose_current(font, shaper, might_short_circuit, &input[idx], &mut out);
            idx += 1;
        }
        if idx == count {
            break;
        }
        all_simple = false;
        let mut end = idx + 1;
        while end < count && input[end].is_unicode_mark() {
            end += 1;
        }
        // One cluster of a base and its marks.
        while idx < end {
            decompose_current(font, shaper, might_short_circuit, &input[idx], &mut out);
            idx += 1;
        }
    }
    buf.info = out;
    if all_simple {
        return;
    }
    // 2. Reorder marks by combining class.
    let count = buf.len();
    let mut i = 0;
    while i < count {
        if cc(&buf.info[i]) == 0 {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < count && cc(&buf.info[end]) != 0 {
            end += 1;
        }
        if end - i <= MAX_COMBINING_MARKS {
            buf.sort(i, end, |info| cc(info) as u32);
            shaper.reorder_marks(buf, i, end);
        }
        i = end;
    }
    // 3. Recompose marks onto their starters, where the font has the result.
    let input = core::mem::take(&mut buf.info);
    let mut out: Vec<Info> = Vec::with_capacity(input.len());
    let mut starter = 0usize;
    out.push(input[0]);
    let mut idx = 1;
    while idx < input.len() {
        let cur = input[idx];
        if cur.is_unicode_mark() {
            let last = out.len() - 1;
            let blocked = !(starter == last || cc(&out[last]) < cc(&cur));
            if !blocked {
                let a = char::from_u32(out[starter].codepoint);
                let b = char::from_u32(cur.codepoint);
                if let (Some(a), Some(b)) = (a, b) {
                    if let Some(composed) = shaper.compose(a, b) {
                        let glyph = font.glyph_id(composed);
                        if glyph != 0 {
                            // Merge clusters from the starter to here.
                            let cluster = out[starter..].iter().map(|i| i.cluster).min().unwrap_or(0).min(cur.cluster);
                            for o in &mut out[starter..] {
                                o.cluster = cluster;
                            }
                            let s = &mut out[starter];
                            s.codepoint = composed as u32;
                            s.glyph = glyph;
                            super::set_unicode_props(s, composed);
                            idx += 1;
                            continue;
                        }
                    }
                }
            } else if starter < last && cc(&out[last]) > cc(&cur) {
                starter = last;
            }
        }
        out.push(cur);
        if cc(&cur) == 0 {
            starter = out.len() - 1;
        }
        idx += 1;
    }
    buf.info = out;
}
