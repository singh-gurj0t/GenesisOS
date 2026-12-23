//! Fixed-point arithmetic, as libopus's fixed-point build does it
//! (`fixed_generic.h`, `mathops`): Q-format multiplies with the same
//! truncation and rounding, and the same approximations of log, exp,
//! square root, reciprocal and cosine, so the output follows the reference
//! decoder's closely.
//!
//! The C code calls its 16-bit values `opus_val16` and its 32-bit ones
//! `opus_val32`; here they are `i16` and `i32`, and these functions take
//! anything that widens to `i32`, casting to 16 bits where the C macros
//! do.

#![allow(dead_code)]

#[inline(always)]
pub fn mult16_16(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (a.into() as i16 as i32) * (b.into() as i16 as i32)
}
#[inline(always)]
pub fn mult16_16su(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (a.into() as i16 as i32) * (b.into() as u16 as i32)
}
#[inline(always)]
pub fn mac16_16(c: i32, a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    c.wrapping_add(mult16_16(a, b))
}
#[inline(always)]
pub fn mult16_16_q11(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    mult16_16(a, b) >> 11
}
#[inline(always)]
pub fn mult16_16_q13(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    mult16_16(a, b) >> 13
}
#[inline(always)]
pub fn mult16_16_q14(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    mult16_16(a, b) >> 14
}
#[inline(always)]
pub fn mult16_16_q15(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    mult16_16(a, b) >> 15
}
#[inline(always)]
pub fn mult16_16_p13(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (4096 + mult16_16(a, b)) >> 13
}
#[inline(always)]
pub fn mult16_16_p14(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (8192 + mult16_16(a, b)) >> 14
}
#[inline(always)]
pub fn mult16_16_p15(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (16384i32).wrapping_add(mult16_16(a, b)) >> 15
}
#[inline(always)]
pub fn mult16_32_q15(a: impl Into<i32>, b: i32) -> i32 {
    ((a.into() as i16 as i64 * b as i64) >> 15) as i32
}
#[inline(always)]
pub fn mult16_32_q16(a: impl Into<i32>, b: i32) -> i32 {
    ((a.into() as i16 as i64 * b as i64) >> 16) as i32
}
#[inline(always)]
pub fn mult16_32_p16(a: impl Into<i32>, b: i32) -> i32 {
    ((a.into() as i16 as i64 * b as i64 + 32768) >> 16) as i32
}
#[inline(always)]
pub fn mult32_32_q31(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 31) as i32
}
#[inline(always)]
pub fn mult32_32_q16(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}
#[inline(always)]
pub fn mac16_32_q15(c: i32, a: impl Into<i32>, b: i32) -> i32 {
    let a = a.into();
    c.wrapping_add(mult16_16(a, b >> 15).wrapping_add(mult16_16(a, b & 0x7fff) >> 15))
}
#[inline(always)]
pub fn mac16_32_q16(c: i32, a: impl Into<i32>, b: i32) -> i32 {
    let a = a.into();
    c.wrapping_add(mult16_16(a, b >> 16).wrapping_add(mult16_16su(a, b & 0xffff) >> 16))
}
#[inline(always)]
pub fn shl32(a: i32, shift: i32) -> i32 {
    ((a as u32) << shift) as i32
}
#[inline(always)]
pub fn shl16(a: impl Into<i32>, shift: i32) -> i16 {
    ((a.into() as u16) << shift) as i16
}
#[inline(always)]
pub fn pshr32(a: i32, shift: i32) -> i32 {
    a.wrapping_add((1 << shift) >> 1) >> shift
}
#[inline(always)]
pub fn vshr32(a: i32, shift: i32) -> i32 {
    if shift > 0 { a >> shift } else { shl32(a, -shift) }
}
#[inline(always)]
pub fn round16(x: i32, a: i32) -> i16 {
    pshr32(x, a) as i16
}
#[inline(always)]
pub fn sround16(x: i32, a: i32) -> i16 {
    saturate(pshr32(x, a), 32767) as i16
}
#[inline(always)]
pub fn saturate(x: i32, a: i32) -> i32 {
    if x > a {
        a
    } else if x < -a {
        -a
    } else {
        x
    }
}
#[inline(always)]
pub fn sat16(x: i32) -> i16 {
    x.clamp(-32768, 32767) as i16
}
#[inline(always)]
pub fn add16(a: impl Into<i32>, b: impl Into<i32>) -> i16 {
    ((a.into() as i16 as i32) + (b.into() as i16 as i32)) as i16
}
#[inline(always)]
pub fn sub16(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (a.into() as i16 as i32) - (b.into() as i16 as i32)
}
#[inline(always)]
pub fn half32(x: i32) -> i32 {
    x >> 1
}
/// A constant in Q`bits`, rounded as `QCONST16` does.
pub const fn qconst16(x: f32, bits: u32) -> i16 {
    (0.5 + (x * (1u32 << bits) as f32) as f64) as i16
}
pub const fn qconst32(x: f32, bits: u32) -> i32 {
    (0.5 + (x * (1u32 << bits) as f32) as f64) as i32
}

pub const Q15ONE: i16 = 32767;
pub const SIG_SHIFT: i32 = 12;
pub const SIG_SAT: i32 = 300_000_000;
pub const DB_SHIFT: i32 = 10;

/// Multiplies two Q15 fractions, as the bit allocation needs exactly.
#[inline(always)]
pub fn frac_mul16(a: impl Into<i32>, b: impl Into<i32>) -> i32 {
    (16384 + (a.into() as i16 as i32) * (b.into() as i16 as i32)) >> 15
}

#[inline(always)]
pub fn celt_ilog2(x: i32) -> i32 {
    31 - (x as u32).leading_zeros() as i32
}
#[inline(always)]
pub fn celt_zlog2(x: i32) -> i32 {
    if x <= 0 { 0 } else { celt_ilog2(x) }
}

pub fn celt_maxabs16(x: &[i16]) -> i32 {
    let mut maxval = 0i16;
    let mut minval = 0i16;
    for &v in x {
        maxval = maxval.max(v);
        minval = minval.min(v);
    }
    (maxval as i32).max(-(minval as i32))
}
pub fn celt_maxabs32(x: &[i32]) -> i32 {
    let mut maxval = 0i32;
    let mut minval = 0i32;
    for &v in x {
        maxval = maxval.max(v);
        minval = minval.min(v);
    }
    maxval.max(minval.wrapping_neg())
}

/// floor(sqrt(val)), exactly.
pub fn isqrt32(mut val: u32) -> u32 {
    let mut g = 0u32;
    let mut bshift = (crate::opus::range::ilog(val) - 1) >> 1;
    let mut b = 1u32 << bshift;
    loop {
        let t = ((g << 1) + b) << bshift;
        if t <= val {
            g += b;
            val -= t;
        }
        b >>= 1;
        bshift -= 1;
        if bshift < 0 {
            break;
        }
    }
    g
}

/// log2(x): Q14 in, Q10 out.
pub fn celt_log2(x: i32) -> i16 {
    const C: [i16; 5] = [-6801 + (1 << (13 - DB_SHIFT)), 15746, -5217, 2545, -1401];
    if x == 0 {
        return -32767;
    }
    let i = celt_ilog2(x);
    let n = (vshr32(x, i - 15) - 32768 - 16384) as i16;
    let frac = add16(
        C[0],
        mult16_16_q15(n, add16(C[1], mult16_16_q15(n, add16(C[2], mult16_16_q15(n, add16(C[3], mult16_16_q15(n, C[4]))))))),
    );
    (shl16(i - 13, DB_SHIFT) as i32 + (frac >> (14 - DB_SHIFT)) as i32) as i16
}

pub fn celt_exp2_frac(x: i16) -> i32 {
    const D0: i16 = 16383;
    const D1: i16 = 22804;
    const D2: i16 = 14819;
    const D3: i16 = 10204;
    let frac = shl16(x, 4);
    add16(D0, mult16_16_q15(frac, add16(D1, mult16_16_q15(frac, add16(D2, mult16_16_q15(D3, frac)))))) as i32
}

/// 2^x: Q10 in, Q16 out.
pub fn celt_exp2(x: i16) -> i32 {
    let integer = (x >> 10) as i32;
    if integer > 14 {
        return 0x7f000000;
    } else if integer < -15 {
        return 0;
    }
    let frac = celt_exp2_frac((x as i32 - shl16(integer, 10) as i32) as i16);
    vshr32(frac, -integer - 2)
}

/// 1/x: Q15 in, Q16 out.
pub fn celt_rcp(x: i32) -> i32 {
    let i = celt_ilog2(x);
    let n = (vshr32(x, i - 15) - 32768) as i16;
    let mut r = add16(30840, mult16_16_q15(-15420, n));
    r = sub16(r, mult16_16_q15(r, add16(mult16_16_q15(r, n), add16(r, -32768)))) as i16;
    r = sub16(r, add16(1, mult16_16_q15(r, add16(mult16_16_q15(r, n), add16(r, -32768))))) as i16;
    vshr32(r as i32, i - 16)
}

#[inline]
pub fn celt_div(a: i32, b: i32) -> i32 {
    mult32_32_q31(a, celt_rcp(b))
}

pub fn frac_div32(a: i32, b: i32) -> i32 {
    let shift = celt_ilog2(b) - 29;
    let a = vshr32(a, shift);
    let b = vshr32(b, shift);
    let rcp = round16(celt_rcp(round16(b, 16) as i32), 3);
    let mut result = mult16_32_q15(rcp, a);
    let rem = pshr32(a, 2).wrapping_sub(mult32_32_q31(result, b));
    result = result.wrapping_add(shl32(mult16_32_q15(rcp, rem), 2));
    if result >= 536870912 {
        2147483647
    } else if result <= -536870912 {
        -2147483647
    } else {
        shl32(result, 2)
    }
}

/// 1/sqrt(x) for x in [0.25, 1): Q16 in, Q14 out.
pub fn celt_rsqrt_norm(x: i32) -> i16 {
    let n = (x - 32768) as i16;
    let r = add16(23557, mult16_16_q15(n, add16(-13490, mult16_16_q15(n, 6713))));
    let r2 = mult16_16_q15(r, r) as i16;
    let y = shl16(sub16(add16(mult16_16_q15(r2, n), r2), 16384), 1);
    add16(r, mult16_16_q15(r, mult16_16_q15(y, sub16(mult16_16_q15(y, 12288), 16384))))
}

/// sqrt(x): QX in, QX/2 out.
pub fn celt_sqrt(x: i32) -> i32 {
    const C: [i16; 5] = [23175, 11561, -3011, 1699, -664];
    if x == 0 {
        return 0;
    } else if x >= 1073741824 {
        return 32767;
    }
    let k = (celt_ilog2(x) >> 1) - 7;
    let x = vshr32(x, 2 * k);
    let n = (x - 32768) as i16;
    let rt = add16(
        C[0],
        mult16_16_q15(n, add16(C[1], mult16_16_q15(n, add16(C[2], mult16_16_q15(n, add16(C[3], mult16_16_q15(n, C[4]))))))),
    ) as i32;
    vshr32(rt, 7 - k)
}

fn cos_pi_2(x: i16) -> i16 {
    const L1: i32 = 32767;
    const L2: i32 = -7651;
    const L3: i32 = 8277;
    const L4: i32 = -626;
    let x2 = mult16_16_p15(x, x) as i16;
    add16(
        1,
        (32766i32).min(
            sub16(L1, x2) + mult16_16_p15(x2, L2 + mult16_16_p15(x2, L3 + mult16_16_p15(L4, x2))),
        ),
    )
}

pub fn celt_cos_norm(x: i32) -> i16 {
    let mut x = x & 0x0001ffff;
    if x > 1 << 16 {
        x = (1 << 17) - x;
    }
    if x & 0x00007fff != 0 {
        if x < 1 << 15 { cos_pi_2(x as i16) } else { -cos_pi_2((65536 - x) as i16) }
    } else if x & 0x0000ffff != 0 {
        0
    } else if x & 0x0001ffff != 0 {
        -32767
    } else {
        32767
    }
}

fn atan01(x: i16) -> i16 {
    const M1: i32 = 32767;
    const M2: i32 = -21;
    const M3: i32 = -11943;
    const M4: i32 = 4936;
    mult16_16_p15(x, M1 + mult16_16_p15(x, M2 + mult16_16_p15(x, M3 + mult16_16_p15(M4, x)))) as i16
}

/// atan2 for positive values, Q15 out (normalised by pi/4... as libopus).
pub fn celt_atan2p(y: i16, x: i16) -> i16 {
    if y < x {
        let arg = celt_div(shl32(y as i32, 15), x as i32).min(32767);
        atan01(arg as i16) >> 1
    } else {
        let arg = celt_div(shl32(x as i32, 15), y as i32).min(32767);
        (25736 - (atan01(arg as i16) >> 1) as i32) as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isqrt_matches() {
        for v in [1u32, 2, 3, 4, 15, 16, 17, 1000, 65535, 65536, 0xFFFF_FFFF] {
            let r = isqrt32(v) as u64;
            assert!(r * r <= v as u64 && (r + 1) * (r + 1) > v as u64, "{v}");
        }
    }

    #[test]
    fn qconst() {
        assert_eq!(qconst16(0.09375, 15), 3072);
        assert_eq!(qconst16(1.5, 10), 1536);
    }
}
