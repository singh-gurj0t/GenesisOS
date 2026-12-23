//! Pyramid vector quantisation (RFC 6716 section 4.3.4, libopus `vq.c`
//! and `cwrs.c`): a band's shape is a vector of K signed unit pulses,
//! sent as its index among all such vectors, then normalised and spread.

use super::tables::{PVQ_U_DATA, PVQ_U_ROW, SPREAD_FACTOR};
use crate::opus::fixed::*;
use crate::opus::range::RangeDecoder;

pub const SPREAD_NONE: i32 = 0;
pub const SPREAD_NORMAL: i32 = 2;
pub const SPREAD_AGGRESSIVE: i32 = 3;

#[inline]
fn u_row(n: usize) -> &'static [u32] {
    &PVQ_U_DATA[PVQ_U_ROW[n] as usize..]
}
/// U(N, K), the number of vectors... (symmetric in N and K).
#[inline]
fn pvq_u(n: i32, k: i32) -> u32 {
    u_row(n.min(k) as usize)[n.max(k) as usize]
}
#[inline]
fn pvq_v(n: i32, k: i32) -> u32 {
    pvq_u(n, k).wrapping_add(pvq_u(n, k + 1))
}

/// Turns codeword `i` back into the pulse vector `y`; returns its energy.
fn cwrsi(mut n: i32, mut k: i32, mut i: u32, y: &mut [i32]) -> i32 {
    let mut yy = 0i32;
    let mut idx = 0usize;
    while n > 2 {
        let val;
        if k >= n {
            let row = u_row(n as usize);
            let mut p = row[(k + 1) as usize];
            let s: i32 = -((i >= p) as i32);
            i -= p & s as u32;
            let k0 = k;
            let q = row[n as usize];
            if q > i {
                k = n;
                loop {
                    k -= 1;
                    p = u_row(k as usize)[n as usize];
                    if p <= i {
                        break;
                    }
                }
            } else {
                p = row[k as usize];
                while p > i {
                    k -= 1;
                    p = row[k as usize];
                }
            }
            i -= p;
            val = (k0 - k + s) ^ s;
        } else {
            let p = u_row(k as usize)[n as usize];
            let q = u_row((k + 1) as usize)[n as usize];
            if p <= i && i < q {
                i -= p;
                y[idx] = 0;
                idx += 1;
                n -= 1;
                continue;
            }
            let s: i32 = -((i >= q) as i32);
            i -= q & s as u32;
            let k0 = k;
            let mut p;
            loop {
                k -= 1;
                p = u_row(k as usize)[n as usize];
                if p <= i {
                    break;
                }
            }
            i -= p;
            val = (k0 - k + s) ^ s;
        }
        y[idx] = val;
        idx += 1;
        yy = mac16_16(yy, val, val);
        n -= 1;
    }
    // n == 2
    let p = (2 * k + 1) as u32;
    let s: i32 = -((i >= p) as i32);
    i -= p & s as u32;
    let k0 = k;
    k = ((i + 1) >> 1) as i32;
    if k != 0 {
        i -= (2 * k - 1) as u32;
    }
    let val = (k0 - k + s) ^ s;
    y[idx] = val;
    yy = mac16_16(yy, val, val);
    // n == 1
    let s = -(i as i32);
    let val = (k + s) ^ s;
    y[idx + 1] = val;
    mac16_16(yy, val, val)
}

pub fn decode_pulses(y: &mut [i32], n: i32, k: i32, rd: &mut RangeDecoder) -> i32 {
    let i = rd.uint(pvq_v(n, k));
    cwrsi(n, k, i, y)
}

fn exp_rotation1(x: &mut [i16], len: usize, stride: usize, c: i16, s: i16) {
    let ms = -(s as i32);
    for i in 0..len - stride {
        let x1 = x[i] as i32;
        let x2 = x[i + stride] as i32;
        x[i + stride] = pshr32(mac16_16(mult16_16(c, x2), s, x1), 15) as i16;
        x[i] = pshr32(mac16_16(mult16_16(c, x1), ms, x2), 15) as i16;
    }
    if len >= 2 * stride + 1 {
        for i in (0..=len - 2 * stride - 1).rev() {
            let x1 = x[i] as i32;
            let x2 = x[i + stride] as i32;
            x[i + stride] = pshr32(mac16_16(mult16_16(c, x2), s, x1), 15) as i16;
            x[i] = pshr32(mac16_16(mult16_16(c, x1), ms, x2), 15) as i16;
        }
    }
}

pub fn exp_rotation(x: &mut [i16], len: i32, dir: i32, stride: i32, k: i32, spread: i32) {
    if 2 * k >= len || spread == SPREAD_NONE {
        return;
    }
    let factor = SPREAD_FACTOR[(spread - 1) as usize] as i32;
    let gain = celt_div(mult16_16(Q15ONE, len), len + factor * k) as i16;
    let theta = (mult16_16_q15(gain, gain) >> 1) as i16;
    let c = celt_cos_norm(theta as i32);
    let s = celt_cos_norm(sub16(Q15ONE, theta));
    let mut stride2 = 0;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let len = (len as u32 / stride as u32) as usize;
    for i in 0..stride as usize {
        let band = &mut x[i * len..(i + 1) * len];
        if dir < 0 {
            if stride2 != 0 {
                exp_rotation1(band, len, stride2 as usize, s, c);
            }
            exp_rotation1(band, len, 1, c, s);
        } else {
            exp_rotation1(band, len, 1, c, -s);
            if stride2 != 0 {
                exp_rotation1(band, len, stride2 as usize, s, -c);
            }
        }
    }
}

fn normalise_residual(iy: &[i32], x: &mut [i16], ryy: i32, gain: i16) {
    let k = celt_ilog2(ryy) >> 1;
    let t = vshr32(ryy, 2 * (k - 7));
    let g = mult16_16_p15(celt_rsqrt_norm(t), gain) as i16;
    for (xi, &yi) in x.iter_mut().zip(iy) {
        *xi = pshr32(mult16_16(g, yi), k + 1) as i16;
    }
}

fn extract_collapse_mask(iy: &[i32], n: i32, b: i32) -> u32 {
    if b <= 1 {
        return 1;
    }
    let n0 = (n as u32 / b as u32) as usize;
    let mut mask = 0u32;
    for i in 0..b as usize {
        let mut tmp = 0i32;
        for j in 0..n0 {
            tmp |= iy[i * n0 + j];
        }
        mask |= ((tmp != 0) as u32) << i;
    }
    mask
}

/// Decodes a band's shape into `x` (`n` long, `k` pulses), scaled to
/// `gain`; returns which of the `b` short blocks got pulses.
pub fn alg_unquant(x: &mut [i16], n: i32, k: i32, spread: i32, b: i32, rd: &mut RangeDecoder, gain: i16) -> u32 {
    let mut iy = [0i32; 176];
    let iy = &mut iy[..n as usize];
    let ryy = decode_pulses(iy, n, k, rd);
    normalise_residual(iy, &mut x[..n as usize], ryy, gain);
    exp_rotation(x, n, -1, b, k, spread);
    extract_collapse_mask(iy, n, b)
}

pub fn inner_prod(x: &[i16], y: &[i16]) -> i32 {
    let mut s = 0i32;
    for (&a, &b) in x.iter().zip(y) {
        s = mac16_16(s, a, b);
    }
    s
}

pub fn renormalise_vector(x: &mut [i16], gain: i16) {
    let e = 1i32.wrapping_add(inner_prod(x, x));
    let k = celt_ilog2(e) >> 1;
    let t = vshr32(e, 2 * (k - 7));
    let g = mult16_16_p15(celt_rsqrt_norm(t), gain) as i16;
    for v in x.iter_mut() {
        *v = pshr32(mult16_16(g, *v), k + 1) as i16;
    }
}
