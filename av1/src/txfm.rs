//! The inverse transforms (section 7.13): DCT 4-64, ADST 4-16, identity
//! 4-32 and the Walsh-Hadamard transform, as the specification's butterfly
//! steps, and the 2-D process that applies them to a block.

use crate::tables::*;

#[inline]
fn round2(x: i64, n: u32) -> i64 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

/// 6-bit reversals: brev(n, x) is BREV6[x] >> (6 - n) for x < 1 << n.
static BREV6: [u8; 64] = {
    let mut t = [0u8; 64];
    let mut x = 0;
    while x < 64 {
        let mut r = 0;
        let mut i = 0;
        while i < 6 {
            r |= ((x >> i) & 1) << (5 - i);
            i += 1;
        }
        t[x] = r as u8;
        x += 1;
    }
    t
};

#[inline]
fn brev(num_bits: u32, x: usize) -> usize {
    (BREV6[x] >> (6 - num_bits)) as usize
}

/// cos128( angle ) for angle & 255, from Cos128_Lookup.
static COS128: [i32; 256] = {
    let mut t = [0i32; 256];
    let mut a = 0;
    while a < 256 {
        t[a] = if a <= 64 {
            Cos128_Lookup[a] as i32
        } else if a <= 128 {
            -(Cos128_Lookup[128 - a] as i32)
        } else if a <= 192 {
            -(Cos128_Lookup[a - 128] as i32)
        } else {
            Cos128_Lookup[256 - a] as i32
        };
        a += 1;
    }
    t
};

#[inline]
fn cos128(angle: i32) -> i64 {
    COS128[(angle & 255) as usize] as i64
}

fn sin128(angle: i32) -> i64 {
    cos128(angle - 64)
}

/// B( a, b, angle, flip ).
#[inline]
fn bf(t: &mut [i32], a: usize, b: usize, angle: i32, flip: bool) {
    let x = t[a] as i64 * cos128(angle) - t[b] as i64 * sin128(angle);
    let y = t[a] as i64 * sin128(angle) + t[b] as i64 * cos128(angle);
    t[a] = round2(x, 12) as i32;
    t[b] = round2(y, 12) as i32;
    if flip {
        t.swap(a, b);
    }
}

/// H( a, b, flip, r ).
#[inline]
fn hd(t: &mut [i32], a: usize, b: usize, flip: bool, r: u32) {
    let (a, b) = if flip { (b, a) } else { (a, b) };
    let x = t[a] as i64;
    let y = t[b] as i64;
    let lo = -(1i64 << (r - 1));
    let hi = (1i64 << (r - 1)) - 1;
    t[a] = (x + y).clamp(lo, hi) as i32;
    t[b] = (x - y).clamp(lo, hi) as i32;
}

/// The inverse DCT of length 1 << n (section 7.13.2.3).
pub fn inverse_dct(t: &mut [i32], n: u32, r: u32) {
    let len = 1usize << n;
    let mut copy = [0i32; 64];
    copy[..len].copy_from_slice(&t[..len]);
    for i in 0..len {
        t[i] = copy[brev(n, i)];
    }
    if n == 6 {
        for i in 0..16 {
            bf(t, 32 + i, 63 - i, 63 - 4 * brev(4, i) as i32, false);
        }
    }
    if n >= 5 {
        for i in 0..8 {
            bf(t, 16 + i, 31 - i, 6 + ((brev(3, 7 - i) as i32) << 3), false);
        }
    }
    if n == 6 {
        for i in 0..16 {
            hd(t, 32 + i * 2, 33 + i * 2, i & 1 != 0, r);
        }
    }
    if n >= 4 {
        for i in 0..4 {
            bf(t, 8 + i, 15 - i, 12 + ((brev(2, 3 - i) as i32) << 4), false);
        }
    }
    if n >= 5 {
        for i in 0..8 {
            hd(t, 16 + 2 * i, 17 + 2 * i, i & 1 != 0, r);
        }
    }
    if n == 6 {
        for i in 0..4 {
            for j in 0..2 {
                bf(t, 62 - i * 4 - j, 33 + i * 4 + j, 60 - 16 * brev(2, i) as i32 + 64 * j as i32, true);
            }
        }
    }
    if n >= 3 {
        for i in 0..2 {
            bf(t, 4 + i, 7 - i, 56 - 32 * i as i32, false);
        }
    }
    if n >= 4 {
        for i in 0..4 {
            hd(t, 8 + 2 * i, 9 + 2 * i, i & 1 != 0, r);
        }
    }
    if n >= 5 {
        for i in 0..2 {
            for j in 0..2 {
                bf(t, 30 - 4 * i - j, 17 + 4 * i + j, 24 + ((j as i32) << 6) + (((1 - i) as i32) << 5), true);
            }
        }
    }
    if n == 6 {
        for i in 0..8 {
            for j in 0..2 {
                hd(t, 32 + i * 4 + j, 35 + i * 4 - j, i & 1 != 0, r);
            }
        }
    }
    for i in 0..2 {
        bf(t, 2 * i, 2 * i + 1, 32 + 16 * i as i32, i == 0);
    }
    if n >= 3 {
        for i in 0..2 {
            hd(t, 4 + 2 * i, 5 + 2 * i, i != 0, r);
        }
    }
    if n >= 4 {
        for i in 0..2 {
            bf(t, 14 - i, 9 + i, 48 + 64 * i as i32, true);
        }
    }
    if n >= 5 {
        for i in 0..4 {
            for j in 0..2 {
                hd(t, 16 + 4 * i + j, 19 + 4 * i - j, i & 1 != 0, r);
            }
        }
    }
    if n == 6 {
        for i in 0..2 {
            for j in 0..4 {
                bf(t, 61 - i * 8 - j, 34 + i * 8 + j, 56 - i as i32 * 32 + (j as i32 >> 1) * 64, true);
            }
        }
    }
    for i in 0..2 {
        hd(t, i, 3 - i, false, r);
    }
    if n >= 3 {
        bf(t, 6, 5, 32, true);
    }
    if n >= 4 {
        for i in 0..2 {
            for j in 0..2 {
                hd(t, 8 + 4 * i + j, 11 + 4 * i - j, i != 0, r);
            }
        }
    }
    if n >= 5 {
        for i in 0..4 {
            bf(t, 29 - i, 18 + i, 48 + (i as i32 >> 1) * 64, true);
        }
    }
    if n == 6 {
        for i in 0..4 {
            for j in 0..4 {
                hd(t, 32 + 8 * i + j, 39 + 8 * i - j, i & 1 != 0, r);
            }
        }
    }
    if n >= 3 {
        for i in 0..4 {
            hd(t, i, 7 - i, false, r);
        }
    }
    if n >= 4 {
        for i in 0..2 {
            bf(t, 13 - i, 10 + i, 32, true);
        }
    }
    if n >= 5 {
        for i in 0..2 {
            for j in 0..4 {
                hd(t, 16 + i * 8 + j, 23 + i * 8 - j, i != 0, r);
            }
        }
    }
    if n == 6 {
        for i in 0..8 {
            bf(t, 59 - i, 36 + i, if i < 4 { 48 } else { 112 }, true);
        }
    }
    if n >= 4 {
        for i in 0..8 {
            hd(t, i, 15 - i, false, r);
        }
    }
    if n >= 5 {
        for i in 0..4 {
            bf(t, 27 - i, 20 + i, 32, true);
        }
    }
    if n == 6 {
        for i in 0..8 {
            hd(t, 32 + i, 47 - i, false, r);
            hd(t, 48 + i, 63 - i, true, r);
        }
    }
    if n >= 5 {
        for i in 0..16 {
            hd(t, i, 31 - i, false, r);
        }
    }
    if n == 6 {
        for i in 0..8 {
            bf(t, 55 - i, 40 + i, 32, true);
        }
    }
    if n == 6 {
        for i in 0..32 {
            hd(t, i, 63 - i, false, r);
        }
    }
}

fn adst_in_permute(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    let mut copy = [0i32; 16];
    copy[..n0].copy_from_slice(&t[..n0]);
    for i in 0..n0 {
        let idx = if i & 1 != 0 { i - 1 } else { n0 - i - 1 };
        t[i] = copy[idx];
    }
}

fn adst_out_permute(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    let mut copy = [0i32; 16];
    copy[..n0].copy_from_slice(&t[..n0]);
    for i in 0..n0 {
        let a = (i >> 3) & 1;
        let b = ((i >> 2) & 1) ^ ((i >> 3) & 1);
        let c = ((i >> 1) & 1) ^ ((i >> 2) & 1);
        let d = (i & 1) ^ ((i >> 1) & 1);
        let idx = ((d << 3) | (c << 2) | (b << 1) | a) >> (4 - n);
        t[i] = if i & 1 != 0 { -copy[idx] } else { copy[idx] };
    }
}

fn inverse_adst4(t: &mut [i32]) {
    let (s1, s2, s3, s4) = (SINPI_1_9 as i64, SINPI_2_9 as i64, SINPI_3_9 as i64, SINPI_4_9 as i64);
    let t0 = t[0] as i64;
    let t1 = t[1] as i64;
    let t2 = t[2] as i64;
    let t3 = t[3] as i64;
    let mut s = [0i64; 7];
    s[0] = s1 * t0;
    s[1] = s2 * t0;
    s[2] = s3 * t1;
    s[3] = s4 * t2;
    s[4] = s1 * t2;
    s[5] = s2 * t3;
    s[6] = s4 * t3;
    let a7 = t0 - t2;
    let b7 = a7 + t3;
    s[0] += s[3];
    s[1] -= s[4];
    s[3] = s[2];
    s[2] = s3 * b7;
    s[0] += s[5];
    s[1] -= s[6];
    let x0 = s[0] + s[3];
    let x1 = s[1] + s[3];
    let x2 = s[2];
    let x3 = s[0] + s[1] - s[3];
    t[0] = round2(x0, 12) as i32;
    t[1] = round2(x1, 12) as i32;
    t[2] = round2(x2, 12) as i32;
    t[3] = round2(x3, 12) as i32;
}

fn inverse_adst8(t: &mut [i32], r: u32) {
    adst_in_permute(t, 3);
    for i in 0..4 {
        bf(t, 2 * i, 2 * i + 1, 60 - 16 * i as i32, true);
    }
    for i in 0..4 {
        hd(t, i, 4 + i, false, r);
    }
    for i in 0..2 {
        bf(t, 4 + 3 * i, 5 + i, 48 - 32 * i as i32, true);
    }
    for i in 0..2 {
        for j in 0..2 {
            hd(t, 4 * j + i, 2 + 4 * j + i, false, r);
        }
    }
    for i in 0..2 {
        bf(t, 2 + 4 * i, 3 + 4 * i, 32, true);
    }
    adst_out_permute(t, 3);
}

fn inverse_adst16(t: &mut [i32], r: u32) {
    adst_in_permute(t, 4);
    for i in 0..8 {
        bf(t, 2 * i, 2 * i + 1, 62 - 8 * i as i32, true);
    }
    for i in 0..8 {
        hd(t, i, 8 + i, false, r);
    }
    for i in 0..2 {
        bf(t, 8 + 2 * i, 9 + 2 * i, 56 - 32 * i as i32, true);
        bf(t, 13 + 2 * i, 12 + 2 * i, 8 + 32 * i as i32, true);
    }
    for i in 0..4 {
        for j in 0..2 {
            hd(t, 8 * j + i, 4 + 8 * j + i, false, r);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            bf(t, 4 + 8 * j + 3 * i, 5 + 8 * j + i, 48 - 32 * i as i32, true);
        }
    }
    for i in 0..2 {
        for j in 0..4 {
            hd(t, 4 * j + i, 2 + 4 * j + i, false, r);
        }
    }
    for i in 0..4 {
        bf(t, 2 + 4 * i, 3 + 4 * i, 32, true);
    }
    adst_out_permute(t, 4);
}

pub fn inverse_adst(t: &mut [i32], n: u32, r: u32) {
    match n {
        2 => inverse_adst4(t),
        3 => inverse_adst8(t, r),
        _ => inverse_adst16(t, r),
    }
}

pub fn inverse_identity(t: &mut [i32], n: u32) {
    let len = 1usize << n;
    for v in t[..len].iter_mut() {
        *v = match n {
            2 => round2(*v as i64 * 5793, 12) as i32,
            3 => *v * 2,
            4 => round2(*v as i64 * 11586, 12) as i32,
            _ => *v * 4,
        };
    }
}

fn inverse_wht(t: &mut [i32], shift: u32) {
    let mut a = t[0] >> shift;
    let mut c = t[1] >> shift;
    let mut d = t[2] >> shift;
    let mut b = t[3] >> shift;
    a += c;
    d -= b;
    let e = (a - d) >> 1;
    b = e - b;
    c = e - c;
    a -= b;
    d += c;
    t[0] = a;
    t[1] = b;
    t[2] = c;
    t[3] = d;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dct,
    Adst,
    Identity,
}

fn row_kind(tx_type: usize) -> Kind {
    match tx_type {
        DCT_DCT | ADST_DCT | FLIPADST_DCT | H_DCT => Kind::Dct,
        DCT_ADST | ADST_ADST | DCT_FLIPADST | FLIPADST_FLIPADST | ADST_FLIPADST | FLIPADST_ADST | H_ADST
        | H_FLIPADST => Kind::Adst,
        _ => Kind::Identity,
    }
}

fn col_kind(tx_type: usize) -> Kind {
    match tx_type {
        DCT_DCT | DCT_ADST | DCT_FLIPADST | V_DCT => Kind::Dct,
        ADST_DCT | ADST_ADST | FLIPADST_DCT | FLIPADST_FLIPADST | ADST_FLIPADST | FLIPADST_ADST | V_ADST
        | V_FLIPADST => Kind::Adst,
        _ => Kind::Identity,
    }
}

/// The 2-D inverse transform process (section 7.13.3): `dequant` holds the
/// block's coefficients in rows of `min(w, 32)`, of which only the first
/// `rows` may be nonzero (and only the first coefficient when `dc_only`);
/// `residual` gets w * h values in rows of w.
#[allow(clippy::too_many_arguments)]
pub fn inverse_transform_2d(
    dequant: &[i32],
    residual: &mut [i32],
    tx_sz: usize,
    tx_type: usize,
    lossless: bool,
    bit_depth: u32,
    rows: usize,
    dc_only: bool,
) {
    let log2w = Tx_Width_Log2[tx_sz] as u32;
    let log2h = Tx_Height_Log2[tx_sz] as u32;
    let w = 1usize << log2w;
    let h = 1usize << log2h;
    let tw = w.min(32);
    let row_shift = if lossless { 0 } else { Transform_Row_Shift[tx_sz] as u32 };
    let col_shift = if lossless { 0 } else { 4 };
    let row_clamp = bit_depth + 8;
    let col_clamp = (bit_depth + 6).max(16);
    let rk = row_kind(tx_type);
    let ck = col_kind(tx_type);
    let lo = -(1i64 << (col_clamp - 1));
    let hi = (1i64 << (col_clamp - 1)) - 1;
    if dc_only && !lossless && rk == Kind::Dct && ck == Kind::Dct {
        // The DCT of (a, 0, 0, ...) is Round2(a * 2896, 12) everywhere
        // (clamped by the butterflies' H steps): the block is one value.
        let mut dc = dequant[0] as i64;
        if log2w.abs_diff(log2h) == 1 {
            dc = round2(dc * 2896, 12);
        }
        let rlo = -(1i64 << (row_clamp - 1));
        let rhi = (1i64 << (row_clamp - 1)) - 1;
        let r0 = round2(round2(dc * 2896, 12).clamp(rlo, rhi), row_shift).clamp(lo, hi);
        let v = round2(round2(r0 * 2896, 12).clamp(lo, hi), col_shift);
        residual[..w * h].fill(v as i32);
        return;
    }
    let mut t = [0i32; 64];
    for i in 0..h {
        if i >= rows {
            // A row of zeros transforms to zeros.
            residual[i * w..(i + 1) * w].fill(0);
            continue;
        }
        for j in 0..w {
            t[j] = if i < 32 && j < 32 { dequant[i * tw + j] } else { 0 };
        }
        if log2w.abs_diff(log2h) == 1 {
            for v in t[..w].iter_mut() {
                *v = round2(*v as i64 * 2896, 12) as i32;
            }
        }
        if lossless {
            inverse_wht(&mut t, 2);
        } else {
            match rk {
                Kind::Dct => inverse_dct(&mut t, log2w, row_clamp),
                Kind::Adst => inverse_adst(&mut t, log2w, row_clamp),
                Kind::Identity => inverse_identity(&mut t, log2w),
            }
        }
        for j in 0..w {
            residual[i * w + j] = (round2(t[j] as i64, row_shift)).clamp(lo, hi) as i32;
        }
    }
    for j in 0..w {
        for i in 0..h {
            t[i] = residual[i * w + j];
        }
        if lossless {
            inverse_wht(&mut t, 0);
        } else {
            match ck {
                Kind::Dct => inverse_dct(&mut t, log2h, col_clamp),
                Kind::Adst => inverse_adst(&mut t, log2h, col_clamp),
                Kind::Identity => inverse_identity(&mut t, log2h),
            }
        }
        for i in 0..h {
            residual[i * w + j] = round2(t[i] as i64, col_shift) as i32;
        }
    }
}
