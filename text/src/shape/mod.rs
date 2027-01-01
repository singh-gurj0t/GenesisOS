//! Shaping: turning a run of text in one font, script and direction into
//! positioned glyphs, with the font's OpenType features (ligatures,
//! kerning, marks, joining forms, Indic conjuncts and reordering). The
//! steps and their order follow HarfBuzz, so results can be checked
//! against it glyph for glyph.

pub mod apply;
pub mod arabic;
pub mod buffer;
pub mod indic;
pub mod normalize;
pub mod plan;

use alloc::vec::Vec;

use apply::Ctx;
use buffer::{Buffer, Info, Pos, CONTINUATION, HIDDEN, IGNORABLE, ZWJ, ZWNJ};
use plan::{Builder, Map, Pause, F_GLOBAL, F_HAS_FALLBACK};

use crate::data::tag;
use crate::font::Font;
use crate::ot::{Gdef, Layout, BASE, MARK};
use crate::unicode::{GeneralCategory, Props, Script};
use crate::var::Coords;

/// One shaped glyph, in font units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub glyph: u16,
    /// Byte offset (in the text) of the first character it stands for.
    pub cluster: u32,
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
}

/// What to shape.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    /// The whole paragraph (text around the run counts for joining).
    pub text: &'a str,
    /// The run to shape: a byte range of `text`.
    pub start: usize,
    pub end: usize,
    pub script: Script,
    pub rtl: bool,
    /// An OpenType language tag (`b"HIN "`), or 0 for the default.
    pub language: u32,
    /// Features to turn on or off: (tag, value).
    pub features: &'a [(u32, u32)],
}

/// Which shaper a run needs.
pub enum Shaper {
    Default,
    Arabic,
    Indic(indic::Config),
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum ZeroMarks {
    None,
    Late,
}

impl Shaper {
    fn select(script: Script, gsub_script: u32) -> Shaper {
        match script {
            Script::Arab | Script::Syrc | Script::Nkoo | Script::Mand | Script::Mani | Script::Phag | Script::Adlm => {
                Shaper::Arabic
            }
            Script::Deva | Script::Beng | Script::Guru | Script::Gujr | Script::Orya | Script::Taml | Script::Telu
            | Script::Knda | Script::Mlym => {
                if gsub_script == tag(b"DFLT") || gsub_script == tag(b"latn") || gsub_script == 0 {
                    Shaper::Default
                } else {
                    Shaper::Indic(indic::Config::for_script(script, gsub_script))
                }
            }
            _ => Shaper::Default,
        }
    }

    fn normalization(&self) -> normalize::Mode {
        match self {
            Shaper::Indic(_) => normalize::Mode::ComposedDiacriticsNoShortCircuit,
            _ => normalize::Mode::ComposedDiacritics,
        }
    }

    fn decompose(&self, c: char) -> Option<(char, Option<char>)> {
        match self {
            Shaper::Indic(_) => indic::decompose(c),
            _ => None,
        }
    }

    fn compose(&self, a: char, b: char) -> Option<char> {
        if let Shaper::Indic(_) = self {
            if Props::of(a).is_mark() {
                return None;
            }
            if a == '\u{09AF}' && b == '\u{09BC}' {
                return Some('\u{09DF}');
            }
        }
        crate::unicode::compose(a, b)
    }

    fn reorder_marks(&self, buf: &mut Buffer, start: usize, end: usize) {
        if let Shaper::Arabic = self {
            arabic::reorder_marks(buf, start, end);
        }
    }

    fn zero_marks(&self) -> ZeroMarks {
        match self {
            Shaper::Indic(_) => ZeroMarks::None,
            _ => ZeroMarks::Late,
        }
    }
}

/// Sets a glyph's Unicode properties from its character.
pub fn set_unicode_props(info: &mut Info, c: char) {
    let p = Props::of(c);
    let gc = p.general_category();
    let mut u = gc as u16;
    if c as u32 >= 0x80 {
        if p.default_ignorable() {
            u |= IGNORABLE;
            match c as u32 {
                0x200C => u |= ZWNJ,
                0x200D => u |= ZWJ,
                0x180B..=0x180D | 0x180F | 0xE0020..=0xE007F | 0x034F => u |= HIDDEN,
                _ => {}
            }
        }
        if matches!(gc, GeneralCategory::Mn | GeneralCategory::Mc | GeneralCategory::Me) {
            u |= CONTINUATION;
            info.ccc = modified_combining_class(c, p.combining_class());
        } else {
            info.ccc = 0;
        }
    } else {
        info.ccc = 0;
    }
    info.uprops = u;
    info.codepoint = c as u32;
}

/// Combining classes as HarfBuzz reorders marks by them: Arabic's shadda
/// first, Hebrew points in the order SBL Hebrew documents, a few Indic,
/// Thai and Tibetan marks moved.
fn modified_combining_class(c: char, ccc: u8) -> u8 {
    match c as u32 {
        0x1A60 | 0x0FC6 => return 254,
        0x0F39 => return 127,
        _ => {}
    }
    match ccc {
        10 => 22,
        11 => 15,
        12 => 16,
        13 => 17,
        14 => 23,
        15 => 18,
        16 => 19,
        17 => 20,
        18 => 21,
        19 => 14,
        20 => 24,
        21 => 12,
        22 => 25,
        23 => 13,
        24 => 10,
        25 => 11,
        27 => 28,
        28 => 29,
        29 => 30,
        30 => 31,
        31 => 32,
        32 => 33,
        33 => 27,
        84 => 4,
        91 => 5,
        103 => 3,
        130 => 132,
        132 => 131,
        other => other,
    }
}

/// The lookup plan for a font, script, direction and features.
pub struct Plan {
    pub map: Map,
    pub shaper: Shaper,
    pub script: Script,
    pub rtl: bool,
}

impl Plan {
    pub fn new(font: &Font, script: Script, rtl: bool, language: u32, features: &[(u32, u32)]) -> Plan {
        let tags = script.opentype_tags();
        let gsub = Layout::new(font.gsub());
        let gsub_script = gsub.lang_sys(&tags, language).map_or(0, |(t, _)| t);
        let shaper = Shaper::select(script, gsub_script);
        let mut b = Builder::default();
        b.enable(tag(b"rvrn"), 0);
        b.gsub_pause(Pause::None);
        if rtl {
            b.enable(tag(b"rtla"), 0);
            b.add(tag(b"rtlm"), 0, 1);
        } else {
            b.enable(tag(b"ltra"), 0);
            b.enable(tag(b"ltrm"), 0);
        }
        b.add(tag(b"frac"), 0, 1);
        b.add(tag(b"numr"), 0, 1);
        b.add(tag(b"dnom"), 0, 1);
        match &shaper {
            Shaper::Arabic => arabic::collect_features(&mut b),
            Shaper::Indic(_) => indic::collect_features(&mut b),
            Shaper::Default => {}
        }
        for t in [b"abvm", b"blwm", b"ccmp", b"locl", b"mkmk", b"rlig"] {
            b.enable(tag(t), 0);
        }
        b.enable(tag(b"mark"), F_HAS_FALLBACK);
        for t in [b"calt", b"clig", b"curs", b"dist", b"liga", b"rclt"] {
            b.enable(tag(t), 0);
        }
        b.enable(tag(b"kern"), F_HAS_FALLBACK);
        if let Shaper::Indic(_) = shaper {
            indic::override_features(&mut b);
        }
        for &(t, v) in features {
            b.add(t, F_GLOBAL, v);
        }
        let map = b.compile(font, &tags, language);
        Plan { map, shaper, script, rtl }
    }
}

/// Shapes `req`'s run with `font` at `coords`. The glyphs come back in
/// visual order (left to right, even for right-to-left text).
pub fn shape(font: &Font, coords: &Coords, plan: &Plan, req: &Request) -> Vec<Glyph> {
    let mut buf = Buffer::new();
    buf.rtl = plan.rtl;
    let run = &req.text[req.start..req.end];
    for (offset, c) in run.char_indices() {
        let mut info = Info { cluster: (req.start + offset) as u32, mask: plan.map.global_mask, ..Info::default() };
        set_unicode_props(&mut info, c);
        buf.info.push(info);
    }
    if buf.is_empty() {
        return Vec::new();
    }
    // Continuations: ZWJ + pictographs, emoji modifiers, regional indicator pairs.
    let n = buf.len();
    let mut i = 0;
    while i < n {
        let c = buf.info[i].codepoint;
        let gc = buf.info[i].general_category();
        if matches!(gc, GeneralCategory::Ll | GeneralCategory::Lu | GeneralCategory::Lt | GeneralCategory::Lo | GeneralCategory::Zs) {
            i += 1;
            continue;
        }
        if gc == GeneralCategory::Sk && (0x1F3FB..=0x1F3FF).contains(&c) {
            buf.info[i].uprops |= CONTINUATION;
        } else if i > 0 && (0x1F1E6..=0x1F1FF).contains(&c) {
            let p = buf.info[i - 1];
            if (0x1F1E6..=0x1F1FF).contains(&p.codepoint) && !p.is_continuation() {
                buf.info[i].uprops |= CONTINUATION;
            }
        } else if buf.info[i].is_zwj() {
            buf.info[i].uprops |= CONTINUATION;
            if i + 1 < n && Props::of(char::from_u32(buf.info[i + 1].codepoint).unwrap_or('\0')).extended_pictographic() {
                i += 1;
                buf.info[i].uprops |= CONTINUATION;
            }
        } else if (0xFF9E..=0xFF9F).contains(&c) || (0xE0020..=0xE007F).contains(&c) {
            buf.info[i].uprops |= CONTINUATION;
        }
        i += 1;
    }
    // Clusters: a base and what continues it share one.
    let mut start = 0;
    for i in 1..=n {
        if i == n || !buf.info[i].is_continuation() {
            buf.merge_clusters(start, i);
            start = i;
        }
    }
    if let Shaper::Indic(config) = &plan.shaper {
        indic::vowel_constraints(&mut buf, config.script);
    }
    // Mirrored characters for right-to-left text.
    let rtlm = plan.map.mask(tag(b"rtlm"));
    if plan.rtl {
        for info in &mut buf.info {
            let c = char::from_u32(info.codepoint).unwrap_or('\0');
            match crate::unicode::mirror(c) {
                Some(m) if font.glyph_id(m) != 0 => info.codepoint = m as u32,
                _ => info.mask |= rtlm,
            }
        }
    }
    normalize::normalize(font, &plan.shaper, &mut buf);
    // The shaper's masks.
    match &plan.shaper {
        Shaper::Arabic => {
            let before = req.text[..req.start].chars().next_back();
            let after = req.text[req.end..].chars().next();
            arabic::setup_masks(&mut buf, &plan.map, before, after);
        }
        Shaper::Indic(_) => indic::setup_masks(&mut buf),
        Shaper::Default => {}
    }
    for info in &mut buf.info {
        if info.glyph == 0 {
            info.glyph = font.glyph_id(char::from_u32(info.codepoint).unwrap_or('\0'));
        }
    }
    substitute(font, coords, plan, &mut buf);
    position(font, coords, plan, &mut buf);
    if plan.rtl {
        buf.info.reverse();
        buf.pos.reverse();
    }
    // Default ignorables (joiners and the like) show as nothing.
    let space = font.glyph_id(' ');
    for i in 0..buf.len() {
        if buf.info[i].is_default_ignorable() && space != 0 {
            buf.info[i].glyph = space;
        }
    }
    buf.info
        .iter()
        .zip(&buf.pos)
        .map(|(i, p)| Glyph {
            glyph: i.glyph,
            cluster: i.cluster,
            x_advance: p.x_advance,
            y_advance: p.y_advance,
            x_offset: p.x_offset,
            y_offset: p.y_offset,
        })
        .collect()
}

fn substitute(font: &Font, coords: &Coords, plan: &Plan, buf: &mut Buffer) {
    let gdef = Gdef::new(font.gdef());
    let has_classes = gdef.has_glyph_classes();
    for info in &mut buf.info {
        info.lig = 0;
        info.syllable = 0;
        info.props = if has_classes {
            gdef.glyph_props(info.glyph)
        } else if info.general_category() != GeneralCategory::Mn || info.is_default_ignorable() {
            BASE
        } else {
            MARK
        };
    }
    let gsub = Layout::new(font.gsub());
    for stage in &plan.map.gsub {
        if !gsub.is_empty() {
            let mut ctx = Ctx::new(font, coords, gsub, false, buf);
            for l in &stage.lookups {
                ctx.apply_lookup(l);
            }
        }
        match stage.pause {
            Pause::None => {}
            Pause::ClearSyllables => {
                for info in &mut buf.info {
                    info.syllable = 0;
                }
            }
            p => {
                if let Shaper::Indic(config) = &plan.shaper {
                    indic::pause(p, config, font, plan, buf);
                }
            }
        }
    }
}

fn position(font: &Font, coords: &Coords, plan: &Plan, buf: &mut Buffer) {
    buf.pos.clear();
    for info in &buf.info {
        buf.pos.push(Pos { x_advance: font.advance(info.glyph, coords), ..Pos::default() });
    }
    let gpos = Layout::new(font.gpos());
    if !gpos.is_empty() {
        let mut ctx = Ctx::new(font, coords, gpos, true, buf);
        for l in &plan.map.gpos {
            ctx.apply_lookup(l);
        }
    } else {
        kern_fallback(font, buf);
    }
    if plan.shaper.zero_marks() == ZeroMarks::Late {
        for i in 0..buf.len() {
            if buf.info[i].is_mark() {
                buf.pos[i].x_advance = 0;
                buf.pos[i].y_advance = 0;
            }
        }
    }
    apply::propagate_attachments(&mut buf.pos, buf.rtl);
    for i in 0..buf.len() {
        if buf.info[i].is_default_ignorable() {
            buf.pos[i] = Pos::default();
        }
    }
}

/// The old `kern` table, for fonts without GPOS.
fn kern_fallback(font: &Font, buf: &mut Buffer) {
    let kern = font.kern();
    if kern.len() < 4 || kern.u16(0) != 0 {
        return;
    }
    let mut at = 4;
    for _ in 0..kern.u16(2) {
        let length = kern.u16(at + 2) as usize;
        let coverage = kern.u16(at + 4);
        if coverage >> 8 == 0 && coverage & 1 != 0 {
            let t = kern.range(at + 6, length.saturating_sub(6));
            let n = t.u16(0) as usize;
            for i in 0..buf.len().saturating_sub(1) {
                let key = (buf.info[i].glyph as u32) << 16 | buf.info[i + 1].glyph as u32;
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let k = t.u32(8 + mid * 6);
                    if k < key {
                        lo = mid + 1;
                    } else if k > key {
                        hi = mid;
                    } else {
                        buf.pos[i].x_advance += t.i16(12 + mid * 6) as i32;
                        break;
                    }
                }
            }
        }
        at += length.max(6);
    }
}
