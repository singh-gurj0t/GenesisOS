//! Super-resolution upscaling (section 7.16) and loop restoration: the
//! Wiener and self-guided filters (section 7.17).

use crate::frame::{FrameBuf, FrameState, Plane};
use crate::header::{FrameHeader, SequenceHeader};
use crate::simd;
use crate::tables::*;
use alloc::vec::Vec;

#[inline]
fn round2(x: i64, n: u32) -> i64 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

/// The upscaling process: returns `input` widened to UpscaledWidth.
pub fn upscale(seq: &SequenceHeader, fh: &FrameHeader, input: &FrameBuf) -> FrameBuf {
    if !fh.use_superres {
        return input.clone();
    }
    let mut out = FrameBuf::new(fh.upscaled_width, fh.frame_height, seq.num_planes, seq.bit_depth, seq.subsampling_x, seq.subsampling_y);
    let max_v = (1i64 << seq.bit_depth) - 1;
    for plane in 0..seq.num_planes {
        let (sub_x, sub_y) = if plane > 0 { (seq.subsampling_x, seq.subsampling_y) } else { (0, 0) };
        let down_w = round2(fh.frame_width as i64, sub_x as u32);
        let up_w = round2(fh.upscaled_width as i64, sub_x as u32);
        let plane_h = round2(fh.frame_height as i64, sub_y as u32) as usize;
        let sb = SUPERRES_SCALE_BITS as i64;
        let step_x = ((down_w << sb) + (up_w / 2)) / up_w;
        let err = up_w * step_x - (down_w << sb);
        let mut initial_subpel_x =
            (-((up_w - down_w) << (sb - 1)) + up_w / 2) / up_w + (1 << (SUPERRES_EXTRA_BITS - 1)) - err / 2;
        initial_subpel_x &= SUPERRES_SCALE_MASK as i64;
        let mi_w = (fh.mi_cols >> sub_x) as i64;
        let max_x = mi_w * MI_SIZE as i64 - 1;
        let src = &input.planes[plane];
        let dst = &mut out.planes[plane];
        for y in 0..plane_h {
            let srow = src.row(y);
            for x in 0..up_w as usize {
                let src_x = -(1i64 << sb) + initial_subpel_x + x as i64 * step_x;
                let src_x_px = src_x >> sb;
                let src_x_subpel = ((src_x & SUPERRES_SCALE_MASK as i64) >> SUPERRES_EXTRA_BITS) as usize;
                let mut sum = 0i64;
                for k in 0..SUPERRES_FILTER_TAPS {
                    let sample_x = (src_x_px + k as i64 - SUPERRES_FILTER_OFFSET as i64).clamp(0, max_x) as usize;
                    sum += srow[sample_x] as i64 * Upscale_Filter[src_x_subpel][k] as i64;
                }
                dst.set(x, y, round2(sum, FILTER_BITS as u32).clamp(0, max_v) as u16);
            }
        }
    }
    out
}

struct Ctx<'a> {
    cur: &'a Plane,
    cdef: &'a Plane,
    plane_end_x: i32,
    plane_end_y: i32,
    stripe_start_y: i32,
    stripe_end_y: i32,
}

impl Ctx<'_> {
    /// The row the get source sample process reads for row y.
    fn source_row(&self, y: i32) -> &[u16] {
        let y = y.min(self.plane_end_y).max(0);
        if y < self.stripe_start_y {
            self.cur.row((self.stripe_start_y - 2).max(y) as usize)
        } else if y > self.stripe_end_y {
            self.cur.row((self.stripe_end_y + 2).min(y) as usize)
        } else {
            self.cdef.row(y as usize)
        }
    }
}

/// Source samples around a region, from get_source_sample: `B` samples of
/// border on every side, and columns to spare on the right (the AVX2
/// filters work 8 outputs at a time).
const B: usize = 3;

#[derive(Default)]
struct Window {
    data: Vec<u16>,
    stride: usize,
}

impl Window {
    fn fill(&mut self, ctx: &Ctx, x0: i32, y0: i32, w: usize, h: usize) {
        let cols = ((w + 7) & !7) + 7;
        self.stride = cols;
        self.data.resize(cols * (h + 2 * B), 0);
        let xs = x0 - B as i32;
        // Columns j with xs + j inside 0..=plane_end_x, the rest clamped.
        let lo = ((-xs).max(0) as usize).min(cols);
        let hi = ((ctx.plane_end_x - xs + 1).max(0) as usize).clamp(lo, cols);
        for i in 0..h + 2 * B {
            let src = ctx.source_row(y0 + i as i32 - B as i32);
            let row = &mut self.data[i * cols..(i + 1) * cols];
            row[..lo].fill(src[0]);
            row[lo..hi].copy_from_slice(&src[(xs + lo as i32) as usize..(xs + hi as i32) as usize]);
            row[hi..].fill(src[ctx.plane_end_x as usize]);
        }
    }

    /// Row y (relative to the region), from x = -B.
    #[inline]
    fn row(&self, y: isize) -> &[u16] {
        let i = (y + B as isize) as usize;
        &self.data[i * self.stride..(i + 1) * self.stride]
    }
}

/// Buffers a restoration job reuses from unit to unit.
#[derive(Default)]
struct Scratch {
    win: Window,
    inter: Vec<i32>,
    inter16: Vec<i16>,
    hs: Vec<i32>,
    hq: Vec<i32>,
    aa: Vec<i32>,
    bb: Vec<i32>,
    flt: [Vec<i32>; 2],
}

/// The loop restoration process: from UpscaledCurrFrame and
/// UpscaledCdefFrame, makes LrFrame.
///
/// The specification filters 4x4 blocks (in luma units); a block's stripe
/// and restoration unit follow from its position, and the result is the
/// same when larger regions that share both are filtered at once, so this
/// filters each (stripe, unit) region in one go.
pub fn loop_restoration(
    seq: &SequenceHeader,
    fh: &FrameHeader,
    f: &FrameState,
    cur: &FrameBuf,
    cdef: &FrameBuf,
    mut out: FrameBuf,
    pool: Option<&dyn crate::Pool>,
) -> FrameBuf {
    // out: a copy of the CDEF output (samples in no restoration unit keep
    // their values).
    let stripes = (fh.frame_height + 8).div_ceil(64);
    let shared = crate::par::Shared::new(&mut out);
    let job = |job: usize| {
        let plane = job / stripes;
        let stripe_num = job % stripes;
        if fh.frame_restoration_type[plane] == RESTORE_NONE as u8 {
            return;
        }
        // SAFETY: each job writes the samples of its own stripe of a plane.
        let out = unsafe { shared.get() };
        let (sub_x, sub_y) = if plane > 0 { (seq.subsampling_x, seq.subsampling_y) } else { (0, 0) };
        let unit_size = fh.loop_restoration_size[plane];
        let lr = &f.lr[plane];
        let plane_end_x = round2(fh.upscaled_width as i64, sub_x as u32) as i32 - 1;
        let plane_end_y = round2(fh.frame_height as i64, sub_y as u32) as i32 - 1;
        // Stripes: 64 luma rows, offset 8 upwards.
        let stripe_start_y = (-8 + stripe_num as i32 * 64) >> sub_y;
        let stripe_end_y = stripe_start_y + (64 >> sub_y) - 1;
        if stripe_start_y > plane_end_y {
            return;
        }
        let y0 = stripe_start_y.max(0);
        let y1 = stripe_end_y.min(plane_end_y);
        // The unit row of the stripe's first 4x4 block row.
        let row = ((y0 as usize) << sub_y) >> MI_SIZE_LOG2;
        let unit_row = (lr.unit_rows - 1).min(((row * MI_SIZE + 8) >> sub_y) / unit_size);
        let ctx = Ctx { cur: &cur.planes[plane], cdef: &cdef.planes[plane], plane_end_x, plane_end_y, stripe_start_y, stripe_end_y };
        let mut s = Scratch::default();
        for unit_col in 0..lr.unit_cols {
            let x0 = (unit_col * unit_size) as i32;
            let x1 = if unit_col + 1 == lr.unit_cols { plane_end_x } else { ((unit_col + 1) * unit_size) as i32 - 1 };
            if x0 > x1 {
                continue;
            }
            let idx = unit_row * lr.unit_cols + unit_col;
            let w = (x1 - x0 + 1) as usize;
            let h = (y1 - y0 + 1) as usize;
            match lr.lr_type[idx] as usize {
                RESTORE_WIENER => {
                    s.win.fill(&ctx, x0, y0, w, h);
                    wiener(seq, f.avx2, &mut s, &mut out.planes[plane], &lr.wiener[idx], x0 as usize, y0 as usize, w, h);
                }
                RESTORE_SGRPROJ => {
                    s.win.fill(&ctx, x0, y0, w, h);
                    self_guided(seq, &mut s, &mut out.planes[plane], lr.sgr_set[idx] as usize, lr.sgr_xqd[idx], x0 as usize, y0 as usize, w, h);
                }
                _ => {}
            }
        }
    };
    crate::par::run(pool, seq.num_planes * stripes, &job);
    out
}

#[allow(clippy::too_many_arguments)]
fn wiener(seq: &SequenceHeader, avx2: bool, s: &mut Scratch, out: &mut Plane, coeffs: &[[i32; 3]; 2], x: usize, y: usize, w: usize, h: usize) {
    let bd = seq.bit_depth as i32;
    let round0 = if bd == 12 { 5 } else { 3 };
    let round1 = if bd == 12 { 9 } else { 11 };
    let filt = |c: &[i32; 3]| {
        let mut f = [0i32; 7];
        f[3] = 128;
        for i in 0..3 {
            f[i] = c[i];
            f[6 - i] = c[i];
            f[3] -= 2 * c[i];
        }
        f
    };
    let vfilter = filt(&coeffs[0]);
    let hfilter = filt(&coeffs[1]);
    let offset = 1i32 << (bd + FILTER_BITS as i32 - round0 - 1);
    let limit = (1i32 << (bd + 1 + FILTER_BITS as i32 - round0)) - 1;
    let max = (1i32 << bd) - 1;
    let win = &s.win;
    let w8 = (w + 7) & !7;
    if avx2 && x + w8 <= out.stride {
        // Whole groups of 8: past the last unit's end are only columns
        // outside the picture (allocated, never shown or referenced).
        let taps = |f: &[i32; 7]| {
            let mut t = [0i16; 8];
            for k in 0..7 {
                t[k] = f[k] as i16;
            }
            t
        };
        let (hf, vf) = (taps(&hfilter), taps(&vfilter));
        s.inter16.resize(w8 * (h + 6), 0);
        let ostride = out.stride;
        assert!(win.data.len() >= win.stride * (h + 6) && win.stride >= w8 + 7);
        assert!((y + h - 1) * ostride + x + w8 <= out.data.len());
        // SAFETY: AVX2 is available (f.avx2); the window has h + 6 rows of
        // at least w8 + 7 samples, the intermediate (h + 6) * w8 and the
        // picture h rows of w8 from (x, y) (all checked above).
        unsafe {
            simd::wiener_h(
                win.data.as_ptr(),
                win.stride as isize,
                s.inter16.as_mut_ptr(),
                w8 as isize,
                w8,
                h + 6,
                hf.as_ptr(),
                round0 as u64,
                -offset as i64,
                (limit - offset) as i64,
            );
            simd::wiener_v(
                s.inter16.as_ptr(),
                w8 as isize,
                out.data[y * ostride + x..].as_mut_ptr(),
                ostride as isize,
                w8,
                h,
                vf.as_ptr(),
                round1 as u64,
                max as u64,
            );
        }
        return;
    }
    s.inter.resize((h + 6) * w, 0);
    let inter = &mut s.inter;
    for r in 0..h + 6 {
        let src = win.row(r as isize - 3);
        for c in 0..w {
            let mut sum = 0;
            for (t, &k) in hfilter.iter().enumerate() {
                sum += k * src[c + t] as i32;
            }
            let v = round2(sum as i64, round0 as u32) as i32;
            inter[r * w + c] = v.clamp(-offset, limit - offset);
        }
    }
    for r in 0..h {
        let orow = out.row_mut(y + r);
        for c in 0..w {
            let mut sum = 0;
            for (t, &k) in vfilter.iter().enumerate() {
                sum += k * inter[(r + t) * w + c];
            }
            let v = round2(sum as i64, round1 as u32) as i32;
            orow[x + c] = v.clamp(0, max) as u16;
        }
    }
}

/// ((z << SGRPROJ_SGR_BITS) + z / 2) / (z + 1) for z in 1..255, and 1 for
/// z = 0 (the box filter's a2).
static SGR_X_BY_X: [i32; 256] = {
    let mut t = [0i32; 256];
    t[0] = 1;
    let mut z = 1;
    while z < 256 {
        t[z] = (((z << SGRPROJ_SGR_BITS) + z / 2) / (z + 1)) as i32;
        z += 1;
    }
    t
};

/// The box filter process for a region: F, `w` x `h` (rows of `w`).
#[allow(clippy::too_many_arguments)]
fn box_filter(bd: u32, win: &Window, hs: &mut Vec<i32>, hq: &mut Vec<i32>, aa: &mut Vec<i32>, bb: &mut Vec<i32>, w: usize, h: usize, set: usize, pass: usize, f: &mut [i32]) {
    let r = Sgr_Params[set][pass * 2] as usize;
    if r == 0 {
        return;
    }
    let eps = Sgr_Params[set][pass * 2 + 1] as i64;
    let n = ((2 * r + 1) * (2 * r + 1)) as i64;
    let n2e = n * n * eps;
    let s = ((1i64 << SGRPROJ_MTABLE_BITS) + n2e / 2) / n2e;
    let one_over_n = ((1i64 << SGRPROJ_RECIP_BITS) + n / 2) / n;
    // A and B for i in -1..h+1, j in -1..w+1 (stored from index 0).
    let aw = w + 2;
    let ah = h + 2;
    // Horizontal sums of c and c*c over 2r+1 samples, for the rows needed
    // (at most 25 * 4095 * 4095 summed: they fit 32 bits).
    let rows = ah + 2 * r;
    hs.resize(rows * aw, 0);
    hq.resize(rows * aw, 0);
    for yy in 0..rows {
        let src = win.row(yy as isize - 1 - r as isize);
        // Column jj covers x = jj - 1 - r ..= jj - 1 + r, src[x + B].
        let first = B - 1 - r;
        for jj in 0..aw {
            let mut b = 0i32;
            let mut a = 0i32;
            for &c in &src[first + jj..first + jj + 2 * r + 1] {
                let c = c as i32;
                b += c;
                a += c * c;
            }
            hs[yy * aw + jj] = b;
            hq[yy * aw + jj] = a;
        }
    }
    aa.resize(ah * aw, 0);
    bb.resize(ah * aw, 0);
    // The radius-2 pass only reads A and B on every other row (the even
    // ones here).
    let step = if pass == 0 { 2 } else { 1 };
    for ii in (0..ah).step_by(step) {
        for jj in 0..aw {
            let mut a = 0i32;
            let mut b = 0i32;
            for dy in 0..2 * r + 1 {
                a += hq[(ii + dy) * aw + jj];
                b += hs[(ii + dy) * aw + jj];
            }
            let a = round2(a as i64, 2 * (bd - 8));
            let d = round2(b as i64, bd - 8);
            let p = (a * n - d * d).max(0);
            let z = round2(p * s, SGRPROJ_MTABLE_BITS as u32);
            let a2 = if z >= 255 { 256 } else { SGR_X_BY_X[z as usize] as i64 };
            let b2 = ((1i64 << SGRPROJ_SGR_BITS) - a2) * b as i64 * one_over_n;
            aa[ii * aw + jj] = a2 as i32;
            bb[ii * aw + jj] = round2(b2, SGRPROJ_RECIP_BITS as u32) as i32;
        }
    }
    for i in 0..h {
        // Rows i, i + 1 and i + 2 of A and B are dy = -1, 0 and 1.
        let (r0, r1, r2) = (i * aw, (i + 1) * aw, (i + 2) * aw);
        let src = win.row(i as isize);
        let (shift, odd) = if pass == 0 && (i & 1) != 0 { (4, true) } else { (5, false) };
        for j in 0..w {
            let weigh = |t: &[i32]| -> i64 {
                if pass == 0 {
                    if odd {
                        // Only row i + 1 (dy = 0) is odd: 5, 6, 5.
                        5 * (t[r1 + j] + t[r1 + j + 2]) as i64 + 6 * t[r1 + j + 1] as i64
                    } else {
                        5 * (t[r0 + j] + t[r0 + j + 2] + t[r2 + j] + t[r2 + j + 2]) as i64
                            + 6 * (t[r0 + j + 1] + t[r2 + j + 1]) as i64
                    }
                } else {
                    3 * (t[r0 + j] + t[r0 + j + 2] + t[r2 + j] + t[r2 + j + 2]) as i64
                        + 4 * (t[r0 + j + 1] + t[r1 + j] + t[r1 + j + 1] + t[r1 + j + 2] + t[r2 + j + 1]) as i64
                }
            };
            let a = weigh(aa);
            let b = weigh(bb);
            let v = a * src[j + B] as i64 + b;
            f[i * w + j] = round2(v, SGRPROJ_SGR_BITS as u32 + shift - SGRPROJ_RST_BITS as u32) as i32;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn self_guided(seq: &SequenceHeader, s: &mut Scratch, out: &mut Plane, set: usize, xqd: [i32; 2], x: usize, y: usize, w: usize, h: usize) {
    let bd = seq.bit_depth;
    let Scratch { win, hs, hq, aa, bb, flt, .. } = s;
    let [flt0, flt1] = flt;
    flt0.resize(w * h, 0);
    flt1.resize(w * h, 0);
    box_filter(bd, win, hs, hq, aa, bb, w, h, set, 0, flt0);
    box_filter(bd, win, hs, hq, aa, bb, w, h, set, 1, flt1);
    let w0 = xqd[0] as i64;
    let w1 = xqd[1] as i64;
    let w2 = (1i64 << SGRPROJ_PRJ_BITS) - w0 - w1;
    let r0 = Sgr_Params[set][0];
    let r1 = Sgr_Params[set][2];
    let max = (1i64 << bd) - 1;
    for i in 0..h {
        let orow = out.row_mut(y + i);
        let src = win.row(i as isize);
        for j in 0..w {
            let u = (src[j + B] as i64) << SGRPROJ_RST_BITS;
            let mut v = w1 * u;
            v += if r0 != 0 { w0 * flt0[i * w + j] as i64 } else { w0 * u };
            v += if r1 != 0 { w2 * flt1[i * w + j] as i64 } else { w2 * u };
            let s = round2(v, (SGRPROJ_RST_BITS + SGRPROJ_PRJ_BITS) as u32);
            orow[x + j] = s.clamp(0, max) as u16;
        }
    }
}
