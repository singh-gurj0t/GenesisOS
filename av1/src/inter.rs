//! Inter prediction (section 7.11.3): motion vector scaling, the 8-tap
//! sub-pixel filters, warped motion (local and global), compound
//! prediction (average, distance weights, wedge and difference masks),
//! inter-intra, and overlapped block motion compensation.

use crate::decode::{block_height, block_width, TileDec, INTRA};
use crate::frame::{Mv, Plane};
use crate::header::get_relative_dist;
use crate::simd;
use crate::tables::*;
use alloc::vec;
use alloc::vec::Vec;

pub struct InterScratch {
    pub preds: [Vec<i32>; 2],
    pub mask: Vec<u8>,
    pub inter: Vec<i32>,
    /// The AVX2 filters' 16-bit intermediate.
    pub inter16: Vec<i16>,
    pub obmc: Vec<i32>,
}

impl InterScratch {
    /// No buffers (a placeholder while the real ones are borrowed).
    fn empty() -> InterScratch {
        InterScratch { preds: [Vec::new(), Vec::new()], mask: Vec::new(), inter: Vec::new(), inter16: Vec::new(), obmc: Vec::new() }
    }
}

impl Default for InterScratch {
    fn default() -> Self {
        InterScratch {
            preds: [vec![0; 128 * 128], vec![0; 128 * 128]],
            mask: vec![0; 128 * 128],
            inter: vec![0; 300 * 128],
            inter16: vec![0; (128 + 7) * 128],
            obmc: vec![0; 128 * 128],
        }
    }
}

/// The AVX2 horizontal pass for `n` rows of `w` (4 or a multiple of 8):
/// `src` points 3 samples left of the first output's position.
///
/// # Safety
/// AVX2 must be available; each row reads w + 7 samples, and `dst` has
/// n rows of w.
#[allow(clippy::too_many_arguments)]
unsafe fn h_pass(src: *const u16, stride: isize, dst: *mut i16, w: usize, n: usize, int_x: bool, filt: *const i16, shift: u64) {
    // SAFETY: as the caller promises.
    unsafe {
        match (w == 4, int_x) {
            (true, true) => simd::mc_h1_w4(src.add(3), stride, dst, n, shift),
            (true, false) => simd::mc_h8_w4(src, stride, dst, n, filt, shift),
            (false, true) => simd::mc_h1(src.add(3), stride, dst, w as isize, w, n, shift),
            (false, false) => simd::mc_h8(src, stride, dst, w as isize, w, n, filt, shift),
        }
    }
}

/// The picture area for a block's `h` rows of `w` at (x, y): its stride
/// and first sample, checked to be inside the plane.
fn block_dst(p: &mut Plane, x: usize, y: usize, w: usize, h: usize) -> (usize, *mut u16) {
    let stride = p.stride;
    assert!(h > 0 && x + w <= stride && (y + h - 1) * stride + x + w <= p.data.len());
    (stride, p.data[y * stride + x..].as_mut_ptr())
}

#[inline]
fn round2(x: i64, n: u32) -> i64 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

#[inline]
fn round2signed(x: i64, n: u32) -> i64 {
    if x >= 0 { round2(x, n) } else { -round2(-x, n) }
}

#[inline]
fn round2signed128(x: i128, n: u32) -> i128 {
    let r = |x: i128| if n == 0 { x } else { (x + (1i128 << (n - 1))) >> n };
    if x >= 0 { r(x) } else { -r(-x) }
}

/// MasterMask[ dir ][ i ][ j ] of the wedge mask process, built at compile
/// time from the specification's 1-D tables.
static MASTER_MASK: [[[u8; 64]; 64]; 6] = master_mask();

const fn clip_mm(v: isize) -> usize {
    if v < 0 {
        0
    } else if v > (MASK_MASTER_SIZE - 1) as isize {
        MASK_MASTER_SIZE - 1
    } else {
        v as usize
    }
}

const fn master_mask() -> [[[u8; 64]; 64]; 6] {
    let mut m = [[[0u8; 64]; 64]; 6];
    let w = MASK_MASTER_SIZE;
    let h = MASK_MASTER_SIZE;
    let mut j = 0;
    while j < w {
        let mut shift = (MASK_MASTER_SIZE / 4) as isize;
        let mut i = 0;
        while i < h {
            m[WEDGE_OBLIQUE63][i][j] = Wedge_Master_Oblique_Even[clip_mm(j as isize - shift)];
            shift -= 1;
            m[WEDGE_OBLIQUE63][i + 1][j] = Wedge_Master_Oblique_Odd[clip_mm(j as isize - shift)];
            m[WEDGE_VERTICAL][i][j] = Wedge_Master_Vertical[j];
            m[WEDGE_VERTICAL][i + 1][j] = Wedge_Master_Vertical[j];
            i += 2;
        }
        j += 1;
    }
    let mut i = 0;
    while i < h {
        let mut j = 0;
        while j < w {
            let msk = m[WEDGE_OBLIQUE63][i][j];
            m[WEDGE_OBLIQUE27][j][i] = msk;
            m[WEDGE_OBLIQUE117][i][w - 1 - j] = 64 - msk;
            m[WEDGE_OBLIQUE153][w - 1 - j][i] = 64 - msk;
            m[WEDGE_HORIZONTAL][j][i] = m[WEDGE_VERTICAL][i][j];
            j += 1;
        }
        i += 1;
    }
    m
}

fn block_shape(bsize: usize) -> usize {
    let w4 = Num_4x4_Blocks_Wide[bsize];
    let h4 = Num_4x4_Blocks_High[bsize];
    if h4 > w4 {
        0
    } else if h4 < w4 {
        1
    } else {
        2
    }
}

/// WedgeMasks[ bsize ][ sign ][ wedge ][ i ][ j ].
fn wedge_mask(bsize: usize, sign: usize, wedge: usize, i: usize, j: usize) -> u8 {
    let w = block_width(bsize);
    let h = block_height(bsize);
    let cb = &Wedge_Codebook[block_shape(bsize)][wedge];
    let dir = cb[0] as usize;
    let xoff = MASK_MASTER_SIZE / 2 - ((cb[1] as usize * w) >> 3);
    let yoff = MASK_MASTER_SIZE / 2 - ((cb[2] as usize * h) >> 3);
    let mm = &MASTER_MASK[dir];
    let mut sum = 0usize;
    for k in 0..w {
        sum += mm[yoff][xoff + k] as usize;
    }
    for k in 1..h {
        sum += mm[yoff + k][xoff] as usize;
    }
    let avg = (sum + (w + h - 1) / 2) / (w + h - 1);
    let flip_sign = (avg < 32) as usize;
    let v = mm[yoff + i][xoff + j];
    if sign == flip_sign { v } else { 64 - v }
}

/// The resolve divisor process: (divShift, divFactor).
fn resolve_divisor(d: i64) -> (i32, i64) {
    let n = (d.unsigned_abs()).ilog2() as i32;
    let e = d.abs() - (1i64 << n);
    let f = if n > DIV_LUT_BITS as i32 {
        round2(e, (n - DIV_LUT_BITS as i32) as u32)
    } else {
        e << (DIV_LUT_BITS as i32 - n)
    };
    let div_shift = n + DIV_LUT_PREC_BITS as i32;
    let div_factor = if d < 0 { -(Div_Lut[f as usize] as i64) } else { Div_Lut[f as usize] as i64 };
    (div_shift, div_factor)
}

/// The setup shear process: (warpValid, alpha, beta, gamma, delta).
fn setup_shear(p: &[i32; 6]) -> (bool, i32, i32, i32, i32) {
    let alpha0 = (p[2] as i64 - (1 << WARPEDMODEL_PREC_BITS)).clamp(-32768, 32767);
    let beta0 = (p[3] as i64).clamp(-32768, 32767);
    let (div_shift, div_factor) = resolve_divisor(p[2] as i64);
    let v = (p[4] as i64) << WARPEDMODEL_PREC_BITS;
    let gamma0 = round2signed128(v as i128 * div_factor as i128, div_shift as u32).clamp(-32768, 32767) as i64;
    let w = p[3] as i64 * p[4] as i64;
    let delta0 = (p[5] as i64 - round2signed128(w as i128 * div_factor as i128, div_shift as u32) as i64 - (1 << WARPEDMODEL_PREC_BITS))
        .clamp(-32768, 32767);
    let rb = WARP_PARAM_REDUCE_BITS as u32;
    let alpha = (round2signed(alpha0, rb) << rb) as i32;
    let beta = (round2signed(beta0, rb) << rb) as i32;
    let gamma = (round2signed(gamma0, rb) << rb) as i32;
    let delta = (round2signed(delta0, rb) << rb) as i32;
    let valid = !(4 * alpha.abs() + 7 * beta.abs() >= (1 << WARPEDMODEL_PREC_BITS)
        || 4 * gamma.abs() + 4 * delta.abs() >= (1 << WARPEDMODEL_PREC_BITS));
    (valid, alpha, beta, gamma, delta)
}

/// Reference picture geometry for prediction.
struct RefPic<'a> {
    plane: &'a Plane,
    upscaled_width: usize,
    frame_height: usize,
    /// Dimensions used for the motion vector scaling.
    scale_width: usize,
    scale_height: usize,
}

struct Rounding {
    round0: u32,
    round1: u32,
    post: u32,
}

fn rounding(bit_depth: u32, is_compound: bool) -> Rounding {
    let mut round0 = 3;
    let mut round1 = if is_compound { 7 } else { 11 };
    if bit_depth == 12 {
        round0 += 2;
        if !is_compound {
            round1 -= 2;
        }
    }
    Rounding { round0, round1, post: 2 * FILTER_BITS as u32 - (round0 + round1) }
}

impl TileDec<'_> {
    /// The motion vector scaling process: (startX, startY, stepX, stepY).
    fn scale_mv(&self, plane: usize, scale_w: usize, scale_h: usize, x: usize, y: usize, mv: Mv) -> (i64, i64, i64, i64) {
        let fw = self.fh.frame_width as i64;
        let fh = self.fh.frame_height as i64;
        let x_scale = (((scale_w as i64) << REF_SCALE_SHIFT) + fw / 2) / fw;
        let y_scale = (((scale_h as i64) << REF_SCALE_SHIFT) + fh / 2) / fh;
        let (sub_x, sub_y) = if plane > 0 { (self.seq.subsampling_x, self.seq.subsampling_y) } else { (0, 0) };
        let half = 1i64 << (SUBPEL_BITS - 1);
        let orig_x = ((x as i64) << SUBPEL_BITS) + ((2 * mv[1] as i64) >> sub_x) + half;
        let orig_y = ((y as i64) << SUBPEL_BITS) + ((2 * mv[0] as i64) >> sub_y) + half;
        let base_x = orig_x * x_scale - (half << REF_SCALE_SHIFT);
        let base_y = orig_y * y_scale - (half << REF_SCALE_SHIFT);
        let off = (1i64 << (SCALE_SUBPEL_BITS - SUBPEL_BITS)) / 2;
        let sh = (REF_SCALE_SHIFT + SUBPEL_BITS - SCALE_SUBPEL_BITS) as u32;
        let start_x = round2signed(base_x, sh) + off;
        let start_y = round2signed(base_y, sh) + off;
        let step_x = round2signed(x_scale, (REF_SCALE_SHIFT - SCALE_SUBPEL_BITS) as u32);
        let step_y = round2signed(y_scale, (REF_SCALE_SHIFT - SCALE_SUBPEL_BITS) as u32);
        (start_x, start_y, step_x, step_y)
    }

    /// The block inter prediction process, into `out` (rows of w).
    #[allow(clippy::too_many_arguments)]
    fn block_inter(
        &self,
        plane: usize,
        r: &RefPic,
        x: i64,
        y: i64,
        step_x: i64,
        step_y: i64,
        w: usize,
        h: usize,
        filters: [u8; 2],
        rnd: &Rounding,
        inter: &mut [i32],
        inter16: &mut [i16],
        out: &mut [i32],
    ) {
        let (sub_x, sub_y) = if plane > 0 { (self.seq.subsampling_x, self.seq.subsampling_y) } else { (0, 0) };
        let last_x = ((r.upscaled_width + sub_x) >> sub_x) as i64 - 1;
        let last_y = ((r.frame_height + sub_y) >> sub_y) as i64 - 1;
        let inter_h = ((((h as i64 - 1) * step_y + (1 << SCALE_SUBPEL_BITS) - 1) >> SCALE_SUBPEL_BITS) + 8) as usize;
        let small = |f: u8, n: usize| -> usize {
            let f = f as usize;
            if n <= 4 {
                if f == EIGHTTAP || f == EIGHTTAP_SHARP {
                    return 4;
                } else if f == EIGHTTAP_SMOOTH {
                    return 5;
                }
            }
            f
        };
        let fx = small(filters[1], w);
        let fy = small(filters[0], h);
        let p = r.plane;
        if step_x == 1 << SCALE_SUBPEL_BITS && step_y == 1 << SCALE_SUBPEL_BITS {
            // Unscaled: every row uses one filter phase, every column too.
            let filt_x = &Subpel_Filters[fx][((x >> 6) & SUBPEL_MASK as i64) as usize];
            let filt_y = &Subpel_Filters[fy][(((y & 1023) >> 6) & SUBPEL_MASK as i64) as usize];
            let x0 = (x >> 10) - 3;
            let y0 = (y >> 10) - 3;
            let inside_x = x0 >= 0 && x0 + w as i64 + 7 <= last_x + 1;
            let int_x = (x >> 6) & SUBPEL_MASK as i64 == 0;
            let int_y = ((y & 1023) >> 6) & SUBPEL_MASK as i64 == 0;
            let mut row_buf = [0u16; 128 + 8];
            if self.f.avx2 && (w % 8 == 0 || w == 4) {
                // A whole-sample vertical position needs only the h rows
                // the centre tap reads.
                let (first, rows) = if int_y { (3, h) } else { (0, h + 7) };
                let shift0 = rnd.round0 as u64;
                let stride = p.stride;
                let filt_x = filt_x.as_ptr();
                let top = y0 + first;
                assert!(inter16.len() >= rows * w && out.len() >= h * w);
                // SAFETY: AVX2 is available (f.avx2); the source rows are
                // clamped to the picture, and with inside_x each reads
                // x0..x0 + w + 7 <= last_x + 1 <= stride (otherwise the
                // edge-extended row_buf, w + 7 long); the intermediate has
                // rows * w and out h * w elements (checked above).
                unsafe {
                    if inside_x && top >= 0 && top + rows as i64 - 1 <= last_y {
                        let start = top as usize * stride + x0 as usize;
                        assert!(start + (rows - 1) * stride + w + 7 <= p.data.len());
                        let src = p.data[start..].as_ptr();
                        h_pass(src, stride as isize, inter16.as_mut_ptr(), w, rows, int_x, filt_x, shift0);
                    } else {
                        for row in 0..rows {
                            let ry = (top + row as i64).clamp(0, last_y) as usize;
                            let src = p.row(ry);
                            let s: &[u16] = if inside_x {
                                &src[x0 as usize..x0 as usize + w + 7]
                            } else {
                                for (k, v) in row_buf[..w + 7].iter_mut().enumerate() {
                                    *v = src[(x0 + k as i64).clamp(0, last_x) as usize];
                                }
                                &row_buf[..w + 7]
                            };
                            h_pass(s.as_ptr(), 0, inter16[row * w..].as_mut_ptr(), w, 1, int_x, filt_x, shift0);
                        }
                    }
                    let shift1 = rnd.round1 as u64;
                    if w == 4 {
                        if !int_y {
                            simd::mc_v8_w4(inter16.as_ptr(), out.as_mut_ptr(), h, filt_y.as_ptr(), shift1);
                        } else if h % 2 == 0 {
                            // Rows of 4, contiguous: as rows of 8.
                            simd::mc_v1(inter16.as_ptr(), 8, out.as_mut_ptr(), 8, 8, h / 2, shift1);
                        } else {
                            for (o, &v) in out[..h * 4].iter_mut().zip(&inter16[..h * 4]) {
                                *o = round2((v as i64) << 7, rnd.round1) as i32;
                            }
                        }
                    } else if int_y {
                        simd::mc_v1(inter16.as_ptr(), w as isize, out.as_mut_ptr(), w as isize, w, h, shift1);
                    } else {
                        simd::mc_v8(inter16.as_ptr(), w as isize, out.as_mut_ptr(), w as isize, w, h, filt_y.as_ptr(), shift1);
                    }
                }
                return;
            }
            for row in 0..inter_h {
                let ry = (y0 + row as i64).clamp(0, last_y) as usize;
                let src = p.row(ry);
                let s: &[u16] = if inside_x {
                    &src[x0 as usize..x0 as usize + w + 7]
                } else {
                    for (k, v) in row_buf[..w + 7].iter_mut().enumerate() {
                        *v = src[(x0 + k as i64).clamp(0, last_x) as usize];
                    }
                    &row_buf[..w + 7]
                };
                let out_row = &mut inter[row * w..row * w + w];
                if int_x {
                    // The filter is 128 at tap 3: exact as a shift.
                    for c in 0..w {
                        out_row[c] = round2((s[c + 3] as i64) << 7, rnd.round0) as i32;
                    }
                } else {
                    for c in 0..w {
                        let mut acc = 0i64;
                        for t in 0..8 {
                            acc += filt_x[t] as i64 * s[c + t] as i64;
                        }
                        out_row[c] = round2(acc, rnd.round0) as i32;
                    }
                }
            }
            for row in 0..h {
                let o = &mut out[row * w..row * w + w];
                if int_y {
                    let src = &inter[(row + 3) * w..(row + 3) * w + w];
                    for c in 0..w {
                        o[c] = round2((src[c] as i64) << 7, rnd.round1) as i32;
                    }
                } else {
                    for c in 0..w {
                        let mut acc = 0i64;
                        for t in 0..8 {
                            acc += filt_y[t] as i64 * inter[(row + t) * w + c] as i64;
                        }
                        o[c] = round2(acc, rnd.round1) as i32;
                    }
                }
            }
            return;
        }
        for row in 0..inter_h {
            let ry = ((y >> 10) + row as i64 - 3).clamp(0, last_y) as usize;
            let src = p.row(ry);
            for c in 0..w {
                let pp = x + step_x * c as i64;
                let filt = &Subpel_Filters[fx][((pp >> 6) & SUBPEL_MASK as i64) as usize];
                let mut s = 0i64;
                for t in 0..8 {
                    let rx = ((pp >> 10) + t as i64 - 3).clamp(0, last_x) as usize;
                    s += filt[t] as i64 * src[rx] as i64;
                }
                inter[row * w + c] = round2(s, rnd.round0) as i32;
            }
        }
        for row in 0..h {
            let pp = (y & 1023) + step_y * row as i64;
            let filt = &Subpel_Filters[fy][((pp >> 6) & SUBPEL_MASK as i64) as usize];
            let base = (pp >> 10) as usize;
            for c in 0..w {
                let mut s = 0i64;
                for t in 0..8 {
                    s += filt[t] as i64 * inter[(base + t) * w + c] as i64;
                }
                out[row * w + c] = round2(s, rnd.round1) as i32;
            }
        }
    }

    /// The block warp process for the 8x8 section (i8, j8), into `out`.
    #[allow(clippy::too_many_arguments)]
    fn block_warp(
        &self,
        plane: usize,
        r: &RefPic,
        warp: &[i32; 6],
        x: usize,
        y: usize,
        i8: usize,
        j8: usize,
        w: usize,
        h: usize,
        rnd: &Rounding,
        out: &mut [i32],
    ) {
        let (sub_x, sub_y) = if plane > 0 { (self.seq.subsampling_x, self.seq.subsampling_y) } else { (0, 0) };
        let last_x = ((r.upscaled_width + sub_x) >> sub_x) as i64 - 1;
        let last_y = ((r.frame_height + sub_y) >> sub_y) as i64 - 1;
        let src_x = ((x + j8 * 8 + 4) << sub_x) as i64;
        let src_y = ((y + i8 * 8 + 4) << sub_y) as i64;
        let dst_x = warp[2] as i64 * src_x + warp[3] as i64 * src_y + warp[0] as i64;
        let dst_y = warp[4] as i64 * src_x + warp[5] as i64 * src_y + warp[1] as i64;
        let (_, alpha, beta, gamma, delta) = setup_shear(warp);
        let x4 = dst_x >> sub_x;
        let y4 = dst_y >> sub_y;
        let ix4 = x4 >> WARPEDMODEL_PREC_BITS;
        let sx4 = x4 & ((1 << WARPEDMODEL_PREC_BITS) - 1);
        let iy4 = y4 >> WARPEDMODEL_PREC_BITS;
        let sy4 = y4 & ((1 << WARPEDMODEL_PREC_BITS) - 1);
        let mut inter = [[0i32; 8]; 15];
        let p = r.plane;
        for i1 in -7i64..8 {
            let ry = (iy4 + i1).clamp(0, last_y) as usize;
            let src = p.row(ry);
            for i2 in -4i64..4 {
                let sx = sx4 + alpha as i64 * i2 + beta as i64 * i1;
                let offs = (round2(sx, WARPEDDIFF_PREC_BITS as u32) + WARPEDPIXEL_PREC_SHIFTS as i64) as usize;
                let mut s = 0i64;
                for i3 in 0..8 {
                    let rx = (ix4 + i2 - 3 + i3).clamp(0, last_x) as usize;
                    s += Warped_Filters[offs][i3 as usize] as i64 * src[rx] as i64;
                }
                inter[(i1 + 7) as usize][(i2 + 4) as usize] = round2(s, rnd.round0) as i32;
            }
        }
        let i1_end = 4i64.min(h as i64 - i8 as i64 * 8 - 4);
        let i2_end = 4i64.min(w as i64 - j8 as i64 * 8 - 4);
        for i1 in -4..i1_end {
            for i2 in -4..i2_end {
                let sy = sy4 + gamma as i64 * i2 + delta as i64 * i1;
                let offs = (round2(sy, WARPEDDIFF_PREC_BITS as u32) + WARPEDPIXEL_PREC_SHIFTS as i64) as usize;
                let mut s = 0i64;
                for i3 in 0..8i64 {
                    s += Warped_Filters[offs][i3 as usize] as i64 * inter[(i1 + i3 + 4) as usize][(i2 + 4) as usize] as i64;
                }
                let oy = (i8 as i64 * 8 + i1 + 4) as usize;
                let ox = (j8 as i64 * 8 + i2 + 4) as usize;
                out[oy * w + ox] = round2(s, rnd.round1) as i32;
            }
        }
    }

    /// The warp estimation process: sets LocalWarpParams and LocalValid.
    fn warp_estimation(&mut self) {
        let mut a = [[0i64; 2]; 2];
        let mut bx = [0i64; 2];
        let mut by = [0i64; 2];
        let w4 = Num_4x4_Blocks_Wide[self.b.mi_size] as i64;
        let h4 = Num_4x4_Blocks_High[self.b.mi_size] as i64;
        let mid_y = self.b.mi_row as i64 * 4 + h4 * 2 - 1;
        let mid_x = self.b.mi_col as i64 * 4 + w4 * 2 - 1;
        let suy = mid_y * 8;
        let sux = mid_x * 8;
        let duy = suy + self.b.mv[0][0] as i64;
        let dux = sux + self.b.mv[0][1] as i64;
        let ls = |a: i64, b: i64| ((a * b) >> 2) + (a + b);
        for i in 0..self.mvp.num_samples {
            let c = self.mvp.cand_list[i];
            let sy = c[0] as i64 - suy;
            let sx = c[1] as i64 - sux;
            let dy = c[2] as i64 - duy;
            let dx = c[3] as i64 - dux;
            if (sx - dx).abs() < LS_MV_MAX as i64 && (sy - dy).abs() < LS_MV_MAX as i64 {
                a[0][0] += ls(sx, sx) + 8;
                a[0][1] += ls(sx, sy) + 4;
                a[1][1] += ls(sy, sy) + 8;
                bx[0] += ls(sx, dx) + 8;
                bx[1] += ls(sy, dx) + 4;
                by[0] += ls(sx, dy) + 4;
                by[1] += ls(sy, dy) + 8;
            }
        }
        let det = a[0][0] * a[1][1] - a[0][1] * a[0][1];
        self.mvp.local_valid = det != 0;
        if det == 0 {
            return;
        }
        let (mut div_shift, mut div_factor) = resolve_divisor(det);
        div_shift -= WARPEDMODEL_PREC_BITS as i32;
        if div_shift < 0 {
            div_factor <<= -div_shift;
            div_shift = 0;
        }
        let nd_clamp = WARPEDMODEL_NONDIAGAFFINE_CLAMP as i128;
        let one = 1i128 << WARPEDMODEL_PREC_BITS;
        let nondiag = |v: i128| round2signed128(v * div_factor as i128, div_shift as u32).clamp(-nd_clamp + 1, nd_clamp - 1) as i64;
        let diag = |v: i128| round2signed128(v * div_factor as i128, div_shift as u32).clamp(one - nd_clamp + 1, one + nd_clamp - 1) as i64;
        let (a00, a01, a11) = (a[0][0] as i128, a[0][1] as i128, a[1][1] as i128);
        let mut p = [0i64; 6];
        p[2] = diag(a11 * bx[0] as i128 - a01 * bx[1] as i128);
        p[3] = nondiag(-a01 * bx[0] as i128 + a00 * bx[1] as i128);
        p[4] = nondiag(a11 * by[0] as i128 - a01 * by[1] as i128);
        p[5] = diag(-a01 * by[0] as i128 + a00 * by[1] as i128);
        let mvx = self.b.mv[0][1] as i64;
        let mvy = self.b.mv[0][0] as i64;
        let vx = mvx * (1 << (WARPEDMODEL_PREC_BITS - 3)) - (mid_x * (p[2] - (1 << WARPEDMODEL_PREC_BITS)) + mid_y * p[3]);
        let vy = mvy * (1 << (WARPEDMODEL_PREC_BITS - 3)) - (mid_x * p[4] + mid_y * (p[5] - (1 << WARPEDMODEL_PREC_BITS)));
        let tc = WARPEDMODEL_TRANS_CLAMP as i64;
        p[0] = vx.clamp(-tc, tc - 1);
        p[1] = vy.clamp(-tc, tc - 1);
        for i in 0..6 {
            self.mvp.local_warp_params[i] = p[i] as i32;
        }
    }

    fn ref_pic(&self, plane: usize, ref_frame: i8) -> RefPic<'_> {
        if self.b.use_intrabc {
            RefPic {
                plane: &self.f.cur.planes[plane],
                upscaled_width: self.fh.mi_cols * MI_SIZE,
                frame_height: self.fh.mi_rows * MI_SIZE,
                scale_width: self.fh.frame_width,
                scale_height: self.fh.frame_height,
            }
        } else {
            let slot = &self.refs[self.fh.ref_frame_idx[ref_frame as usize - LAST_FRAME]];
            let frame = slot.frame.as_ref().expect("reference frames are checked in the frame header");
            RefPic {
                plane: &frame.planes[plane.min(frame.planes.len() - 1)],
                upscaled_width: slot.upscaled_width,
                frame_height: slot.frame_height,
                scale_width: slot.upscaled_width,
                scale_height: slot.frame_height,
            }
        }
    }

    /// predict_inter( plane, x, y, w, h, candRow, candCol ).
    #[allow(clippy::too_many_arguments)]
    pub fn predict_inter(&mut self, plane: usize, x: usize, y: usize, w: usize, h: usize, cand_row: usize, cand_col: usize) {
        let cand = *self.mi(cand_row, cand_col);
        let is_compound = cand.ref_frame[1] > INTRA;
        let bd = self.seq.bit_depth;
        let rnd = rounding(bd, is_compound);
        if plane == 0 && self.b.motion_mode == LOCALWARP {
            self.warp_estimation();
            if self.mvp.local_valid {
                self.mvp.local_valid = setup_shear(&self.mvp.local_warp_params).0;
            }
        }
        let mut scratch = core::mem::replace(&mut self.scratch, InterScratch::empty());
        let global_mode = self.b.y_mode == GLOBALMV || self.b.y_mode == GLOBAL_GLOBALMV;
        for ref_list in 0..1 + is_compound as usize {
            let ref_frame = cand.ref_frame[ref_list];
            let global_valid = if global_mode && self.fh.gm_type[ref_frame as usize] > TRANSLATION as u8 {
                setup_shear(&self.fh.gm_params[ref_frame as usize]).0
            } else {
                false
            };
            let use_warp = if w < 8 || h < 8 || self.fh.force_integer_mv {
                0
            } else if self.b.motion_mode == LOCALWARP && self.mvp.local_valid {
                1
            } else if global_mode
                && self.fh.gm_type[ref_frame as usize] > TRANSLATION as u8
                && !self.is_scaled(ref_frame as usize)
                && global_valid
            {
                2
            } else {
                0
            };
            let mv = cand.mv[ref_list];
            let r = self.ref_pic(plane, ref_frame);
            let (pred, rest) = scratch.preds.split_at_mut(1);
            let out = if ref_list == 0 { &mut pred[0] } else { &mut rest[0] };
            if use_warp != 0 {
                let params = if use_warp == 1 { self.mvp.local_warp_params } else { self.fh.gm_params[ref_frame as usize] };
                for i8 in 0..=((h - 1) >> 3) {
                    for j8 in 0..=((w - 1) >> 3) {
                        self.block_warp(plane, &r, &params, x, y, i8, j8, w, h, &rnd, out);
                    }
                }
            } else {
                let (sx, sy, stx, sty) = self.scale_mv(plane, r.scale_width, r.scale_height, x, y, mv);
                self.block_inter(plane, &r, sx, sy, stx, sty, w, h, cand.interp_filter, &rnd, &mut scratch.inter, &mut scratch.inter16, out);
            }
        }
        let is_inter_intra = self.b.is_inter && self.b.ref_frame[1] == INTRA;
        let ct = self.b.compound_type;
        if ct == COMPOUND_WEDGE && plane == 0 {
            for i in 0..h {
                for j in 0..w {
                    scratch.mask[i * w + j] = wedge_mask(self.b.mi_size, self.b.wedge_sign, self.b.wedge_index, i, j);
                }
            }
        } else if ct == COMPOUND_INTRA {
            let size_scale = MAX_SB_SIZE / h.max(w);
            for i in 0..h {
                for j in 0..w {
                    scratch.mask[i * w + j] = match self.b.interintra_mode {
                        II_V_PRED => Ii_Weights_1d[i * size_scale],
                        II_H_PRED => Ii_Weights_1d[j * size_scale],
                        II_SMOOTH_PRED => Ii_Weights_1d[i.min(j) * size_scale],
                        _ => 32,
                    };
                }
            }
        } else if ct == COMPOUND_DIFFWTD && plane == 0 {
            for i in 0..h {
                for j in 0..w {
                    let diff = (scratch.preds[0][i * w + j] - scratch.preds[1][i * w + j]).abs() as i64;
                    let diff = round2(diff, (bd - 8) + rnd.post);
                    let m = (38 + diff / 16).clamp(0, 64) as u8;
                    scratch.mask[i * w + j] = if self.b.mask_type != 0 { 64 - m } else { m };
                }
            }
        }
        let max = (1i64 << bd) - 1;
        let fast = self.f.avx2 && (w % 8 == 0 || w == 4);
        if fast && !is_compound && !is_inter_intra {
            let p = &mut self.f.cur.planes[plane];
            let (stride, dst) = block_dst(p, x, y, w, h);
            let src = scratch.preds[0].as_ptr();
            // SAFETY: AVX2 is available; block_dst checked the h rows of w.
            unsafe {
                if w == 4 {
                    simd::put_w4(src, dst, stride as isize, h, max as u64);
                } else {
                    simd::put(src, dst, stride as isize, w, h, max as u64);
                }
            }
        } else if fast && ct == COMPOUND_AVERAGE {
            let p = &mut self.f.cur.planes[plane];
            let (stride, dst) = block_dst(p, x, y, w, h);
            let (a, b) = (scratch.preds[0].as_ptr(), scratch.preds[1].as_ptr());
            let shift = 1 + rnd.post as u64;
            // SAFETY: as above; both predictions have h rows of w.
            unsafe {
                if w == 4 {
                    simd::avg_w4(a, b, dst, stride as isize, h, shift, max as u64);
                } else {
                    simd::avg(a, b, dst, stride as isize, w, h, shift, max as u64);
                }
            }
        } else if !is_compound && !is_inter_intra {
            let p = &mut self.f.cur.planes[plane];
            for i in 0..h {
                let row = p.row_mut(y + i);
                for j in 0..w {
                    row[x + j] = (scratch.preds[0][i * w + j] as i64).clamp(0, max) as u16;
                }
            }
        } else if ct == COMPOUND_AVERAGE {
            let p = &mut self.f.cur.planes[plane];
            for i in 0..h {
                let row = p.row_mut(y + i);
                for j in 0..w {
                    let v = round2(scratch.preds[0][i * w + j] as i64 + scratch.preds[1][i * w + j] as i64, 1 + rnd.post);
                    row[x + j] = v.clamp(0, max) as u16;
                }
            }
        } else if self.f.avx2 && w % 4 == 0 && ct == COMPOUND_DISTANCE {
            let (fwd, bck) = self.distance_weights(cand_row, cand_col);
            let p = &mut self.f.cur.planes[plane];
            let (stride, dst) = block_dst(p, x, y, w, h);
            let weights = fwd as u32 as u64 | (bck as u32 as u64) << 32;
            // SAFETY: AVX2 is available; block_dst checked the h rows of w,
            // and both predictions have h rows of w. The weights add up to
            // 16, so the sums stay far inside 32 bits.
            unsafe {
                simd::dist(
                    scratch.preds[0].as_ptr(),
                    scratch.preds[1].as_ptr(),
                    dst,
                    stride as isize,
                    w,
                    h,
                    weights,
                    4 + rnd.post as u64,
                    max as u64,
                )
            };
        } else if ct == COMPOUND_DISTANCE {
            let (fwd, bck) = self.distance_weights(cand_row, cand_col);
            let p = &mut self.f.cur.planes[plane];
            for i in 0..h {
                let row = p.row_mut(y + i);
                for j in 0..w {
                    let v = round2(fwd * scratch.preds[0][i * w + j] as i64 + bck * scratch.preds[1][i * w + j] as i64, 4 + rnd.post);
                    row[x + j] = v.clamp(0, max) as u16;
                }
            }
        } else {
            self.mask_blend(&scratch, plane, x, y, w, h, &rnd);
        }
        self.scratch = scratch;
        if self.b.motion_mode == OBMC {
            self.overlapped_motion_compensation(plane, w, h);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mask_blend(&mut self, s: &InterScratch, plane: usize, dst_x: usize, dst_y: usize, w: usize, h: usize, rnd: &Rounding) {
        let (sub_x, sub_y) = if plane > 0 { (self.seq.subsampling_x, self.seq.subsampling_y) } else { (0, 0) };
        let max = (1i64 << self.seq.bit_depth) - 1;
        // The mask is for the luma block (rows of the luma width) unless it
        // was made for this plane (COMPOUND_INTRA).
        let own = (sub_x == 0 && sub_y == 0) || (self.b.interintra && !self.b.wedge_interintra);
        let mw = if own { w } else { w << sub_x };
        let mask = |r: usize, c: usize| s.mask[r * mw + c] as i64;
        let p = &mut self.f.cur.planes[plane];
        for yy in 0..h {
            for xx in 0..w {
                let m = if own {
                    mask(yy, xx)
                } else if sub_x != 0 && sub_y == 0 {
                    round2(mask(yy, 2 * xx) + mask(yy, 2 * xx + 1), 1)
                } else {
                    round2(mask(2 * yy, 2 * xx) + mask(2 * yy, 2 * xx + 1) + mask(2 * yy + 1, 2 * xx) + mask(2 * yy + 1, 2 * xx + 1), 2)
                };
                if self.b.interintra {
                    let pred0 = round2(s.preds[0][yy * w + xx] as i64, rnd.post).clamp(0, max);
                    let pred1 = p.get(xx + dst_x, yy + dst_y) as i64;
                    p.set(xx + dst_x, yy + dst_y, round2(m * pred1 + (64 - m) * pred0, 6) as u16);
                } else {
                    let pred0 = s.preds[0][yy * w + xx] as i64;
                    let pred1 = s.preds[1][yy * w + xx] as i64;
                    let v = round2(m * pred0 + (64 - m) * pred1, 6 + rnd.post).clamp(0, max);
                    p.set(xx + dst_x, yy + dst_y, v as u16);
                }
            }
        }
    }

    /// The distance weights process: (FwdWeight, BckWeight).
    fn distance_weights(&self, cand_row: usize, cand_col: usize) -> (i64, i64) {
        let m = self.mi(cand_row, cand_col);
        let mut dist = [0i32; 2];
        for (ref_list, d) in dist.iter_mut().enumerate() {
            let h = self.fh.order_hints[m.ref_frame[ref_list] as usize];
            *d = get_relative_dist(self.seq, h, self.fh.order_hint).abs().clamp(0, MAX_FRAME_DISTANCE as i32);
        }
        let d0 = dist[1];
        let d1 = dist[0];
        let order = (d0 <= d1) as usize;
        if d0 == 0 || d1 == 0 {
            return (Quant_Dist_Lookup[3][order] as i64, Quant_Dist_Lookup[3][1 - order] as i64);
        }
        let mut i = 0;
        while i < 3 {
            let c0 = Quant_Dist_Weight[i][order] as i32;
            let c1 = Quant_Dist_Weight[i][1 - order] as i32;
            if order != 0 {
                if d0 * c0 > d1 * c1 {
                    break;
                }
            } else if d0 * c0 < d1 * c1 {
                break;
            }
            i += 1;
        }
        (Quant_Dist_Lookup[i][order] as i64, Quant_Dist_Lookup[i][1 - order] as i64)
    }

    fn overlapped_motion_compensation(&mut self, plane: usize, w: usize, h: usize) {
        let (sub_x, sub_y) = if plane > 0 { (self.seq.subsampling_x, self.seq.subsampling_y) } else { (0, 0) };
        let (mi_row, mi_col, mi_size) = (self.b.mi_row, self.b.mi_col, self.b.mi_size);
        if self.b.avail_u && self.plane_residual_size(mi_size, plane) >= BLOCK_8X8 {
            let w4 = Num_4x4_Blocks_Wide[mi_size] as usize;
            let mut x4 = mi_col;
            let y4 = mi_row;
            let mut n_count = 0;
            let n_limit = 4.min(Mi_Width_Log2[mi_size] as usize);
            while n_count < n_limit && x4 < self.fh.mi_cols.min(mi_col + w4) {
                let cand_row = mi_row - 1;
                let cand_col = x4 | 1;
                let cand_sz = self.mi(cand_row, cand_col).mi_size as usize;
                let step4 = (Num_4x4_Blocks_Wide[cand_sz] as usize).clamp(2, 16);
                if self.mi(cand_row, cand_col).ref_frame[0] > INTRA {
                    n_count += 1;
                    let pred_w = w.min((step4 * MI_SIZE) >> sub_x);
                    let pred_h = (h >> 1).min(32 >> sub_y);
                    self.predict_overlap(plane, cand_row, cand_col, x4, y4, pred_w, pred_h, 0);
                }
                x4 += step4;
            }
        }
        if self.b.avail_l {
            let h4 = Num_4x4_Blocks_High[mi_size] as usize;
            let x4 = mi_col;
            let mut y4 = mi_row;
            let mut n_count = 0;
            let n_limit = 4.min(Mi_Height_Log2[mi_size] as usize);
            while n_count < n_limit && y4 < self.fh.mi_rows.min(mi_row + h4) {
                let cand_col = mi_col - 1;
                let cand_row = y4 | 1;
                let cand_sz = self.mi(cand_row, cand_col).mi_size as usize;
                let step4 = (Num_4x4_Blocks_High[cand_sz] as usize).clamp(2, 16);
                if self.mi(cand_row, cand_col).ref_frame[0] > INTRA {
                    n_count += 1;
                    let pred_w = (w >> 1).min(32 >> sub_x);
                    let pred_h = h.min((step4 * MI_SIZE) >> sub_y);
                    self.predict_overlap(plane, cand_row, cand_col, x4, y4, pred_w, pred_h, 1);
                }
                y4 += step4;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn predict_overlap(&mut self, plane: usize, cand_row: usize, cand_col: usize, x4: usize, y4: usize, pred_w: usize, pred_h: usize, pass: usize) {
        let (sub_x, sub_y) = if plane > 0 { (self.seq.subsampling_x, self.seq.subsampling_y) } else { (0, 0) };
        let cand = *self.mi(cand_row, cand_col);
        let mv = cand.mv[0];
        let pred_x = (x4 * 4) >> sub_x;
        let pred_y = (y4 * 4) >> sub_y;
        let rnd = rounding(self.seq.bit_depth, false);
        let mut scratch = core::mem::replace(&mut self.scratch, InterScratch::empty());
        {
            let r = self.ref_pic(plane, cand.ref_frame[0]);
            let (sx, sy, stx, sty) = self.scale_mv(plane, r.scale_width, r.scale_height, pred_x, pred_y, mv);
            self.block_inter(plane, &r, sx, sy, stx, sty, pred_w, pred_h, cand.interp_filter, &rnd, &mut scratch.inter, &mut scratch.inter16, &mut scratch.obmc);
        }
        let max = (1i64 << self.seq.bit_depth) - 1;
        let mask: &[u8] = match if pass == 0 { pred_h } else { pred_w } {
            2 => &Obmc_Mask_2,
            4 => &Obmc_Mask_4,
            8 => &Obmc_Mask_8,
            16 => &Obmc_Mask_16,
            _ => &Obmc_Mask_32,
        };
        let p = &mut self.f.cur.planes[plane];
        for i in 0..pred_h {
            for j in 0..pred_w {
                let obmc = (scratch.obmc[i * pred_w + j] as i64).clamp(0, max);
                let m = if pass == 0 { mask[i] } else { mask[j] } as i64;
                let cur = p.get(pred_x + j, pred_y + i) as i64;
                p.set(pred_x + j, pred_y + i, round2(m * cur + (64 - m) * obmc, 6) as u16);
            }
        }
        self.scratch = scratch;
    }
}
