//! TrueType outlines (`glyf` and `loca`): simple glyphs of quadratic
//! curves, composite glyphs built from others, and `gvar`'s deltas for
//! variable fonts.

use alloc::vec::Vec;

use crate::data::Data;
use crate::font::Font;
use crate::outline::Sink;
use crate::var::{self, Coords};

/// Composite glyphs nest no deeper than this.
const MAX_DEPTH: u32 = 8;
/// Nor have more points than this in all.
const MAX_POINTS: usize = 1 << 16;

/// A glyph's points after variation, in 1/64ths of a font unit.
#[derive(Default)]
struct Points {
    xy: Vec<(i32, i32)>,
    on: Vec<bool>,
    ends: Vec<u16>,
}

pub fn outline(font: &Font, glyph: u16, coords: &Coords, sink: &mut dyn Sink) {
    let mut p = Points::default();
    load(font, glyph, coords, 0, &mut p);
    emit(&p, sink);
}

/// The glyph's advance at `coords` from `gvar`'s phantom points (for fonts
/// without HVAR): (left side bearing shift, advance), font units.
pub fn phantom_advance(font: &Font, glyph: u16, coords: &Coords) -> (i32, i32) {
    let base = font.base_advance(glyph) as i32;
    let Some((start, end)) = font.loca(glyph) else { return (0, base) };
    let g = font.glyf().range(start, end - start);
    let mut orig: Vec<(i32, i32)> = Vec::new();
    let mut ends: Vec<u16> = Vec::new();
    if g.len() >= 10 {
        let contours = g.i16(0);
        if contours >= 0 {
            let n = contours as usize;
            let count = if n == 0 { 0 } else { g.u16(10 + (n - 1) * 2) as usize + 1 };
            let mut tmp = Points::default();
            if simple_points(g, &mut tmp) {
                orig.extend(tmp.xy.iter().map(|&(x, y)| (x >> 6, y >> 6)));
                ends = tmp.ends;
            } else {
                orig.resize(count, (0, 0));
            }
        } else {
            let mut at = 10;
            loop {
                let flags = g.u16(at);
                orig.push((0, 0));
                at += 4 + if flags & 1 != 0 { 4 } else { 2 };
                at += if flags & 8 != 0 { 2 } else if flags & 0x40 != 0 { 4 } else if flags & 0x80 != 0 { 8 } else { 0 };
                if flags & 0x20 == 0 || at >= g.len() || orig.len() > 4096 {
                    break;
                }
            }
        }
    }
    let x_min = if g.len() >= 10 { g.i16(2) as i32 } else { 0 };
    let lsb = font.base_lsb(glyph) as i32;
    let pp1 = x_min - lsb;
    orig.push((pp1, 0));
    orig.push((pp1 + base, 0));
    orig.push((0, 0));
    orig.push((0, 0));
    let n = orig.len();
    let mut dx = alloc::vec![0i64; n];
    let mut dy = alloc::vec![0i64; n];
    var::gvar_deltas(font.gvar(), glyph, coords, &orig, &ends, &mut dx, &mut dy);
    let d1 = ((dx[n - 4] + 0x8000) >> 16) as i32;
    let d2 = ((dx[n - 3] + 0x8000) >> 16) as i32;
    (d1, base + d2 - d1)
}

/// Reads a simple glyph's points (unvaried) into `p`, 1/64 font units.
fn simple_points(g: Data, p: &mut Points) -> bool {
    let contours = g.i16(0);
    if contours <= 0 {
        return contours == 0;
    }
    let n_contours = contours as usize;
    let mut at = 10;
    let base = p.xy.len();
    let mut last_end = 0usize;
    for i in 0..n_contours {
        let end = g.u16(at + i * 2) as usize;
        if i > 0 && end < last_end {
            return false;
        }
        last_end = end;
    }
    let count = last_end + 1;
    if base + count > MAX_POINTS {
        return false;
    }
    for i in 0..n_contours {
        p.ends.push((base + g.u16(at + i * 2) as usize) as u16);
    }
    at += n_contours * 2;
    let instructions = g.u16(at) as usize;
    at += 2 + instructions;
    // Flags, with repeats.
    let mut flags: Vec<u8> = Vec::with_capacity(count);
    while flags.len() < count {
        if at >= g.len() {
            return false;
        }
        let f = g.u8(at);
        at += 1;
        flags.push(f);
        if f & 8 != 0 {
            let repeat = g.u8(at) as usize;
            at += 1;
            for _ in 0..repeat {
                if flags.len() < count {
                    flags.push(f);
                }
            }
        }
    }
    let mut x = 0i32;
    let mut xs: Vec<i32> = Vec::with_capacity(count);
    for &f in &flags {
        if f & 2 != 0 {
            let d = g.u8(at) as i32;
            at += 1;
            x += if f & 0x10 != 0 { d } else { -d };
        } else if f & 0x10 == 0 {
            x += g.i16(at) as i32;
            at += 2;
        }
        xs.push(x);
    }
    let mut y = 0i32;
    for (i, &f) in flags.iter().enumerate() {
        if f & 4 != 0 {
            let d = g.u8(at) as i32;
            at += 1;
            y += if f & 0x20 != 0 { d } else { -d };
        } else if f & 0x20 == 0 {
            y += g.i16(at) as i32;
            at += 2;
        }
        p.xy.push((xs[i] << 6, y << 6));
        p.on.push(f & 1 != 0);
    }
    true
}

fn load(font: &Font, glyph: u16, coords: &Coords, depth: u32, p: &mut Points) {
    let Some((start, end)) = font.loca(glyph) else { return };
    if end <= start || depth > MAX_DEPTH {
        return;
    }
    let g = font.glyf().range(start, end - start);
    let contours = g.i16(0);
    let varied = !coords.is_default() && !font.gvar().is_empty();
    if contours >= 0 {
        let first = p.xy.len();
        let first_end = p.ends.len();
        if !simple_points(g, p) {
            p.xy.truncate(first);
            p.on.truncate(first);
            p.ends.truncate(first_end);
            return;
        }
        if varied {
            // Deltas work on whole font units, with the four phantom points.
            let mut orig: Vec<(i32, i32)> = p.xy[first..].iter().map(|&(x, y)| (x >> 6, y >> 6)).collect();
            orig.extend([(0, 0); 4]);
            let ends: Vec<u16> = p.ends[first_end..].iter().map(|&e| e - first as u16).collect();
            let n = orig.len();
            let mut dx = alloc::vec![0i64; n];
            let mut dy = alloc::vec![0i64; n];
            var::gvar_deltas(font.gvar(), glyph, coords, &orig, &ends, &mut dx, &mut dy);
            for i in 0..n - 4 {
                let q = &mut p.xy[first + i];
                q.0 += (((dx[i] + 0x8000) >> 16) as i32) << 6;
                q.1 += (((dy[i] + 0x8000) >> 16) as i32) << 6;
            }
        }
        return;
    }
    // A composite: read the components first, then vary their offsets.
    struct Component {
        glyph: u16,
        flags: u16,
        arg1: i32,
        arg2: i32,
        m: [i32; 4],
    }
    let mut components: Vec<Component> = Vec::new();
    let mut at = 10;
    loop {
        let flags = g.u16(at);
        let child = g.u16(at + 2);
        at += 4;
        let (arg1, arg2) = if flags & 1 != 0 {
            let r = if flags & 2 != 0 {
                (g.i16(at) as i32, g.i16(at + 2) as i32)
            } else {
                (g.u16(at) as i32, g.u16(at + 2) as i32)
            };
            at += 4;
            r
        } else {
            let r = if flags & 2 != 0 { (g.i8(at) as i32, g.i8(at + 1) as i32) } else { (g.u8(at) as i32, g.u8(at + 1) as i32) };
            at += 2;
            r
        };
        let mut m = [16384, 0, 0, 16384];
        if flags & 8 != 0 {
            let s = g.i16(at) as i32;
            m = [s, 0, 0, s];
            at += 2;
        } else if flags & 0x40 != 0 {
            m = [g.i16(at) as i32, 0, 0, g.i16(at + 2) as i32];
            at += 4;
        } else if flags & 0x80 != 0 {
            m = [g.i16(at) as i32, g.i16(at + 2) as i32, g.i16(at + 4) as i32, g.i16(at + 6) as i32];
            at += 8;
        }
        components.push(Component { glyph: child, flags, arg1, arg2, m });
        if flags & 0x20 == 0 || at >= g.len() || components.len() > 1024 {
            break;
        }
    }
    if varied {
        let mut orig: Vec<(i32, i32)> =
            components.iter().map(|c| if c.flags & 2 != 0 { (c.arg1, c.arg2) } else { (0, 0) }).collect();
        orig.extend([(0, 0); 4]);
        let n = orig.len();
        let mut dx = alloc::vec![0i64; n];
        let mut dy = alloc::vec![0i64; n];
        var::gvar_deltas(font.gvar(), glyph, coords, &orig, &[], &mut dx, &mut dy);
        for (i, c) in components.iter_mut().enumerate() {
            if c.flags & 2 != 0 {
                c.arg1 += ((dx[i] + 0x8000) >> 16) as i32;
                c.arg2 += ((dy[i] + 0x8000) >> 16) as i32;
            }
        }
    }
    for c in &components {
        let first = p.xy.len();
        let first_end = p.ends.len();
        load(font, c.glyph, coords, depth + 1, p);
        let [a, b, cc, d] = c.m;
        let scaled = c.m != [16384, 0, 0, 16384];
        if scaled {
            for q in &mut p.xy[first..] {
                let (x, y) = (q.0 as i64, q.1 as i64);
                q.0 = ((x * a as i64 + y * cc as i64 + 8192) >> 14) as i32;
                q.1 = ((x * b as i64 + y * d as i64 + 8192) >> 14) as i32;
            }
        }
        let (ox, oy) = if c.flags & 2 != 0 {
            let (mut ox, mut oy) = (c.arg1 << 6, c.arg2 << 6);
            // Offsets are scaled too only when the font asks.
            if scaled && c.flags & 0x800 != 0 && c.flags & 0x1000 == 0 {
                let (x, y) = (ox as i64, oy as i64);
                ox = ((x * a as i64 + y * cc as i64 + 8192) >> 14) as i32;
                oy = ((x * b as i64 + y * d as i64 + 8192) >> 14) as i32;
            }
            if c.flags & 4 != 0 {
                // ROUND_XY_TO_GRID matters only for hinting; whole units already.
            }
            (ox, oy)
        } else {
            // Point matching: the child's point arg2 lands on our point arg1.
            let (parent, child) = (c.arg1 as usize, first + c.arg2 as usize);
            match (p.xy.get(parent), p.xy.get(child)) {
                (Some(&pp), Some(&cp)) if parent < first => (pp.0 - cp.0, pp.1 - cp.1),
                _ => (0, 0),
            }
        };
        if ox != 0 || oy != 0 {
            for q in &mut p.xy[first..] {
                q.0 += ox;
                q.1 += oy;
            }
        }
        let _ = first_end;
    }
}

/// Turns TrueType contours (on-curve points, and off-curve control points
/// with implied on-curve points between two of them) into commands.
fn emit(p: &Points, sink: &mut dyn Sink) {
    let mut start = 0usize;
    for &end in &p.ends {
        let end = end as usize;
        if end < start || end >= p.xy.len() {
            break;
        }
        let pts = &p.xy[start..=end];
        let on = &p.on[start..=end];
        let n = pts.len();
        start = end + 1;
        if n < 2 {
            continue;
        }
        let mid = |a: (i32, i32), b: (i32, i32)| ((a.0 + b.0) / 2, (a.1 + b.1) / 2);
        // Where the contour starts: an on-curve point if there is one.
        let (first, first_index) = if on[0] {
            (pts[0], 0)
        } else if on[n - 1] {
            (pts[n - 1], n - 1)
        } else {
            (mid(pts[n - 1], pts[0]), n)
        };
        sink.move_to(first.0, first.1);
        let mut control: Option<(i32, i32)> = None;
        // Go round once, starting after the start point.
        let begin = if first_index == n { 0 } else { first_index + 1 };
        let steps = if first_index == n { n } else { n - 1 };
        for k in 0..steps {
            let i = (begin + k) % n;
            let pt = pts[i];
            if on[i] {
                match control.take() {
                    Some(c) => sink.quad_to(c.0, c.1, pt.0, pt.1),
                    None => sink.line_to(pt.0, pt.1),
                }
            } else {
                if let Some(c) = control {
                    let m = mid(c, pt);
                    sink.quad_to(c.0, c.1, m.0, m.1);
                }
                control = Some(pt);
            }
        }
        match control {
            Some(c) => sink.quad_to(c.0, c.1, first.0, first.1),
            None => sink.line_to(first.0, first.1),
        }
        sink.close();
    }
}
