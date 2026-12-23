//! Inter prediction (motion compensation): a block copied from a reference
//! frame at a motion vector's offset, through 8-tap sub-pixel filters, and
//! scaled when the reference is a different size. Ported from libvpx
//! (dec_build_inter_predictors and vpx_convolve.c): pixels outside the
//! reference repeat its edge, and the scaled case reproduces libvpx's own
//! arithmetic.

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
    src: [u8; 135 * 136],
    tmp: [u8; 64 * 135],
    pred: [u8; 64 * 64],
}

impl Scratch {
    pub fn new() -> alloc::boxed::Box<Scratch> {
        alloc::boxed::Box::new(Scratch { src: [0; 135 * 136], tmp: [0; 64 * 135], pred: [0; 64 * 64] })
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
        for row in 0..wh {
            for col in 0..ww {
                s.src[row * ww + col] = r.clamped(wx + col as i32, wy + row as i32);
            }
        }
        (&s.src[..], ww, 0)
    };
    let pred = &mut s.pred;
    match (subx != 0, suby != 0) {
        (false, false) => {
            for row in 0..h {
                pred[row * 64..row * 64 + w].copy_from_slice(&src[sat + row * sstride..sat + row * sstride + w]);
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
    store(t, pred);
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
    store(t, &pred);
}

#[inline(always)]
fn tap8(f: &[i16; 8], px: impl Fn(usize) -> u8) -> u8 {
    let mut sum = 0i32;
    for k in 0..8 {
        sum += px(k) as i32 * f[k] as i32;
    }
    ((sum + 64) >> 7).clamp(0, 255) as u8
}

fn store(t: &mut Target, pred: &[u8; 64 * 64]) {
    for row in 0..t.h {
        let d = &mut t.dst[(t.y + row) * t.stride + t.x..][..t.w];
        let p = &pred[row * 64..row * 64 + t.w];
        if t.average {
            for (a, &b) in d.iter_mut().zip(p) {
                *a = ((*a as u32 + b as u32 + 1) >> 1) as u8;
            }
        } else {
            d.copy_from_slice(p);
        }
    }
}
