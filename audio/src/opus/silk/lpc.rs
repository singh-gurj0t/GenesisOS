//! SILK's spectral envelope (RFC 6716 sections 4.2.7.5.x, libopus
//! `NLSF_*.c`, `NLSF2A.c`, `LPC_*.c`, `bwexpander*.c`): normalised line
//! spectral frequencies from a two-stage codebook, made stable, and
//! turned into LPC filter coefficients.

use super::fix::*;
use super::tables::*;

pub const MAX_LPC_ORDER: usize = 16;

/// One of the two NLSF codebooks (narrow/medium band, or wideband).
pub struct NlsfCodebook {
    pub n_vectors: usize,
    pub order: usize,
    pub quant_step_size_q16: i32,
    pub cb1_nlsf_q8: &'static [u8],
    pub cb1_wght_q9: &'static [i16],
    pub cb1_icdf: &'static [u8],
    pub pred_q8: &'static [u8],
    pub ec_sel: &'static [u8],
    pub ec_icdf: &'static [u8],
    pub delta_min_q15: &'static [i16],
}

pub static NLSF_CB_NB_MB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 10,
    quant_step_size_q16: NLSF_QUANT_STEP_SIZE_NB_MB_Q16 as i32,
    cb1_nlsf_q8: &NLSF_CB1_NB_MB_Q8,
    cb1_wght_q9: &NLSF_CB1_WGHT_NB_MB_Q9,
    cb1_icdf: &NLSF_CB1_ICDF_NB_MB,
    pred_q8: &NLSF_PRED_NB_MB_Q8,
    ec_sel: &NLSF_CB2_SELECT_NB_MB,
    ec_icdf: &NLSF_CB2_ICDF_NB_MB,
    delta_min_q15: &NLSF_DELTA_MIN_NB_MB_Q15,
};

pub static NLSF_CB_WB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 16,
    quant_step_size_q16: NLSF_QUANT_STEP_SIZE_WB_Q16 as i32,
    cb1_nlsf_q8: &NLSF_CB1_WB_Q8,
    cb1_wght_q9: &NLSF_CB1_WGHT_WB_Q9,
    cb1_icdf: &NLSF_CB1_ICDF_WB,
    pred_q8: &NLSF_PRED_WB_Q8,
    ec_sel: &NLSF_CB2_SELECT_WB,
    ec_icdf: &NLSF_CB2_ICDF_WB,
    delta_min_q15: &NLSF_DELTA_MIN_WB_Q15,
};

const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;

/// Which second-stage probability table each coefficient uses, and its
/// backward predictor.
pub fn nlsf_unpack(ec_ix: &mut [i16], pred_q8: &mut [u8], cb: &NlsfCodebook, cb1_index: usize) {
    let sel = &cb.ec_sel[cb1_index * cb.order / 2..];
    for i in (0..cb.order).step_by(2) {
        let entry = sel[i / 2] as i32;
        ec_ix[i] = smulbb((entry >> 1) & 7, 2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as i16;
        pred_q8[i] = cb.pred_q8[i + (entry & 1) as usize * (cb.order - 1)];
        ec_ix[i + 1] = smulbb((entry >> 5) & 7, 2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as i16;
        pred_q8[i + 1] = cb.pred_q8[i + ((entry >> 4) & 1) as usize * (cb.order - 1) + 1];
    }
}

pub fn nlsf_decode(nlsf_q15: &mut [i16], indices: &[i8], cb: &NlsfCodebook) {
    let order = cb.order;
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut res_q10 = [0i16; MAX_LPC_ORDER];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, indices[0] as usize);
    // Residual dequantisation, backwards.
    let mut out_q10 = 0i32;
    for i in (0..order).rev() {
        let pred_q10 = smulbb(out_q10, pred_q8[i] as i16 as i32) >> 8;
        out_q10 = lshift(indices[i + 1] as i32, 10);
        if out_q10 > 0 {
            out_q10 -= const { (0.1f64 * 1024.0 + 0.5) as i32 };
        } else if out_q10 < 0 {
            out_q10 += const { (0.1f64 * 1024.0 + 0.5) as i32 };
        }
        out_q10 = smlawb(pred_q10, out_q10, cb.quant_step_size_q16);
        res_q10[i] = out_q10 as i16;
    }
    let base = indices[0] as usize * order;
    for i in 0..order {
        let tmp = (lshift(res_q10[i] as i32, 14) / cb.cb1_wght_q9[base + i] as i32) + lshift(cb.cb1_nlsf_q8[base + i] as i16 as i32, 7);
        nlsf_q15[i] = tmp.clamp(0, 32767) as i16;
    }
    nlsf_stabilize(&mut nlsf_q15[..order], cb.delta_min_q15);
}

/// Pushes the NLSFs apart to at least the minimum distances.
pub fn nlsf_stabilize(nlsf: &mut [i16], delta_min: &[i16]) {
    let l = nlsf.len();
    let mut loops = 0;
    while loops < 20 {
        let mut min_diff = nlsf[0] as i32 - delta_min[0] as i32;
        let mut ii = 0;
        for i in 1..l {
            let diff = nlsf[i] as i32 - (nlsf[i - 1] as i32 + delta_min[i] as i32);
            if diff < min_diff {
                min_diff = diff;
                ii = i;
            }
        }
        let diff = (1 << 15) - (nlsf[l - 1] as i32 + delta_min[l] as i32);
        if diff < min_diff {
            min_diff = diff;
            ii = l;
        }
        if min_diff >= 0 {
            return;
        }
        if ii == 0 {
            nlsf[0] = delta_min[0];
        } else if ii == l {
            nlsf[l - 1] = ((1 << 15) - delta_min[l] as i32) as i16;
        } else {
            let mut min_center = 0i32;
            for k in 0..ii {
                min_center += delta_min[k] as i32;
            }
            min_center += (delta_min[ii] >> 1) as i32;
            let mut max_center = 1i32 << 15;
            for k in (ii + 1..=l).rev() {
                max_center -= delta_min[k] as i32;
            }
            max_center -= (delta_min[ii] >> 1) as i32;
            let center = limit(rshift_round(nlsf[ii - 1] as i32 + nlsf[ii] as i32, 1), min_center, max_center) as i16;
            nlsf[ii - 1] = (center as i32 - (delta_min[ii] >> 1) as i32) as i16;
            nlsf[ii] = (nlsf[ii - 1] as i32 + delta_min[ii] as i32) as i16;
        }
        loops += 1;
    }
    // Fall back to sorting and forcing the distances.
    for i in 1..l {
        let value = nlsf[i];
        let mut j = i as isize - 1;
        while j >= 0 && value < nlsf[j as usize] {
            nlsf[(j + 1) as usize] = nlsf[j as usize];
            j -= 1;
        }
        nlsf[(j + 1) as usize] = value;
    }
    nlsf[0] = nlsf[0].max(delta_min[0]);
    for i in 1..l {
        nlsf[i] = nlsf[i].max((nlsf[i - 1] as i32 + delta_min[i] as i32).clamp(-32768, 32767) as i16);
    }
    nlsf[l - 1] = (nlsf[l - 1] as i32).min((1 << 15) - delta_min[l] as i32) as i16;
    for i in (0..l - 1).rev() {
        nlsf[i] = (nlsf[i] as i32).min(nlsf[i + 1] as i32 - delta_min[i + 1] as i32) as i16;
    }
}

pub fn bwexpander(ar: &mut [i16], mut chirp_q16: i32) {
    let d = ar.len();
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for v in ar[..d - 1].iter_mut() {
        *v = rshift_round(chirp_q16.wrapping_mul(*v as i32), 16) as i16;
        chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[d - 1] = rshift_round(chirp_q16.wrapping_mul(ar[d - 1] as i32), 16) as i16;
}

pub fn bwexpander_32(ar: &mut [i32], mut chirp_q16: i32) {
    let d = ar.len();
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for v in ar[..d - 1].iter_mut() {
        *v = smulww(chirp_q16, *v);
        chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[d - 1] = smulww(chirp_q16, ar[d - 1]);
}

/// Into 16 bits (QOUT) without wrapping, bandwidth-expanding as needed.
fn lpc_fit(a_qout: &mut [i16], a_qin: &mut [i32], qout: i32, qin: i32) {
    let d = a_qin.len();
    let mut idx = 0;
    let mut i = 0;
    while i < 10 {
        let mut maxabs = 0i32;
        for k in 0..d {
            let absval = abs(a_qin[k]);
            if absval > maxabs {
                maxabs = absval;
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, qin - qout);
        if maxabs > i16::MAX as i32 {
            maxabs = maxabs.min(163838);
            let chirp_q16 = const { (0.999f64 * 65536.0 + 0.5) as i32 } - lshift(maxabs - i16::MAX as i32, 14) / ((maxabs * (idx as i32 + 1)) >> 2);
            bwexpander_32(a_qin, chirp_q16);
        } else {
            break;
        }
        i += 1;
    }
    if i == 10 {
        for k in 0..d {
            a_qout[k] = sat16(rshift_round(a_qin[k], qin - qout)) as i16;
            a_qin[k] = lshift(a_qout[k] as i32, qin - qout);
        }
    } else {
        for k in 0..d {
            a_qout[k] = rshift_round(a_qin[k], qin - qout) as i16;
        }
    }
}

const QA_GAIN: i32 = 24;
const A_LIMIT: i32 = (0.99975f64 * (1u64 << QA_GAIN) as f64 + 0.5) as i32;

fn mul32_frac_q(a: i32, b: i32, q: i32) -> i32 {
    rshift_round64(a as i64 * b as i64, q) as i32
}

/// The inverse of the filter's prediction gain (Q30), or 0 if unstable.
pub fn lpc_inverse_pred_gain(a_q12: &[i16]) -> i32 {
    let order = a_q12.len();
    let mut a_qa = [0i32; MAX_LPC_ORDER];
    let mut dc_resp = 0i32;
    for k in 0..order {
        dc_resp += a_q12[k] as i32;
        a_qa[k] = lshift(a_q12[k] as i32, QA_GAIN - 12);
    }
    if dc_resp >= 4096 {
        return 0;
    }
    const MIN_INV_GAIN: i32 = ((1.0f32 / 1e4f32) as f64 * (1u64 << 30) as f64 + 0.5) as i32;
    let min_inv_gain = MIN_INV_GAIN;
    let mut inv_gain_q30 = 1i32 << 30;
    let mut k = order - 1;
    while k > 0 {
        if a_qa[k] > A_LIMIT || a_qa[k] < -A_LIMIT {
            return 0;
        }
        let rc_q31 = -lshift(a_qa[k], 31 - QA_GAIN);
        let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
        inv_gain_q30 = lshift(smmul(inv_gain_q30, rc_mult1_q30), 2);
        if inv_gain_q30 < min_inv_gain {
            return 0;
        }
        let mult2q = 32 - clz32(abs(rc_mult1_q30));
        let rc_mult2 = inverse32_varq(rc_mult1_q30, mult2q + 30);
        for n in 0..(k + 1) >> 1 {
            let tmp1 = a_qa[n];
            let tmp2 = a_qa[k - n - 1];
            let t = rshift_round64(sub_sat32(tmp1, mul32_frac_q(tmp2, rc_q31, 31)) as i64 * rc_mult2 as i64, mult2q);
            if t > i32::MAX as i64 || t < i32::MIN as i64 {
                return 0;
            }
            a_qa[n] = t as i32;
            let t = rshift_round64(sub_sat32(tmp2, mul32_frac_q(tmp1, rc_q31, 31)) as i64 * rc_mult2 as i64, mult2q);
            if t > i32::MAX as i64 || t < i32::MIN as i64 {
                return 0;
            }
            a_qa[k - n - 1] = t as i32;
        }
        k -= 1;
    }
    if a_qa[0] > A_LIMIT || a_qa[0] < -A_LIMIT {
        return 0;
    }
    let rc_q31 = -lshift(a_qa[0], 31 - QA_GAIN);
    let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
    inv_gain_q30 = lshift(smmul(inv_gain_q30, rc_mult1_q30), 2);
    if inv_gain_q30 < min_inv_gain {
        return 0;
    }
    inv_gain_q30
}

const QA: i32 = 16;

fn nlsf2a_find_poly(out: &mut [i32], c_lsf: &[i32], stride_offset: usize, dd: usize) {
    out[0] = lshift(1, QA);
    out[1] = -c_lsf[stride_offset];
    for k in 1..dd {
        let ftmp = c_lsf[stride_offset + 2 * k] as i64;
        out[k + 1] = lshift(out[k - 1], 1).wrapping_sub(rshift_round64(ftmp * out[k] as i64, QA) as i32);
        for n in (2..=k).rev() {
            out[n] = out[n].wrapping_add(out[n - 2].wrapping_sub(rshift_round64(ftmp * out[n - 1] as i64, QA) as i32));
        }
        out[1] = out[1].wrapping_sub(ftmp as i32);
    }
}

/// NLSFs (Q15) to a monic LPC filter (Q12), made stable.
pub fn nlsf2a(a_q12: &mut [i16], nlsf: &[i16], d: usize) {
    const ORDERING16: [u8; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDERING10: [u8; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let ordering: &[u8] = if d == 16 { &ORDERING16 } else { &ORDERING10 };
    let mut cos_lsf_qa = [0i32; MAX_LPC_ORDER];
    for k in 0..d {
        let f_int = (nlsf[k] >> (15 - 7)) as i32;
        let f_frac = nlsf[k] as i32 - lshift(f_int, 15 - 7);
        let cos_val = LSF_COS_TAB_FIX_Q12[f_int as usize] as i32;
        let delta = LSF_COS_TAB_FIX_Q12[f_int as usize + 1] as i32 - cos_val;
        cos_lsf_qa[ordering[k] as usize] = rshift_round(lshift(cos_val, 8) + delta * f_frac, 20 - QA);
    }
    let dd = d >> 1;
    let mut p = [0i32; MAX_LPC_ORDER / 2 + 1];
    let mut q = [0i32; MAX_LPC_ORDER / 2 + 1];
    nlsf2a_find_poly(&mut p, &cos_lsf_qa, 0, dd);
    nlsf2a_find_poly(&mut q, &cos_lsf_qa, 1, dd);
    let mut a32_qa1 = [0i32; MAX_LPC_ORDER];
    for k in 0..dd {
        let ptmp = p[k + 1].wrapping_add(p[k]);
        let qtmp = q[k + 1].wrapping_sub(q[k]);
        a32_qa1[k] = qtmp.wrapping_neg().wrapping_sub(ptmp);
        a32_qa1[d - k - 1] = qtmp.wrapping_sub(ptmp);
    }
    lpc_fit(&mut a_q12[..d], &mut a32_qa1[..d], 12, QA + 1);
    let mut i = 0;
    while lpc_inverse_pred_gain(&a_q12[..d]) == 0 && i < 16 {
        bwexpander_32(&mut a32_qa1[..d], 65536 - lshift(2, i));
        for k in 0..d {
            a_q12[k] = rshift_round(a32_qa1[k], QA + 1 - 12) as i16;
        }
        i += 1;
    }
}
