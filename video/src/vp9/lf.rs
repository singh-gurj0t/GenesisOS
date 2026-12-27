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

/// Pixels being filtered, by raw pointer: the frame's superblock rows are
/// filtered on several threads at once, each waiting until the rows it
/// touches are done with (see `decode::loop_filter`), so no two threads
/// ever touch one pixel at the same time.
#[derive(Clone, Copy)]
pub struct Px {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: threads share a `Px` only as described above.
unsafe impl Send for Px {}
unsafe impl Sync for Px {}

impl Px {
    pub fn new(data: &mut [u8]) -> Px {
        Px { ptr: data.as_mut_ptr(), len: data.len() }
    }

    /// The address of `start`, checking that `rows` rows of `width` bytes
    /// from there (`stride` apart) are inside the plane.
    fn region(self, start: usize, rows: usize, stride: usize, width: usize) -> *mut u8 {
        assert!(rows > 0 && start + (rows - 1) * stride + width <= self.len);
        // SAFETY: inside the plane (checked).
        unsafe { self.ptr.add(start) }
    }

    #[inline(always)]
    fn get(self, i: usize) -> u8 {
        assert!(i < self.len);
        // SAFETY: inside the plane (checked), which outlives the filtering.
        unsafe { *self.ptr.add(i) }
    }

    #[inline(always)]
    fn set(self, i: usize, v: u8) {
        assert!(i < self.len);
        // SAFETY: as `get`.
        unsafe { *self.ptr.add(i) = v }
    }
}

/// A plane being filtered: its pixels and stride, and whether to use the
/// AVX2 code.
pub struct PlaneBuf {
    pub px: Px,
    pub stride: usize,
    pub simd: bool,
}

/// Filters one superblock's luma (vp9_filter_block_plane_ss00).
pub fn filter_sb_y(p: &PlaneBuf, origin: usize, mi_row: usize, mi_rows: usize, lfm: &Mask, th: &[Thresh; 64]) {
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
pub fn filter_sb_uv(p: &PlaneBuf, origin: usize, mi_row: usize, mi_rows: usize, lfm: &Mask, th: &[Thresh; 64]) {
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
    p: &PlaneBuf,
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
            // Each kind of edge in turn, for both rows of blocks at once
            // where both have it. (16-wide on both rows uses the first
            // row's thresholds, as libvpx does.)
            for (m, kind, offset) in [(m16, 2u8, 0usize), (m8, 1, 0), (m4, 0, 0), (m4i, 0, 4)] {
                if m & dual == dual {
                    let t1 = if kind == 2 { t[0] } else { t[1] };
                    edge(p, s[0] + offset, true, kind, 16, t[0], t1);
                } else if m & dual != 0 {
                    let k = (m & 1 == 0) as usize;
                    edge(p, s[k] + offset, true, kind, 8, t[k], t[k]);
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
fn horiz(p: &PlaneBuf, origin: usize, mut m16: u32, mut m8: u32, mut m4: u32, mut m4i: u32, th: &[Thresh; 64], lfl: &[u8]) {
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
                    edge(p, s, false, 2, 16, t, t);
                    count = 2;
                } else {
                    edge(p, s, false, 2, 8, t, t);
                }
            } else if m8 & 1 != 0 || m4 & 1 != 0 {
                let kind = (m8 & 1 != 0) as u8;
                let pair = if kind == 1 { m8 & 3 == 3 } else { m4 & 3 == 3 };
                if pair {
                    let tn = th[lfl[li + 1] as usize];
                    edge(p, s, false, kind, 16, t, tn);
                    if m4i & 3 == 3 {
                        edge(p, s + 4 * stride, false, 0, 16, t, tn);
                    } else if m4i & 1 != 0 {
                        edge(p, s + 4 * stride, false, 0, 8, t, t);
                    } else if m4i & 2 != 0 {
                        edge(p, s + 8 + 4 * stride, false, 0, 8, tn, tn);
                    }
                    count = 2;
                } else {
                    edge(p, s, false, kind, 8, t, t);
                    if m4i & 1 != 0 {
                        edge(p, s + 4 * stride, false, 0, 8, t, t);
                    }
                }
            } else {
                edge(p, s + 4 * stride, false, 0, 8, t, t);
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

/// Filters an edge along `lines` (8 or 16) lines from `at`: a vertical
/// edge (pixels left and right of `at`, rows going down) or a horizontal
/// one (pixels above and below, going right). `kind` 0 is the 4-tap
/// filter, 1 up to the 8-tap, 2 up to the 16-tap; the first 8 lines use
/// `t0`, the next `t1`.
#[allow(clippy::too_many_arguments)]
fn edge(p: &PlaneBuf, at: usize, vertical: bool, kind: u8, lines: usize, t0: Thresh, t1: Thresh) {
    if p.simd {
        return edge_simd(p, at, vertical, kind, lines, t0, t1);
    }
    let (across, along) = if vertical { (1, p.stride) } else { (p.stride, 1) };
    let f: fn(Px, usize, usize, usize, usize, Thresh) = match kind {
        0 => filter4,
        1 => filter8,
        _ => filter16,
    };
    f(p.px, at, across, along, 8, t0);
    if lines == 16 {
        f(p.px, at + 8 * along, across, along, 8, t1);
    }
}

/// `edge` with AVX2: the pixels are gathered into 16 lines of 16 (one
/// position across the edge each; transposed for a vertical edge),
/// filtered all at once, and put back.
#[allow(clippy::too_many_arguments)]
fn edge_simd(p: &PlaneBuf, at: usize, vertical: bool, kind: u8, lines: usize, t0: Thresh, t1: Thresh) {
    use super::simd;
    let mut th = [0u8; 48];
    for lane in 0..16 {
        let t = if lane < 8 { t0 } else { t1 };
        th[lane] = t.mblim;
        th[16 + lane] = t.lim;
        th[32 + lane] = t.hev_thr;
    }
    // Lines 0..16 of `buf` are p7..p0 and q0..q7; room for 16 more.
    // Not cleared: the lines the 4- and 8-tap filters don't read (p7..p4,
    // q4..q7) aren't gathered for them, and nothing from them is used.
    let mut space = core::mem::MaybeUninit::<[u8; 512]>::uninit();
    let buf = space.as_mut_ptr() as *mut u8;
    // The 4- and 8-tap filters read only p3..q3.
    let first = if kind == 2 { 0 } else { 4 };
    let stride = p.stride;
    if vertical {
        // 16 columns from `at - 8 + first` become lines `first..first + 16`.
        let start = at + first - 8;
        let src = p.px.region(start, lines, stride, 16);
        // SAFETY: AVX2 (the caller checked); the region is checked, and
        // `buf` holds the 16 lines written from `first`.
        unsafe {
            simd::transpose(src, stride as isize, buf.add(16 * first), 16, lines, 16);
            simd::lf_core(buf, th.as_ptr(), kind as u64);
            simd::transpose(buf.add(16 * first), 16, src, stride as isize, 16, lines);
        }
    } else {
        // Rows become lines, as they are.
        let top = at - (8 - first) * stride;
        let rows = 16 - 2 * first;
        let src = p.px.region(top, rows, stride, 16);
        for i in 0..rows {
            // SAFETY: inside the checked region.
            unsafe { core::ptr::copy_nonoverlapping(src.add(i * stride), buf.add(16 * (first + i)), 16) };
        }
        // SAFETY: AVX2 (the caller checked); `buf` and `th` are whole.
        unsafe { simd::lf_core(buf, th.as_ptr(), kind as u64) };
        // Put back the lines the filter changes, `lines` pixels of each.
        let (from, to) = match kind {
            0 => (6, 10),
            1 => (5, 11),
            _ => (1, 15),
        };
        for i in from..to {
            // SAFETY: inside the checked region. (Constant lengths, so the
            // copies are inlined rather than calls to `memcpy`.)
            unsafe {
                if lines == 16 {
                    core::ptr::copy_nonoverlapping(buf.add(16 * i), src.add((i - first) * stride), 16);
                } else {
                    core::ptr::copy_nonoverlapping(buf.add(16 * i), src.add((i - first) * stride), 8);
                }
            }
        }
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
fn apply4(d: Px, at: usize, across: usize, thresh: i32, p: &[i32; 4], q: &[i32; 4]) {
    let ps1 = p[1] - 128;
    let ps0 = p[0] - 128;
    let qs0 = q[0] - 128;
    let qs1 = q[1] - 128;
    let hev = (p[1] - p[0]).abs() > thresh || (q[1] - q[0]).abs() > thresh;
    let mut filter = if hev { sclamp(ps1 - qs1) } else { 0 };
    filter = sclamp(filter + 3 * (qs0 - ps0));
    let filter1 = sclamp(filter + 4) >> 3;
    let filter2 = sclamp(filter + 3) >> 3;
    d.set(at, (sclamp(qs0 - filter1) + 128) as u8);
    d.set(at - across, (sclamp(ps0 + filter2) + 128) as u8);
    if !hev {
        let f = (filter1 + 1) >> 1;
        d.set(at + across, (sclamp(qs1 - f) + 128) as u8);
        d.set(at - 2 * across, (sclamp(ps1 + f) + 128) as u8);
    }
}

#[inline(always)]
fn load4(d: Px, at: usize, across: usize) -> ([i32; 4], [i32; 4]) {
    let mut p = [0; 4];
    let mut q = [0; 4];
    for k in 0..4 {
        p[k] = d.get(at - (k + 1) * across) as i32;
        q[k] = d.get(at + k * across) as i32;
    }
    (p, q)
}

/// `count` lines of the 4-tap filter; the edge is between `at - across` and
/// `at`, and `along` steps to the next line.
pub fn filter4(d: Px, mut at: usize, across: usize, along: usize, count: usize, t: Thresh) {
    for _ in 0..count {
        let (p, q) = load4(d, at, across);
        if filter_mask(t.lim as i32, t.mblim as i32, &p, &q) {
            apply4(d, at, across, t.hev_thr as i32, &p, &q);
        }
        at += along;
    }
}

pub fn filter8(d: Px, mut at: usize, across: usize, along: usize, count: usize, t: Thresh) {
    for _ in 0..count {
        let (p, q) = load4(d, at, across);
        if filter_mask(t.lim as i32, t.mblim as i32, &p, &q) {
            if flat4(&p, &q) {
                let [p0, p1, p2, p3] = p;
                let [q0, q1, q2, q3] = q;
                let r = |v: i32| ((v + 4) >> 3) as u8;
                d.set(at - 3 * across, r(p3 + p3 + p3 + 2 * p2 + p1 + p0 + q0));
                d.set(at - 2 * across, r(p3 + p3 + p2 + 2 * p1 + p0 + q0 + q1));
                d.set(at - across, r(p3 + p2 + p1 + 2 * p0 + q0 + q1 + q2));
                d.set(at, r(p2 + p1 + p0 + 2 * q0 + q1 + q2 + q3));
                d.set(at + across, r(p1 + p0 + q0 + 2 * q1 + q2 + q3 + q3));
                d.set(at + 2 * across, r(p0 + q0 + q1 + 2 * q2 + q3 + q3 + q3));
            } else {
                apply4(d, at, across, t.hev_thr as i32, &p, &q);
            }
        }
        at += along;
    }
}

pub fn filter16(d: Px, mut at: usize, across: usize, along: usize, count: usize, t: Thresh) {
    for _ in 0..count {
        let (p, q) = load4(d, at, across);
        if filter_mask(t.lim as i32, t.mblim as i32, &p, &q) {
            if flat4(&p, &q) {
                let mut pp = [0i32; 8];
                let mut qq = [0i32; 8];
                for k in 0..8 {
                    pp[k] = d.get(at - (k + 1) * across) as i32;
                    qq[k] = d.get(at + k * across) as i32;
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
                        d.set(pos, v);
                    }
                } else {
                    let [p0, p1, p2, p3] = p;
                    let [q0, q1, q2, q3] = q;
                    let r = |v: i32| ((v + 4) >> 3) as u8;
                    d.set(at - 3 * across, r(p3 + p3 + p3 + 2 * p2 + p1 + p0 + q0));
                    d.set(at - 2 * across, r(p3 + p3 + p2 + 2 * p1 + p0 + q0 + q1));
                    d.set(at - across, r(p3 + p2 + p1 + 2 * p0 + q0 + q1 + q2));
                    d.set(at, r(p2 + p1 + p0 + 2 * q0 + q1 + q2 + q3));
                    d.set(at + across, r(p1 + p0 + q0 + 2 * q1 + q2 + q3 + q3));
                    d.set(at + 2 * across, r(p0 + q0 + q1 + 2 * q2 + q3 + q3 + q3));
                }
            } else {
                apply4(d, at, across, t.hev_thr as i32, &p, &q);
            }
        }
        at += along;
    }
}
