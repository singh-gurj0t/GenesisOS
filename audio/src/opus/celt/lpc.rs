//! What CELT's packet-loss concealment needs (libopus `celt_lpc.c`,
//! `pitch.c`): linear prediction from autocorrelation, FIR and IIR
//! filters, and a pitch search on a downsampled signal.
//!
//! Opus runs this not only for lost packets but also to blend switches
//! between SILK and CELT, so it's part of normal decoding.

use crate::opus::fixed::*;

pub const LPC_ORDER: usize = 24;

/// Levinson-Durbin: `p` Q12 coefficients from `p + 1` autocorrelations.
pub fn celt_lpc(lpc_out: &mut [i16], ac: &[i32], p: usize) {
    let mut lpc = [0i32; LPC_ORDER];
    let mut error = ac[0];
    if ac[0] != 0 {
        for i in 0..p {
            let mut rr = 0i32;
            for j in 0..i {
                rr = rr.wrapping_add(mult32_32_q31(lpc[j], ac[i - j]));
            }
            rr = rr.wrapping_add(ac[i + 1] >> 6);
            let r = -frac_div32(shl32(rr, 6), error);
            lpc[i] = r >> 6;
            for j in 0..(i + 1) >> 1 {
                let tmp1 = lpc[j];
                let tmp2 = lpc[i - 1 - j];
                lpc[j] = tmp1.wrapping_add(mult32_32_q31(r, tmp2));
                lpc[i - 1 - j] = tmp2.wrapping_add(mult32_32_q31(r, tmp1));
            }
            error = error.wrapping_sub(mult32_32_q31(mult32_32_q31(r, r), error));
            if error <= ac[0] >> 10 {
                break;
            }
        }
    }
    // Into 16 bits, with bandwidth expansion until nothing wraps.
    let mut iter = 0;
    let mut idx = 0;
    while iter < 10 {
        let mut maxabs = 0i32;
        for (i, &v) in lpc[..p].iter().enumerate() {
            let absval = v.wrapping_abs();
            if absval > maxabs {
                maxabs = absval;
                idx = i;
            }
        }
        maxabs = pshr32(maxabs, 13);
        if maxabs > 32767 {
            maxabs = maxabs.min(163838);
            let mut chirp_q16 = const { qconst32(0.999, 16) } - shl32(maxabs - 32767, 14) / ((maxabs * (idx as i32 + 1)) >> 2);
            let chirp_minus_one_q16 = chirp_q16 - 65536;
            for v in lpc[..p - 1].iter_mut() {
                *v = mult32_32_q16(chirp_q16, *v);
                chirp_q16 += pshr32(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
            }
            lpc[p - 1] = mult32_32_q16(chirp_q16, lpc[p - 1]);
        } else {
            break;
        }
        iter += 1;
    }
    if iter == 10 {
        lpc_out[..p].fill(0);
        lpc_out[0] = 4096;
    } else {
        for i in 0..p {
            lpc_out[i] = pshr32(lpc[i], 13) as i16;
        }
    }
}

/// y = x filtered by 1 + sum(num[j] z^-(j+1)); `x` holds `ord` samples of
/// history before `start`.
pub fn celt_fir(x: &[i16], start: usize, num: &[i16], y: &mut [i16], n: usize, ord: usize) {
    for i in 0..n {
        let mut sum = shl32(x[start + i] as i32, SIG_SHIFT);
        for j in 0..ord {
            sum = mac16_16(sum, num[j], x[start + i - j - 1]);
        }
        y[i] = sround16(sum, SIG_SHIFT);
    }
}

/// The all-pole filter 1 / (1 + sum(den[j] z^-(j+1))), in place on `x`,
/// starting from the (rounded) history `mem` (most recent first).
pub fn celt_iir(x: &mut [i32], den: &[i16], ord: usize, mem: &[i16]) {
    let mut hist = [0i16; LPC_ORDER];
    hist[..ord].copy_from_slice(&mem[..ord]);
    for v in x.iter_mut() {
        let mut sum = *v;
        for j in 0..ord {
            sum = sum.wrapping_sub(mult16_16(den[j], hist[j]));
        }
        for j in (1..ord).rev() {
            hist[j] = hist[j - 1];
        }
        hist[0] = sround16(sum, SIG_SHIFT);
        *v = sum;
    }
}

pub fn pitch_xcorr(x: &[i16], y: &[i16], xcorr: &mut [i32], len: usize, max_pitch: usize) -> i32 {
    let mut maxcorr = 1i32;
    for i in 0..max_pitch {
        let mut sum = 0i32;
        for j in 0..len {
            sum = mac16_16(sum, x[j], y[i + j]);
        }
        xcorr[i] = sum;
        maxcorr = maxcorr.max(sum);
    }
    maxcorr
}

/// Autocorrelation of `x` (windowed at both ends if `window` is given) for
/// lags 0..=lag, normalised; returns the shift applied.
pub fn celt_autocorr(x: &[i16], ac: &mut [i32], window: Option<&[i16]>, overlap: usize, lag: usize, n: usize) -> i32 {
    let fast_n = n - lag;
    let mut xx = alloc::vec![0i16; n];
    xx.copy_from_slice(&x[..n]);
    if let Some(w) = window {
        for i in 0..overlap {
            xx[i] = mult16_16_q15(x[i], w[i]) as i16;
            xx[n - i - 1] = mult16_16_q15(x[n - i - 1], w[i]) as i16;
        }
    }
    let mut ac0 = 1 + ((n as i32) << 7);
    if n & 1 != 0 {
        ac0 += mult16_16(xx[0], xx[0]) >> 9;
    }
    let mut i = n & 1;
    while i < n {
        ac0 += mult16_16(xx[i], xx[i]) >> 9;
        ac0 += mult16_16(xx[i + 1], xx[i + 1]) >> 9;
        i += 2;
    }
    let mut shift = celt_ilog2(ac0) - 30 + 10;
    shift /= 2;
    if shift > 0 {
        for v in xx.iter_mut() {
            *v = pshr32(*v as i32, shift) as i16;
        }
    } else {
        shift = 0;
    }
    pitch_xcorr(&xx, &xx, ac, fast_n, lag + 1);
    for k in 0..=lag {
        let mut d = 0i32;
        for i in k + fast_n..n {
            d = mac16_16(d, xx[i], xx[i - k]);
        }
        ac[k] = ac[k].wrapping_add(d);
    }
    shift *= 2;
    if shift <= 0 {
        ac[0] = ac[0].wrapping_add(shl32(1, -shift));
    }
    if ac[0] < 268435456 {
        let shift2 = 29 - crate::opus::range::ilog(ac[0] as u32);
        for v in ac[..=lag].iter_mut() {
            *v = shl32(*v, shift2);
        }
        shift -= shift2;
    } else if ac[0] >= 536870912 {
        let mut shift2 = 1;
        if ac[0] >= 1073741824 {
            shift2 += 1;
        }
        for v in ac[..=lag].iter_mut() {
            *v >>= shift2;
        }
        shift += shift2;
    }
    shift
}

fn find_best_pitch(xcorr: &[i32], y: &[i16], len: usize, max_pitch: usize, best_pitch: &mut [usize; 2], yshift: i32, maxcorr: i32) {
    let mut syy = 1i32;
    let mut best_num = [-1i16; 2];
    let mut best_den = [0i32; 2];
    let xshift = celt_ilog2(maxcorr) - 14;
    best_pitch[0] = 0;
    best_pitch[1] = 1;
    for j in 0..len {
        syy = syy.wrapping_add(mult16_16(y[j], y[j]) >> yshift);
    }
    for i in 0..max_pitch {
        if xcorr[i] > 0 {
            let xcorr16 = vshr32(xcorr[i], xshift) as i16;
            let num = mult16_16_q15(xcorr16, xcorr16) as i16;
            if mult16_32_q15(num, best_den[1]) > mult16_32_q15(best_num[1], syy) {
                if mult16_32_q15(num, best_den[0]) > mult16_32_q15(best_num[0], syy) {
                    best_num[1] = best_num[0];
                    best_den[1] = best_den[0];
                    best_pitch[1] = best_pitch[0];
                    best_num[0] = num;
                    best_den[0] = syy;
                    best_pitch[0] = i;
                } else {
                    best_num[1] = num;
                    best_den[1] = syy;
                    best_pitch[1] = i;
                }
            }
        }
        syy = syy.wrapping_add((mult16_16(y[i + len], y[i + len]) >> yshift) - (mult16_16(y[i], y[i]) >> yshift));
        syy = syy.max(1);
    }
}

fn fir5(x: &mut [i16], num: &[i16; 5]) {
    let mut mem = [0i32; 5];
    for v in x.iter_mut() {
        let mut sum = shl32(*v as i32, SIG_SHIFT);
        for k in 0..5 {
            sum = mac16_16(sum, num[k], mem[k]);
        }
        mem[4] = mem[3];
        mem[3] = mem[2];
        mem[2] = mem[1];
        mem[1] = mem[0];
        mem[0] = *v as i32;
        *v = round16(sum, SIG_SHIFT);
    }
}

/// Halves the sample rate (summing channels) and whitens with a short
/// LPC filter, for the pitch search.
pub fn pitch_downsample(x: &[&[i32]], x_lp: &mut [i16], len: usize) {
    let c = x.len();
    let mut maxabs = celt_maxabs32(&x[0][..len]);
    if c == 2 {
        maxabs = maxabs.max(celt_maxabs32(&x[1][..len]));
    }
    if maxabs < 1 {
        maxabs = 1;
    }
    let mut shift = celt_ilog2(maxabs) - 10;
    if shift < 0 {
        shift = 0;
    }
    if c == 2 {
        shift += 1;
    }
    for ch in 0..c {
        let xc = x[ch];
        for i in 1..len >> 1 {
            let v = (xc[2 * i - 1] >> (shift + 2)) + (xc[2 * i + 1] >> (shift + 2)) + (xc[2 * i] >> (shift + 1));
            x_lp[i] = if ch == 0 { v as i16 } else { (x_lp[i] as i32 + v) as i16 };
        }
        let v = (xc[1] >> (shift + 2)) + (xc[0] >> (shift + 1));
        x_lp[0] = if ch == 0 { v as i16 } else { (x_lp[0] as i32 + v) as i16 };
    }
    let mut ac = [0i32; 5];
    celt_autocorr(&x_lp[..len >> 1], &mut ac, None, 0, 4, len >> 1);
    ac[0] = ac[0].wrapping_add(ac[0] >> 13);
    for i in 1..=4 {
        ac[i] -= mult16_32_q15((2 * i * i) as i32, ac[i]);
    }
    let mut lpc = [0i16; 4];
    celt_lpc(&mut lpc, &ac, 4);
    let mut tmp = Q15ONE;
    for v in lpc.iter_mut() {
        tmp = mult16_16_q15(const { qconst16(0.9, 15) }, tmp) as i16;
        *v = mult16_16_q15(*v, tmp) as i16;
    }
    let c1 = const { qconst16(0.8, 15) };
    let lpc2 = [
        (lpc[0] as i32 + const { qconst16(0.8, SIG_SHIFT as u32) } as i32) as i16,
        (lpc[1] as i32 + mult16_16_q15(c1, lpc[0])) as i16,
        (lpc[2] as i32 + mult16_16_q15(c1, lpc[1])) as i16,
        (lpc[3] as i32 + mult16_16_q15(c1, lpc[2])) as i16,
        mult16_16_q15(c1, lpc[3]) as i16,
    ];
    fir5(&mut x_lp[..len >> 1], &lpc2);
}

/// The pitch period (in downsampled samples, as libopus counts it).
pub fn pitch_search(x_lp: &[i16], y: &[i16], len: usize, max_pitch: usize) -> i32 {
    let lag = len + max_pitch;
    let mut x_lp4 = alloc::vec![0i16; len >> 2];
    let mut y_lp4 = alloc::vec![0i16; lag >> 2];
    let mut xcorr = alloc::vec![0i32; max_pitch >> 1];
    for j in 0..len >> 2 {
        x_lp4[j] = x_lp[2 * j];
    }
    for j in 0..lag >> 2 {
        y_lp4[j] = y[2 * j];
    }
    let xmax = celt_maxabs16(&x_lp4);
    let ymax = celt_maxabs16(&y_lp4);
    let mut shift = celt_ilog2(1.max(xmax.max(ymax))) - 11;
    if shift > 0 {
        for v in x_lp4.iter_mut() {
            *v >>= shift;
        }
        for v in y_lp4.iter_mut() {
            *v >>= shift;
        }
        shift *= 2;
    } else {
        shift = 0;
    }
    let mut best_pitch = [0usize; 2];
    let maxcorr = pitch_xcorr(&x_lp4, &y_lp4, &mut xcorr, len >> 2, max_pitch >> 2);
    find_best_pitch(&xcorr, &y_lp4, len >> 2, max_pitch >> 2, &mut best_pitch, 0, maxcorr);
    let mut maxcorr = 1i32;
    for i in 0..max_pitch >> 1 {
        xcorr[i] = 0;
        if (i as i32 - 2 * best_pitch[0] as i32).abs() > 2 && (i as i32 - 2 * best_pitch[1] as i32).abs() > 2 {
            continue;
        }
        let mut sum = 0i32;
        for j in 0..len >> 1 {
            sum = sum.wrapping_add(mult16_16(x_lp[j], y[i + j]) >> shift);
        }
        xcorr[i] = sum.max(-1);
        maxcorr = maxcorr.max(sum);
    }
    find_best_pitch(&xcorr, y, len >> 1, max_pitch >> 1, &mut best_pitch, shift + 1, maxcorr);
    let offset;
    if best_pitch[0] > 0 && best_pitch[0] < (max_pitch >> 1) - 1 {
        let a = xcorr[best_pitch[0] - 1];
        let b = xcorr[best_pitch[0]];
        let c = xcorr[best_pitch[0] + 1];
        if (c - a) > mult16_32_q15(const { qconst16(0.7, 15) }, b - a) {
            offset = 1;
        } else if (a - c) > mult16_32_q15(const { qconst16(0.7, 15) }, b - c) {
            offset = -1;
        } else {
            offset = 0;
        }
    } else {
        offset = 0;
    }
    2 * best_pitch[0] as i32 - offset
}
