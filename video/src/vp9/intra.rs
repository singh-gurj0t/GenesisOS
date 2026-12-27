//! Intra prediction: a block predicted from the decoded pixels above and to
//! its left, in one of ten ways. Ported from libvpx (vp9_reconintra.c and
//! vpx_dsp/intrapred.c), including how it fills in the edge at frame borders
//! and where neighbours aren't available. The four simple ways (DC,
//! vertical, horizontal, TrueMotion) have AVX2 versions.

use super::simd;

pub const DC_PRED: u8 = 0;
pub const V_PRED: u8 = 1;
pub const H_PRED: u8 = 2;
pub const D45_PRED: u8 = 3;
pub const D135_PRED: u8 = 4;
pub const D117_PRED: u8 = 5;
pub const D153_PRED: u8 = 6;
pub const D207_PRED: u8 = 7;
pub const D63_PRED: u8 = 8;
pub const TM_PRED: u8 = 9;

const NEED_LEFT: u8 = 1 << 1;
const NEED_ABOVE: u8 = 1 << 2;
const NEED_ABOVERIGHT: u8 = 1 << 3;

const EXTEND_MODES: [u8; 10] = [
    NEED_ABOVE | NEED_LEFT,
    NEED_ABOVE,
    NEED_LEFT,
    NEED_ABOVERIGHT,
    NEED_LEFT | NEED_ABOVE,
    NEED_LEFT | NEED_ABOVE,
    NEED_LEFT | NEED_ABOVE,
    NEED_LEFT,
    NEED_ABOVERIGHT,
    NEED_LEFT | NEED_ABOVE,
];

/// Where a transform block sits and what's around it.
pub struct Edges {
    /// Pixel position of the block in its plane.
    pub x: usize,
    pub y: usize,
    pub have_top: bool,
    pub have_left: bool,
    /// The pixels above and to the right belong to the same block.
    pub have_right: bool,
    /// The plane's decoded size (the frame's size rounded up to 8 pixels,
    /// subsampled).
    pub frame_w: usize,
    pub frame_h: usize,
    /// The prediction block reaches past the frame's right/bottom edge.
    pub crosses_right: bool,
    pub crosses_bottom: bool,
}

/// Predicts the `4 << tx_size` square block at `e.x, e.y` in place, with
/// AVX2 if `avx2`.
pub fn predict(buf: &mut [u8], stride: usize, mode: u8, tx_size: usize, e: &Edges, avx2: bool) {
    let bs = 4usize << tx_size;
    let at = e.y * stride + e.x;
    let mut left = [0u8; 32];
    // above[0] is the top-left pixel, above[1..] the row above.
    let mut above_data = [0u8; 65];
    let extend = EXTEND_MODES[mode as usize];

    if extend & NEED_LEFT != 0 {
        if e.have_left {
            let rows = if e.crosses_bottom && e.y + bs > e.frame_h { e.frame_h - e.y } else { bs };
            for (i, l) in left.iter_mut().enumerate().take(bs) {
                let r = i.min(rows - 1);
                *l = buf[at + r * stride - 1];
            }
        } else {
            left[..bs].fill(129);
        }
    }

    if extend & (NEED_ABOVE | NEED_ABOVERIGHT) != 0 {
        let above = &mut above_data[1..];
        if e.have_top {
            let row = at - stride;
            let fw = e.frame_w;
            let x0 = e.x;
            let want = if extend & NEED_ABOVERIGHT != 0 { 2 * bs } else { bs };
            // How many real pixels to copy before repeating the last one.
            let copy = if extend & NEED_ABOVERIGHT != 0 {
                if e.crosses_right {
                    if x0 + 2 * bs <= fw {
                        if e.have_right && bs == 4 { 2 * bs } else { bs }
                    } else if x0 + bs <= fw {
                        if e.have_right && bs == 4 { fw - x0 } else { bs }
                    } else {
                        fw - x0
                    }
                } else if bs == 4 && e.have_right {
                    2 * bs
                } else {
                    bs
                }
            } else if e.crosses_right && x0 + bs > fw {
                fw - x0
            } else {
                bs
            };
            above[..copy].copy_from_slice(&buf[row..row + copy]);
            let last = above[copy - 1];
            above[copy..want].fill(last);
            above_data[0] = if e.have_left { buf[row - 1] } else { 129 };
        } else {
            let want = if extend & NEED_ABOVERIGHT != 0 { 2 * bs } else { bs };
            above[..want].fill(127);
            above_data[0] = 127;
        }
    }

    let a = &above_data;
    let l = &left;
    let dst = &mut buf[at..];
    if avx2 && matches!(mode, DC_PRED | V_PRED | H_PRED | TM_PRED) {
        assert!((bs - 1) * stride + bs <= dst.len());
        let d = dst.as_mut_ptr();
        let s = stride as isize;
        // SAFETY: AVX2 is there; the block is inside `dst` (checked), and
        // the kernels read at most 32 bytes of `left` and `above_data[1..]`
        // (65 long).
        unsafe {
            match mode {
                DC_PRED => simd::fill_dc(d, s, bs, dc(a, l, bs, e) as u64),
                V_PRED => simd::fill_v(d, s, bs, a[1..].as_ptr()),
                H_PRED => simd::fill_h(d, s, bs, l.as_ptr()),
                _ => simd::tm(d, s, bs, a[1..].as_ptr(), l.as_ptr(), a[0] as u64),
            }
        }
        return;
    }
    match mode {
        DC_PRED => {
            let value = dc(a, l, bs, e);
            for r in 0..bs {
                dst[r * stride..r * stride + bs].fill(value);
            }
        }
        V_PRED => {
            for r in 0..bs {
                dst[r * stride..r * stride + bs].copy_from_slice(&a[1..=bs]);
            }
        }
        H_PRED => {
            for r in 0..bs {
                dst[r * stride..r * stride + bs].fill(l[r]);
            }
        }
        TM_PRED => {
            let tl = a[0] as i32;
            for r in 0..bs {
                for c in 0..bs {
                    dst[r * stride + c] = (l[r] as i32 + a[1 + c] as i32 - tl).clamp(0, 255) as u8;
                }
            }
        }
        D45_PRED => d45(dst, stride, bs, a),
        D63_PRED => d63(dst, stride, bs, a),
        D207_PRED => d207(dst, stride, bs, l),
        D117_PRED => d117(dst, stride, bs, a, l),
        D135_PRED => d135(dst, stride, bs, a, l),
        D153_PRED => d153(dst, stride, bs, a, l),
        _ => {}
    }
}

/// DC prediction's value: the average of the edges there are.
fn dc(a: &[u8; 65], l: &[u8; 32], bs: usize, e: &Edges) -> u8 {
    (match (e.have_left, e.have_top) {
        (false, false) => 128,
        (false, true) => {
            let sum: u32 = a[1..=bs].iter().map(|&v| v as u32).sum();
            (sum + (bs as u32 >> 1)) / bs as u32
        }
        (true, false) => {
            let sum: u32 = l[..bs].iter().map(|&v| v as u32).sum();
            (sum + (bs as u32 >> 1)) / bs as u32
        }
        (true, true) => {
            let sum: u32 = a[1..=bs].iter().chain(&l[..bs]).map(|&v| v as u32).sum();
            (sum + bs as u32) / (2 * bs as u32)
        }
    }) as u8
}

#[inline(always)]
fn avg2(a: u8, b: u8) -> u8 {
    ((a as u32 + b as u32 + 1) >> 1) as u8
}

#[inline(always)]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((a as u32 + 2 * b as u32 + c as u32 + 2) >> 2) as u8
}

// In the directional predictors `a[0]` is the top-left pixel and `a[1 + i]`
// the i-th pixel above; `ab(i)` reads "above[i]" as libvpx indexes it.

fn d207(dst: &mut [u8], stride: usize, bs: usize, l: &[u8; 32]) {
    if bs == 4 {
        let (i, j, k, ll) = (l[0], l[1], l[2], l[3]);
        let mut put = |x: usize, y: usize, v: u8| dst[y * stride + x] = v;
        put(0, 0, avg2(i, j));
        put(2, 0, avg2(j, k));
        put(0, 1, avg2(j, k));
        put(2, 1, avg2(k, ll));
        put(0, 2, avg2(k, ll));
        put(1, 0, avg3(i, j, k));
        put(3, 0, avg3(j, k, ll));
        put(1, 1, avg3(j, k, ll));
        put(3, 1, avg3(k, ll, ll));
        put(1, 2, avg3(k, ll, ll));
        for (x, y) in [(3, 2), (2, 2), (0, 3), (1, 3), (2, 3), (3, 3)] {
            put(x, y, ll);
        }
        return;
    }
    // First column.
    for r in 0..bs - 1 {
        dst[r * stride] = avg2(l[r], l[r + 1]);
    }
    dst[(bs - 1) * stride] = l[bs - 1];
    // Second column.
    for r in 0..bs - 2 {
        dst[r * stride + 1] = avg3(l[r], l[r + 1], l[r + 2]);
    }
    dst[(bs - 2) * stride + 1] = avg3(l[bs - 2], l[bs - 1], l[bs - 1]);
    dst[(bs - 1) * stride + 1] = l[bs - 1];
    // The rest of the last row.
    for c in 0..bs - 2 {
        dst[(bs - 1) * stride + 2 + c] = l[bs - 1];
    }
    // The rest, each row from the one below shifted by two.
    for r in (0..bs - 1).rev() {
        for c in 0..bs - 2 {
            dst[r * stride + 2 + c] = dst[(r + 1) * stride + c];
        }
    }
}

fn d63(dst: &mut [u8], stride: usize, bs: usize, a: &[u8; 65]) {
    let ab = |i: usize| a[1 + i];
    if bs == 4 {
        let (aa, b, c, d, e, f, g) = (ab(0), ab(1), ab(2), ab(3), ab(4), ab(5), ab(6));
        let mut put = |x: usize, y: usize, v: u8| dst[y * stride + x] = v;
        put(0, 0, avg2(aa, b));
        put(1, 0, avg2(b, c));
        put(0, 2, avg2(b, c));
        put(2, 0, avg2(c, d));
        put(1, 2, avg2(c, d));
        put(3, 0, avg2(d, e));
        put(2, 2, avg2(d, e));
        put(3, 2, avg2(e, f));
        put(0, 1, avg3(aa, b, c));
        put(1, 1, avg3(b, c, d));
        put(0, 3, avg3(b, c, d));
        put(2, 1, avg3(c, d, e));
        put(1, 3, avg3(c, d, e));
        put(3, 1, avg3(d, e, f));
        put(2, 3, avg3(d, e, f));
        put(3, 3, avg3(e, f, g));
        return;
    }
    for c in 0..bs {
        dst[c] = avg2(ab(c), ab(c + 1));
        dst[stride + c] = avg3(ab(c), ab(c + 1), ab(c + 2));
    }
    let mut r = 2;
    let mut size = bs - 2;
    while r < bs {
        for c in 0..size {
            dst[r * stride + c] = dst[(r >> 1) + c];
            dst[(r + 1) * stride + c] = dst[stride + (r >> 1) + c];
        }
        for c in size..bs {
            dst[r * stride + c] = ab(bs - 1);
            dst[(r + 1) * stride + c] = ab(bs - 1);
        }
        r += 2;
        size -= 1;
    }
}

fn d45(dst: &mut [u8], stride: usize, bs: usize, a: &[u8; 65]) {
    let ab = |i: usize| a[1 + i];
    if bs == 4 {
        let (aa, b, c, d, e, f, g, h) = (ab(0), ab(1), ab(2), ab(3), ab(4), ab(5), ab(6), ab(7));
        let mut put = |x: usize, y: usize, v: u8| dst[y * stride + x] = v;
        put(0, 0, avg3(aa, b, c));
        for (x, y) in [(1, 0), (0, 1)] {
            put(x, y, avg3(b, c, d));
        }
        for (x, y) in [(2, 0), (1, 1), (0, 2)] {
            put(x, y, avg3(c, d, e));
        }
        for (x, y) in [(3, 0), (2, 1), (1, 2), (0, 3)] {
            put(x, y, avg3(d, e, f));
        }
        for (x, y) in [(3, 1), (2, 2), (1, 3)] {
            put(x, y, avg3(e, f, g));
        }
        for (x, y) in [(3, 2), (2, 3)] {
            put(x, y, avg3(f, g, h));
        }
        put(3, 3, h);
        return;
    }
    let above_right = ab(bs - 1);
    for x in 0..bs - 1 {
        dst[x] = avg3(ab(x), ab(x + 1), ab(x + 2));
    }
    dst[bs - 1] = above_right;
    let mut size = bs - 2;
    for x in 1..bs {
        // Row x: row 0 shifted left by x, then above_right.
        for c in 0..size {
            dst[x * stride + c] = dst[x + c];
        }
        for c in size..bs {
            dst[x * stride + c] = above_right;
        }
        size = size.wrapping_sub(1);
    }
}

fn d117(dst: &mut [u8], stride: usize, bs: usize, a: &[u8; 65], l: &[u8; 32]) {
    // ab(-1) is the top-left pixel.
    let ab = |i: isize| a[(1 + i) as usize];
    if bs == 4 {
        let (i, j, k) = (l[0], l[1], l[2]);
        let (x, aa, b, c, d) = (ab(-1), ab(0), ab(1), ab(2), ab(3));
        let mut put = |px: usize, py: usize, v: u8| dst[py * stride + px] = v;
        put(0, 0, avg2(x, aa));
        put(1, 2, avg2(x, aa));
        put(1, 0, avg2(aa, b));
        put(2, 2, avg2(aa, b));
        put(2, 0, avg2(b, c));
        put(3, 2, avg2(b, c));
        put(3, 0, avg2(c, d));
        put(0, 3, avg3(k, j, i));
        put(0, 2, avg3(j, i, x));
        put(0, 1, avg3(i, x, aa));
        put(1, 3, avg3(i, x, aa));
        put(1, 1, avg3(x, aa, b));
        put(2, 3, avg3(x, aa, b));
        put(2, 1, avg3(aa, b, c));
        put(3, 3, avg3(aa, b, c));
        put(3, 1, avg3(b, c, d));
        return;
    }
    for c in 0..bs {
        dst[c] = avg2(ab(c as isize - 1), ab(c as isize));
    }
    dst[stride] = avg3(l[0], ab(-1), ab(0));
    for c in 1..bs {
        dst[stride + c] = avg3(ab(c as isize - 2), ab(c as isize - 1), ab(c as isize));
    }
    dst[2 * stride] = avg3(ab(-1), l[0], l[1]);
    for r in 3..bs {
        dst[r * stride] = avg3(l[r - 3], l[r - 2], l[r - 1]);
    }
    for r in 2..bs {
        for c in 1..bs {
            dst[r * stride + c] = dst[(r - 2) * stride + c - 1];
        }
    }
}

fn d135(dst: &mut [u8], stride: usize, bs: usize, a: &[u8; 65], l: &[u8; 32]) {
    let ab = |i: isize| a[(1 + i) as usize];
    if bs == 4 {
        let (i, j, k, ll) = (l[0], l[1], l[2], l[3]);
        let (x, aa, b, c, d) = (ab(-1), ab(0), ab(1), ab(2), ab(3));
        let mut put = |px: usize, py: usize, v: u8| dst[py * stride + px] = v;
        put(0, 3, avg3(j, k, ll));
        for (px, py) in [(1, 3), (0, 2)] {
            put(px, py, avg3(i, j, k));
        }
        for (px, py) in [(2, 3), (1, 2), (0, 1)] {
            put(px, py, avg3(x, i, j));
        }
        for (px, py) in [(3, 3), (2, 2), (1, 1), (0, 0)] {
            put(px, py, avg3(aa, x, i));
        }
        for (px, py) in [(3, 2), (2, 1), (1, 0)] {
            put(px, py, avg3(b, aa, x));
        }
        for (px, py) in [(3, 1), (2, 0)] {
            put(px, py, avg3(c, b, aa));
        }
        put(3, 0, avg3(d, c, b));
        return;
    }
    let mut border = [0u8; 64];
    for i in 0..bs - 2 {
        border[i] = avg3(l[bs - 3 - i], l[bs - 2 - i], l[bs - 1 - i]);
    }
    border[bs - 2] = avg3(ab(-1), l[0], l[1]);
    border[bs - 1] = avg3(l[0], ab(-1), ab(0));
    border[bs] = avg3(ab(-1), ab(0), ab(1));
    for i in 0..bs - 2 {
        border[bs + 1 + i] = avg3(ab(i as isize), ab(i as isize + 1), ab(i as isize + 2));
    }
    for i in 0..bs {
        dst[i * stride..i * stride + bs].copy_from_slice(&border[bs - 1 - i..2 * bs - 1 - i]);
    }
}

fn d153(dst: &mut [u8], stride: usize, bs: usize, a: &[u8; 65], l: &[u8; 32]) {
    let ab = |i: isize| a[(1 + i) as usize];
    if bs == 4 {
        let (i, j, k, ll) = (l[0], l[1], l[2], l[3]);
        let (x, aa, b, c) = (ab(-1), ab(0), ab(1), ab(2));
        let mut put = |px: usize, py: usize, v: u8| dst[py * stride + px] = v;
        put(0, 0, avg2(i, x));
        put(2, 1, avg2(i, x));
        put(0, 1, avg2(j, i));
        put(2, 2, avg2(j, i));
        put(0, 2, avg2(k, j));
        put(2, 3, avg2(k, j));
        put(0, 3, avg2(ll, k));
        put(3, 0, avg3(aa, b, c));
        put(2, 0, avg3(x, aa, b));
        put(1, 0, avg3(i, x, aa));
        put(3, 1, avg3(i, x, aa));
        put(1, 1, avg3(j, i, x));
        put(3, 2, avg3(j, i, x));
        put(1, 2, avg3(k, j, i));
        put(3, 3, avg3(k, j, i));
        put(1, 3, avg3(ll, k, j));
        return;
    }
    dst[0] = avg2(ab(-1), l[0]);
    for r in 1..bs {
        dst[r * stride] = avg2(l[r - 1], l[r]);
    }
    dst[1] = avg3(l[0], ab(-1), ab(0));
    dst[stride + 1] = avg3(ab(-1), l[0], l[1]);
    for r in 2..bs {
        dst[r * stride + 1] = avg3(l[r - 2], l[r - 1], l[r]);
    }
    for c in 0..bs - 2 {
        dst[2 + c] = avg3(ab(c as isize - 1), ab(c as isize), ab(c as isize + 1));
    }
    for r in 1..bs {
        for c in 0..bs - 2 {
            dst[r * stride + 2 + c] = dst[(r - 1) * stride + c];
        }
    }
}
