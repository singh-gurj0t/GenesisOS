//! SILK's fixed-point arithmetic (libopus `SigProc_FIX.h`, `macros.h`,
//! `Inlines.h`, `log2lin.c`, `lin2log.c`), with the same truncation,
//! rounding and wrap-around.

#![allow(dead_code)]

#[inline(always)]
pub fn smulwb(a: i32, b: i32) -> i32 {
    ((a as i64 * (b as i16) as i64) >> 16) as i32
}
#[inline(always)]
pub fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(((b as i64 * (c as i16) as i64) >> 16) as i32)
}
#[inline(always)]
pub fn smulwt(a: i32, b: i32) -> i32 {
    ((a as i64 * (b >> 16) as i64) >> 16) as i32
}
#[inline(always)]
pub fn smulbb(a: i32, b: i32) -> i32 {
    (a as i16 as i32) * (b as i16 as i32)
}
#[inline(always)]
pub fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add((b as i16 as i32) * (c as i16 as i32))
}
#[inline(always)]
pub fn smultt(a: i32, b: i32) -> i32 {
    (a >> 16) * (b >> 16)
}
#[inline(always)]
pub fn smulww(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}
#[inline(always)]
pub fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(((b as i64 * c as i64) >> 16) as i32)
}
#[inline(always)]
pub fn smmul(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 32) as i32
}
#[inline(always)]
pub fn rshift_round(a: i32, shift: i32) -> i32 {
    if shift == 1 { (a >> 1) + (a & 1) } else { ((a >> (shift - 1)) + 1) >> 1 }
}
#[inline(always)]
pub fn rshift_round64(a: i64, shift: i32) -> i64 {
    if shift == 1 { (a >> 1) + (a & 1) } else { ((a >> (shift - 1)) + 1) >> 1 }
}
#[inline(always)]
pub fn lshift(a: i32, shift: i32) -> i32 {
    ((a as u32) << shift) as i32
}
#[inline(always)]
pub fn sat16(a: i32) -> i32 {
    a.clamp(i16::MIN as i32, i16::MAX as i32)
}
#[inline(always)]
pub fn add_sat32(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}
#[inline(always)]
pub fn sub_sat32(a: i32, b: i32) -> i32 {
    a.saturating_sub(b)
}
#[inline(always)]
pub fn limit(a: i32, l1: i32, l2: i32) -> i32 {
    if l1 > l2 { a.clamp(l2, l1) } else { a.clamp(l1, l2) }
}
#[inline(always)]
pub fn lshift_sat32(a: i32, shift: i32) -> i32 {
    lshift(limit(a, i32::MIN >> shift, i32::MAX >> shift), shift)
}
#[inline(always)]
pub fn clz32(x: i32) -> i32 {
    (x as u32).leading_zeros() as i32
}
#[inline(always)]
pub fn abs(a: i32) -> i32 {
    if a > 0 { a } else { a.wrapping_neg() }
}

pub fn ror32(a: i32, rot: i32) -> i32 {
    let x = a as u32;
    if rot == 0 {
        a
    } else if rot < 0 {
        let m = (-rot) as u32;
        ((x << m) | (x >> (32 - m))) as i32
    } else {
        let r = rot as u32;
        ((x << (32 - r)) | (x >> r)) as i32
    }
}

/// Leading zeros, and the 7 bits after the leading one.
pub fn clz_frac(x: i32) -> (i32, i32) {
    let lz = clz32(x);
    (lz, ror32(x, 24 - lz) & 0x7f)
}

pub fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let (lz, frac_q7) = clz_frac(x);
    let mut y = if lz & 1 != 0 { 32768 } else { 46214 };
    y >>= lz >> 1;
    smlawb(y, y, smulbb(213, frac_q7))
}

/// (a << q) / b, approximately.
pub fn div32_varq(a32: i32, b32: i32, qres: i32) -> i32 {
    let a_headrm = clz32(abs(a32)) - 1;
    let mut a32_nrm = lshift(a32, a_headrm);
    let b_headrm = clz32(abs(b32)) - 1;
    let b32_nrm = lshift(b32, b_headrm);
    let b32_inv = (i32::MAX >> 2) / (b32_nrm >> 16);
    let mut result = smulwb(a32_nrm, b32_inv);
    a32_nrm = a32_nrm.wrapping_sub(lshift(smmul(b32_nrm, result), 3));
    result = smlawb(result, a32_nrm, b32_inv);
    let lshift_ = 29 + a_headrm - b_headrm - qres;
    if lshift_ < 0 {
        lshift_sat32(result, -lshift_)
    } else if lshift_ < 32 {
        result >> lshift_
    } else {
        0
    }
}

/// (1 << q) / b, approximately.
pub fn inverse32_varq(b32: i32, qres: i32) -> i32 {
    let b_headrm = clz32(abs(b32)) - 1;
    let b32_nrm = lshift(b32, b_headrm);
    let b32_inv = (i32::MAX >> 2) / (b32_nrm >> 16);
    let mut result = lshift(b32_inv, 16);
    let err_q32 = lshift((1i32 << 29).wrapping_sub(smulwb(b32_nrm, b32_inv)), 3);
    result = smlaww(result, err_q32, b32_inv);
    let lshift_ = 61 - b_headrm - qres;
    if lshift_ <= 0 {
        lshift_sat32(result, -lshift_)
    } else if lshift_ < 32 {
        result >> lshift_
    } else {
        0
    }
}

/// 2^(x/128).
pub fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    } else if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let mut out = lshift(1, in_log_q7 >> 7);
    let frac_q7 = in_log_q7 & 0x7f;
    if in_log_q7 < 2048 {
        out = out.wrapping_add(out.wrapping_mul(smlawb(frac_q7, smulbb(frac_q7, 128 - frac_q7), -174)) >> 7);
    } else {
        out = out.wrapping_add((out >> 7).wrapping_mul(smlawb(frac_q7, smulbb(frac_q7, 128 - frac_q7), -174)));
    }
    out
}

/// 128 * log2(x).
pub fn lin2log(in_lin: i32) -> i32 {
    let (lz, frac_q7) = clz_frac(in_lin);
    smlawb(frac_q7, frac_q7 * (128 - frac_q7), 179) + lshift(31 - lz, 7)
}

pub const RAND_MULTIPLIER: i32 = 196314165;
pub const RAND_INCREMENT: i32 = 907633515;
#[inline(always)]
pub fn rand(seed: i32) -> i32 {
    RAND_INCREMENT.wrapping_add(seed.wrapping_mul(RAND_MULTIPLIER))
}

/// Number of bits right shift so the energy of `x` fits in 32 bits, and
/// the energy after that shift.
pub fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let len = x.len() as i32;
    let mut shft = 31 - clz32(len);
    let mut nrg = len;
    let mut i = 0usize;
    while (i as i32) < len - 1 {
        let mut t = smulbb(x[i] as i32, x[i] as i32) as u32;
        t = t.wrapping_add(smulbb(x[i + 1] as i32, x[i + 1] as i32) as u32);
        nrg = (nrg as u32).wrapping_add(t >> shft) as i32;
        i += 2;
    }
    if (i as i32) < len {
        let t = smulbb(x[i] as i32, x[i] as i32) as u32;
        nrg = (nrg as u32).wrapping_add(t >> shft) as i32;
    }
    shft = 0.max(shft + 3 - clz32(nrg));
    nrg = 0;
    i = 0;
    while (i as i32) < len - 1 {
        let mut t = smulbb(x[i] as i32, x[i] as i32) as u32;
        t = t.wrapping_add(smulbb(x[i + 1] as i32, x[i + 1] as i32) as u32);
        nrg = (nrg as u32).wrapping_add(t >> shft) as i32;
        i += 2;
    }
    if (i as i32) < len {
        let t = smulbb(x[i] as i32, x[i] as i32) as u32;
        nrg = (nrg as u32).wrapping_add(t >> shft) as i32;
    }
    (nrg, shft)
}
