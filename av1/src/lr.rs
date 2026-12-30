//! Super-resolution upscaling (section 7.16) and loop restoration: the
//! Wiener and self-guided filters (section 7.17).

use crate::frame::{FrameBuf, FrameState, Plane};
use crate::header::{FrameHeader, SequenceHeader};
use crate::tables::*;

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
    /// The get source sample process.
    #[inline]
    fn get(&self, x: i32, y: i32) -> i32 {
        let x = x.min(self.plane_end_x).max(0) as usize;
        let y = y.min(self.plane_end_y).max(0);
        if y < self.stripe_start_y {
            let y = (self.stripe_start_y - 2).max(y) as usize;
            self.cur.get(x, y) as i32
        } else if y > self.stripe_end_y {
            let y = (self.stripe_end_y + 2).min(y) as usize;
            self.cur.get(x, y) as i32
        } else {
            self.cdef.get(x, y as usize) as i32
        }
    }
}

/// Source samples around a region, from get_source_sample: `B` samples of
/// border on every side.
const B: usize = 3;

struct Window {
    data: alloc::vec::Vec<i32>,
    stride: usize,
}

impl Window {
    fn new(ctx: &Ctx, x0: i32, y0: i32, w: usize, h: usize) -> Window {
        let stride = w + 2 * B;
        let mut data = alloc::vec![0; stride * (h + 2 * B)];
        for i in 0..h + 2 * B {
            for j in 0..stride {
                data[i * stride + j] = ctx.get(x0 + j as i32 - B as i32, y0 + i as i32 - B as i32);
            }
        }
        Window { data, stride }
    }

    /// The source sample at (x, y) relative to the region's corner.
    #[inline]
    fn at(&self, x: isize, y: isize) -> i32 {
        self.data[((y + B as isize) as usize) * self.stride + (x + B as isize) as usize]
    }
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
    cdef: FrameBuf,
    pool: Option<&dyn crate::Pool>,
) -> FrameBuf {
    if !fh.uses_lr {
        return cdef;
    }
    let mut out = cdef.clone();
    let stripes = (fh.frame_height + 8).div_ceil(64);
    let shared = crate::par::Shared::new(&mut out);
    let cdef = &cdef;
    let job = |job: usize| {
        let plane = job / stripes;
        let only_stripe = job % stripes;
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
        let stripe_num = only_stripe;
        {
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
                        let win = Window::new(&ctx, x0, y0, w, h);
                        wiener(seq, &win, &mut out.planes[plane], &lr.wiener[idx], x0 as usize, y0 as usize, w, h);
                    }
                    RESTORE_SGRPROJ => {
                        let win = Window::new(&ctx, x0, y0, w, h);
                        self_guided(seq, &win, &mut out.planes[plane], lr.sgr_set[idx] as usize, lr.sgr_xqd[idx], x0 as usize, y0 as usize, w, h);
                    }
                    _ => {}
                }
            }
        }
    };
    crate::par::run(pool, seq.num_planes * stripes, &job);
    out
}

#[allow(clippy::too_many_arguments)]
fn wiener(seq: &SequenceHeader, win: &Window, out: &mut Plane, coeffs: &[[i32; 3]; 2], x: usize, y: usize, w: usize, h: usize) {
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
    let mut inter = alloc::vec![0i32; (h + 6) * w];
    for r in 0..h + 6 {
        for c in 0..w {
            let mut s = 0;
            for (t, &k) in hfilter.iter().enumerate() {
                s += k * win.at(c as isize + t as isize - 3, r as isize - 3);
            }
            let v = round2(s as i64, round0 as u32) as i32;
            inter[r * w + c] = v.clamp(-offset, limit - offset);
        }
    }
    let max = (1i32 << bd) - 1;
    for r in 0..h {
        let orow = out.row_mut(y + r);
        for c in 0..w {
            let mut s = 0;
            for (t, &k) in vfilter.iter().enumerate() {
                s += k * inter[(r + t) * w + c];
            }
            let v = round2(s as i64, round1 as u32) as i32;
            orow[x + c] = v.clamp(0, max) as u16;
        }
    }
}

/// The box filter process for a region: F, `w` x `h` (rows of `w`).
fn box_filter(seq: &SequenceHeader, win: &Window, w: usize, h: usize, set: usize, pass: usize, f: &mut [i32]) {
    let r = Sgr_Params[set][pass * 2] as isize;
    if r == 0 {
        return;
    }
    let eps = Sgr_Params[set][pass * 2 + 1] as i64;
    let bd = seq.bit_depth;
    let n = ((2 * r + 1) * (2 * r + 1)) as i64;
    let n2e = n * n * eps;
    let s = ((1i64 << SGRPROJ_MTABLE_BITS) + n2e / 2) / n2e;
    let one_over_n = ((1i64 << SGRPROJ_RECIP_BITS) + n / 2) / n;
    // A and B for i in -1..h+1, j in -1..w+1 (stored from index 0).
    let aw = w + 2;
    let ah = h + 2;
    // Horizontal sums of c and c*c over 2r+1 samples, for the rows needed.
    let rows = ah + 2 * r as usize;
    let mut hs = alloc::vec![0i64; rows * aw];
    let mut hq = alloc::vec![0i64; rows * aw];
    for yy in 0..rows {
        let y = yy as isize - 1 - r;
        for jj in 0..aw {
            let j = jj as isize - 1;
            let mut b = 0i64;
            let mut a = 0i64;
            for dx in -r..=r {
                let c = win.at(j + dx, y) as i64;
                a += c * c;
                b += c;
            }
            hs[yy * aw + jj] = b;
            hq[yy * aw + jj] = a;
        }
    }
    let mut aa = alloc::vec![0i64; ah * aw];
    let mut bb = alloc::vec![0i64; ah * aw];
    for ii in 0..ah {
        for jj in 0..aw {
            let mut a = 0i64;
            let mut b = 0i64;
            for dy in 0..(2 * r + 1) as usize {
                a += hq[(ii + dy) * aw + jj];
                b += hs[(ii + dy) * aw + jj];
            }
            a = round2(a, 2 * (bd - 8));
            let d = round2(b, bd - 8);
            let p = (a * n - d * d).max(0);
            let z = round2(p * s, SGRPROJ_MTABLE_BITS as u32);
            let a2 = if z >= 255 {
                256
            } else if z == 0 {
                1
            } else {
                ((z << SGRPROJ_SGR_BITS) + (z / 2)) / (z + 1)
            };
            let b2 = ((1i64 << SGRPROJ_SGR_BITS) - a2) * b * one_over_n;
            aa[ii * aw + jj] = a2;
            bb[ii * aw + jj] = round2(b2, SGRPROJ_RECIP_BITS as u32);
        }
    }
    for i in 0..h {
        let shift = if pass == 0 && (i & 1) != 0 { 4 } else { 5 };
        for j in 0..w {
            let mut a = 0i64;
            let mut b = 0i64;
            for dy in -1..=1isize {
                for dx in -1..=1isize {
                    let weight = if pass == 0 {
                        if ((i as isize + dy) & 1) != 0 {
                            if dx == 0 { 6 } else { 5 }
                        } else {
                            0
                        }
                    } else if dx == 0 || dy == 0 {
                        4
                    } else {
                        3
                    };
                    let k = ((i as isize + dy + 1) as usize) * aw + (j as isize + dx + 1) as usize;
                    a += weight * aa[k];
                    b += weight * bb[k];
                }
            }
            let v = a * win.at(j as isize, i as isize) as i64 + b;
            f[i * w + j] = round2(v, SGRPROJ_SGR_BITS as u32 + shift - SGRPROJ_RST_BITS as u32) as i32;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn self_guided(seq: &SequenceHeader, win: &Window, out: &mut Plane, set: usize, xqd: [i32; 2], x: usize, y: usize, w: usize, h: usize) {
    let mut flt0 = alloc::vec![0i32; w * h];
    let mut flt1 = alloc::vec![0i32; w * h];
    box_filter(seq, win, w, h, set, 0, &mut flt0);
    box_filter(seq, win, w, h, set, 1, &mut flt1);
    let w0 = xqd[0] as i64;
    let w1 = xqd[1] as i64;
    let w2 = (1i64 << SGRPROJ_PRJ_BITS) - w0 - w1;
    let r0 = Sgr_Params[set][0];
    let r1 = Sgr_Params[set][2];
    let max = (1i64 << seq.bit_depth) - 1;
    for i in 0..h {
        let orow = out.row_mut(y + i);
        for j in 0..w {
            let u = (win.at(j as isize, i as isize) as i64) << SGRPROJ_RST_BITS;
            let mut v = w1 * u;
            v += if r0 != 0 { w0 * flt0[i * w + j] as i64 } else { w0 * u };
            v += if r1 != 0 { w2 * flt1[i * w + j] as i64 } else { w2 * u };
            let s = round2(v, (SGRPROJ_RST_BITS + SGRPROJ_PRJ_BITS) as u32);
            orow[x + j] = s.clamp(0, max) as u16;
        }
    }
}
