//! The loop filter, which smooths block edges after a frame is decoded.
//!
//! As in libvpx, each 64x64 superblock gets bit masks saying which edges to
//! filter and how widely (one bit per 8x8 block for luma, per 8x8 chroma
//! block for U and V), built while its blocks decode. The frame is then
//! filtered superblock by superblock in raster order: for each plane, all
//! the vertical edges, then all the horizontal ones. The order matters, as
//! the filters overlap.

use super::tables::*;
use super::Mi;

pub const MAX_LOOP_FILTER: usize = 63;

#[derive(Clone, Copy, Default)]
pub struct Thresh {
    pub mblim: u8,
    pub lim: u8,
    pub hev_thr: u8,
}

/// Each filter level's thresholds for a sharpness.
pub fn thresholds(sharpness: u8) -> [Thresh; MAX_LOOP_FILTER + 1] {
    let mut t = [Thresh::default(); MAX_LOOP_FILTER + 1];
    for (lvl, th) in t.iter_mut().enumerate() {
        let lvl = lvl as i32;
        let s = sharpness as i32;
        let mut inside = lvl >> ((s > 0) as i32 + (s > 4) as i32);
        if s > 0 && inside > 9 - s {
            inside = 9 - s;
        }
        if inside < 1 {
            inside = 1;
        }
        th.lim = inside as u8;
        th.mblim = (2 * (lvl + 2) + inside) as u8;
        th.hev_thr = (lvl >> 4) as u8;
    }
    t
}

/// One superblock's edge masks: bit (row * 8 + col) for luma, (row * 4 +
/// col) for chroma; [tx size] says which filter.
#[derive(Clone, Copy)]
pub struct Mask {
    pub left_y: [u64; 4],
    pub above_y: [u64; 4],
    pub int_4x4_y: u64,
    pub left_uv: [u16; 4],
    pub above_uv: [u16; 4],
    pub int_4x4_uv: u16,
    pub lfl_y: [u8; 64],
}

impl Default for Mask {
    fn default() -> Self {
        Mask {
            left_y: [0; 4],
            above_y: [0; 4],
            int_4x4_y: 0,
            left_uv: [0; 4],
            above_uv: [0; 4],
            int_4x4_uv: 0,
            lfl_y: [0; 64],
        }
    }
}

const LEFT_BORDER: u64 = 0x1111111111111111;
const ABOVE_BORDER: u64 = 0x000000ff000000ff;
const LEFT_BORDER_UV: u16 = 0x1111;
const ABOVE_BORDER_UV: u16 = 0x000f;

const FIRST_BLOCK_IN_16X16: [[bool; 8]; 8] = {
    let even = [true, false, true, false, true, false, true, false];
    let odd = [false; 8];
    [even, odd, even, odd, even, odd, even, odd]
};

/// Adds a block's edges to its superblock's mask (vp9_build_mask).
pub fn build_mask(lfm: &mut Mask, mi: &Mi, level: u8, mi_row: usize, mi_col: usize, bw: usize, bh: usize) {
    if level == 0 {
        return;
    }
    let bs = mi.sb_type as usize;
    let tx_y = mi.tx_size as usize;
    let tx_uv = UV_TXSIZE_LOOKUP[bs][tx_y][1][1] as usize;
    let row = mi_row & 7;
    let col = mi_col & 7;
    let shift_y = col + (row << 3);
    let shift_uv = (col >> 1) + ((row >> 1) << 2);
    let build_uv = FIRST_BLOCK_IN_16X16[row][col];
    for i in 0..bh {
        let start = shift_y + i * 8;
        let end = (start + bw).min(64);
        if start < 64 {
            lfm.lfl_y[start..end].fill(level);
        }
    }
    lfm.above_y[tx_y] |= ABOVE_PREDICTION_MASK[bs] << shift_y;
    lfm.left_y[tx_y] |= LEFT_PREDICTION_MASK[bs] << shift_y;
    if build_uv {
        lfm.above_uv[tx_uv] |= ABOVE_PREDICTION_MASK_UV[bs] << shift_uv;
        lfm.left_uv[tx_uv] |= LEFT_PREDICTION_MASK_UV[bs] << shift_uv;
    }
    // Inter blocks without coefficients have no inner edges.
    if mi.skip && mi.ref_frame[0] > 0 {
        return;
    }
    lfm.above_y[tx_y] |= (SIZE_MASK[bs] & ABOVE_64X64_TXFORM_MASK[tx_y]) << shift_y;
    lfm.left_y[tx_y] |= (SIZE_MASK[bs] & LEFT_64X64_TXFORM_MASK[tx_y]) << shift_y;
    if build_uv {
        lfm.above_uv[tx_uv] |= (SIZE_MASK_UV[bs] & ABOVE_64X64_TXFORM_MASK_UV[tx_uv]) << shift_uv;
        lfm.left_uv[tx_uv] |= (SIZE_MASK_UV[bs] & LEFT_64X64_TXFORM_MASK_UV[tx_uv]) << shift_uv;
    }
    if tx_y == 0 {
        lfm.int_4x4_y |= SIZE_MASK[bs] << shift_y;
    }
    if build_uv && tx_uv == 0 {
        lfm.int_4x4_uv |= SIZE_MASK_UV[bs] << shift_uv;
    }
}

/// Final fix-ups before filtering a superblock (vp9_adjust_mask).
pub fn adjust_mask(lfm: &mut Mask, mi_row: usize, mi_col: usize, mi_rows: usize, mi_cols: usize) {
    lfm.left_y[2] |= lfm.left_y[3];
    lfm.above_y[2] |= lfm.above_y[3];
    lfm.left_uv[2] |= lfm.left_uv[3];
    lfm.above_uv[2] |= lfm.above_uv[3];

    // At least an 8-tap filter on every 32x32 border, even with 4x4
    // transforms.
    lfm.left_y[1] |= lfm.left_y[0] & LEFT_BORDER;
    lfm.left_y[0] &= !LEFT_BORDER;
    lfm.above_y[1] |= lfm.above_y[0] & ABOVE_BORDER;
    lfm.above_y[0] &= !ABOVE_BORDER;
    lfm.left_uv[1] |= lfm.left_uv[0] & LEFT_BORDER_UV;
    lfm.left_uv[0] &= !LEFT_BORDER_UV;
    lfm.above_uv[1] |= lfm.above_uv[0] & ABOVE_BORDER_UV;
    lfm.above_uv[0] &= !ABOVE_BORDER_UV;

    if mi_row + 8 > mi_rows {
        let rows = (mi_rows - mi_row) as u64;
        let mask_y = (1u64 << (rows << 3)) - 1;
        let mask_uv = ((1u32 << (((rows + 1) >> 1) << 2)) - 1) as u16;
        for i in 0..3 {
            lfm.left_y[i] &= mask_y;
            lfm.above_y[i] &= mask_y;
            lfm.left_uv[i] &= mask_uv;
            lfm.above_uv[i] &= mask_uv;
        }
        lfm.int_4x4_y &= mask_y;
        lfm.int_4x4_uv &= mask_uv;
        // No wide filter on the last chroma row.
        if rows == 1 {
            lfm.above_uv[1] |= lfm.above_uv[2];
            lfm.above_uv[2] = 0;
        }
        if rows == 5 {
            lfm.above_uv[1] |= lfm.above_uv[2] & 0xff00;
            lfm.above_uv[2] &= !(lfm.above_uv[2] & 0xff00);
        }
    }
    if mi_col + 8 > mi_cols {
        let columns = (mi_cols - mi_col) as u64;
        let mask_y = ((1u64 << columns) - 1) * 0x0101010101010101;
        let mask_uv = (((1u32 << ((columns + 1) >> 1)) - 1) * 0x1111) as u16;
        let mask_uv_int = (((1u32 << (columns >> 1)) - 1) * 0x1111) as u16;
        for i in 0..3 {
            lfm.left_y[i] &= mask_y;
            lfm.above_y[i] &= mask_y;
            lfm.left_uv[i] &= mask_uv;
            lfm.above_uv[i] &= mask_uv;
        }
        lfm.int_4x4_y &= mask_y;
        lfm.int_4x4_uv &= mask_uv_int;
        if columns == 1 {
            lfm.left_uv[1] |= lfm.left_uv[2];
            lfm.left_uv[2] = 0;
        }
        if columns == 5 {
            lfm.left_uv[1] |= lfm.left_uv[2] & 0xcccc;
            lfm.left_uv[2] &= !(lfm.left_uv[2] & 0xcccc);
        }
    }
    // No filtering on the frame's left edge.
    if mi_col == 0 {
        for i in 0..3 {
            lfm.left_y[i] &= 0xfefefefefefefefe;
            lfm.left_uv[i] &= 0xeeee;
        }
    }
}

/// A plane being filtered: its pixels and stride.
pub struct PlaneBuf<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
}

/// Filters one superblock's luma (vp9_filter_block_plane_ss00).
pub fn filter_sb_y(p: &mut PlaneBuf, origin: usize, mi_row: usize, mi_rows: usize, lfm: &Mask, th: &[Thresh; 64]) {
    let stride = p.stride;
    let (mut m16, mut m8, mut m4, mut m4i) = (lfm.left_y[2], lfm.left_y[1], lfm.left_y[0], lfm.int_4x4_y);
    let mut r = 0;
    let mut pos = origin;
    while r < 8 && mi_row + r < mi_rows {
        vert_row2(p, pos, false, m16 as u32, m8 as u32, m4 as u32, m4i as u32, th, &lfm.lfl_y[r << 3..]);
        pos += 16 * stride;
        m16 >>= 16;
        m8 >>= 16;
        m4 >>= 16;
        m4i >>= 16;
        r += 2;
    }
    let (mut m16, mut m8, mut m4, mut m4i) = (lfm.above_y[2], lfm.above_y[1], lfm.above_y[0], lfm.int_4x4_y);
    let mut pos = origin;
    let mut r = 0;
    while r < 8 && mi_row + r < mi_rows {
        let (a, b, c) = if mi_row + r == 0 {
            (0, 0, 0)
        } else {
            ((m16 & 0xff) as u32, (m8 & 0xff) as u32, (m4 & 0xff) as u32)
        };
        horiz(p, pos, a, b, c, (m4i & 0xff) as u32, th, &lfm.lfl_y[r << 3..]);
        pos += 8 * stride;
        m16 >>= 8;
        m8 >>= 8;
        m4 >>= 8;
        m4i >>= 8;
        r += 1;
    }
}

/// Filters one superblock of a 4:2:0 chroma plane (vp9_filter_block_plane_ss11).
pub fn filter_sb_uv(p: &mut PlaneBuf, origin: usize, mi_row: usize, mi_rows: usize, lfm: &Mask, th: &[Thresh; 64]) {
    let stride = p.stride;
    let mut lfl_uv = [0u8; 16];
    let (mut m16, mut m8, mut m4, mut m4i) = (lfm.left_uv[2], lfm.left_uv[1], lfm.left_uv[0], lfm.int_4x4_uv);
    let mut r = 0;
    let mut pos = origin;
    while r < 8 && mi_row + r < mi_rows {
        for c in 0..4 {
            lfl_uv[(r << 1) + c] = lfm.lfl_y[(r << 3) + (c << 1)];
            lfl_uv[((r + 2) << 1) + c] = lfm.lfl_y[((r + 2) << 3) + (c << 1)];
        }
        vert_row2(p, pos, true, m16 as u32, m8 as u32, m4 as u32, m4i as u32, th, &lfl_uv[r << 1..]);
        pos += 16 * stride;
        m16 >>= 8;
        m8 >>= 8;
        m4 >>= 8;
        m4i >>= 8;
        r += 4;
    }
    let (mut m16, mut m8, mut m4, mut m4i) = (lfm.above_uv[2], lfm.above_uv[1], lfm.above_uv[0], lfm.int_4x4_uv);
    let mut pos = origin;
    let mut r = 0;
    while r < 8 && mi_row + r < mi_rows {
        let skip_border_4x4 = mi_row + r == mi_rows - 1;
        let int_r = if skip_border_4x4 { 0 } else { (m4i & 0xf) as u32 };
        let (a, b, c) = if mi_row + r == 0 {
            (0, 0, 0)
        } else {
            ((m16 & 0xf) as u32, (m8 & 0xf) as u32, (m4 & 0xf) as u32)
        };
        horiz(p, pos, a, b, c, int_r, th, &lfl_uv[r << 1..]);
        pos += 8 * stride;
        m16 >>= 4;
        m8 >>= 4;
        m4 >>= 4;
        m4i >>= 4;
        r += 2;
    }
}

/// Vertical edges for two rows of 8x8 blocks (filter_selectively_vert_row2).
#[allow(clippy::too_many_arguments)]
fn vert_row2(
    p: &mut PlaneBuf,
    origin: usize,
    chroma: bool,
    mut m16: u32,
    mut m8: u32,
    mut m4: u32,
    mut m4i: u32,
    th: &[Thresh; 64],
    lfl: &[u8],
) {
    let stride = p.stride;
    let cutoff = if chroma { 0xff } else { 0xffff };
    let forward = if chroma { 4 } else { 8 };
    let dual = 1u32 | (1 << forward);
    let mut s0 = origin;
    let mut li = 0;
    let mut mask = (m16 | m8 | m4 | m4i) & cutoff;
    while mask != 0 {
        if mask & dual != 0 {
            let t = [th[lfl[li] as usize], th[lfl[li + forward] as usize]];
            let s = [s0, s0 + 8 * stride];
            if m16 & dual != 0 {
                if m16 & dual == dual {
                    // Both rows with the first row's thresholds, as libvpx.
                    filter16(p.data, s[0], 1, stride, 16, t[0]);
                } else {
                    let k = (m16 & 1 == 0) as usize;
                    filter16(p.data, s[k], 1, stride, 8, t[k]);
                }
            }
            if m8 & dual != 0 {
                if m8 & dual == dual {
                    filter8(p.data, s[0], 1, stride, 8, t[0]);
                    filter8(p.data, s[1], 1, stride, 8, t[1]);
                } else {
                    let k = (m8 & 1 == 0) as usize;
                    filter8(p.data, s[k], 1, stride, 8, t[k]);
                }
            }
            if m4 & dual != 0 {
                if m4 & dual == dual {
                    filter4(p.data, s[0], 1, stride, 8, t[0]);
                    filter4(p.data, s[1], 1, stride, 8, t[1]);
                } else {
                    let k = (m4 & 1 == 0) as usize;
                    filter4(p.data, s[k], 1, stride, 8, t[k]);
                }
            }
            if m4i & dual != 0 {
                if m4i & dual == dual {
                    filter4(p.data, s[0] + 4, 1, stride, 8, t[0]);
                    filter4(p.data, s[1] + 4, 1, stride, 8, t[1]);
                } else {
                    let k = (m4i & 1 == 0) as usize;
                    filter4(p.data, s[k] + 4, 1, stride, 8, t[k]);
                }
            }
        }
        s0 += 8;
        li += 1;
        m16 >>= 1;
        m8 >>= 1;
        m4 >>= 1;
        m4i >>= 1;
        mask = (mask & !dual) >> 1;
    }
}

/// Horizontal edges for one row of 8x8 blocks (filter_selectively_horiz).
#[allow(clippy::too_many_arguments)]
fn horiz(p: &mut PlaneBuf, origin: usize, mut m16: u32, mut m8: u32, mut m4: u32, mut m4i: u32, th: &[Thresh; 64], lfl: &[u8]) {
    let stride = p.stride;
    let mut s = origin;
    let mut li = 0;
    let mut mask = m16 | m8 | m4 | m4i;
    while mask != 0 {
        let mut count = 1;
        if mask & 1 != 0 {
            let t = th[lfl[li] as usize];
            if m16 & 1 != 0 {
                if m16 & 3 == 3 {
                    filter16(p.data, s, stride, 1, 16, t);
                    count = 2;
                } else {
                    filter16(p.data, s, stride, 1, 8, t);
                }
            } else if m8 & 1 != 0 || m4 & 1 != 0 {
                let wide = m8 & 1 != 0;
                let pair = if wide { m8 & 3 == 3 } else { m4 & 3 == 3 };
                let edge = |d: &mut [u8], at: usize, t: Thresh| {
                    if wide { filter8(d, at, stride, 1, 8, t) } else { filter4(d, at, stride, 1, 8, t) }
                };
                if pair {
                    let tn = th[lfl[li + 1] as usize];
                    edge(p.data, s, t);
                    edge(p.data, s + 8, tn);
                    if m4i & 3 == 3 {
                        filter4(p.data, s + 4 * stride, stride, 1, 8, t);
                        filter4(p.data, s + 8 + 4 * stride, stride, 1, 8, tn);
                    } else if m4i & 1 != 0 {
                        filter4(p.data, s + 4 * stride, stride, 1, 8, t);
                    } else if m4i & 2 != 0 {
                        filter4(p.data, s + 8 + 4 * stride, stride, 1, 8, tn);
                    }
                    count = 2;
                } else {
                    edge(p.data, s, t);
                    if m4i & 1 != 0 {
                        filter4(p.data, s + 4 * stride, stride, 1, 8, t);
                    }
                }
            } else {
                filter4(p.data, s + 4 * stride, stride, 1, 8, t);
            }
        }
        s += 8 * count;
        li += count;
        m16 >>= count;
        m8 >>= count;
        m4 >>= count;
        m4i >>= count;
        mask >>= count;
    }
}

#[inline(always)]
fn sclamp(t: i32) -> i32 {
    t.clamp(-128, 127)
}

#[inline(always)]
fn filter_mask(limit: i32, blimit: i32, p: &[i32; 4], q: &[i32; 4]) -> bool {
    (p[3] - p[2]).abs() <= limit
        && (p[2] - p[1]).abs() <= limit
        && (p[1] - p[0]).abs() <= limit
        && (q[1] - q[0]).abs() <= limit
        && (q[2] - q[1]).abs() <= limit
        && (q[3] - q[2]).abs() <= limit
        && (p[0] - q[0]).abs() * 2 + (p[1] - q[1]).abs() / 2 <= blimit
}

#[inline(always)]
fn flat4(p: &[i32; 4], q: &[i32; 4]) -> bool {
    (p[1] - p[0]).abs() <= 1
        && (q[1] - q[0]).abs() <= 1
        && (p[2] - p[0]).abs() <= 1
        && (q[2] - q[0]).abs() <= 1
        && (p[3] - p[0]).abs() <= 1
        && (q[3] - q[0]).abs() <= 1
}

/// The narrow filter on p1 p0 | q0 q1 (libvpx's filter4).
#[inline(always)]
fn apply4(d: &mut [u8], at: usize, across: usize, thresh: i32, p: &[i32; 4], q: &[i32; 4]) {
    let ps1 = p[1] - 128;
    let ps0 = p[0] - 128;
    let qs0 = q[0] - 128;
    let qs1 = q[1] - 128;
    let hev = (p[1] - p[0]).abs() > thresh || (q[1] - q[0]).abs() > thresh;
    let mut filter = if hev { sclamp(ps1 - qs1) } else { 0 };
    filter = sclamp(filter + 3 * (qs0 - ps0));
    let filter1 = sclamp(filter + 4) >> 3;
    let filter2 = sclamp(filter + 3) >> 3;
    d[at] = (sclamp(qs0 - filter1) + 128) as u8;
    d[at - across] = (sclamp(ps0 + filter2) + 128) as u8;
    if !hev {
        let f = (filter1 + 1) >> 1;
        d[at + across] = (sclamp(qs1 - f) + 128) as u8;
        d[at - 2 * across] = (sclamp(ps1 + f) + 128) as u8;
    }
}

#[inline(always)]
fn load4(d: &[u8], at: usize, across: usize) -> ([i32; 4], [i32; 4]) {
    let mut p = [0; 4];
    let mut q = [0; 4];
    for k in 0..4 {
        p[k] = d[at - (k + 1) * across] as i32;
        q[k] = d[at + k * across] as i32;
    }
    (p, q)
}

/// `count` lines of the 4-tap filter; the edge is between `at - across` and
/// `at`, and `along` steps to the next line.
pub fn filter4(d: &mut [u8], mut at: usize, across: usize, along: usize, count: usize, t: Thresh) {
    for _ in 0..count {
        let (p, q) = load4(d, at, across);
        if filter_mask(t.lim as i32, t.mblim as i32, &p, &q) {
            apply4(d, at, across, t.hev_thr as i32, &p, &q);
        }
        at += along;
    }
}

pub fn filter8(d: &mut [u8], mut at: usize, across: usize, along: usize, count: usize, t: Thresh) {
    for _ in 0..count {
        let (p, q) = load4(d, at, across);
        if filter_mask(t.lim as i32, t.mblim as i32, &p, &q) {
            if flat4(&p, &q) {
                let [p0, p1, p2, p3] = p;
                let [q0, q1, q2, q3] = q;
                let r = |v: i32| ((v + 4) >> 3) as u8;
                d[at - 3 * across] = r(p3 + p3 + p3 + 2 * p2 + p1 + p0 + q0);
                d[at - 2 * across] = r(p3 + p3 + p2 + 2 * p1 + p0 + q0 + q1);
                d[at - across] = r(p3 + p2 + p1 + 2 * p0 + q0 + q1 + q2);
                d[at] = r(p2 + p1 + p0 + 2 * q0 + q1 + q2 + q3);
                d[at + across] = r(p1 + p0 + q0 + 2 * q1 + q2 + q3 + q3);
                d[at + 2 * across] = r(p0 + q0 + q1 + 2 * q2 + q3 + q3 + q3);
            } else {
                apply4(d, at, across, t.hev_thr as i32, &p, &q);
            }
        }
        at += along;
    }
}

pub fn filter16(d: &mut [u8], mut at: usize, across: usize, along: usize, count: usize, t: Thresh) {
    for _ in 0..count {
        let (p, q) = load4(d, at, across);
        if filter_mask(t.lim as i32, t.mblim as i32, &p, &q) {
            if flat4(&p, &q) {
                let mut pp = [0i32; 8];
                let mut qq = [0i32; 8];
                for k in 0..8 {
                    pp[k] = d[at - (k + 1) * across] as i32;
                    qq[k] = d[at + k * across] as i32;
                }
                let flat2 = (1..8).skip(3).all(|k| (pp[k] - pp[0]).abs() <= 1 && (qq[k] - qq[0]).abs() <= 1);
                if flat2 {
                    // 15-tap filter [1, 1, 1, 1, 1, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1]:
                    // each output sums a window of 16 taps along
                    // p7..p0 q0..q7, the ends repeated.
                    let line = [
                        pp[7], pp[6], pp[5], pp[4], pp[3], pp[2], pp[1], pp[0], qq[0], qq[1], qq[2], qq[3], qq[4],
                        qq[5], qq[6], qq[7],
                    ];
                    let at_line = |i: isize| line[i.clamp(0, 15) as usize];
                    // Output index o (1..=14 in `line`) = sum of line[o-7..=o+7]
                    // (clamped) + line[o].
                    for o in 1..15isize {
                        let mut sum = at_line(o);
                        for k in -7..=7 {
                            sum += at_line(o + k);
                        }
                        let v = ((sum + 8) >> 4) as u8;
                        let pos = if o < 8 { at - (8 - o as usize) * across } else { at + (o as usize - 8) * across };
                        d[pos] = v;
                    }
                } else {
                    let [p0, p1, p2, p3] = p;
                    let [q0, q1, q2, q3] = q;
                    let r = |v: i32| ((v + 4) >> 3) as u8;
                    d[at - 3 * across] = r(p3 + p3 + p3 + 2 * p2 + p1 + p0 + q0);
                    d[at - 2 * across] = r(p3 + p3 + p2 + 2 * p1 + p0 + q0 + q1);
                    d[at - across] = r(p3 + p2 + p1 + 2 * p0 + q0 + q1 + q2);
                    d[at] = r(p2 + p1 + p0 + 2 * q0 + q1 + q2 + q3);
                    d[at + across] = r(p1 + p0 + q0 + 2 * q1 + q2 + q3 + q3);
                    d[at + 2 * across] = r(p0 + q0 + q1 + 2 * q2 + q3 + q3 + q3);
                }
            } else {
                apply4(d, at, across, t.hev_thr as i32, &p, &q);
            }
        }
        at += along;
    }
}
