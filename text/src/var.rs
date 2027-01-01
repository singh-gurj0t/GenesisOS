//! Variable fonts: the design axes (`fvar`, `avar`), the outline deltas
//! (`gvar`) and the item variation stores that `HVAR` and `GDEF` keep
//! advance and position deltas in.
//!
//! Coordinates are "normalized": -1.0 to 1.0 on each axis, as F2Dot14
//! (16384 is 1.0), with 0 at the font's default instance. Scalars are
//! 16.16 fixed point. No floating point anywhere.

use alloc::vec::Vec;

use crate::data::Data;

/// The most axes an instance carries; a font with more keeps the rest at
/// their defaults.
pub const MAX_AXES: usize = 8;

/// One design axis, in the font's own units (16.16 fixed point).
#[derive(Clone, Copy, Debug)]
pub struct Axis {
    pub tag: u32,
    pub min: i32,
    pub default: i32,
    pub max: i32,
}

/// A point in the font's design space, normalized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Coords {
    pub values: [i16; MAX_AXES],
    pub len: u8,
}

impl Coords {
    pub fn get(&self, axis: usize) -> i32 {
        if axis < self.len as usize { self.values[axis] as i32 } else { 0 }
    }

    /// The default instance (no variation at all).
    pub fn is_default(&self) -> bool {
        self.values[..self.len as usize].iter().all(|&v| v == 0)
    }
}

pub fn read_axes(fvar: Data) -> Vec<Axis> {
    let mut axes = Vec::new();
    if fvar.len() < 16 {
        return axes;
    }
    let array = fvar.u16(4) as usize;
    let count = fvar.u16(8) as usize;
    let size = fvar.u16(10) as usize;
    for i in 0..count.min(64) {
        let a = array + i * size;
        let (min, default, max) = (fvar.i32(a + 4), fvar.i32(a + 8), fvar.i32(a + 12));
        axes.push(Axis { tag: fvar.u32(a), min: min.min(default), default, max: max.max(default) });
    }
    axes
}

/// Turns a design-space value (16.16) on `axis` into a normalized one,
/// through the font's `avar` mapping when it has one.
pub fn normalize(axes: &[Axis], avar: Data, axis: usize, value: i32) -> i16 {
    let a = axes[axis];
    let v = value.clamp(a.min, a.max);
    let mut n: i32 = if v < a.default {
        -(((a.default - v) as i64 * 16384 + (a.default - a.min) as i64 / 2) / (a.default - a.min) as i64) as i32
    } else if v > a.default {
        (((v - a.default) as i64 * 16384 + (a.max - a.default) as i64 / 2) / (a.max - a.default) as i64) as i32
    } else {
        0
    };
    // avar: a piecewise-linear map per axis.
    if avar.len() >= 8 {
        let mut at = 8;
        for i in 0..(avar.u16(6) as usize).min(axes.len()) {
            let pairs = avar.u16(at) as usize;
            if i == axis && pairs >= 2 {
                let from = |k: usize| avar.i16(at + 2 + k * 4) as i32;
                let to = |k: usize| avar.i16(at + 4 + k * 4) as i32;
                let mut k = 1;
                while k < pairs - 1 && from(k) < n {
                    k += 1;
                }
                let (f0, f1, t0, t1) = (from(k - 1), from(k), to(k - 1), to(k));
                n = if n <= f0 {
                    t0
                } else if n >= f1 {
                    t1
                } else {
                    t0 + (((n - f0) as i64 * (t1 - t0) as i64 + (f1 - f0) as i64 / 2) / (f1 - f0) as i64) as i32
                };
            }
            at += 2 + pairs * 4;
        }
    }
    n.clamp(-16384, 16384) as i16
}

/// How much of one region (or tuple) applies at `coords`, 16.16 (0x10000
/// is all of it). `region(i)` gives (start, peak, end) for axis `i`.
fn region_scalar(coords: &Coords, axes: usize, region: impl Fn(usize) -> (i32, i32, i32), intermediate: bool) -> i64 {
    let mut scalar: i64 = 0x10000;
    for i in 0..axes {
        let (start, peak, end) = region(i);
        if peak == 0 {
            continue;
        }
        let v = coords.get(i);
        if v == peak {
            continue;
        }
        if intermediate {
            if start > peak || peak > end || (start < 0 && end > 0) {
                continue;
            }
            if v < start || v > end {
                return 0;
            }
            if v < peak {
                if peak != start {
                    scalar = scalar * (v - start) as i64 / (peak - start) as i64;
                }
            } else if peak != end {
                scalar = scalar * (end - v) as i64 / (end - peak) as i64;
            }
        } else {
            if v == 0 || v < peak.min(0) || v > peak.max(0) {
                return 0;
            }
            scalar = scalar * v as i64 / peak as i64;
        }
    }
    scalar
}

/// An ItemVariationStore (in HVAR, GDEF, MVAR...).
#[derive(Clone, Copy)]
pub struct ItemStore<'a> {
    data: Data<'a>,
}

impl<'a> ItemStore<'a> {
    pub fn new(data: Data<'a>) -> Self {
        ItemStore { data }
    }

    /// The delta for item (outer, inner), in 16.16 font units.
    pub fn delta(&self, outer: u16, inner: u16, coords: &Coords) -> i64 {
        let d = self.data;
        if d.len() < 8 || coords.is_default() || outer >= d.u16(6) {
            return 0;
        }
        let regions = d.offset32(2);
        let region_axes = regions.u16(0) as usize;
        let region_count = regions.u16(2) as usize;
        let item = d.from(d.u32(8 + outer as usize * 4) as usize);
        let item_count = item.u16(0);
        if inner >= item_count {
            return 0;
        }
        let word_field = item.u16(2);
        let long = word_field & 0x8000 != 0;
        let words = (word_field & 0x7FFF) as usize;
        let index_count = item.u16(4) as usize;
        let (big, small) = if long { (4, 2) } else { (2, 1) };
        let row_size = words * big + index_count.saturating_sub(words) * small;
        let row = 6 + index_count * 2 + inner as usize * row_size;
        let mut total: i64 = 0;
        let mut at = row;
        for k in 0..index_count {
            let delta = if k < words {
                if long { item.i32(at) } else { item.i16(at) as i32 }
            } else if long {
                item.i16(at) as i32
            } else {
                item.i8(at) as i32
            };
            at += if k < words { big } else { small };
            if delta == 0 {
                continue;
            }
            let r = item.u16(6 + k * 2) as usize;
            if r >= region_count {
                continue;
            }
            let base = 4 + r * region_axes * 6;
            let s = region_scalar(
                coords,
                region_axes,
                |i| {
                    let a = base + i * 6;
                    (regions.i16(a) as i32, regions.i16(a + 2) as i32, regions.i16(a + 4) as i32)
                },
                true,
            );
            total += delta as i64 * s;
        }
        total
    }
}

/// Reads a DeltaSetIndexMap entry: (outer, inner) for `index`.
pub fn delta_set_index(map: Data, index: u32) -> (u16, u16) {
    let format = map.u8(0);
    let entry_format = map.u8(1);
    let (count, start) = if format == 0 { (map.u16(2) as u32, 4) } else { (map.u32(2), 6) };
    if count == 0 {
        return (0, index as u16);
    }
    let index = index.min(count - 1);
    let size = ((entry_format >> 4) & 3) as usize + 1;
    let at = start + index as usize * size;
    let mut entry = 0u32;
    for i in 0..size {
        entry = entry << 8 | map.u8(at + i) as u32;
    }
    let inner_bits = (entry_format & 0x0F) as u32 + 1;
    ((entry >> inner_bits) as u16, (entry & ((1 << inner_bits) - 1)) as u16)
}

/// The advance-width delta for `glyph` from HVAR, in 16.16 font units.
pub fn hvar_advance(hvar: Data, glyph: u16, coords: &Coords) -> i64 {
    if hvar.len() < 20 || coords.is_default() {
        return 0;
    }
    let store = ItemStore::new(hvar.offset32(4));
    let map = hvar.offset32(8);
    let (outer, inner) = if map.is_empty() { (0, glyph) } else { delta_set_index(map, glyph as u32) };
    store.delta(outer, inner, coords)
}

/// Reads `count` packed point numbers; `None` means "all points".
/// Returns the position after them.
fn packed_points(d: Data, mut at: usize, out: &mut Vec<u16>) -> (usize, bool) {
    out.clear();
    let first = d.u8(at) as usize;
    at += 1;
    if first == 0 {
        return (at, true);
    }
    let count = if first & 0x80 != 0 {
        let c = ((first & 0x7F) << 8) | d.u8(at) as usize;
        at += 1;
        c
    } else {
        first
    };
    let mut point: u16 = 0;
    while out.len() < count && at < d.len() {
        let control = d.u8(at);
        at += 1;
        let run = (control & 0x7F) as usize + 1;
        for _ in 0..run {
            if out.len() >= count {
                break;
            }
            let step = if control & 0x80 != 0 {
                let s = d.u16(at);
                at += 2;
                s
            } else {
                let s = d.u8(at) as u16;
                at += 1;
                s
            };
            point = point.wrapping_add(step);
            out.push(point);
        }
    }
    (at, false)
}

/// Reads `count` packed deltas. Returns the position after them.
fn packed_deltas(d: Data, mut at: usize, count: usize, out: &mut Vec<i32>) -> usize {
    out.clear();
    while out.len() < count && at < d.len() {
        let control = d.u8(at);
        at += 1;
        let run = (control & 0x3F) as usize + 1;
        for _ in 0..run {
            if out.len() >= count {
                break;
            }
            let v = match control & 0xC0 {
                0x80 => 0,
                0x40 => {
                    at += 2;
                    d.i16(at - 2) as i32
                }
                0xC0 => {
                    at += 4;
                    d.i32(at - 4)
                }
                _ => {
                    at += 1;
                    d.i8(at - 1) as i32
                }
            };
            out.push(v);
        }
    }
    while out.len() < count {
        out.push(0);
    }
    at
}

/// Adds glyph `glyph`'s outline deltas at `coords` to `points` (16.16
/// font units, accumulated in `dx`/`dy`). `orig` are the points as the
/// glyph stores them (for inferring untouched points), `ends` the last
/// point of each contour (phantom points and composite components come
/// after the last contour and are never inferred).
pub fn gvar_deltas(gvar: Data, glyph: u16, coords: &Coords, orig: &[(i32, i32)], ends: &[u16], dx: &mut [i64], dy: &mut [i64]) {
    if gvar.len() < 20 || coords.is_default() {
        return;
    }
    let axis_count = gvar.u16(4) as usize;
    let shared_count = gvar.u16(6) as usize;
    let shared = gvar.from(gvar.u32(8) as usize);
    let glyph_count = gvar.u16(12);
    let long = gvar.u16(14) & 1 != 0;
    let array = gvar.u32(16) as usize;
    if glyph >= glyph_count {
        return;
    }
    let (start, end) = if long {
        (gvar.u32(20 + glyph as usize * 4) as usize, gvar.u32(24 + glyph as usize * 4) as usize)
    } else {
        (gvar.u16(20 + glyph as usize * 2) as usize * 2, gvar.u16(22 + glyph as usize * 2) as usize * 2)
    };
    if end <= start {
        return;
    }
    let g = gvar.range(array + start, end - start);
    let n = orig.len();
    let tuple_field = g.u16(0);
    let tuple_count = (tuple_field & 0x0FFF) as usize;
    let mut serialized = g.u16(2) as usize;
    let mut shared_points = Vec::new();
    let mut shared_all = true;
    if tuple_field & 0x8000 != 0 {
        let (next, all) = packed_points(g, serialized, &mut shared_points);
        serialized = next;
        shared_all = all;
    }
    let mut header = 4;
    let mut points = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut tx: Vec<i64> = Vec::new();
    let mut ty: Vec<i64> = Vec::new();
    let mut touched: Vec<bool> = Vec::new();
    for _ in 0..tuple_count {
        let size = g.u16(header) as usize;
        let index = g.u16(header + 2);
        let mut at = header + 4;
        let peak_at;
        if index & 0x8000 != 0 {
            peak_at = Some(g.from(at));
            at += axis_count * 2;
        } else {
            let i = (index & 0x0FFF) as usize;
            peak_at = if i < shared_count { Some(shared.from(i * axis_count * 2)) } else { None };
        }
        let intermediate = index & 0x4000 != 0;
        let inter_at = at;
        if intermediate {
            at += axis_count * 4;
        }
        let this_data = serialized;
        serialized += size;
        header = at;
        let Some(peak) = peak_at else { continue };
        let scalar = region_scalar(
            coords,
            axis_count,
            |i| {
                let p = peak.i16(i * 2) as i32;
                if intermediate {
                    (g.i16(inter_at + i * 2) as i32, p, g.i16(inter_at + axis_count * 2 + i * 2) as i32)
                } else {
                    (p.min(0), p, p.max(0))
                }
            },
            intermediate,
        );
        if scalar == 0 {
            continue;
        }
        let mut at = this_data;
        let (point_list, all) = if index & 0x2000 != 0 {
            let (next, all) = packed_points(g, at, &mut points);
            at = next;
            (&points, all)
        } else {
            (&shared_points, shared_all)
        };
        let count = if all { n } else { point_list.len() };
        at = packed_deltas(g, at, count, &mut xs);
        packed_deltas(g, at, count, &mut ys);
        if all {
            for i in 0..n {
                dx[i] += xs[i] as i64 * scalar;
                dy[i] += ys[i] as i64 * scalar;
            }
            continue;
        }
        // Explicit points: the others in each contour are inferred.
        tx.clear();
        tx.resize(n, 0);
        ty.clear();
        ty.resize(n, 0);
        touched.clear();
        touched.resize(n, false);
        for (k, &p) in point_list.iter().enumerate() {
            let p = p as usize;
            if p < n {
                tx[p] += (xs[k] as i64) << 16;
                ty[p] += (ys[k] as i64) << 16;
                touched[p] = true;
            }
        }
        infer_untouched(orig, ends, &touched, &mut tx, &mut ty);
        for i in 0..n {
            dx[i] += tx[i] * scalar >> 16;
            dy[i] += ty[i] * scalar >> 16;
        }
    }
}

/// Interpolates the deltas (16.16) of points a tuple didn't list (IUP),
/// contour by contour, from the nearest listed points either side.
fn infer_untouched(orig: &[(i32, i32)], ends: &[u16], touched: &[bool], tx: &mut [i64], ty: &mut [i64]) {
    let mut start = 0usize;
    let mut listed = Vec::new();
    for &end in ends {
        let end = end as usize;
        if end >= orig.len() || end < start {
            break;
        }
        listed.clear();
        listed.extend((start..=end).filter(|&i| touched[i]));
        match listed.len() {
            0 => {}
            1 => {
                let t = listed[0];
                for i in start..=end {
                    tx[i] = tx[t];
                    ty[i] = ty[t];
                }
            }
            count => {
                for k in 0..count {
                    let (a, b) = (listed[k], listed[(k + 1) % count]);
                    let mut i = if a == end { start } else { a + 1 };
                    while i != b {
                        tx[i] = infer(orig[i].0, orig[a].0, orig[b].0, tx[a], tx[b]);
                        ty[i] = infer(orig[i].1, orig[a].1, orig[b].1, ty[a], ty[b]);
                        i = if i == end { start } else { i + 1 };
                    }
                }
            }
        }
        start = end + 1;
    }
}

fn infer(c: i32, c1: i32, c2: i32, d1: i64, d2: i64) -> i64 {
    if c1 == c2 {
        return if d1 == d2 { d1 } else { 0 };
    }
    let (lo, hi, dlo, dhi) = if c1 < c2 { (c1, c2, d1, d2) } else { (c2, c1, d2, d1) };
    if c <= lo {
        dlo
    } else if c >= hi {
        dhi
    } else {
        dlo + (c - lo) as i64 * (dhi - dlo) / (hi - lo) as i64
    }
}
