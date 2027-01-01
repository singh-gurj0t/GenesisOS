//! Text for the Browser and the desktop: measuring a run of text, breaking
//! a paragraph into lines at a width, and drawing lines, in any size and
//! weight, in any script the fonts cover. It brings the rest of the crate
//! together: bidi levels, script runs, font fallback, shaping, line
//! breaking, and glyph pictures (cached) placed at quarter-pixel
//! positions.
//!
//! All lengths are in 1/64ths of a pixel unless they say otherwise.

use alloc::vec::Vec;
use core::ops::Range;

use crate::bidi;
use crate::cache::{GlyphCache, Key};
use crate::font::Font;
use crate::linebreak::{self, Break};
use crate::outline::Path;
use crate::raster::{Rasterizer, Scale};
use crate::shape::{self, Plan, Request};
use crate::unicode::{self, GeneralCategory, LineBreak, Props, Script};

pub type FontId = u16;

/// Which font family to draw in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Sans,
    Mono,
}

/// What a font is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Sans,
    SansItalic,
    Mono,
    /// Other scripts' fonts, tried in the order added.
    Fallback,
}

/// How text looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    /// Pixels per em, in 1/64ths (16 px is 1024).
    pub size: u32,
    /// 100 to 900 (400 regular, 700 bold).
    pub weight: u16,
    pub italic: bool,
    pub family: Family,
    /// An OpenType language tag (`*b"HIN "` as a u32), or 0.
    pub language: u32,
}

impl Style {
    /// Regular sans text, `px` pixels per em.
    pub const fn px(px: u32) -> Style {
        Style { size: px * 64, weight: 400, italic: false, family: Family::Sans, language: 0 }
    }
    pub const fn weight(mut self, weight: u16) -> Style {
        self.weight = weight;
        self
    }
    pub const fn bold(self) -> Style {
        self.weight(700)
    }
    pub const fn italic(mut self) -> Style {
        self.italic = true;
        self
    }
    pub const fn mono(mut self) -> Style {
        self.family = Family::Mono;
        self
    }
}

/// Which way a paragraph runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// From its first strong letter (rules P2 and P3).
    Auto,
    Ltr,
    Rtl,
}

/// A font's vertical measurements at a size (1/64 px; descent is
/// positive, below the baseline).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub ascent: i32,
    pub descent: i32,
    pub line_gap: i32,
    pub x_height: i32,
    pub cap_height: i32,
    pub underline_position: i32,
    pub underline_thickness: i32,
}

impl Metrics {
    /// From one baseline to the next ("line-height: normal").
    pub fn line_height(&self) -> i32 {
        self.ascent + self.descent + self.line_gap
    }
}

/// One glyph, placed on a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub font: FontId,
    pub id: u16,
    /// From the line's start (left edge) to the glyph's origin.
    pub x: i32,
    /// Up from the baseline.
    pub y: i32,
    pub advance: i32,
    /// Byte offset of the first character it shows.
    pub cluster: u32,
    /// Which span (style) it belongs to.
    pub span: u16,
    pub size: u32,
    pub weight: u16,
    /// Slanted because the font has no italic.
    pub oblique: bool,
    /// Don't draw (a control character, a newline).
    pub hidden: bool,
}

/// One line of a paragraph: its glyphs left to right.
#[derive(Clone, Debug, Default)]
pub struct Line {
    /// Its bytes in the text.
    pub start: usize,
    pub end: usize,
    /// Without trailing spaces.
    pub width: i32,
    pub ascent: i32,
    pub descent: i32,
    pub line_gap: i32,
    pub glyphs: Vec<Glyph>,
    /// The paragraph runs right to left (align it right, by default).
    pub rtl: bool,
}

impl Line {
    pub fn height(&self) -> i32 {
        self.ascent + self.descent + self.line_gap
    }

    /// The x (from the line's start) of the caret before byte `offset`.
    pub fn caret_x(&self, offset: usize) -> i32 {
        let mut best: Option<(u32, i32)> = None;
        for g in &self.glyphs {
            if g.cluster as usize >= offset {
                let rtl_glyph = self.glyphs.len() > 1 && g.advance > 0 && self.is_rtl_at(g);
                let x = if rtl_glyph { g.x + g.advance } else { g.x };
                if best.is_none_or(|(c, _)| g.cluster < c) {
                    best = Some((g.cluster, x));
                }
            }
        }
        match best {
            Some((_, x)) => x,
            None => {
                if self.rtl { 0 } else { self.width }
            }
        }
    }

    fn is_rtl_at(&self, g: &Glyph) -> bool {
        // A glyph is in right-to-left text when the next cluster in the text
        // lies to its left.
        self.glyphs.iter().any(|o| o.cluster > g.cluster && o.x < g.x)
    }

    /// The byte offset nearest to `x` (from the line's start).
    pub fn offset_at(&self, x: i32) -> usize {
        let mut best = (i32::MAX, self.end);
        for g in &self.glyphs {
            let mid = g.x + g.advance / 2;
            let d = (x - mid).abs();
            if d < best.0 {
                let after = x > mid;
                let rtl = self.is_rtl_at(g);
                let offset = if after != rtl { self.next_cluster(g.cluster as usize) } else { g.cluster as usize };
                best = (d, offset);
            }
        }
        best.1
    }

    fn next_cluster(&self, cluster: usize) -> usize {
        self.glyphs.iter().map(|g| g.cluster as usize).filter(|&c| c > cluster).min().unwrap_or(self.end)
    }
}

/// A paragraph laid out in lines.
#[derive(Clone, Debug, Default)]
pub struct Paragraph {
    pub lines: Vec<Line>,
    /// The widest line.
    pub width: i32,
}

impl Paragraph {
    pub fn height(&self) -> i32 {
        self.lines.iter().map(|l| l.height()).sum()
    }
}

/// A plain picture to draw into: 0x00RRGGBB pixels.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: usize,
    pub height: usize,
}

impl Canvas<'_> {
    /// Blends `color` (0xRRGGBB) over the pixel by `amount` (0 to 255).
    pub fn blend(&mut self, x: i32, y: i32, color: u32, amount: u8) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height || amount == 0 {
            return;
        }
        let p = &mut self.pixels[y as usize * self.width + x as usize];
        let a = amount as u32;
        let mix = |shift: u32| {
            let (bg, fg) = ((*p >> shift) & 0xFF, (color >> shift) & 0xFF);
            ((bg * (255 - a) + fg * a + 127) / 255) << shift
        };
        *p = mix(16) | mix(8) | mix(0);
    }
}

/// Coverage as drawn: a little darker than linear (as Genesis's text
/// always was), (c/255)^0.75.
const GAMMA: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut a = 0;
    while a < 256 {
        // The v with v^4 nearest to 255 * a^3.
        let target = 255u64 * (a as u64) * (a as u64) * (a as u64) * 16;
        let mut v = 0u64;
        while v < 255 && (2 * v + 1) * (2 * v + 1) * (2 * v + 1) * (2 * v + 1) <= target {
            v += 1;
        }
        t[a] = v as u8;
        a += 1;
    }
    t
};

struct Run {
    range: Range<usize>,
    level: u8,
    script: Script,
    span: u16,
    font: FontId,
}

/// Genesis's fonts, and what's needed to use them.
pub struct Fonts {
    fonts: Vec<Font>,
    roles: Vec<Role>,
    cache: GlyphCache,
    raster: Rasterizer,
    plans: Vec<((FontId, Script, bool, u32), Plan)>,
    /// Darken coverage slightly when drawing (on by default).
    pub gamma: bool,
}

impl Default for Fonts {
    fn default() -> Self {
        Self::new()
    }
}

impl Fonts {
    pub fn new() -> Fonts {
        Fonts { fonts: Vec::new(), roles: Vec::new(), cache: GlyphCache::default(), raster: Rasterizer::new(), plans: Vec::new(), gamma: true }
    }

    pub fn add(&mut self, font: Font, role: Role) -> FontId {
        self.fonts.push(font);
        self.roles.push(role);
        (self.fonts.len() - 1) as FontId
    }

    /// Genesis's standard fonts, read by `read(file name)` (from
    /// `/boot/genesis/fonts`, say). Returns how many it found.
    pub fn load_standard(&mut self, mut read: impl FnMut(&str) -> Option<Vec<u8>>) -> usize {
        let mut n = 0;
        for (name, role) in STANDARD {
            if let Some(data) = read(name) {
                if let Ok(font) = Font::from_vec(data, 0) {
                    self.add(font, role);
                    n += 1;
                }
            }
        }
        n
    }

    pub fn font(&self, id: FontId) -> &Font {
        &self.fonts[id as usize]
    }

    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
    }

    pub fn cache(&self) -> &GlyphCache {
        &self.cache
    }

    /// The fonts to try for a style, in order.
    fn chain(&self, style: &Style) -> Vec<FontId> {
        let mut out = Vec::with_capacity(self.fonts.len());
        let push = |role: Role, out: &mut Vec<FontId>| {
            for (i, &r) in self.roles.iter().enumerate() {
                if r == role && !out.contains(&(i as FontId)) {
                    out.push(i as FontId);
                }
            }
        };
        if style.family == Family::Mono {
            push(Role::Mono, &mut out);
        }
        if style.italic {
            push(Role::SansItalic, &mut out);
        }
        push(Role::Sans, &mut out);
        push(Role::SansItalic, &mut out);
        push(Role::Fallback, &mut out);
        push(Role::Mono, &mut out);
        out
    }

    fn primary(&self, style: &Style) -> Option<FontId> {
        self.chain(style).first().copied()
    }

    fn scale(&self, font: FontId, v: i32, size: u32) -> i32 {
        let upem = self.fonts[font as usize].units_per_em as i64;
        let n = v as i64 * size as i64;
        (if n >= 0 { (n + upem / 2) / upem } else { -((-n + upem / 2) / upem) }) as i32
    }

    fn font_metrics(&self, font: FontId, size: u32) -> Metrics {
        let f = &self.fonts[font as usize];
        Metrics {
            ascent: self.scale(font, f.ascender as i32, size),
            descent: self.scale(font, -(f.descender as i32), size),
            line_gap: self.scale(font, f.line_gap as i32, size),
            x_height: self.scale(font, f.x_height as i32, size),
            cap_height: self.scale(font, f.cap_height as i32, size),
            underline_position: self.scale(font, -(f.underline_position as i32), size),
            underline_thickness: self.scale(font, f.underline_thickness as i32, size),
        }
    }

    /// The style's main font's measurements.
    pub fn metrics(&self, style: &Style) -> Metrics {
        match self.primary(style) {
            Some(f) => self.font_metrics(f, style.size),
            None => Metrics::default(),
        }
    }

    fn weight_for(&self, font: FontId, weight: u16) -> u16 {
        let (lo, hi) = self.fonts[font as usize].weight_range();
        weight.clamp(lo, hi)
    }

    fn plan(&mut self, font: FontId, script: Script, rtl: bool, language: u32) -> usize {
        let key = (font, script, rtl, language);
        if let Some(i) = self.plans.iter().position(|(k, _)| *k == key) {
            return i;
        }
        if self.plans.len() >= 32 {
            self.plans.remove(0);
        }
        let plan = Plan::new(&self.fonts[font as usize], script, rtl, language, &[]);
        self.plans.push((key, plan));
        self.plans.len() - 1
    }

    /// How wide `text` is in `style` (on one line; newlines count as
    /// nothing).
    pub fn measure(&mut self, text: &str, style: &Style) -> i32 {
        let p = self.layout(text, &[(0..text.len(), *style)], None, Direction::Auto);
        p.lines.iter().map(|l| l.width).max().unwrap_or(0)
    }

    /// Lays out `text` in lines no wider than `max_width` (None: break only
    /// at newlines). `spans` give the styles of byte ranges of the text,
    /// in order and covering it all.
    pub fn layout(&mut self, text: &str, spans: &[(Range<usize>, Style)], max_width: Option<i32>, direction: Direction) -> Paragraph {
        let mut out = Paragraph::default();
        if self.fonts.is_empty() || spans.is_empty() {
            return out;
        }
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let n = chars.len();
        let span_of = |byte: usize| -> u16 {
            spans.iter().position(|(r, _)| r.contains(&byte)).unwrap_or(spans.len() - 1) as u16
        };
        if n == 0 {
            let style = spans[0].1;
            let m = self.metrics(&style);
            out.lines.push(Line { ascent: m.ascent, descent: m.descent, line_gap: m.line_gap, ..Line::default() });
            return out;
        }
        let plain: Vec<char> = chars.iter().map(|&(_, c)| c).collect();
        // Bidi levels.
        let para = bidi::resolve(
            &plain,
            match direction {
                Direction::Auto => None,
                Direction::Ltr => Some(0),
                Direction::Rtl => Some(1),
            },
        );
        // Scripts, with Common and Inherited taking their neighbours'.
        let mut scripts: Vec<Script> = plain.iter().map(|&c| unicode::script(c)).collect();
        let mut last = None;
        for s in scripts.iter_mut() {
            if s.is_neutral() {
                if let Some(l) = last {
                    *s = l;
                }
            } else {
                last = Some(*s);
            }
        }
        let first_real = scripts.iter().copied().find(|s| !s.is_neutral()).unwrap_or(Script::Latn);
        for s in scripts.iter_mut() {
            if s.is_neutral() {
                *s = first_real;
            } else {
                break;
            }
        }
        // Fonts, a cluster (a character and its marks) at a time.
        let mut fonts: Vec<FontId> = alloc::vec![0; n];
        let mut i = 0;
        let mut prev_font: Option<(u16, FontId)> = None;
        let chains: Vec<Vec<FontId>> = spans.iter().map(|(_, s)| self.chain(s)).collect();
        while i < n {
            let mut j = i + 1;
            while j < n && is_continuation(plain[j]) {
                j += 1;
            }
            let span = span_of(chars[i].0);
            let chain = &chains[span as usize];
            let neutral = unicode::script(plain[i]).is_neutral();
            let covers = |f: FontId| plain[i..j].iter().all(|&c| ignorable_for_coverage(c) || self.fonts[f as usize].glyph_id(c) != 0);
            let chosen = match prev_font {
                Some((s, f)) if s == span && neutral && covers(f) => f,
                _ => chain
                    .iter()
                    .copied()
                    .find(|&f| covers(f))
                    .or_else(|| chain.iter().copied().find(|&f| self.fonts[f as usize].glyph_id(plain[i]) != 0))
                    .unwrap_or(chain[0]),
            };
            for f in &mut fonts[i..j] {
                *f = chosen;
            }
            prev_font = Some((span, chosen));
            i = j;
        }
        // Runs: same level, script, span and font.
        let mut runs: Vec<Run> = Vec::new();
        for k in 0..n {
            let (byte, c) = chars[k];
            let end = byte + c.len_utf8();
            let span = span_of(byte);
            let key = (para.levels[k], scripts[k], span, fonts[k]);
            match runs.last_mut() {
                Some(r) if r.range.end == byte && (r.level, r.script, r.span, r.font) == key => r.range.end = end,
                _ => runs.push(Run { range: byte..end, level: key.0, script: key.1, span, font: key.3 }),
            }
        }
        // Widths per character, from shaping each run.
        let mut widths: Vec<i32> = alloc::vec![0; n];
        let index_of = |byte: usize| chars.partition_point(|&(b, _)| b < byte);
        for r in &runs {
            let (glyphs, _) = self.shape_run(text, r, &spans[r.span as usize].1);
            for g in glyphs {
                let k = index_of(g.cluster as usize);
                if k < n {
                    widths[k] += g.advance;
                }
            }
        }
        // Break opportunities, and lines.
        let opportunities = linebreak::breaks_chars(&plain);
        let is_space = |c: char| matches!(unicode::line_break(c), LineBreak::SP | LineBreak::BK | LineBreak::CR | LineBreak::LF | LineBreak::NL | LineBreak::ZW);
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut line_start = 0usize;
        let mut line_width = 0i32;
        let mut seg_start = 0usize;
        for k in 0..n {
            if opportunities[k] == Break::Never && k + 1 < n {
                continue;
            }
            // The segment seg_start..=k.
            let seg_width: i32 = widths[seg_start..=k].iter().sum();
            let mut trailing = 0;
            let mut t = k + 1;
            while t > seg_start && is_space(plain[t - 1]) {
                t -= 1;
                trailing += widths[t];
            }
            if let Some(max) = max_width {
                if seg_start > line_start && line_width + seg_width - trailing > max {
                    lines.push((line_start, seg_start));
                    line_start = seg_start;
                    line_width = 0;
                }
                // A segment too wide on its own breaks between clusters.
                if line_width + seg_width - trailing > max && seg_start == line_start {
                    let mut w = 0;
                    let mut cut = line_start;
                    let mut m = line_start;
                    while m <= k {
                        let mut e = m + 1;
                        while e <= k && is_continuation(plain[e]) {
                            e += 1;
                        }
                        let cw: i32 = widths[m..e].iter().sum();
                        if w + cw > max && m > cut {
                            lines.push((cut, m));
                            cut = m;
                            w = 0;
                        }
                        w += cw;
                        m = e;
                    }
                    line_start = cut;
                    line_width = w;
                    seg_start = k + 1;
                    if opportunities[k] == Break::Mandatory && k + 1 < n {
                        lines.push((line_start, k + 1));
                        line_start = k + 1;
                        line_width = 0;
                    }
                    continue;
                }
            }
            line_width += seg_width;
            seg_start = k + 1;
            if opportunities[k] == Break::Mandatory && k + 1 < n {
                lines.push((line_start, k + 1));
                line_start = k + 1;
                line_width = 0;
            }
        }
        lines.push((line_start, n));
        for (a, b) in lines {
            let line = self.build_line(text, &chars, &para, &scripts, &fonts, spans, a, b);
            out.width = out.width.max(line.width);
            out.lines.push(line);
        }
        out
    }

    /// Shapes one run; glyphs in visual order, positions relative to the
    /// run's start.
    fn shape_run(&mut self, text: &str, r: &Run, style: &Style) -> (Vec<Glyph>, i32) {
        let rtl = r.level & 1 == 1;
        let pi = self.plan(r.font, r.script, rtl, style.language);
        let font = &self.fonts[r.font as usize];
        let weight = self.weight_for(r.font, style.weight);
        let coords = font.coords_for_weight(weight);
        let req = Request { text, start: r.range.start, end: r.range.end, script: r.script, rtl, language: style.language, features: &[] };
        let shaped = shape::shape(font, &coords, &self.plans[pi].1, &req);
        let oblique = style.italic && !font.italic;
        let space = font.glyph_id(' ');
        let space_advance = font.advance(space, &coords);
        let mut out = Vec::with_capacity(shaped.len());
        let mut pen = 0i64;
        for g in shaped {
            let c = text[g.cluster as usize..].chars().next().unwrap_or(' ');
            let (mut id, mut advance, mut hidden) = (g.glyph, g.x_advance, false);
            if c == '\t' {
                id = space;
                advance = space_advance * 4;
                hidden = true;
            } else if matches!(unicode::general_category(c), GeneralCategory::Cc) {
                advance = 0;
                hidden = true;
            }
            let x0 = self.scale(r.font, (pen + g.x_offset as i64) as i32, style.size);
            let a0 = self.scale(r.font, pen as i32, style.size);
            pen += advance as i64;
            let a1 = self.scale(r.font, pen as i32, style.size);
            out.push(Glyph {
                font: r.font,
                id,
                x: x0,
                y: self.scale(r.font, g.y_offset, style.size),
                advance: a1 - a0,
                cluster: g.cluster,
                span: r.span,
                size: style.size,
                weight,
                oblique,
                hidden,
            });
        }
        let total = self.scale(r.font, pen as i32, style.size);
        (out, total)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_line(
        &mut self,
        text: &str,
        chars: &[(usize, char)],
        para: &bidi::Paragraph,
        scripts: &[Script],
        fonts: &[FontId],
        spans: &[(Range<usize>, Style)],
        a: usize,
        b: usize,
    ) -> Line {
        let start = chars.get(a).map_or(text.len(), |c| c.0);
        let end = chars.get(b).map_or(text.len(), |c| c.0);
        let mut line = Line { start, end, rtl: para.level & 1 == 1, ..Line::default() };
        let span_of = |byte: usize| -> u16 {
            spans.iter().position(|(r, _)| r.contains(&byte)).unwrap_or(spans.len() - 1) as u16
        };
        // Line metrics start from the style of the line's first character.
        let first_span = span_of(start.min(text.len().saturating_sub(1)));
        let m = self.metrics(&spans[first_span as usize].1);
        line.ascent = m.ascent;
        line.descent = m.descent;
        line.line_gap = m.line_gap;
        // Drop the newline at the end.
        let mut b = b;
        while b > a && matches!(unicode::line_break(chars[b - 1].1), LineBreak::BK | LineBreak::CR | LineBreak::LF | LineBreak::NL) {
            b -= 1;
        }
        if a == b {
            return line;
        }
        let levels = bidi::line_levels(para, a, b);
        // Pieces of the line with one level, script, span and font.
        let mut pieces: Vec<Run> = Vec::new();
        for k in a..b {
            let (byte, c) = chars[k];
            let key = (levels[k - a], scripts[k], span_of(byte), fonts[k]);
            match pieces.last_mut() {
                Some(r) if (r.level, r.script, r.span, r.font) == key => r.range.end = byte + c.len_utf8(),
                _ => pieces.push(Run { range: byte..byte + c.len_utf8(), level: key.0, script: key.1, span: key.2, font: key.3 }),
            }
        }
        let piece_levels: Vec<u8> = pieces.iter().map(|p| p.level).collect();
        let order = bidi::visual_order(&piece_levels);
        let mut x = 0i32;
        for &pi in &order {
            let piece = &pieces[pi];
            let style = spans[piece.span as usize].1;
            let fm = self.font_metrics(piece.font, style.size);
            line.ascent = line.ascent.max(fm.ascent);
            line.descent = line.descent.max(fm.descent);
            let (glyphs, run_width) = self.shape_run(text, piece, &style);
            for mut g in glyphs {
                g.x += x;
                line.glyphs.push(g);
            }
            x += run_width;
        }
        // Width without trailing spaces (in the paragraph's direction).
        let mut width = x;
        let trailing: Vec<usize> = (a..b).rev().take_while(|&k| unicode::line_break(chars[k].1) == LineBreak::SP).map(|k| chars[k].0).collect();
        for g in &line.glyphs {
            if trailing.contains(&(g.cluster as usize)) {
                width -= g.advance;
            }
        }
        line.width = width;
        if line.rtl {
            // Trailing spaces hang off the left edge: shift so the text
            // proper starts at 0.
            let hang = x - width;
            if hang > 0 {
                for g in &mut line.glyphs {
                    g.x -= hang;
                }
            }
        }
        line
    }

    /// Draws one line with its start at `x` and its baseline at `baseline`
    /// (1/64 px). `plot(glyph, x, y, coverage)` blends one pixel.
    pub fn draw_line(&mut self, line: &Line, x: i32, baseline: i32, mut plot: impl FnMut(&Glyph, i32, i32, u8)) {
        let base_y = (baseline + 32).div_euclid(64);
        for g in &line.glyphs {
            if g.hidden {
                continue;
            }
            let gx = x + g.x;
            let mut px = gx.div_euclid(64);
            let mut quarter = ((gx.rem_euclid(64) + 8) / 16) as u8;
            if quarter == 4 {
                quarter = 0;
                px += 1;
            }
            let py = base_y - (g.y + 32).div_euclid(64);
            let gamma = self.gamma;
            let key = Key { font: g.font, glyph: g.id, size: g.size, weight: g.weight, quarter, oblique: g.oblique };
            if self.cache.get(&key).is_none() {
                let font = &self.fonts[g.font as usize];
                let coords = font.coords_for_weight(g.weight);
                let mut path = Path::default();
                font.outline(g.id, &coords, &mut path);
                let scale = Scale {
                    size: g.size,
                    units_per_em: font.units_per_em,
                    x_offset: quarter as i32 * 64,
                    shear: if g.oblique { 13_930 } else { 0 },
                };
                let bitmap = self.raster.render(&path, &scale);
                self.cache.insert(key, bitmap);
            }
            let bm = self.cache.get(&key).unwrap();
            let w = bm.width as usize;
            for (row, line_px) in bm.data.chunks(w.max(1)).enumerate() {
                for (col, &c) in line_px.iter().enumerate() {
                    if c != 0 {
                        let c = if gamma { GAMMA[c as usize] } else { c };
                        plot(g, px + bm.left + col as i32, py - bm.top + row as i32, c);
                    }
                }
            }
        }
    }

    /// Draws `text` (lines broken only at newlines) with its first line's
    /// start at `x` and baseline at `baseline` (1/64 px). Returns the width.
    pub fn draw(&mut self, text: &str, style: &Style, x: i32, baseline: i32, mut plot: impl FnMut(i32, i32, u8)) -> i32 {
        let p = self.layout(text, &[(0..text.len(), *style)], None, Direction::Auto);
        let mut y = baseline;
        for (i, line) in p.lines.iter().enumerate() {
            if i > 0 {
                y += line.ascent + p.lines[i - 1].descent + p.lines[i - 1].line_gap;
            }
            self.draw_line(line, x, y, |_, px, py, c| plot(px, py, c));
        }
        p.width
    }
}

/// Genesis's fonts, as `fonts/noto` holds them and the boot drive's
/// `genesis/fonts` carries them.
pub const STANDARD: [(&str, Role); 6] = [
    ("NotoSans.ttf", Role::Sans),
    ("NotoSans-Italic.ttf", Role::SansItalic),
    ("NotoSansMono.ttf", Role::Mono),
    ("NotoSansDevanagari.ttf", Role::Fallback),
    ("NotoSansGurmukhi.ttf", Role::Fallback),
    ("NotoSansArabic.ttf", Role::Fallback),
];

/// Characters that stay with the character before them (for choosing a
/// font): marks, joiners, variation selectors, emoji modifiers.
fn is_continuation(c: char) -> bool {
    let p = Props::of(c);
    p.is_mark() || matches!(c as u32, 0x200C | 0x200D | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0100..=0xE01EF)
}

/// Characters a font needn't have for its text to be drawn.
fn ignorable_for_coverage(c: char) -> bool {
    Props::of(c).default_ignorable() || matches!(unicode::general_category(c), GeneralCategory::Cc)
}
