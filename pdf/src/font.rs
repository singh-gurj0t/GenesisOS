//! Fonts (ISO 32000-1, 9.5-9.10): for each code a page shows, which
//! glyph draws it and how far it moves on.
//!
//! Embedded TrueType and OpenType programs draw their own glyphs (found
//! through their cmaps as 9.6.6.4 says, or CIDToGIDMap for CID fonts).
//! Fonts not embedded, or in a format not read yet (Type1, bare CFF,
//! Type3), are drawn with Noto, by each code's character: from the font's
//! ToUnicode map, or its encoding's glyph names.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use genesis_text::{Coords, Font};

use crate::document::Document;
use crate::encoding_tables::{GLYPH_NAMES, MAC_ROMAN, STANDARD, WIN_ANSI};
use crate::object::{Dict, Lexer, Object, Token};

/// Fonts for text whose own font can't draw it.
#[derive(Clone, Default)]
pub struct Fallbacks {
    pub sans: Option<Rc<Font>>,
    pub italic: Option<Rc<Font>>,
    pub mono: Option<Rc<Font>>,
}

pub struct PdfFont {
    /// What draws the glyphs, and at which weight (for a variable fallback).
    pub program: Option<Rc<Font>>,
    pub coords: Coords,
    pub units_per_em: f32,
    /// Codes are two bytes (a Type0 font).
    pub two_byte: bool,
    /// Simple fonts: each code's glyph and width (thousandths of an em).
    simple: Vec<(u16, f32)>,
    /// Type0 fonts.
    cid_widths: BTreeMap<u32, f32>,
    default_width: f32,
    cid_to_gid: Option<Vec<u16>>,
    /// Drawn with a fallback: each code's character.
    fallback_chars: Option<BTreeMap<u32, char>>,
}

/// The character an Adobe Glyph List name stands for (uniXXXX and uXXXX
/// included).
pub fn glyph_char(name: &[u8]) -> Option<char> {
    let name = core::str::from_utf8(name).ok()?;
    let base = name.split('.').next().unwrap_or(name);
    if let Ok(i) = GLYPH_NAMES.binary_search_by(|(n, _)| (*n).cmp(base)) {
        return char::from_u32(GLYPH_NAMES[i].1);
    }
    let hex = base.strip_prefix("uni").filter(|h| h.len() == 4).or_else(|| base.strip_prefix('u').filter(|h| (4..=6).contains(&h.len())))?;
    char::from_u32(u32::from_str_radix(hex, 16).ok()?)
}

fn char_at(table: &[u32; 256], code: usize) -> Option<char> {
    char::from_u32(table[code]).filter(|&c| c != '\0')
}

/// A TrueType font's cmap subtables, read from its file.
struct Cmaps<'a> {
    data: &'a [u8],
    /// (platform, encoding, offset of the subtable).
    subtables: Vec<(u16, u16, usize)>,
}

impl<'a> Cmaps<'a> {
    fn read(data: &'a [u8]) -> Option<Cmaps<'a>> {
        let u16_at = |at: usize| data.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        let u32_at = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        let tables = u16_at(4)? as usize;
        let cmap = (0..tables).find_map(|i| {
            let record = 12 + i * 16;
            (data.get(record..record + 4)? == b"cmap").then(|| u32_at(record + 8)).flatten()
        })? as usize;
        let count = u16_at(cmap + 2)? as usize;
        let subtables = (0..count).filter_map(|i| Some((u16_at(cmap + 4 + i * 8)?, u16_at(cmap + 6 + i * 8)?, cmap + u32_at(cmap + 8 + i * 8)? as usize))).collect();
        Some(Cmaps { data, subtables })
    }

    fn find(&self, platform: u16, encoding: u16) -> Option<usize> {
        self.subtables.iter().find(|s| s.0 == platform && s.1 == encoding).map(|s| s.2)
    }

    /// The glyph subtable `at` maps `code` to (0: none).
    fn lookup(&self, at: usize, code: u32) -> u16 {
        let d = self.data;
        let u16_at = |p: usize| d.get(p..p + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
        let u32_at = |p: usize| d.get(p..p + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        match u16_at(at) {
            0 => {
                if code < 256 { d.get(at + 6 + code as usize).copied().unwrap_or(0) as u16 } else { 0 }
            }
            4 => {
                let segments = u16_at(at + 6) as usize / 2;
                let ends = at + 14;
                let starts = ends + segments * 2 + 2;
                let deltas = starts + segments * 2;
                let ranges = deltas + segments * 2;
                for s in 0..segments {
                    let end = u16_at(ends + s * 2) as u32;
                    if code > end {
                        continue;
                    }
                    let start = u16_at(starts + s * 2) as u32;
                    if code < start {
                        return 0;
                    }
                    let delta = u16_at(deltas + s * 2);
                    let range = u16_at(ranges + s * 2) as usize;
                    if range == 0 {
                        return (code as u16).wrapping_add(delta);
                    }
                    let glyph = u16_at(ranges + s * 2 + range + (code - start) as usize * 2);
                    return if glyph == 0 { 0 } else { glyph.wrapping_add(delta) };
                }
                0
            }
            6 => {
                let (first, count) = (u16_at(at + 6) as u32, u16_at(at + 8) as u32);
                if code >= first && code < first + count { u16_at(at + 10 + (code - first) as usize * 2) } else { 0 }
            }
            12 => {
                let groups = u32_at(at + 12) as usize;
                for g in 0..groups.min(65536) {
                    let p = at + 16 + g * 12;
                    let (start, end, glyph) = (u32_at(p), u32_at(p + 4), u32_at(p + 8));
                    if code >= start && code <= end {
                        return (glyph + code - start) as u16;
                    }
                }
                0
            }
            _ => 0,
        }
    }
}

/// A ToUnicode CMap's characters, by code.
fn to_unicode(doc: &Document, dict: &Dict) -> Option<BTreeMap<u32, char>> {
    let Object::Stream(s) = doc.get_in(dict, b"ToUnicode") else { return None };
    let data = doc.decode(&s).ok()?;
    let mut map = BTreeMap::new();
    let mut lexer = Lexer::new(&data, 0);
    let code = |b: &[u8]| b.iter().fold(0u32, |v, &x| v << 8 | x as u32);
    let first_char = |b: &[u8]| -> Option<char> {
        let units: Vec<u16> = b.chunks(2).map(|p| u16::from_be_bytes([p[0], *p.get(1).unwrap_or(&0)])).collect();
        char::decode_utf16(units).next()?.ok()
    };
    let mut mode = 0;
    let mut pending: Vec<Object> = Vec::new();
    while let Some(token) = lexer.token() {
        match token {
            Token::Keyword(k) => {
                mode = match k.as_slice() {
                    b"beginbfchar" => 1,
                    b"beginbfrange" => 2,
                    b"endbfchar" | b"endbfrange" => 0,
                    _ => mode,
                };
                pending.clear();
            }
            Token::ArrayStart if mode == 2 => {
                if let Some(Object::Array(a)) = lexer.object_from(Token::ArrayStart, 0) {
                    pending.push(Object::Array(a));
                }
            }
            Token::Object(o) if mode != 0 => pending.push(o),
            _ => {}
        }
        match (mode, pending.as_slice()) {
            (1, [Object::String(src), Object::String(dst)]) => {
                if let Some(c) = first_char(dst) {
                    map.insert(code(src), c);
                }
                pending.clear();
            }
            (2, [Object::String(lo), Object::String(hi), dst]) => {
                let (lo, hi) = (code(lo), code(hi));
                for (i, c) in (lo..=hi.min(lo + 65535)).enumerate() {
                    let ch = match dst {
                        Object::String(d) => first_char(d).and_then(|f| char::from_u32(f as u32 + i as u32)),
                        Object::Array(a) => a.get(i).and_then(Object::as_bytes).and_then(first_char),
                        _ => None,
                    };
                    if let Some(ch) = ch {
                        map.insert(c, ch);
                    }
                }
                pending.clear();
            }
            _ if pending.len() > 3 => pending.clear(),
            _ => {}
        }
    }
    Some(map).filter(|m| !m.is_empty())
}

/// The font program embedded in a font descriptor, if it's one this reads.
fn embedded(doc: &Document, descriptor: Option<&Dict>) -> Option<(Vec<u8>, Font)> {
    let d = descriptor?;
    for key in [&b"FontFile2"[..], b"FontFile3"] {
        if let Object::Stream(s) = doc.get_in(d, key) {
            if key == b"FontFile3" && s.dict.get(b"Subtype").and_then(Object::as_name) != Some(b"OpenType") {
                continue; // bare CFF: not yet
            }
            let data = doc.decode(&s).ok()?;
            let font = Font::from_vec(data.clone(), 0).ok()?;
            return Some((data, font));
        }
    }
    None
}

fn pick_fallback(fallbacks: &Fallbacks, base_name: &[u8], flags: i64) -> (Option<Rc<Font>>, Coords) {
    let name: Vec<u8> = base_name.iter().map(u8::to_ascii_lowercase).collect();
    let has = |w: &[u8]| name.windows(w.len()).any(|x| x == w);
    let mono = has(b"courier") || has(b"mono") || has(b"consol") || flags & 1 != 0;
    let italic = has(b"italic") || has(b"oblique") || flags & 64 != 0;
    let bold = has(b"bold") || has(b"black") || has(b"heavy") || flags & (1 << 18) != 0;
    let font = if mono { fallbacks.mono.clone() } else if italic { fallbacks.italic.clone() } else { None }.or_else(|| fallbacks.sans.clone());
    let coords = font.as_ref().map_or_else(Coords::default, |f| f.coords_for_weight(if bold { 700 } else { 400 }));
    (font, coords)
}

impl PdfFont {
    pub fn load(doc: &Document, dict: &Dict, fallbacks: &Fallbacks) -> PdfFont {
        let subtype = dict.get(b"Subtype").and_then(Object::as_name).unwrap_or(b"");
        if subtype == b"Type0" {
            return PdfFont::load_type0(doc, dict, fallbacks);
        }
        let descriptor = doc.get_in(dict, b"FontDescriptor");
        let descriptor = descriptor.as_dict();
        let flags = descriptor.and_then(|d| doc.get_in(d, b"Flags").as_i64()).unwrap_or(0);
        let base_name = doc.get_in(dict, b"BaseFont");
        let base_name = base_name.as_name().unwrap_or(b"");
        // The encoding: a base, and differences by glyph name.
        let mut names: Vec<Option<Vec<u8>>> = vec![None; 256];
        let encoding = doc.get_in(dict, b"Encoding");
        let base_of = |n: &[u8]| -> Option<&'static [u32; 256]> {
            match n {
                b"WinAnsiEncoding" => Some(&WIN_ANSI),
                b"MacRomanEncoding" => Some(&MAC_ROMAN),
                b"StandardEncoding" => Some(&STANDARD),
                _ => None,
            }
        };
        let mut base = match &encoding {
            Object::Name(n) => base_of(n),
            Object::Dict(d) => d.get(b"BaseEncoding").and_then(Object::as_name).and_then(base_of),
            _ => None,
        };
        if let Object::Dict(d) = &encoding
            && let Some(differences) = doc.get_in(d, b"Differences").as_array()
        {
            let mut code = 0usize;
            for item in differences {
                match item {
                    Object::Int(n) => code = (*n).clamp(0, 255) as usize,
                    Object::Name(n) => {
                        if code < 256 {
                            names[code] = Some(n.clone());
                        }
                        code += 1;
                    }
                    _ => {}
                }
            }
        }
        let symbolic = flags & 4 != 0;
        let program = embedded(doc, descriptor);
        if base.is_none() && program.is_none() && !symbolic {
            base = Some(&STANDARD);
        }
        let unicode = to_unicode(doc, dict);
        let first = doc.get_in(dict, b"FirstChar").as_i64().unwrap_or(0).clamp(0, 255) as usize;
        let widths = doc.get_in(dict, b"Widths");
        let widths: Vec<f32> = widths.as_array().unwrap_or(&[]).iter().map(|w| doc.resolve(w).as_f32().unwrap_or(0.0)).collect();
        let missing = descriptor.and_then(|d| doc.get_in(d, b"MissingWidth").as_f32()).unwrap_or(0.0);
        let character = |code: usize| -> Option<char> {
            unicode.as_ref().and_then(|u| u.get(&(code as u32)).copied()).or_else(|| names[code].as_deref().and_then(glyph_char)).or_else(|| base.and_then(|b| char_at(b, code))).or_else(|| (symbolic || base.is_none()).then(|| char_at(&WIN_ANSI, code)).flatten())
        };
        let (draw, coords, raw, fallback) = match program {
            Some((raw, font)) => (Some(Rc::new(font)), Coords::default(), Some(raw), false),
            None => {
                let (font, coords) = pick_fallback(fallbacks, base_name, flags);
                (font, coords, None, true)
            }
        };
        let units_per_em = draw.as_ref().map_or(1000.0, |f| f.units_per_em.max(16) as f32);
        let cmaps = raw.as_deref().and_then(Cmaps::read);
        let mut simple = Vec::with_capacity(256);
        let mut fallback_chars = BTreeMap::new();
        for code in 0..256 {
            let ch = character(code);
            let gid = match (&draw, fallback) {
                (Some(f), true) => ch.map_or(0, |c| f.glyph_id(c)),
                (Some(_), false) => match &cmaps {
                    Some(cmaps) => {
                        let try31 = || ch.and_then(|c| cmaps.find(3, 1).map(|t| cmaps.lookup(t, c as u32))).filter(|&g| g != 0);
                        let try30 = || cmaps.find(3, 0).and_then(|t| [code as u32, 0xF000 + code as u32, 0xF100 + code as u32, 0xF200 + code as u32].into_iter().map(|c| cmaps.lookup(t, c)).find(|&g| g != 0));
                        let try10 = || cmaps.find(1, 0).map(|t| cmaps.lookup(t, code as u32)).filter(|&g| g != 0);
                        if symbolic { try30().or_else(try10).or_else(try31) } else { try31().or_else(try30).or_else(try10) }.unwrap_or(0)
                    }
                    None => code as u16,
                },
                (None, _) => 0,
            };
            if fallback && let Some(c) = ch {
                fallback_chars.insert(code as u32, c);
            }
            let width = match widths.get(code.wrapping_sub(first)) {
                Some(&w) if code >= first => w,
                _ if missing > 0.0 => missing,
                _ => draw.as_ref().map_or(500.0, |f| f.base_advance(gid) as f32 * 1000.0 / units_per_em),
            };
            simple.push((gid, width));
        }
        PdfFont {
            program: draw,
            coords,
            units_per_em,
            two_byte: false,
            simple,
            cid_widths: BTreeMap::new(),
            default_width: 1000.0,
            cid_to_gid: None,
            fallback_chars: fallback.then_some(fallback_chars),
        }
    }

    fn load_type0(doc: &Document, dict: &Dict, fallbacks: &Fallbacks) -> PdfFont {
        let descendant = doc.get_in(dict, b"DescendantFonts");
        let descendant = descendant.as_array().and_then(|a| a.first()).map(|d| doc.resolve(d)).unwrap_or(Object::Null);
        let empty = Dict::default();
        let cid = descendant.as_dict().unwrap_or(&empty);
        let descriptor = doc.get_in(cid, b"FontDescriptor");
        let descriptor = descriptor.as_dict();
        let flags = descriptor.and_then(|d| doc.get_in(d, b"Flags").as_i64()).unwrap_or(0);
        let mut cid_widths = BTreeMap::new();
        if let Some(w) = doc.get_in(cid, b"W").as_array() {
            let mut i = 0;
            while i < w.len() {
                let first = doc.resolve(&w[i]).as_i64().unwrap_or(0).max(0) as u32;
                match w.get(i + 1).map(|o| doc.resolve(o)) {
                    Some(Object::Array(list)) => {
                        for (k, width) in list.iter().enumerate().take(65536) {
                            cid_widths.insert(first + k as u32, doc.resolve(width).as_f32().unwrap_or(0.0));
                        }
                        i += 2;
                    }
                    Some(last) => {
                        let last = last.as_i64().unwrap_or(0).max(0) as u32;
                        let width = w.get(i + 2).and_then(|o| doc.resolve(o).as_f32()).unwrap_or(0.0);
                        for c in first..=last.min(first + 65535) {
                            cid_widths.insert(c, width);
                        }
                        i += 3;
                    }
                    None => break,
                }
            }
        }
        let default_width = doc.get_in(cid, b"DW").as_f32().unwrap_or(1000.0);
        let cid_to_gid = match doc.get_in(cid, b"CIDToGIDMap") {
            Object::Stream(s) => doc.decode(&s).ok().map(|d| d.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect()),
            _ => None,
        };
        let program = embedded(doc, descriptor);
        let (draw, coords, fallback_chars) = match program {
            Some((_, font)) => (Some(Rc::new(font)), Coords::default(), None),
            None => {
                let base_name = doc.get_in(dict, b"BaseFont");
                let (font, coords) = pick_fallback(fallbacks, base_name.as_name().unwrap_or(b""), flags);
                (font, coords, Some(to_unicode(doc, dict).unwrap_or_default()))
            }
        };
        PdfFont {
            units_per_em: draw.as_ref().map_or(1000.0, |f| f.units_per_em.max(16) as f32),
            program: draw,
            coords,
            two_byte: true,
            simple: Vec::new(),
            cid_widths,
            default_width,
            cid_to_gid,
            fallback_chars,
        }
    }

    /// The glyph drawing `code` (0: none), and how wide it is
    /// (thousandths of an em).
    pub fn glyph(&self, code: u32) -> (u16, f32) {
        if !self.two_byte {
            return self.simple.get(code as usize).copied().unwrap_or((0, 0.0));
        }
        let width = self.cid_widths.get(&code).copied().unwrap_or(self.default_width);
        let gid = match (&self.fallback_chars, &self.program) {
            (Some(chars), Some(f)) => chars.get(&code).map_or(0, |&c| f.glyph_id(c)),
            (None, Some(_)) => match &self.cid_to_gid {
                Some(map) => map.get(code as usize).copied().unwrap_or(0),
                None => code as u16,
            },
            _ => 0,
        };
        (gid, width)
    }
}
