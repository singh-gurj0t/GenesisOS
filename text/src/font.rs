//! An OpenType or TrueType font file: its tables, which glyph shows each
//! character (`cmap`), the glyphs' advances (`hmtx`, `HVAR`), the font's
//! vertical metrics, and its outlines (`glyf`, or `CFF` in [`crate::cff`]).

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::data::{tag, Data};
use crate::var::{self, Axis, Coords, MAX_AXES};

/// Where the font's bytes live.
enum Bytes {
    Static(&'static [u8]),
    Owned(Box<[u8]>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum T {
    Head,
    Hhea,
    Maxp,
    Hmtx,
    Cmap,
    Loca,
    Glyf,
    Os2,
    Gdef,
    Gsub,
    Gpos,
    Kern,
    Fvar,
    Avar,
    Gvar,
    Hvar,
    Cff,
    Cff2,
    Mvar,
    Count,
}

const TAGS: [(u32, T); T::Count as usize] = [
    (tag(b"head"), T::Head),
    (tag(b"hhea"), T::Hhea),
    (tag(b"maxp"), T::Maxp),
    (tag(b"hmtx"), T::Hmtx),
    (tag(b"cmap"), T::Cmap),
    (tag(b"loca"), T::Loca),
    (tag(b"glyf"), T::Glyf),
    (tag(b"OS/2"), T::Os2),
    (tag(b"GDEF"), T::Gdef),
    (tag(b"GSUB"), T::Gsub),
    (tag(b"GPOS"), T::Gpos),
    (tag(b"kern"), T::Kern),
    (tag(b"fvar"), T::Fvar),
    (tag(b"avar"), T::Avar),
    (tag(b"gvar"), T::Gvar),
    (tag(b"HVAR"), T::Hvar),
    (tag(b"CFF "), T::Cff),
    (tag(b"CFF2"), T::Cff2),
    (tag(b"MVAR"), T::Mvar),
];

/// A font, ready to read glyphs from.
pub struct Font {
    bytes: Bytes,
    tables: [(u32, u32); T::Count as usize],
    pub units_per_em: u16,
    pub glyph_count: u16,
    long_loca: bool,
    h_metrics: u16,
    /// The best character map: (offset in `cmap`, format).
    cmap: (u32, u16),
    /// Unicode variation sequences (cmap format 14), offset in `cmap`.
    cmap14: u32,
    /// Font units above the baseline (positive) and below it (negative),
    /// and the gap between lines.
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub x_height: i16,
    pub cap_height: i16,
    /// 100 to 900 (400 is regular, 700 bold), for a static font.
    pub weight_class: u16,
    pub italic: bool,
    /// Underline position and thickness, font units.
    pub underline_position: i16,
    pub underline_thickness: i16,
    pub axes: Vec<Axis>,
}

pub type Result<T> = core::result::Result<T, &'static str>;

impl Font {
    /// Reads a font that lives as long as the program (an `include_bytes!`).
    pub fn from_static(data: &'static [u8], index: u32) -> Result<Font> {
        Font::new(Bytes::Static(data), index)
    }

    /// Reads a font from a file's contents. `index` picks one font from a
    /// collection (`.ttc`); 0 otherwise.
    pub fn from_vec(data: Vec<u8>, index: u32) -> Result<Font> {
        Font::new(Bytes::Owned(data.into_boxed_slice()), index)
    }

    fn new(bytes: Bytes, index: u32) -> Result<Font> {
        let all = match &bytes {
            Bytes::Static(s) => *s,
            Bytes::Owned(b) => &b[..],
        };
        let file = Data(all);
        let mut dir = 0usize;
        if file.u32(0) == tag(b"ttcf") {
            if index >= file.u32(8) {
                return Err("no such font in the collection");
            }
            dir = file.u32(12 + index as usize * 4) as usize;
        }
        let version = file.u32(dir);
        if version != 0x0001_0000 && version != tag(b"OTTO") && version != tag(b"true") {
            return Err("not an OpenType or TrueType font");
        }
        let count = file.u16(dir + 4) as usize;
        let mut tables = [(0u32, 0u32); T::Count as usize];
        for i in 0..count {
            let record = dir + 12 + i * 16;
            let t = file.u32(record);
            let (offset, length) = (file.u32(record + 8), file.u32(record + 12));
            if offset as usize > all.len() || (offset as usize).saturating_add(length as usize) > all.len() {
                continue;
            }
            if let Some(&(_, which)) = TAGS.iter().find(|&&(tg, _)| tg == t) {
                tables[which as usize] = (offset, length);
            }
        }
        let get = |t: T| {
            let (o, l) = tables[t as usize];
            Data(all).range(o as usize, l as usize)
        };
        let head = get(T::Head);
        let hhea = get(T::Hhea);
        let maxp = get(T::Maxp);
        if head.len() < 54 || hhea.len() < 36 || maxp.len() < 6 {
            return Err("the font lacks its head, hhea or maxp table");
        }
        if get(T::Glyf).is_empty() && get(T::Cff).is_empty() && get(T::Cff2).is_empty() {
            return Err("the font has no outlines");
        }
        let units_per_em = head.u16(18).clamp(16, 16384);
        let os2 = get(T::Os2);
        let (mut ascender, mut descender, mut line_gap) = (hhea.i16(4), hhea.i16(6), hhea.i16(8));
        // OS/2's typographic metrics, where the font says to use them (or
        // hhea has none).
        if os2.len() >= 78 && (os2.u16(62) & 0x80 != 0 || (ascender == 0 && descender == 0)) {
            ascender = os2.i16(68);
            descender = os2.i16(70);
            line_gap = os2.i16(72);
        }
        let x_height = if os2.len() >= 90 && os2.u16(0) >= 2 { os2.i16(86) } else { (units_per_em / 2) as i16 };
        let cap_height = if os2.len() >= 90 && os2.u16(0) >= 2 { os2.i16(88) } else { (units_per_em as i32 * 7 / 10) as i16 };
        let weight_class = if os2.len() >= 6 { os2.u16(4).clamp(1, 1000) } else { 400 };
        let italic = (os2.len() >= 64 && os2.u16(62) & 1 != 0) || head.u16(44) & 2 != 0;
        let mut font = Font {
            tables,
            units_per_em,
            glyph_count: maxp.u16(4),
            long_loca: head.i16(50) != 0,
            h_metrics: hhea.u16(34),
            cmap: (0, 0),
            cmap14: 0,
            ascender,
            descender,
            line_gap,
            x_height,
            cap_height,
            weight_class,
            italic,
            underline_position: -(units_per_em as i16) / 10,
            underline_thickness: (units_per_em / 20) as i16,
            axes: var::read_axes(get(T::Fvar)),
            bytes: Bytes::Static(&[]),
        };
        let post = {
            let (mut o, mut l) = (0, 0);
            for i in 0..count {
                let record = dir + 12 + i * 16;
                if file.u32(record) == tag(b"post") {
                    o = file.u32(record + 8);
                    l = file.u32(record + 12);
                }
            }
            Data(all).range(o as usize, l as usize)
        };
        if post.len() >= 12 {
            font.underline_position = post.i16(8);
            font.underline_thickness = post.i16(10).max(1);
        }
        font.pick_cmap(get(T::Cmap));
        font.bytes = bytes;
        Ok(font)
    }

    fn all(&self) -> &[u8] {
        match &self.bytes {
            Bytes::Static(s) => s,
            Bytes::Owned(b) => b,
        }
    }

    fn table(&self, t: T) -> Data<'_> {
        let (o, l) = self.tables[t as usize];
        Data(self.all()).range(o as usize, l as usize)
    }

    pub fn gdef(&self) -> Data<'_> {
        self.table(T::Gdef)
    }
    pub fn gsub(&self) -> Data<'_> {
        self.table(T::Gsub)
    }
    pub fn gpos(&self) -> Data<'_> {
        self.table(T::Gpos)
    }
    pub fn kern(&self) -> Data<'_> {
        self.table(T::Kern)
    }
    pub(crate) fn glyf(&self) -> Data<'_> {
        self.table(T::Glyf)
    }
    pub(crate) fn gvar(&self) -> Data<'_> {
        self.table(T::Gvar)
    }
    pub(crate) fn cff(&self) -> Data<'_> {
        self.table(T::Cff)
    }
    /// The variable CFF table (whose outlines aren't read yet).
    pub fn cff2(&self) -> Data<'_> {
        self.table(T::Cff2)
    }
    pub fn mvar(&self) -> Data<'_> {
        self.table(T::Mvar)
    }

    /// Whether the outlines are TrueType's (`glyf`) rather than CFF's.
    pub fn has_glyf(&self) -> bool {
        !self.table(T::Glyf).is_empty()
    }

    /// Whether the font has variable axes.
    pub fn is_variable(&self) -> bool {
        !self.axes.is_empty()
    }

    fn pick_cmap(&mut self, cmap: Data) {
        let count = cmap.u16(2) as usize;
        let mut best = (0u32, 0u16, 0u8);
        for i in 0..count {
            let record = 4 + i * 8;
            let (platform, encoding, offset) = (cmap.u16(record), cmap.u16(record + 2), cmap.u32(record + 4));
            let format = cmap.u16(offset as usize);
            if platform == 0 && encoding == 5 && format == 14 {
                self.cmap14 = offset;
                continue;
            }
            // Full Unicode maps beat BMP-only ones; symbol fonts come last.
            let rank = match (platform, encoding, format) {
                (3, 10, 12) | (0, 4, 12) | (0, 6, 13) => 5,
                (0, _, 12) => 4,
                (3, 1, 4) | (0, _, 4) => 3,
                (3, 1, 6) | (0, _, 6) => 2,
                (3, 0, _) => 1,
                _ => 0,
            };
            if rank > best.2 {
                best = (offset, format, rank);
            }
        }
        self.cmap = (best.0, best.1);
    }

    /// The glyph that shows `c`, or 0 (the font's "missing" glyph).
    pub fn glyph_id(&self, c: char) -> u16 {
        let cmap = self.table(T::Cmap);
        let (offset, format) = self.cmap;
        let t = cmap.from(offset as usize);
        let c = c as u32;
        match format {
            4 => {
                if c > 0xFFFF {
                    return 0;
                }
                let segs = (t.u16(6) / 2) as usize;
                let ends = 14;
                let starts = ends + segs * 2 + 2;
                let deltas = starts + segs * 2;
                let ranges = deltas + segs * 2;
                // Binary search the segment whose end is >= c.
                let (mut lo, mut hi) = (0usize, segs);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if (t.u16(ends + mid * 2) as u32) < c {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo >= segs {
                    return 0;
                }
                let start = t.u16(starts + lo * 2) as u32;
                if c < start {
                    return 0;
                }
                let delta = t.u16(deltas + lo * 2);
                let range = t.u16(ranges + lo * 2) as usize;
                if range == 0 {
                    return (c as u16).wrapping_add(delta);
                }
                let at = ranges + lo * 2 + range + (c - start) as usize * 2;
                match t.u16(at) {
                    0 => 0,
                    g => g.wrapping_add(delta),
                }
            }
            12 | 13 => {
                let groups = t.u32(12) as usize;
                let (mut lo, mut hi) = (0usize, groups);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let g = 16 + mid * 12;
                    if t.u32(g + 4) < c {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo >= groups {
                    return 0;
                }
                let g = 16 + lo * 12;
                let (start, glyph) = (t.u32(g), t.u32(g + 8));
                if c < start {
                    return 0;
                }
                let id = if format == 12 { glyph + (c - start) } else { glyph };
                if id < self.glyph_count as u32 { id as u16 } else { 0 }
            }
            6 => {
                let (first, count) = (t.u16(6) as u32, t.u16(8) as u32);
                if c >= first && c < first + count { t.u16(10 + (c - first) as usize * 2) } else { 0 }
            }
            0 => {
                if c < 256 { t.u8(6 + c as usize) as u16 } else { 0 }
            }
            _ => 0,
        }
    }

    /// The glyph for `c` followed by variation selector `selector`, if the
    /// font has a variant for that pair (`None`: use the plain glyph).
    pub fn variant_glyph_id(&self, c: char, selector: char) -> Option<u16> {
        if self.cmap14 == 0 {
            return None;
        }
        let t = self.table(T::Cmap).from(self.cmap14 as usize);
        let count = t.u32(6) as usize;
        let vs = selector as u32;
        for i in 0..count {
            let r = 10 + i * 11;
            if t.u24(r) != vs {
                continue;
            }
            let c = c as u32;
            let default = t.u32(r + 3) as usize;
            if default != 0 {
                let d = t.from(default);
                for k in 0..d.u32(0) as usize {
                    let start = d.u24(4 + k * 4);
                    let extra = d.u8(7 + k * 4) as u32;
                    if c >= start && c <= start + extra {
                        return Some(self.glyph_id(char::from_u32(c)?));
                    }
                }
            }
            let special = t.u32(r + 7) as usize;
            if special != 0 {
                let d = t.from(special);
                for k in 0..d.u32(0) as usize {
                    if d.u24(4 + k * 5) == c {
                        return Some(d.u16(7 + k * 5));
                    }
                }
            }
            return None;
        }
        None
    }

    /// The glyph's advance (font units) at the default instance.
    pub fn base_advance(&self, glyph: u16) -> u16 {
        let hmtx = self.table(T::Hmtx);
        let n = self.h_metrics.max(1);
        let i = glyph.min(n - 1) as usize;
        hmtx.u16(i * 4)
    }

    /// The glyph's left side bearing (font units) at the default instance.
    pub fn base_lsb(&self, glyph: u16) -> i16 {
        let hmtx = self.table(T::Hmtx);
        let n = self.h_metrics as usize;
        let g = glyph as usize;
        if g < n { hmtx.i16(g * 4 + 2) } else { hmtx.i16(n * 4 + (g - n) * 2) }
    }

    /// The glyph's advance in font units at `coords`, rounded as HarfBuzz
    /// rounds it.
    pub fn advance(&self, glyph: u16, coords: &Coords) -> i32 {
        let base = self.base_advance(glyph) as i32;
        if coords.is_default() {
            return base;
        }
        let hvar = self.table(T::Hvar);
        if !hvar.is_empty() {
            let delta = var::hvar_advance(hvar, glyph, coords);
            return base + ((delta + 0x8000) >> 16) as i32;
        }
        if self.has_glyf() {
            // No HVAR: the phantom points' deltas move the advance.
            let (_, adv) = crate::glyf::phantom_advance(self, glyph, coords);
            return adv;
        }
        base
    }

    /// Normalized coordinates for design-space `settings` (axis tag, value
    /// in the font's units as 16.16). Axes not mentioned stay default.
    pub fn coords(&self, settings: &[(u32, i32)]) -> Coords {
        let mut c = Coords { len: self.axes.len().min(MAX_AXES) as u8, ..Coords::default() };
        let avar = self.table(T::Avar);
        for &(t, value) in settings {
            if let Some(i) = self.axes.iter().position(|a| a.tag == t) {
                if i < MAX_AXES {
                    c.values[i] = var::normalize(&self.axes, avar, i, value);
                }
            }
        }
        c
    }

    /// Coordinates for a CSS weight (100 to 900) and, if the font has the
    /// axis, width (percent).
    pub fn coords_for_weight(&self, weight: u16) -> Coords {
        self.coords(&[(tag(b"wght"), (weight as i32) << 16)])
    }

    /// The range of weights the font can draw: its `wght` axis, or its one
    /// weight.
    pub fn weight_range(&self) -> (u16, u16) {
        match self.axes.iter().find(|a| a.tag == tag(b"wght")) {
            Some(a) => ((a.min >> 16) as u16, (a.max >> 16) as u16),
            None => (self.weight_class, self.weight_class),
        }
    }

    pub(crate) fn loca(&self, glyph: u16) -> Option<(usize, usize)> {
        if glyph >= self.glyph_count {
            return None;
        }
        let loca = self.table(T::Loca);
        let g = glyph as usize;
        let (start, end) = if self.long_loca {
            (loca.u32(g * 4) as usize, loca.u32(g * 4 + 4) as usize)
        } else {
            (loca.u16(g * 2) as usize * 2, loca.u16(g * 2 + 2) as usize * 2)
        };
        if end < start || end > self.table(T::Glyf).len() { None } else { Some((start, end)) }
    }

    /// Calls `sink` with glyph `glyph`'s outline at `coords`, in 1/64ths of
    /// a font unit, y up.
    pub fn outline(&self, glyph: u16, coords: &Coords, sink: &mut dyn crate::outline::Sink) {
        if self.has_glyf() {
            crate::glyf::outline(self, glyph, coords, sink);
        } else {
            crate::cff::outline(self, glyph, coords, sink);
        }
    }

    /// MVAR's delta for a metric (`tag`, such as `hasc`), in font units.
    pub fn metric_delta(&self, metric: u32, coords: &Coords) -> i32 {
        let mvar = self.mvar();
        if mvar.len() < 12 || coords.is_default() {
            return 0;
        }
        let record_size = mvar.u16(6) as usize;
        let count = mvar.u16(8) as usize;
        let store = var::ItemStore::new(mvar.offset16(10));
        for i in 0..count {
            let r = 12 + i * record_size;
            if mvar.u32(r) == metric {
                let d = store.delta(mvar.u16(r + 4), mvar.u16(r + 6), coords);
                return ((d + 0x8000) >> 16) as i32;
            }
        }
        0
    }
}
