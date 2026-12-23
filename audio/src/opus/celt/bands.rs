//! Decoding the bands' shapes (RFC 6716 section 4.3.4, libopus `bands.c`):
//! splitting bands in time or frequency, stereo mid/side and intensity,
//! folding lower bands into ones that got no pulses, and the
//! anti-collapse noise for transients.
//!
//! The C code points into one array from many places (a band, the folding
//! source, a scratch area); here everything lives in one `i16` buffer and
//! positions are indices into it.

use super::rate::*;
use super::tables::*;
use super::vq::*;
use crate::opus::fixed::*;
use crate::opus::range::{BITRES, RangeDecoder, ilog};

pub fn lcg_rand(seed: u32) -> u32 {
    1664525u32.wrapping_mul(seed).wrapping_add(1013904223)
}

fn bitexact_cos(x: i16) -> i16 {
    let tmp = (4096 + x as i32 * x as i32) >> 13;
    let x2 = tmp as i16;
    let x2 = ((32767 - x2 as i32) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)))) as i16;
    (1 + x2 as i32) as i16
}

fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = ilog(icos as u32);
    let ls = ilog(isin as u32);
    let icos = icos << (15 - lc);
    let isin = isin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(isin, frac_mul16(isin, -2597) + 7932) - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

/// Scales the unit-norm bands back up by their energies, into MDCT
/// coefficients.
pub fn denormalise_bands(x: &[i16], freq: &mut [i32], band_log_e: &[i16], start: usize, end: usize, m: i32, silence: bool) {
    let n = m as usize * 120;
    let (mut start, mut end) = (start, end);
    let mut bound = (m * eband(end)) as usize;
    if silence {
        bound = 0;
        start = 0;
        end = 0;
    }
    let mut f = 0usize;
    let mut xi = (m * eband(start)) as usize;
    while f < (m * eband(start)) as usize {
        freq[f] = 0;
        f += 1;
    }
    for i in start..end {
        let band_end = (m * eband(i + 1)) as usize;
        let lg = (band_log_e[i] as i32 + shl32(E_MEANS[i] as i32, 6)).clamp(-32768, 32767) as i16;
        let mut shift = 16 - (lg as i32 >> DB_SHIFT);
        let mut g: i16;
        if shift > 31 {
            shift = 0;
            g = 0;
        } else {
            g = celt_exp2_frac(lg & ((1 << DB_SHIFT) - 1)) as i16;
        }
        if shift < 0 {
            if shift <= -2 {
                g = 16384;
                shift = -2;
            }
            while f < band_end {
                freq[f] = shl32(mult16_16(x[xi], g), -shift);
                f += 1;
                xi += 1;
            }
        } else {
            while f < band_end {
                freq[f] = mult16_16(x[xi], g) >> shift;
                f += 1;
                xi += 1;
            }
        }
    }
    for v in &mut freq[bound..n] {
        *v = 0;
    }
}

/// Fills short blocks that got no pulses with noise, for transients.
#[allow(clippy::too_many_arguments)]
pub fn anti_collapse(
    x_: &mut [i16],
    collapse_masks: &[u8],
    lm: i32,
    c: usize,
    size: usize,
    start: usize,
    end: usize,
    log_e: &[i16],
    prev1_log_e: &[i16],
    prev2_log_e: &[i16],
    pulses: &[i32; NB_EBANDS],
    mut seed: u32,
) {
    for i in start..end {
        let n0 = eband(i + 1) - eband(i);
        let depth = ((1 + pulses[i]) as u32 / n0 as u32) as i32 >> lm;
        let thresh32 = celt_exp2(-shl16(depth, 10 - BITRES)) >> 1;
        let thresh = mult16_32_q15(const { qconst16(0.5, 15) }, thresh32.min(32767)) as i16;
        let sqrt_1;
        let shift;
        {
            let t = n0 << lm;
            shift = celt_ilog2(t) >> 1;
            let t = shl32(t, (7 - shift) << 1);
            sqrt_1 = celt_rsqrt_norm(t);
        }
        for ch in 0..c {
            let mut prev1 = prev1_log_e[ch * NB_EBANDS + i];
            let mut prev2 = prev2_log_e[ch * NB_EBANDS + i];
            if c == 1 {
                prev1 = prev1.max(prev1_log_e[NB_EBANDS + i]);
                prev2 = prev2.max(prev2_log_e[NB_EBANDS + i]);
            }
            let ediff = (log_e[ch * NB_EBANDS + i] as i32 - prev1.min(prev2) as i32).max(0);
            let mut r: i16 = if ediff < 16384 {
                let r32 = celt_exp2(-(ediff as i16)) >> 1;
                (2 * r32.min(16383)) as i16
            } else {
                0
            };
            if lm == 3 {
                r = mult16_16_q14(23170, (r as i32).min(23169)) as i16;
            }
            r = (thresh.min(r)) >> 1;
            r = (mult16_16_q15(sqrt_1, r) >> shift) as i16;
            let base = ch * size + (eband(i) << lm) as usize;
            let mut renormalize = false;
            for k in 0..1usize << lm {
                if collapse_masks[i * c + ch] as u32 & (1 << k) == 0 {
                    for j in 0..n0 as usize {
                        seed = lcg_rand(seed);
                        x_[base + (j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                renormalise_vector(&mut x_[base..base + (n0 << lm) as usize], Q15ONE);
            }
        }
    }
}

fn stereo_merge(buf: &mut [i16], x: usize, y: usize, mid: i16, n: usize) {
    let mut xp = 0i32;
    let mut side = 0i32;
    for j in 0..n {
        xp = mac16_16(xp, buf[y + j], buf[x + j]);
        side = mac16_16(side, buf[y + j], buf[y + j]);
    }
    xp = mult16_32_q15(mid, xp);
    let mid2 = mid >> 1;
    let el = mult16_16(mid2, mid2).wrapping_add(side).wrapping_sub(2 * xp);
    let er = mult16_16(mid2, mid2).wrapping_add(side).wrapping_add(2 * xp);
    if er < const { qconst32(6e-4, 28) } || el < const { qconst32(6e-4, 28) } {
        buf.copy_within(x..x + n, y);
        return;
    }
    let mut kl = celt_ilog2(el) >> 1;
    let mut kr = celt_ilog2(er) >> 1;
    let t = vshr32(el, (kl - 7) << 1);
    let lgain = celt_rsqrt_norm(t);
    let t = vshr32(er, (kr - 7) << 1);
    let rgain = celt_rsqrt_norm(t);
    if kl < 7 {
        kl = 7;
    }
    if kr < 7 {
        kr = 7;
    }
    for j in 0..n {
        let l = mult16_16_p15(mid, buf[x + j]) as i16;
        let r = buf[y + j];
        buf[x + j] = pshr32(mult16_16(lgain, sub16(l, r)), kl + 1) as i16;
        buf[y + j] = pshr32(mult16_16(rgain, add16(l, r)), kr + 1) as i16;
    }
}

fn deinterleave_hadamard(buf: &mut [i16], x: usize, n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0i16; 176];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[ordery[i] as usize * n0 + j] = buf[x + j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = buf[x + j * stride + i];
            }
        }
    }
    buf[x..x + n].copy_from_slice(&tmp[..n]);
}

fn interleave_hadamard(buf: &mut [i16], x: usize, n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0i16; 176];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = buf[x + ordery[i] as usize * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = buf[x + i * n0 + j];
            }
        }
    }
    buf[x..x + n].copy_from_slice(&tmp[..n]);
}

fn haar1(buf: &mut [i16], x: usize, n0: usize, stride: usize) {
    let n0 = n0 >> 1;
    for i in 0..stride {
        for j in 0..n0 {
            let a = x + stride * 2 * j + i;
            let b = x + stride * (2 * j + 1) + i;
            let tmp1 = mult16_16(const { qconst16(0.70710678, 15) }, buf[a]);
            let tmp2 = mult16_16(const { qconst16(0.70710678, 15) }, buf[b]);
            buf[a] = pshr32(tmp1.wrapping_add(tmp2), 15) as i16;
            buf[b] = pshr32(tmp1.wrapping_sub(tmp2), 15) as i16;
        }
    }
}

fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b + n2 * offset) / n2;
    qb = qb.min(b - pulse_cap - (4 << BITRES));
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 0x7) as usize] as i32 >> (14 - (qb >> BITRES));
        (qn + 1) >> 1 << 1
    }
}

struct Split {
    inv: bool,
    imid: i32,
    iside: i32,
    delta: i32,
    itheta: i32,
    qalloc: i32,
}

pub struct BandCtx<'a, 'b> {
    pub rd: &'a mut RangeDecoder<'b>,
    pub i: usize,
    pub intensity: usize,
    pub spread: i32,
    pub tf_change: i32,
    pub remaining_bits: i32,
    pub seed: u32,
    pub disable_inv: bool,
}

impl BandCtx<'_, '_> {
    fn compute_theta(&mut self, n: i32, b: &mut i32, bb: i32, b0: i32, lm: i32, stereo: bool, fill: &mut i32) -> Split {
        let i = self.i;
        let pulse_cap = LOGN[i] as i32 + lm * (1 << BITRES);
        let offset = (pulse_cap >> 1) - if stereo && n == 2 { QTHETA_OFFSET_TWOPHASE } else { QTHETA_OFFSET };
        let mut qn = compute_qn(n, *b, offset, pulse_cap, stereo);
        if stereo && i >= self.intensity {
            qn = 1;
        }
        let tell = self.rd.tell_frac() as i32;
        let mut itheta = 0i32;
        let mut inv = false;
        if qn != 1 {
            if stereo && n > 2 {
                let p0 = 3;
                let x0 = qn / 2;
                let ft = p0 * (x0 + 1) + x0;
                let fs = self.rd.decode(ft as u32) as i32;
                let x = if fs < (x0 + 1) * p0 { fs / p0 } else { x0 + 1 + (fs - (x0 + 1) * p0) };
                let (fl, fh) = if x <= x0 { (p0 * x, p0 * (x + 1)) } else { ((x - 1 - x0) + (x0 + 1) * p0, (x - x0) + (x0 + 1) * p0) };
                self.rd.update(fl as u32, fh as u32, ft as u32);
                itheta = x;
            } else if b0 > 1 || stereo {
                itheta = self.rd.uint((qn + 1) as u32) as i32;
            } else {
                let ft = ((qn >> 1) + 1) * ((qn >> 1) + 1);
                let fm = self.rd.decode(ft as u32) as i32;
                let (fs, fl);
                if fm < ((qn >> 1) * ((qn >> 1) + 1) >> 1) {
                    itheta = ((isqrt32(8 * fm as u32 + 1) - 1) >> 1) as i32;
                    fs = itheta + 1;
                    fl = itheta * (itheta + 1) >> 1;
                } else {
                    itheta = (2 * (qn + 1) - isqrt32(8 * (ft - fm - 1) as u32 + 1) as i32) >> 1;
                    fs = qn + 1 - itheta;
                    fl = ft - ((qn + 1 - itheta) * (qn + 2 - itheta) >> 1);
                }
                self.rd.update(fl as u32, (fl + fs) as u32, ft as u32);
            }
            itheta = (itheta as u32 * 16384 / qn as u32) as i32;
        } else if stereo {
            if *b > 2 << BITRES && self.remaining_bits > 2 << BITRES {
                inv = self.rd.bit_logp(2);
            }
            if self.disable_inv {
                inv = false;
            }
            itheta = 0;
        }
        let qalloc = self.rd.tell_frac() as i32 - tell;
        *b -= qalloc;
        let (imid, iside, delta);
        if itheta == 0 {
            imid = 32767;
            iside = 0;
            *fill &= (1 << bb) - 1;
            delta = -16384;
        } else if itheta == 16384 {
            imid = 0;
            iside = 32767;
            *fill &= ((1 << bb) - 1) << bb;
            delta = 16384;
        } else {
            imid = bitexact_cos(itheta as i16) as i32;
            iside = bitexact_cos((16384 - itheta) as i16) as i32;
            delta = frac_mul16((n - 1) << 7, bitexact_log2tan(iside, imid));
        }
        Split { inv, imid, iside, delta, itheta, qalloc }
    }

    fn quant_band_n1(&mut self, buf: &mut [i16], x: usize, y: Option<usize>, lowband_out: Option<usize>) -> u32 {
        for pos in core::iter::once(x).chain(y) {
            let mut sign = 0;
            if self.remaining_bits >= 1 << BITRES {
                sign = self.rd.bits(1);
                self.remaining_bits -= 1 << BITRES;
            }
            buf[pos] = if sign != 0 { -16384 } else { 16384 };
        }
        if let Some(out) = lowband_out {
            buf[out] = buf[x] >> 4;
        }
        1
    }

    #[allow(clippy::too_many_arguments)]
    fn quant_partition(&mut self, buf: &mut [i16], x: usize, mut n: i32, mut b: i32, mut bb: i32, lowband: Option<usize>, mut lm: i32, gain: i16, mut fill: i32) -> u32 {
        let i = self.i;
        let b0 = bb;
        let mut cm: u32;
        if lm != -1 && b > split_threshold(i, lm) + 12 && n > 2 {
            n >>= 1;
            let y = x + n as usize;
            lm -= 1;
            if bb == 1 {
                fill = (fill & 1) | (fill << 1);
            }
            bb = (bb + 1) >> 1;
            let s = self.compute_theta(n, &mut b, bb, b0, lm, false, &mut fill);
            let mid = s.imid as i16;
            let side = s.iside as i16;
            let mut delta = s.delta;
            let itheta = s.itheta;
            if b0 > 1 && (itheta & 0x3fff) != 0 {
                if itheta > 8192 {
                    delta -= delta >> (4 - lm);
                } else {
                    delta = 0.min(delta + (n << BITRES >> (5 - lm)));
                }
            }
            let mut mbits = 0.max(b.min((b - delta) / 2));
            let mut sbits = b - mbits;
            self.remaining_bits -= s.qalloc;
            let next_lowband2 = lowband.map(|l| l + n as usize);
            let mut rebalance = self.remaining_bits;
            if mbits >= sbits {
                cm = self.quant_partition(buf, x, n, mbits, bb, lowband, lm, mult16_16_p15(gain, mid) as i16, fill);
                rebalance = mbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 0 {
                    sbits += rebalance - (3 << BITRES);
                }
                cm |= self.quant_partition(buf, y, n, sbits, bb, next_lowband2, lm, mult16_16_p15(gain, side) as i16, fill >> bb) << (b0 >> 1);
            } else {
                cm = self.quant_partition(buf, y, n, sbits, bb, next_lowband2, lm, mult16_16_p15(gain, side) as i16, fill >> bb) << (b0 >> 1);
                rebalance = sbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 16384 {
                    mbits += rebalance - (3 << BITRES);
                }
                cm |= self.quant_partition(buf, x, n, mbits, bb, lowband, lm, mult16_16_p15(gain, mid) as i16, fill);
            }
        } else {
            let mut q = bits2pulses(i, lm, b);
            let mut curr_bits = pulses2bits(i, lm, q);
            self.remaining_bits -= curr_bits;
            while self.remaining_bits < 0 && q > 0 {
                self.remaining_bits += curr_bits;
                q -= 1;
                curr_bits = pulses2bits(i, lm, q);
                self.remaining_bits -= curr_bits;
            }
            if q != 0 {
                let k = get_pulses(q);
                cm = alg_unquant(&mut buf[x..x + n as usize], n, k, self.spread, bb, self.rd, gain);
            } else {
                let cm_mask = ((1u64 << bb) - 1) as u32;
                fill &= cm_mask as i32;
                cm = 0;
                if fill == 0 {
                    buf[x..x + n as usize].fill(0);
                } else {
                    match lowband {
                        None => {
                            for j in 0..n as usize {
                                self.seed = lcg_rand(self.seed);
                                buf[x + j] = (self.seed as i32 >> 20) as i16;
                            }
                            cm = cm_mask;
                        }
                        Some(l) => {
                            for j in 0..n as usize {
                                self.seed = lcg_rand(self.seed);
                                let tmp = const { qconst16(1.0 / 256.0, 10) };
                                let tmp = if self.seed & 0x8000 != 0 { tmp } else { -tmp };
                                buf[x + j] = (buf[l + j] as i32 + tmp as i32) as i16;
                            }
                            cm = fill as u32;
                        }
                    }
                    renormalise_vector(&mut buf[x..x + n as usize], gain);
                }
            }
        }
        cm
    }

    #[allow(clippy::too_many_arguments)]
    fn quant_band(
        &mut self,
        buf: &mut [i16],
        x: usize,
        n: i32,
        b: i32,
        mut bb: i32,
        mut lowband: Option<usize>,
        lm: i32,
        lowband_out: Option<usize>,
        gain: i16,
        lowband_scratch: Option<usize>,
        mut fill: i32,
    ) -> u32 {
        let n0 = n;
        let mut n_b = n;
        let mut b0 = bb;
        let mut time_divide = 0;
        let mut recombine = 0;
        let long_blocks = b0 == 1;
        let mut tf_change = self.tf_change;
        n_b = (n_b as u32 / bb as u32) as i32;
        if n == 1 {
            return self.quant_band_n1(buf, x, None, lowband_out);
        }
        if tf_change > 0 {
            recombine = tf_change;
        }
        if let (Some(scratch), Some(l)) = (lowband_scratch, lowband) {
            if recombine != 0 || ((n_b & 1) == 0 && tf_change < 0) || b0 > 1 {
                buf.copy_within(l..l + n as usize, scratch);
                lowband = Some(scratch);
            }
        }
        for k in 0..recombine {
            if let Some(l) = lowband {
                haar1(buf, l, (n >> k) as usize, 1 << k);
            }
            fill = BIT_INTERLEAVE_TABLE[(fill & 0xF) as usize] as i32 | (BIT_INTERLEAVE_TABLE[(fill >> 4) as usize] as i32) << 2;
        }
        bb >>= recombine;
        n_b <<= recombine;
        while (n_b & 1) == 0 && tf_change < 0 {
            if let Some(l) = lowband {
                haar1(buf, l, n_b as usize, bb as usize);
            }
            fill |= fill << bb;
            bb <<= 1;
            n_b >>= 1;
            time_divide += 1;
            tf_change += 1;
        }
        b0 = bb;
        let n_b0 = n_b;
        if b0 > 1 {
            if let Some(l) = lowband {
                deinterleave_hadamard(buf, l, (n_b >> recombine) as usize, (b0 << recombine) as usize, long_blocks);
            }
        }
        let mut cm = self.quant_partition(buf, x, n, b, bb, lowband, lm, gain, fill);
        if b0 > 1 {
            interleave_hadamard(buf, x, (n_b >> recombine) as usize, (b0 << recombine) as usize, long_blocks);
        }
        n_b = n_b0;
        bb = b0;
        for _ in 0..time_divide {
            bb >>= 1;
            n_b <<= 1;
            cm |= cm >> bb;
            haar1(buf, x, n_b as usize, bb as usize);
        }
        for k in 0..recombine {
            cm = BIT_DEINTERLEAVE_TABLE[cm as usize] as u32;
            haar1(buf, x, (n0 >> k) as usize, 1 << k);
        }
        bb <<= recombine;
        if let Some(out) = lowband_out {
            let nn = celt_sqrt(shl32(n0, 22)) as i16;
            for j in 0..n0 as usize {
                buf[out + j] = mult16_16_q15(nn, buf[x + j]) as i16;
            }
        }
        cm & ((1u32 << bb) - 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn quant_band_stereo(
        &mut self,
        buf: &mut [i16],
        x: usize,
        y: usize,
        n: i32,
        mut b: i32,
        bb: i32,
        lowband: Option<usize>,
        lm: i32,
        lowband_out: Option<usize>,
        lowband_scratch: Option<usize>,
        mut fill: i32,
    ) -> u32 {
        if n == 1 {
            return self.quant_band_n1(buf, x, Some(y), lowband_out);
        }
        let orig_fill = fill;
        let s = self.compute_theta(n, &mut b, bb, bb, lm, true, &mut fill);
        let mid = s.imid as i16;
        let side = s.iside as i16;
        let itheta = s.itheta;
        let mut cm;
        if n == 2 {
            let mut mbits = b;
            let mut sbits = 0;
            if itheta != 0 && itheta != 16384 {
                sbits = 1 << BITRES;
            }
            mbits -= sbits;
            let c = itheta > 8192;
            self.remaining_bits -= s.qalloc + sbits;
            let (x2, y2) = if c { (y, x) } else { (x, y) };
            let mut sign = 0i32;
            if sbits != 0 {
                sign = self.rd.bits(1) as i32;
            }
            let sign = 1 - 2 * sign;
            cm = self.quant_band(buf, x2, n, mbits, bb, lowband, lm, lowband_out, Q15ONE, lowband_scratch, orig_fill);
            buf[y2] = (-sign * buf[x2 + 1] as i32) as i16;
            buf[y2 + 1] = (sign * buf[x2] as i32) as i16;
            buf[x] = mult16_16_q15(mid, buf[x]) as i16;
            buf[x + 1] = mult16_16_q15(mid, buf[x + 1]) as i16;
            buf[y] = mult16_16_q15(side, buf[y]) as i16;
            buf[y + 1] = mult16_16_q15(side, buf[y + 1]) as i16;
            let tmp = buf[x];
            buf[x] = sub16(tmp, buf[y]) as i16;
            buf[y] = add16(tmp, buf[y]);
            let tmp = buf[x + 1];
            buf[x + 1] = sub16(tmp, buf[y + 1]) as i16;
            buf[y + 1] = add16(tmp, buf[y + 1]);
        } else {
            let mut mbits = 0.max(b.min((b - s.delta) / 2));
            let mut sbits = b - mbits;
            self.remaining_bits -= s.qalloc;
            let mut rebalance = self.remaining_bits;
            if mbits >= sbits {
                cm = self.quant_band(buf, x, n, mbits, bb, lowband, lm, lowband_out, Q15ONE, lowband_scratch, fill);
                rebalance = mbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 0 {
                    sbits += rebalance - (3 << BITRES);
                }
                cm |= self.quant_band(buf, y, n, sbits, bb, None, lm, None, side, None, fill >> bb);
            } else {
                cm = self.quant_band(buf, y, n, sbits, bb, None, lm, None, side, None, fill >> bb);
                rebalance = sbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 16384 {
                    mbits += rebalance - (3 << BITRES);
                }
                cm |= self.quant_band(buf, x, n, mbits, bb, lowband, lm, lowband_out, Q15ONE, lowband_scratch, fill);
            }
        }
        if n != 2 {
            stereo_merge(buf, x, y, mid, n as usize);
        }
        if s.inv {
            for j in 0..n as usize {
                buf[y + j] = -buf[y + j];
            }
        }
        cm
    }
}

/// Decodes every band's shape. `buf` holds X (`n` values), then Y if
/// stereo (`n` more), then room for the folding copies (`norm`).
#[allow(clippy::too_many_arguments)]
pub fn quant_all_bands(
    ctx: &mut BandCtx,
    start: usize,
    end: usize,
    buf: &mut [i16],
    stereo: bool,
    collapse_masks: &mut [u8],
    pulses: &[i32; NB_EBANDS],
    short_blocks: bool,
    mut dual_stereo: bool,
    tf_res: &[i32; NB_EBANDS],
    total_bits: i32,
    mut balance: i32,
    lm: i32,
    coded_bands: usize,
) {
    let m = 1i32 << lm;
    let n_all = (m * 120) as usize;
    let c = if stereo { 2 } else { 1 };
    let bb = if short_blocks { m } else { 1 };
    let norm_offset = (m * eband(start)) as usize;
    let norm_len = (m * eband(NB_EBANDS - 1)) as usize - norm_offset;
    let x_base = 0usize;
    let y_base = n_all;
    let norm = 2 * n_all;
    let norm2 = norm + norm_len;
    let mut lowband_scratch = Some(x_base + (m * eband(NB_EBANDS - 1)) as usize);
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    for i in start..end {
        ctx.i = i;
        let last = i == end - 1;
        let x = x_base + (m * eband(i)) as usize;
        let y = if stereo { Some(y_base + (m * eband(i)) as usize) } else { None };
        let n = m * eband(i + 1) - m * eband(i);
        let tell = ctx.rd.tell_frac() as i32;
        if i != start {
            balance -= tell;
        }
        let remaining_bits = total_bits - tell - 1;
        ctx.remaining_bits = remaining_bits;
        let b = if i < coded_bands {
            let curr_balance = balance / 3.min(coded_bands as i32 - i as i32);
            0.max(16383.min((remaining_bits + 1).min(pulses[i] + curr_balance)))
        } else {
            0
        };
        if (m * eband(i) - n >= m * eband(start) || i == start + 1) && (update_lowband || lowband_offset == 0) {
            lowband_offset = i;
        }
        if i == start + 1 {
            // Special hybrid folding: copy enough of the first band to fold
            // the second.
            let n1 = (m * (eband(start + 1) - eband(start))) as usize;
            let n2 = (m * (eband(start + 2) - eband(start + 1))) as usize;
            if n2 > n1 {
                buf.copy_within(norm + 2 * n1 - n2..norm + n1, norm + n1);
                if dual_stereo {
                    buf.copy_within(norm2 + 2 * n1 - n2..norm2 + n1, norm2 + n1);
                }
            }
        }
        ctx.tf_change = tf_res[i];
        if last {
            lowband_scratch = None;
        }
        let mut effective_lowband: Option<usize> = None;
        let (mut x_cm, mut y_cm);
        if lowband_offset != 0 && (ctx.spread != SPREAD_AGGRESSIVE || bb > 1 || ctx.tf_change < 0) {
            let el = 0.max(m * eband(lowband_offset) - norm_offset as i32 - n);
            effective_lowband = Some(el as usize);
            let mut fold_start = lowband_offset;
            loop {
                fold_start -= 1;
                if m * eband(fold_start) <= el + norm_offset as i32 {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if !(fold_end < i && m * eband(fold_end) < el + norm_offset as i32 + n) {
                    break;
                }
            }
            x_cm = 0u32;
            y_cm = 0u32;
            let mut fold_i = fold_start;
            loop {
                x_cm |= collapse_masks[fold_i * c] as u32;
                y_cm |= collapse_masks[fold_i * c + c - 1] as u32;
                fold_i += 1;
                if fold_i >= fold_end {
                    break;
                }
            }
        } else {
            x_cm = (1u32 << bb) - 1;
            y_cm = x_cm;
        }
        let out_pos = (m * eband(i)) as usize - norm_offset;
        if dual_stereo && i == ctx.intensity {
            dual_stereo = false;
            for j in 0..out_pos {
                buf[norm + j] = ((buf[norm + j] as i32 + buf[norm2 + j] as i32) >> 1) as i16;
            }
        }
        if dual_stereo {
            x_cm = ctx.quant_band(
                buf,
                x,
                n,
                b / 2,
                bb,
                effective_lowband.map(|e| norm + e),
                lm,
                if last { None } else { Some(norm + out_pos) },
                Q15ONE,
                lowband_scratch,
                x_cm as i32,
            );
            y_cm = ctx.quant_band(
                buf,
                y.unwrap(),
                n,
                b / 2,
                bb,
                effective_lowband.map(|e| norm2 + e),
                lm,
                if last { None } else { Some(norm2 + out_pos) },
                Q15ONE,
                lowband_scratch,
                y_cm as i32,
            );
        } else {
            if let Some(y) = y {
                x_cm = ctx.quant_band_stereo(
                    buf,
                    x,
                    y,
                    n,
                    b,
                    bb,
                    effective_lowband.map(|e| norm + e),
                    lm,
                    if last { None } else { Some(norm + out_pos) },
                    lowband_scratch,
                    (x_cm | y_cm) as i32,
                );
            } else {
                x_cm = ctx.quant_band(
                    buf,
                    x,
                    n,
                    b,
                    bb,
                    effective_lowband.map(|e| norm + e),
                    lm,
                    if last { None } else { Some(norm + out_pos) },
                    Q15ONE,
                    lowband_scratch,
                    (x_cm | y_cm) as i32,
                );
            }
            y_cm = x_cm;
        }
        collapse_masks[i * c] = x_cm as u8;
        collapse_masks[i * c + c - 1] = y_cm as u8;
        balance += pulses[i] + tell;
        update_lowband = b > (n << BITRES);
    }
}
