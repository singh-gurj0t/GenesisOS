//! Text in the world's scripts: Hindi, Punjabi, Arabic... The built-in
//! faces (`gui::fonts`) hold Latin letters only, drawn ahead of time. Text
//! with other letters is shaped and drawn by genesis-text instead, from the
//! Noto fonts on the boot drive, read the first time they're needed. The
//! text fields and text areas (`ui`) measure and draw through here, so
//! Hindi and Punjabi (typed with Win+Space's layouts, or pasted) work in
//! any of them.

use alloc::format;
use alloc::vec::Vec;

use genesis_fonts::Face;
use genesis_text::{Direction, Fonts, Line, Style};

use crate::gui::{Color, Window};
use crate::sync::Mutex;

const FOLDER: &str = "/boot/genesis/fonts";
/// The fonts read: Latin (for the letters and digits mixed in) and the
/// scripts the built-in faces don't have.
const FILES: [&str; 4] = ["NotoSans.ttf", "NotoSansDevanagari.ttf", "NotoSansGurmukhi.ttf", "NotoSansArabic.ttf"];

/// The fonts: not read yet (None), or read (Some), or not there (Some(None)).
static FONTS: Mutex<Option<Option<Fonts>>> = Mutex::new(None);

/// Whether `text` has letters `face` doesn't.
pub fn needs_shaping(face: &Face, text: &str) -> bool {
    text.chars().any(|c| !c.is_control() && !face.has(c))
}

fn style(face: &Face) -> Style {
    Style::px(face.size as u32).weight(if face.bold { 700 } else { 400 })
}

/// Runs `f` with the fonts, reading them first if need be; None if there
/// are none to read.
fn with_fonts<T>(f: impl FnOnce(&mut Fonts) -> T) -> Option<T> {
    let mut fonts = FONTS.lock();
    if fonts.is_none() {
        let mut read = Fonts::new();
        let found = read.load_standard(|name| if FILES.contains(&name) { crate::read_file(&format!("{FOLDER}/{name}")).ok() } else { None });
        *fonts = Some((found > 0).then_some(read));
    }
    fonts.as_mut()?.as_mut().map(f)
}

/// `text` (one line) shaped in `face`'s size and weight, if it has letters
/// `face` lacks (and the fonts are there); otherwise `face` draws it.
pub fn shaped(face: &Face, text: &str) -> Option<Line> {
    if !needs_shaping(face, text) {
        return None;
    }
    with_fonts(|fonts| fonts.layout(text, &[(0..text.len(), style(face))], None, Direction::Auto).lines.into_iter().next().unwrap_or_default())
}

/// How far across `line` (shaped from text `len` bytes long) the caret
/// before byte `offset` is, in pixels.
pub fn caret_x(line: &Line, offset: usize, len: usize) -> i32 {
    let x = if offset >= len {
        // The end, past any spaces there (`Line::width` leaves them out).
        if line.rtl { 0 } else { line.glyphs.iter().map(|g| g.x + g.advance).max().unwrap_or(0) }
    } else {
        line.caret_x(offset)
    };
    (x + 32).div_euclid(64)
}

/// The byte in `line` nearest `x` pixels across.
pub fn offset_at(line: &Line, x: i32) -> usize {
    line.offset_at(x * 64)
}

/// Draws `line` at `x`, with its baseline at `baseline`.
pub fn draw(window: &mut Window, line: &Line, x: i32, baseline: i32, color: Color) {
    with_fonts(|fonts| fonts.draw_line(line, x * 64, baseline * 64, |_, px, py, amount| window.blend_pixel(px, py, color, amount)));
}

/// `line` (with no line breaks) cut into rows that fit in `width` pixels,
/// by Unicode's line-breaking rules: each row's byte range, the rows
/// meeting end to start. None if `face` draws it itself.
pub fn wrap(face: &Face, line: &str, width: i32) -> Option<Vec<(usize, usize)>> {
    if !needs_shaping(face, line) {
        return None;
    }
    with_fonts(|fonts| {
        let paragraph = fonts.layout(line, &[(0..line.len(), style(face))], Some(width.max(1) * 64), Direction::Auto);
        let mut starts: Vec<usize> = paragraph.lines.iter().map(|l| l.start).filter(|&s| s > 0 && s < line.len()).collect();
        starts.dedup();
        let mut rows = Vec::with_capacity(starts.len() + 1);
        let mut start = 0;
        for next in starts {
            if next > start {
                rows.push((start, next));
                start = next;
            }
        }
        rows.push((start, line.len()));
        rows
    })
}
