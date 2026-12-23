//! The inverse MDCT (libopus `mdct.c`, `kiss_fft.c`, fixed point): an
//! N/4-point complex FFT (mixed radix 2/3/4/5) between a pre- and
//! post-rotation, then the windowed overlap with the previous frame.

use super::tables::*;
use crate::opus::fixed::*;

#[derive(Clone, Copy, Default)]
struct Cpx {
    r: i32,
    i: i32,
}

#[inline(always)]
fn s_mul(a: i32, b: i16) -> i32 {
    mult16_32_q15(b, a)
}
#[inline(always)]
fn c_mul(a: Cpx, br: i16, bi: i16) -> Cpx {
    Cpx {
        r: s_mul(a.r, br).wrapping_sub(s_mul(a.i, bi)),
        i: s_mul(a.r, bi).wrapping_add(s_mul(a.i, br)),
    }
}
#[inline(always)]
fn c_add(a: Cpx, b: Cpx) -> Cpx {
    Cpx { r: a.r.wrapping_add(b.r), i: a.i.wrapping_add(b.i) }
}
#[inline(always)]
fn c_sub(a: Cpx, b: Cpx) -> Cpx {
    Cpx { r: a.r.wrapping_sub(b.r), i: a.i.wrapping_sub(b.i) }
}
#[inline(always)]
fn tw(k: usize) -> (i16, i16) {
    (FFT_TWIDDLES[2 * k], FFT_TWIDDLES[2 * k + 1])
}

fn bfly2(f: &mut [Cpx], m: usize, n: usize) {
    let _ = m;
    let t = const { qconst16(0.7071067812, 15) };
    let mut base = 0;
    for _ in 0..n {
        let f2 = base + 4;
        let tt = f[f2];
        f[f2] = c_sub(f[base], tt);
        f[base] = c_add(f[base], tt);
        let tt = Cpx { r: s_mul(f[f2 + 1].r.wrapping_add(f[f2 + 1].i), t), i: s_mul(f[f2 + 1].i.wrapping_sub(f[f2 + 1].r), t) };
        f[f2 + 1] = c_sub(f[base + 1], tt);
        f[base + 1] = c_add(f[base + 1], tt);
        let tt = Cpx { r: f[f2 + 2].i, i: f[f2 + 2].r.wrapping_neg() };
        f[f2 + 2] = c_sub(f[base + 2], tt);
        f[base + 2] = c_add(f[base + 2], tt);
        let tt = Cpx {
            r: s_mul(f[f2 + 3].i.wrapping_sub(f[f2 + 3].r), t),
            i: s_mul(f[f2 + 3].i.wrapping_add(f[f2 + 3].r).wrapping_neg(), t),
        };
        f[f2 + 3] = c_sub(f[base + 3], tt);
        f[base + 3] = c_add(f[base + 3], tt);
        base += 8;
    }
}

fn bfly4(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    if m == 1 {
        let mut b = 0;
        for _ in 0..n {
            let s0 = c_sub(f[b], f[b + 2]);
            f[b] = c_add(f[b], f[b + 2]);
            let mut s1 = c_add(f[b + 1], f[b + 3]);
            f[b + 2] = c_sub(f[b], s1);
            f[b] = c_add(f[b], s1);
            s1 = c_sub(f[b + 1], f[b + 3]);
            f[b + 1] = Cpx { r: s0.r.wrapping_add(s1.i), i: s0.i.wrapping_sub(s1.r) };
            f[b + 3] = Cpx { r: s0.r.wrapping_sub(s1.i), i: s0.i.wrapping_add(s1.r) };
            b += 4;
        }
    } else {
        let m2 = 2 * m;
        let m3 = 3 * m;
        for i in 0..n {
            let mut b = i * mm;
            let (mut t1, mut t2, mut t3) = (0usize, 0usize, 0usize);
            for _ in 0..m {
                let (r1, i1) = tw(t1);
                let (r2, i2) = tw(t2);
                let (r3, i3) = tw(t3);
                let s0 = c_mul(f[b + m], r1, i1);
                let s1 = c_mul(f[b + m2], r2, i2);
                let s2 = c_mul(f[b + m3], r3, i3);
                let s5 = c_sub(f[b], s1);
                f[b] = c_add(f[b], s1);
                let s3 = c_add(s0, s2);
                let s4 = c_sub(s0, s2);
                f[b + m2] = c_sub(f[b], s3);
                t1 += fstride;
                t2 += fstride * 2;
                t3 += fstride * 3;
                f[b] = c_add(f[b], s3);
                f[b + m] = Cpx { r: s5.r.wrapping_add(s4.i), i: s5.i.wrapping_sub(s4.r) };
                f[b + m3] = Cpx { r: s5.r.wrapping_sub(s4.i), i: s5.i.wrapping_add(s4.r) };
                b += 1;
            }
        }
    }
}

fn bfly3(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    let m2 = 2 * m;
    let epi3_i: i16 = -28378;
    for i in 0..n {
        let mut b = i * mm;
        let (mut t1, mut t2) = (0usize, 0usize);
        for _ in 0..m {
            let (r1, i1) = tw(t1);
            let (r2, i2) = tw(t2);
            let s1 = c_mul(f[b + m], r1, i1);
            let s2 = c_mul(f[b + m2], r2, i2);
            let s3 = c_add(s1, s2);
            let mut s0 = c_sub(s1, s2);
            t1 += fstride;
            t2 += fstride * 2;
            f[b + m] = Cpx { r: f[b].r.wrapping_sub(s3.r >> 1), i: f[b].i.wrapping_sub(s3.i >> 1) };
            s0 = Cpx { r: s_mul(s0.r, epi3_i), i: s_mul(s0.i, epi3_i) };
            f[b] = c_add(f[b], s3);
            f[b + m2] = Cpx { r: f[b + m].r.wrapping_add(s0.i), i: f[b + m].i.wrapping_sub(s0.r) };
            f[b + m] = Cpx { r: f[b + m].r.wrapping_sub(s0.i), i: f[b + m].i.wrapping_add(s0.r) };
            b += 1;
        }
    }
}

fn bfly5(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    let (ya_r, ya_i): (i16, i16) = (10126, -31164);
    let (yb_r, yb_i): (i16, i16) = (-26510, -19261);
    for i in 0..n {
        let base = i * mm;
        for u in 0..m {
            let f0 = base + u;
            let (f1, f2, f3, f4) = (f0 + m, f0 + 2 * m, f0 + 3 * m, f0 + 4 * m);
            let s0 = f[f0];
            let (r, im) = tw(u * fstride);
            let s1 = c_mul(f[f1], r, im);
            let (r, im) = tw(2 * u * fstride);
            let s2 = c_mul(f[f2], r, im);
            let (r, im) = tw(3 * u * fstride);
            let s3 = c_mul(f[f3], r, im);
            let (r, im) = tw(4 * u * fstride);
            let s4 = c_mul(f[f4], r, im);
            let s7 = c_add(s1, s4);
            let s10 = c_sub(s1, s4);
            let s8 = c_add(s2, s3);
            let s9 = c_sub(s2, s3);
            f[f0] = Cpx { r: f[f0].r.wrapping_add(s7.r.wrapping_add(s8.r)), i: f[f0].i.wrapping_add(s7.i.wrapping_add(s8.i)) };
            let s5 = Cpx {
                r: s0.r.wrapping_add(s_mul(s7.r, ya_r).wrapping_add(s_mul(s8.r, yb_r))),
                i: s0.i.wrapping_add(s_mul(s7.i, ya_r).wrapping_add(s_mul(s8.i, yb_r))),
            };
            let s6 = Cpx {
                r: s_mul(s10.i, ya_i).wrapping_add(s_mul(s9.i, yb_i)),
                i: s_mul(s10.r, ya_i).wrapping_add(s_mul(s9.r, yb_i)).wrapping_neg(),
            };
            f[f1] = c_sub(s5, s6);
            f[f4] = c_add(s5, s6);
            let s11 = Cpx {
                r: s0.r.wrapping_add(s_mul(s7.r, yb_r).wrapping_add(s_mul(s8.r, ya_r))),
                i: s0.i.wrapping_add(s_mul(s7.i, yb_r).wrapping_add(s_mul(s8.i, ya_r))),
            };
            let s12 = Cpx {
                r: s_mul(s9.i, ya_i).wrapping_sub(s_mul(s10.i, yb_i)),
                i: s_mul(s10.r, yb_i).wrapping_sub(s_mul(s9.r, ya_i)),
            };
            f[f2] = c_add(s11, s12);
            f[f3] = c_sub(s11, s12);
        }
    }
}

/// The unscaled forward FFT of size 480 >> `shift_index` in place.
fn fft_impl(state: usize, f: &mut [Cpx]) {
    let st = &FFT_STATES[state * 20..state * 20 + 20];
    let factors = &st[4..20];
    let shift = if st[3] > 0 { st[3] as usize } else { 0 };
    let mut fstride = [0usize; 9];
    fstride[0] = 1;
    let mut l = 0;
    loop {
        let p = factors[2 * l] as usize;
        let m = factors[2 * l + 1];
        fstride[l + 1] = fstride[l] * p;
        l += 1;
        if m == 1 {
            break;
        }
    }
    let mut m = factors[2 * l - 1] as usize;
    for i in (0..l).rev() {
        let m2 = if i != 0 { factors[2 * i - 1] as usize } else { 1 };
        match factors[2 * i] {
            2 => bfly2(f, m, fstride[i]),
            4 => bfly4(f, fstride[i] << shift, m, fstride[i], m2),
            3 => bfly3(f, fstride[i] << shift, m, fstride[i], m2),
            5 => bfly5(f, fstride[i] << shift, m, fstride[i], m2),
            _ => {}
        }
        m = m2;
    }
}

/// One inverse MDCT of `n = 1920 >> shift` coefficients taken from
/// `input` every `stride` values, into `out[0 .. n/2 + overlap]` (the
/// first `overlap` values blend with what's already there).
pub fn imdct(input: &[i32], stride: usize, out: &mut [i32], overlap: usize, shift: usize) {
    let mut n = 1920usize;
    let mut trig = 0usize;
    for _ in 0..shift {
        n >>= 1;
        trig += n;
    }
    let trig = &MDCT_TWIDDLES[trig..];
    let n2 = n >> 1;
    let n4 = n >> 2;
    let bitrev: &[i16] = match shift {
        0 => &FFT_BITREV480,
        1 => &FFT_BITREV240,
        2 => &FFT_BITREV120,
        _ => &FFT_BITREV60,
    };
    let mut buf = [Cpx::default(); 480];
    let f = &mut buf[..n4];
    // Pre-rotate, storing in bit-reversed order.
    {
        let mut xp1 = 0usize;
        let mut xp2 = stride * (n2 - 1);
        for i in 0..n4 {
            let rev = bitrev[i] as usize;
            let yr = s_mul(input[xp2], trig[i]).wrapping_add(s_mul(input[xp1], trig[n4 + i]));
            let yi = s_mul(input[xp1], trig[i]).wrapping_sub(s_mul(input[xp2], trig[n4 + i]));
            f[rev] = Cpx { r: yi, i: yr };
            xp1 += 2 * stride;
            xp2 = xp2.wrapping_sub(2 * stride);
        }
    }
    fft_impl(shift, f);
    // Post-rotate and de-shuffle from both ends at once (in place).
    let half = overlap >> 1;
    {
        // The FFT output viewed as n2 interleaved scalars at out[half..].
        let y = &mut out[half..half + n2];
        for (k, c) in f.iter().enumerate() {
            y[2 * k] = c.r;
            y[2 * k + 1] = c.i;
        }
        let mut p0 = 0usize;
        let mut p1 = n2 - 2;
        for i in 0..(n4 + 1) >> 1 {
            let re = y[p0 + 1];
            let im = y[p0];
            let t0 = trig[i];
            let t1 = trig[n4 + i];
            let yr = s_mul(re, t0).wrapping_add(s_mul(im, t1));
            let yi = s_mul(re, t1).wrapping_sub(s_mul(im, t0));
            let re = y[p1 + 1];
            let im = y[p1];
            y[p0] = yr;
            y[p1 + 1] = yi;
            let t0 = trig[n4 - i - 1];
            let t1 = trig[n2 - i - 1];
            let yr = s_mul(re, t0).wrapping_add(s_mul(im, t1));
            let yi = s_mul(re, t1).wrapping_sub(s_mul(im, t0));
            y[p1] = yr;
            y[p0 + 1] = yi;
            p0 += 2;
            p1 = p1.wrapping_sub(2);
        }
    }
    // Mirror on both sides for TDAC.
    for i in 0..overlap / 2 {
        let x1 = out[overlap - 1 - i];
        let x2 = out[i];
        let wp1 = WINDOW[i];
        let wp2 = WINDOW[overlap - 1 - i];
        out[i] = mult16_32_q15(wp2, x2).wrapping_sub(mult16_32_q15(wp1, x1));
        out[overlap - 1 - i] = mult16_32_q15(wp1, x2).wrapping_add(mult16_32_q15(wp2, x1));
    }
}
