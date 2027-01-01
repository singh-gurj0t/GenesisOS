//! OpenType layout tables' common parts: coverage and class definitions,
//! the script, feature and lookup lists that GSUB and GPOS share, GDEF's
//! glyph classes and mark sets, and device tables' variation deltas.

use alloc::vec::Vec;

use crate::data::{tag, Data};
use crate::var::{Coords, ItemStore};

/// Glyph properties, as GDEF classes them (the same bits as the lookup
/// flags that skip them).
pub const BASE: u16 = 0x02;
pub const LIGATURE: u16 = 0x04;
pub const MARK: u16 = 0x08;
/// Set once a substitution has changed the glyph.
pub const SUBSTITUTED: u16 = 0x10;
pub const LIGATED: u16 = 0x20;
pub const MULTIPLIED: u16 = 0x40;
pub const PRESERVE: u16 = SUBSTITUTED | LIGATED | MULTIPLIED;

/// Lookup flags.
pub const RIGHT_TO_LEFT: u16 = 0x0001;
pub const IGNORE_FLAGS: u16 = 0x000E;
pub const USE_MARK_FILTERING_SET: u16 = 0x0010;
pub const MARK_ATTACHMENT_TYPE: u16 = 0xFF00;

/// Where `glyph` is in a Coverage table, if it's there.
pub fn coverage(c: Data, glyph: u16) -> Option<u16> {
    match c.u16(0) {
        1 => {
            let count = c.u16(2) as usize;
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = c.u16(4 + mid * 2);
                if g < glyph {
                    lo = mid + 1;
                } else if g > glyph {
                    hi = mid;
                } else {
                    return Some(mid as u16);
                }
            }
            None
        }
        2 => {
            let count = c.u16(2) as usize;
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let r = 4 + mid * 6;
                if c.u16(r + 2) < glyph {
                    lo = mid + 1;
                } else if c.u16(r) > glyph {
                    hi = mid;
                } else {
                    return Some(c.u16(r + 4).wrapping_add(glyph - c.u16(r)));
                }
            }
            None
        }
        _ => None,
    }
}

/// `glyph`'s class in a ClassDef table (0 if it isn't listed).
pub fn class(c: Data, glyph: u16) -> u16 {
    match c.u16(0) {
        1 => {
            let start = c.u16(2);
            let count = c.u16(4);
            if glyph >= start && glyph - start < count { c.u16(6 + (glyph - start) as usize * 2) } else { 0 }
        }
        2 => {
            let count = c.u16(2) as usize;
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let r = 4 + mid * 6;
                if c.u16(r + 2) < glyph {
                    lo = mid + 1;
                } else if c.u16(r) > glyph {
                    hi = mid;
                } else {
                    return c.u16(r + 4);
                }
            }
            0
        }
        _ => 0,
    }
}

/// GDEF: glyph classes, mark attachment classes, mark sets, and the
/// variation store GPOS's device tables point into.
#[derive(Clone, Copy, Default)]
pub struct Gdef<'a> {
    pub glyph_classes: Data<'a>,
    pub mark_classes: Data<'a>,
    pub mark_sets: Data<'a>,
    pub store: Data<'a>,
}

impl<'a> Gdef<'a> {
    pub fn new(d: Data<'a>) -> Self {
        if d.len() < 12 {
            return Gdef::default();
        }
        let minor = d.u16(2);
        Gdef {
            glyph_classes: d.offset16(4),
            mark_classes: d.offset16(10),
            mark_sets: if minor >= 2 { d.offset16(12) } else { Data::default() },
            store: if minor >= 3 { d.offset32(14) } else { Data::default() },
        }
    }

    pub fn has_glyph_classes(&self) -> bool {
        !self.glyph_classes.is_empty()
    }

    /// The glyph's properties (BASE, LIGATURE or MARK with its attachment
    /// class in the high byte; 0 for unclassified and component glyphs).
    pub fn glyph_props(&self, glyph: u16) -> u16 {
        match class(self.glyph_classes, glyph) {
            1 => BASE,
            2 => LIGATURE,
            3 => MARK | (class(self.mark_classes, glyph) << 8),
            _ => 0,
        }
    }

    /// Whether mark filtering set `set` holds `glyph`.
    pub fn mark_set_covers(&self, set: u16, glyph: u16) -> bool {
        let s = self.mark_sets;
        if set >= s.u16(2) {
            return false;
        }
        coverage(s.from(s.u32(4 + set as usize * 4) as usize), glyph).is_some()
    }

    /// A VariationIndex device table's delta, rounded to font units.
    pub fn delta(&self, device: Data, coords: &Coords) -> i32 {
        if device.len() < 6 || device.u16(4) != 0x8000 || coords.is_default() {
            return 0;
        }
        let d = ItemStore::new(self.store).delta(device.u16(0), device.u16(2), coords);
        // HarfBuzz rounds each delta to the nearest unit, halves away from 0.
        if d >= 0 { ((d + 0x8000) >> 16) as i32 } else { -((-d + 0x8000) >> 16) as i32 }
    }
}

/// GSUB or GPOS: their script, feature and lookup lists.
#[derive(Clone, Copy, Default)]
pub struct Layout<'a> {
    pub table: Data<'a>,
    pub scripts: Data<'a>,
    pub features: Data<'a>,
    pub lookups: Data<'a>,
}

impl<'a> Layout<'a> {
    pub fn new(t: Data<'a>) -> Self {
        if t.len() < 10 {
            return Layout::default();
        }
        Layout { table: t, scripts: t.offset16(4), features: t.offset16(6), lookups: t.offset16(8) }
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// The language system for the first of `scripts` the font has (then
    /// DFLT, dflt or latn, as HarfBuzz falls back), and `language` in it
    /// (or its default). Returns (script tag found, LangSys).
    pub fn lang_sys(&self, scripts: &[u32], language: u32) -> Option<(u32, Data<'a>)> {
        let s = self.scripts;
        let count = s.u16(0) as usize;
        let find = |t: u32| (0..count).find(|&i| s.u32(2 + i * 6) == t).map(|i| s.from(s.u16(6 + i * 6) as usize));
        let mut found = None;
        for &t in scripts.iter().filter(|&&t| t != 0).chain([tag(b"DFLT"), tag(b"dflt"), tag(b"latn")].iter()) {
            if let Some(script) = find(t) {
                found = Some((t, script));
                break;
            }
        }
        let (script_tag, script) = found?;
        if language != 0 {
            let n = script.u16(2) as usize;
            for i in 0..n {
                if script.u32(4 + i * 6) == language {
                    return Some((script_tag, script.from(script.u16(8 + i * 6) as usize)));
                }
            }
        }
        match script.u16(0) {
            0 => None,
            off => Some((script_tag, script.from(off as usize))),
        }
    }

    /// The feature indices a LangSys enables: (required feature, others).
    pub fn lang_sys_features(ls: Data) -> (Option<u16>, Vec<u16>) {
        let required = ls.u16(2);
        let n = ls.u16(4) as usize;
        let list = (0..n).map(|i| ls.u16(6 + i * 2)).collect();
        (if required == 0xFFFF { None } else { Some(required) }, list)
    }

    pub fn feature_tag(&self, index: u16) -> u32 {
        self.features.u32(2 + index as usize * 6)
    }

    /// The lookups feature `index` uses.
    pub fn feature_lookups(&self, index: u16) -> impl Iterator<Item = u16> + 'a {
        let f = self.features;
        let feature = f.from(f.u16(6 + index as usize * 6) as usize);
        let n = if (index as usize) < f.u16(0) as usize { feature.u16(2) as usize } else { 0 };
        (0..n).map(move |i| feature.u16(4 + i * 2))
    }

    pub fn lookup_count(&self) -> u16 {
        self.lookups.u16(0)
    }

    pub fn lookup(&self, index: u16) -> Lookup<'a> {
        let l = self.lookups;
        if index >= l.u16(0) {
            return Lookup::default();
        }
        let d = l.from(l.u16(2 + index as usize * 2) as usize);
        let flags = d.u16(2);
        let count = d.u16(4);
        let mark_set = if flags & USE_MARK_FILTERING_SET != 0 { d.u16(6 + count as usize * 2) } else { 0 };
        Lookup { data: d, kind: d.u16(0), flags, count, mark_set }
    }
}

/// One lookup: its type, flags and subtables.
#[derive(Clone, Copy, Default)]
pub struct Lookup<'a> {
    pub data: Data<'a>,
    pub kind: u16,
    pub flags: u16,
    pub count: u16,
    pub mark_set: u16,
}

impl<'a> Lookup<'a> {
    /// Subtable `i`, and its type, looking through Extension subtables.
    pub fn subtable(&self, i: u16, extension_kind: u16) -> (u16, Data<'a>) {
        let s = self.data.from(self.data.u16(6 + i as usize * 2) as usize);
        if self.kind == extension_kind && s.u16(0) == 1 {
            return (s.u16(2), s.from(s.u32(4) as usize));
        }
        (self.kind, s)
    }

    /// The props a glyph is matched against: the flags, with the mark
    /// filtering set in the high half.
    pub fn match_props(&self) -> u32 {
        self.flags as u32 | if self.flags & USE_MARK_FILTERING_SET != 0 { (self.mark_set as u32) << 16 } else { 0 }
    }
}
