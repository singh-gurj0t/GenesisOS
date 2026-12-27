//! Inter prediction (motion compensation): a block copied from a reference
//! frame at a motion vector's offset, through 8-tap sub-pixel filters, and
//! scaled when the reference is a different size. Ported from libvpx
//! (dec_build_inter_predictors and vpx_convolve.c): pixels outside the
//! reference repeat its edge, and the scaled case reproduces libvpx's own
//! arithmetic.

use super::simd;

pub type Kernel = [[i16; 8]; 16];

/// A plane of a reference frame.
pub struct RefPlane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    /// Its visible size; reads outside repeat the edge pixels.
    pub width: i32,
    pub height: i32,
    /// How many rows the buffer holds (for keeping stray reads inside it).
    pub rows: usize,
}

impl RefPlane<'_> {
    #[inline(always)]
    fn clamped(&self, x: i32, y: i32) -> u8 {
        let x = x.clamp(0, self.width - 1) as usize;
        let y = y.clamp(0, self.height - 1) as usize;
        self.data[y * self.stride + x]
    }

    /// A pixel the way libvpx reads one it believes is inside the frame:
    /// straight from the buffer (decoded pixels past the visible edge
    /// included), kept within the buffer.
    #[inline(always)]
    fn raw(&self, x: i32, y: i32) -> u8 {
        let x = x.clamp(0, self.stride as i32 - 1) as usize;
        let y = y.clamp(0, self.rows as i32 - 1) as usize;
        self.data[y * self.stride + x]
    }
}

/// Reference scaling, in libvpx's 14-bit fixed point.
#[derive(Clone, Copy)]
pub struct Scale {
    pub x_fp: i32,
    pub y_fp: i32,
    pub x_step: i32,
    pub y_step: i32,
}

const REF_SCALE_SHIFT: i32 = 14;

impl Scale {
    /// None if the reference's size isn't usable for a frame of this size.
    pub fn new(ref_w: i32, ref_h: i32, w: i32, h: i32) -> Option<Scale> {
        let valid = 2 * w >= ref_w && 2 * h >= ref_h && w <= 16 * ref_w && h <= 16 * ref_h;
        if !valid {
            return None;
        }
        let x_fp = (ref_w << REF_SCALE_SHIFT) / w;
        let y_fp = (ref_h << REF_SCALE_SHIFT) / h;
        let mut s = Scale { x_fp, y_fp, x_step: 0, y_step: 0 };
        s.x_step = s.sx(16);
        s.y_step = s.sy(16);
        Some(s)
    }

    pub fn is_scaled(&self) -> bool {
        self.x_fp != 1 << REF_SCALE_SHIFT || self.y_fp != 1 << REF_SCALE_SHIFT
    }

    #[inline(always)]
    fn sx(&self, v: i32) -> i32 {
        ((v as i64 * self.x_fp as i64) >> REF_SCALE_SHIFT) as i32
    }

    #[inline(always)]
    fn sy(&self, v: i32) -> i32 {
        ((v as i64 * self.y_fp as i64) >> REF_SCALE_SHIFT) as i32
    }
}

/// Scratch space for one prediction.
pub struct Scratch {
    /// The source window, when it had to be copied (with slack for the
    /// AVX2 filters' reads past each row's end).
    src: [u8; 135 * 136 + 64],
    tmp: [u8; 64 * 135],
    pred: [u8; 64 * 64],
}

impl Scratch {
    pub fn new() -> alloc::boxed::Box<Scratch> {
        alloc::boxed::Box::new(Scratch { src: [0; 135 * 136 + 64], tmp: [0; 64 * 135], pred: [0; 64 * 64] })
    }
}

/// Where a prediction goes and how it is made.
pub struct Target<'a> {
    pub dst: &'a mut [u8],
    pub stride: usize,
    /// The block's top-left in the destination plane.
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    /// Average with what's there (the second reference of a compound
    /// prediction) rather than overwrite it.
    pub average: bool,
}

/// An unscaled prediction. `x`, `y`: the block in plane pixels; `mv_row`,
/// `mv_col`: the motion vector in 1/16 plane pixels.
#[allow(clippy::too_many_arguments)]
pub fn predict(
    t: &mut Target,
    s: &mut Scratch,
    r: &RefPlane,
    x: i32,
    y: i32,
    mv_row: i32,
    mv_col: i32,
    kernel: &Kernel,
    avx2: bool,
) {
    let (w, h) = (t.w, t.h);
    let subx = (mv_col & 15) as usize;
    let suby = (mv_row & 15) as usize;
    let x0 = x + (mv_col >> 4);
    let y0 = y + (mv_row >> 4);
    // The source window, with the filter's taps.
    let (wx, ww) = if subx != 0 { (x0 - 3, w + 7) } else { (x0, w) };
    let (wy, wh) = if suby != 0 { (y0 - 3, h + 7) } else { (y0, h) };
    let inside = wx >= 0 && wy >= 0 && wx + ww as i32 <= r.width && wy + wh as i32 <= r.height;
    let (src, sstride, sat): (&[u8], usize, usize) = if inside {
        (r.data, r.stride, wy as usize * r.stride + wx as usize)
    } else {
        // The window with the edges repeated: rows clamped to the frame;
        // within a row, the columns left of the frame take its first pixel,
        // those right of it its last, and the rest are copied.
        let start = (-wx).clamp(0, ww as i32) as usize;
        let end = (r.width - wx).clamp(start as i32, ww as i32) as usize;
        for row in 0..wh {
            let sy = (wy + row as i32).clamp(0, r.height - 1) as usize;
            let line = &r.data[sy * r.stride..sy * r.stride + r.width as usize];
            let out = &mut s.src[row * ww..(row + 1) * ww];
            out[..start].fill(line[0]);
            if end > start {
                let from = (wx + start as i32) as usize;
                out[start..end].copy_from_slice(&line[from..from + end - start]);
            }
            out[end..].fill(line[r.width as usize - 1]);
        }
        (&s.src[..], ww, 0)
    };
    // A block that isn't averaged can be filtered straight into the frame.
    let direct = !t.average;
    // Blocks 4 and 8 wide have kernels of their own.
    type Filter = unsafe extern "sysv64" fn(*const u8, isize, *mut u8, isize, usize, usize, *const i16);
    let (filter_h, filter_v): (Filter, Filter) =
        if w < 16 { (simd::filter_h8, simd::filter_v8) } else { (simd::filter_h, simd::filter_v) };
    let pred = &mut s.pred;
    match (subx != 0, suby != 0) {
        (false, false) if !t.average => {
            // Whole pixels: straight into place.
            let d = t.y * t.stride + t.x;
            copy_block(&src[sat..], sstride, &mut t.dst[d..], t.stride, w, h, avx2);
            return;
        }
        (false, false) => {
            copy_block(&src[sat..], sstride, &mut pred[..], 64, w, h, avx2);
        }
        (true, false) if avx2 && direct => {
            let d = t.y * t.stride + t.x;
            check_rows(t, h);
            // SAFETY: as below; the output rows are inside `dst` (checked)
            // and exactly `w` wide.
            unsafe { filter_h(src.as_ptr().add(sat), sstride as isize, t.dst.as_mut_ptr().add(d), t.stride as isize, w, h, kernel[subx].as_ptr()) };
            return;
        }
        (false, true) if avx2 && direct => {
            let d = t.y * t.stride + t.x;
            check_rows(t, h);
            // SAFETY: as below.
            unsafe { filter_v(src.as_ptr().add(sat), sstride as isize, t.dst.as_mut_ptr().add(d), t.stride as isize, w, h, kernel[suby].as_ptr()) };
            return;
        }
        (true, true) if avx2 && direct => {
            let d = t.y * t.stride + t.x;
            check_rows(t, h);
            let tmp = &mut s.tmp;
            // SAFETY: as below.
            unsafe {
                filter_h(src.as_ptr().add(sat), sstride as isize, tmp.as_mut_ptr(), 64, w, h + 7, kernel[subx].as_ptr());
                filter_v(tmp.as_ptr(), 64, t.dst.as_mut_ptr().add(d), t.stride as isize, w, h, kernel[suby].as_ptr());
            }
            return;
        }
        (true, false) if avx2 => {
            // SAFETY: AVX2 is there; the window (and the 16 pixels a row's
            // last group may read past it) lies within the source, which
            // has a margin, and the outputs within `pred`'s 64 columns.
            unsafe { filter_h(src.as_ptr().add(sat), sstride as isize, pred.as_mut_ptr(), 64, w, h, kernel[subx].as_ptr()) };
        }
        (false, true) if avx2 => {
            // SAFETY: as above.
            unsafe { filter_v(src.as_ptr().add(sat), sstride as isize, pred.as_mut_ptr(), 64, w, h, kernel[suby].as_ptr()) };
        }
        (true, true) if avx2 => {
            let tmp = &mut s.tmp;
            // SAFETY: as above; `tmp` holds h + 7 rows of 64.
            unsafe {
                filter_h(src.as_ptr().add(sat), sstride as isize, tmp.as_mut_ptr(), 64, w, h + 7, kernel[subx].as_ptr());
                filter_v(tmp.as_ptr(), 64, pred.as_mut_ptr(), 64, w, h, kernel[suby].as_ptr());
            }
        }
        (true, false) => {
            let f = &kernel[subx];
            for row in 0..h {
                let line = &src[sat + row * sstride..];
                for col in 0..w {
                    pred[row * 64 + col] = tap8(f, |k| line[col + k]);
                }
            }
        }
        (false, true) => {
            let f = &kernel[suby];
            for row in 0..h {
                for col in 0..w {
                    pred[row * 64 + col] = tap8(f, |k| src[sat + (row + k) * sstride + col]);
                }
            }
        }
        (true, true) => {
            let fx = &kernel[subx];
            let tmp = &mut s.tmp;
            for row in 0..h + 7 {
                let line = &src[sat + row * sstride..];
                for col in 0..w {
                    tmp[row * 64 + col] = tap8(fx, |k| line[col + k]);
                }
            }
            let fy = &kernel[suby];
            for row in 0..h {
                for col in 0..w {
                    pred[row * 64 + col] = tap8(fy, |k| tmp[(row + k) * 64 + col]);
                }
            }
        }
    }
    store(t, pred, avx2);
}

/// A prediction from a reference of a different size, the way libvpx does
/// it. `bx`, `by`: the whole prediction block's position in plane pixels and
/// `bw`, `bh` its size; `ox`, `oy`: this piece's offset in it (sub-8x8
/// blocks are predicted 4x4 at a time); `mi_x`, `mi_y`: the block's position
/// in luma pixels; `mv` in 1/8 luma pixels; edges: libvpx's `mb_to_*_edge`.
#[allow(clippy::too_many_arguments)]
pub fn predict_scaled(
    t: &mut Target,
    s: &mut Scratch,
    r: &RefPlane,
    sc: &Scale,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
    ox: i32,
    oy: i32,
    mi_x: i32,
    mi_y: i32,
    mv: (i32, i32),
    ss: (i32, i32),
    edges: [i32; 4],
    kernel: &Kernel,
) {
    let (w, h) = (t.w as i32, t.h as i32);
    let [to_left, to_right, to_top, to_bottom] = edges;
    // clamp_mv_to_umv_border_sb.
    let (ssx, ssy) = ss;
    let spel_left = (4 + bw) << 4;
    let spel_right = spel_left - 16;
    let spel_top = (4 + bh) << 4;
    let spel_bottom = spel_top - 16;
    let mv_row = (mv.0 * (1 << (1 - ssy)))
        .clamp(to_top * (1 << (1 - ssy)) - spel_top, to_bottom * (1 << (1 - ssy)) + spel_bottom);
    let mv_col = (mv.1 * (1 << (1 - ssx)))
        .clamp(to_left * (1 << (1 - ssx)) - spel_left, to_right * (1 << (1 - ssx)) + spel_right);
    let mut x0_16 = sc.sx((bx + ox) << 4);
    let mut y0_16 = sc.sy((by + oy) << 4);
    let mut x0 = sc.sx(bx + ox);
    let mut y0 = sc.sy(by + oy);
    // vp9_scale_mv.
    let x_off = sc.sx((mi_x + ox) << 4) & 15;
    let y_off = sc.sy((mi_y + oy) << 4) & 15;
    let smv_row = sc.sy(mv_row) + y_off;
    let smv_col = sc.sx(mv_col) + x_off;
    let (xs, ys) = (sc.x_step, sc.y_step);
    let subx = smv_col & 15;
    let suby = smv_row & 15;
    x0 += smv_col >> 4;
    y0 += smv_row >> 4;
    x0_16 += smv_col;
    y0_16 += smv_row;
    // The block as libvpx locates it: if it's not wholly inside, it's
    // copied with the edges repeated; otherwise read where it is.
    let base_x = x0;
    let base_y = y0;
    let mut y1 = ((y0_16 + (h - 1) * ys) >> 4) + 1;
    let mut x1 = ((x0_16 + (w - 1) * xs) >> 4) + 1;
    let mut px = x0;
    let mut py = y0;
    if subx != 0 || xs != 16 {
        px -= 3;
        x1 += 4;
    }
    if suby != 0 || ys != 16 {
        py -= 3;
        y1 += 4;
    }
    let outside = px < 0 || px > r.width - 1 || x1 < 0 || x1 > r.width - 1 || py < 0 || py > r.height - 1 || y1 < 0
        || y1 > r.height - 1;
    // The filters read 3 before and 4 after each position.
    let rows = (((h - 1) * ys + suby) >> 4) + 8;
    let cols = (((w - 1) * xs + subx) >> 4) + 8;
    let cols_u = cols as usize;
    for row in 0..rows {
        for col in 0..cols {
            let (sx, sy) = (base_x - 3 + col, base_y - 3 + row);
            s.src[row as usize * cols_u + col as usize] = if outside {
                // build_mc_border repeats the visible edge.
                r.clamped(sx, sy)
            } else {
                r.raw(sx, sy)
            };
        }
    }
    let _ = (y1, x1);
    // vpx_convolve8: horizontal into a temporary, then vertical.
    for row in 0..rows as usize {
        let mut x_q4 = subx;
        for col in 0..w as usize {
            let at = row * cols_u + (x_q4 >> 4) as usize;
            let f = &kernel[(x_q4 & 15) as usize];
            s.tmp[row * 64 + col] = tap8(f, |k| s.src[at + k]);
            x_q4 += xs;
        }
    }
    for col in 0..w as usize {
        let mut y_q4 = suby;
        for row in 0..h as usize {
            let at = (y_q4 >> 4) as usize;
            let f = &kernel[(y_q4 & 15) as usize];
            s.pred[row * 64 + col] = tap8(f, |k| s.tmp[(at + k) * 64 + col]);
            y_q4 += ys;
        }
    }
    let pred = s.pred;
    store(t, &pred, false);
}

#[inline(always)]
fn tap8(f: &[i16; 8], px: impl Fn(usize) -> u8) -> u8 {
    let mut sum = 0i32;
    for k in 0..8 {
        sum += px(k) as i32 * f[k] as i32;
    }
    ((sum + 64) >> 7).clamp(0, 255) as u8
}

fn store(t: &mut Target, pred: &[u8; 64 * 64], avx2: bool) {
    if avx2 && t.average {
        let at = t.y * t.stride + t.x;
        assert!(at + (t.h - 1) * t.stride + t.w <= t.dst.len());
        let dst = t.dst.as_mut_ptr();
        // SAFETY: AVX2 is there, and the rows written are inside `dst`
        // (checked) and exactly `w` wide (4, 8 or a multiple of 16).
        unsafe {
            if t.w < 16 {
                simd::average8(pred.as_ptr(), 64, dst.add(at), t.stride as isize, t.w, t.h);
            } else {
                simd::average(pred.as_ptr(), 64, dst.add(at), t.stride as isize, t.w, t.h);
            }
        }
        return;
    }
    if !t.average {
        let d = t.y * t.stride + t.x;
        copy_block(&pred[..], 64, &mut t.dst[d..], t.stride, t.w, t.h, avx2);
        return;
    }
    for row in 0..t.h {
        let d = &mut t.dst[(t.y + row) * t.stride + t.x..][..t.w];
        let p = &pred[row * 64..row * 64 + t.w];
        for (a, &b) in d.iter_mut().zip(p) {
            *a = ((*a as u32 + b as u32 + 1) >> 1) as u8;
        }
    }
}

/// Checks that `h` rows of the target fit in its buffer.
fn check_rows(t: &Target, h: usize) {
    assert!((t.y + h - 1) * t.stride + t.x + t.w <= t.dst.len());
}

/// Copies `h` rows of `w` bytes. Without SSE, `memcpy` starts slowly
/// (`rep movs`), which costs more than these short rows; so 8 bytes at a
/// time, or AVX2 for rows a multiple of 16.
fn copy_block(src: &[u8], sstride: usize, dst: &mut [u8], dstride: usize, w: usize, h: usize, avx2: bool) {
    if h == 0 || w == 0 {
        return;
    }
    assert!((h - 1) * sstride + w <= src.len() && (h - 1) * dstride + w <= dst.len());
    if avx2 && w % 16 == 0 {
        // SAFETY: AVX2 is there; the rows are inside both (checked).
        unsafe { simd::copy(src.as_ptr(), sstride as isize, dst.as_mut_ptr(), dstride as isize, w, h) };
        return;
    }
    for row in 0..h {
        let s = &src[row * sstride..row * sstride + w];
        let d = &mut dst[row * dstride..row * dstride + w];
        let mut i = 0;
        while i + 8 <= w {
            let v = u64::from_ne_bytes(s[i..i + 8].try_into().unwrap());
            d[i..i + 8].copy_from_slice(&v.to_ne_bytes());
            i += 8;
        }
        if i + 4 <= w {
            let v = u32::from_ne_bytes(s[i..i + 4].try_into().unwrap());
            d[i..i + 4].copy_from_slice(&v.to_ne_bytes());
            i += 4;
        }
        while i < w {
            d[i] = s[i];
            i += 1;
        }
    }
}
