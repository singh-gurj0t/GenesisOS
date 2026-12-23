//! CELT, Opus's transform codec for music and the high band of hybrid
//! frames (RFC 6716 section 4.3), ported from libopus's fixed-point
//! decoder (`celt_decoder.c`, `celt.c`): one MDCT frame of 2.5 to 20 ms
//! at 48 kHz, in 21 bands.

mod bands;
mod energy;
mod lpc;
mod mdct;
mod rate;
pub mod tables;
mod vq;

use alloc::vec;
use alloc::vec::Vec;

use crate::opus::fixed::*;
use crate::opus::range::{BITRES, RangeDecoder};
use bands::{BandCtx, anti_collapse, denormalise_bands, lcg_rand, quant_all_bands};
use energy::*;
use lpc::LPC_ORDER;
use rate::{NB_EBANDS, compute_allocation, eband, init_caps};
use tables::*;
use vq::{SPREAD_NORMAL, renormalise_vector};

const DECODE_BUFFER_SIZE: usize = 2048;
const OVERLAP: usize = 120;
const MAX_PERIOD: usize = 1024;
const COMBFILTER_MINPERIOD: i32 = 15;
const PLC_PITCH_LAG_MAX: usize = 720;
const PLC_PITCH_LAG_MIN: usize = 100;
const PREEMPH: i16 = 27853;
const SHORT_MDCT_SIZE: usize = 120;
const MAX_LM: i32 = 3;

pub struct CeltDecoder {
    /// Output channels (1 or 2).
    channels: usize,
    /// Channels in the stream being decoded.
    pub stream_channels: usize,
    pub start: usize,
    pub end: usize,
    disable_inv: bool,
    pub rng: u32,
    loss_duration: i32,
    skip_plc: bool,
    last_pitch_index: i32,
    postfilter_period: i32,
    postfilter_period_old: i32,
    postfilter_gain: i16,
    postfilter_gain_old: i16,
    postfilter_tapset: i32,
    postfilter_tapset_old: i32,
    prefilter_and_fold: bool,
    preemph_mem: [i32; 2],
    /// Per channel: DECODE_BUFFER_SIZE + OVERLAP samples of history.
    decode_mem: Vec<i32>,
    lpc: [i16; 2 * LPC_ORDER],
    old_band_e: [i16; 2 * NB_EBANDS],
    old_log_e: [i16; 2 * NB_EBANDS],
    old_log_e2: [i16; 2 * NB_EBANDS],
    background_log_e: [i16; 2 * NB_EBANDS],
    work: Vec<i16>,
}

const MEM: usize = DECODE_BUFFER_SIZE + OVERLAP;

impl CeltDecoder {
    pub fn new(channels: usize) -> Self {
        let mut d = CeltDecoder {
            channels,
            stream_channels: channels,
            start: 0,
            end: NB_EBANDS,
            disable_inv: channels == 1,
            rng: 0,
            loss_duration: 0,
            skip_plc: false,
            last_pitch_index: 0,
            postfilter_period: 0,
            postfilter_period_old: 0,
            postfilter_gain: 0,
            postfilter_gain_old: 0,
            postfilter_tapset: 0,
            postfilter_tapset_old: 0,
            prefilter_and_fold: false,
            preemph_mem: [0; 2],
            decode_mem: vec![0; channels * MEM],
            lpc: [0; 2 * LPC_ORDER],
            old_band_e: [0; 2 * NB_EBANDS],
            old_log_e: [0; 2 * NB_EBANDS],
            old_log_e2: [0; 2 * NB_EBANDS],
            background_log_e: [0; 2 * NB_EBANDS],
            work: vec![0; 4 * 960],
        };
        d.reset();
        d
    }

    /// Forgets everything about previous frames.
    pub fn reset(&mut self) {
        self.rng = 0;
        self.loss_duration = 0;
        self.last_pitch_index = 0;
        self.postfilter_period = 0;
        self.postfilter_period_old = 0;
        self.postfilter_gain = 0;
        self.postfilter_gain_old = 0;
        self.postfilter_tapset = 0;
        self.postfilter_tapset_old = 0;
        self.prefilter_and_fold = false;
        self.preemph_mem = [0; 2];
        self.decode_mem.fill(0);
        self.lpc = [0; 2 * LPC_ORDER];
        self.old_band_e = [0; 2 * NB_EBANDS];
        self.background_log_e = [0; 2 * NB_EBANDS];
        self.old_log_e = [-const { qconst16(28.0, DB_SHIFT as u32) }; 2 * NB_EBANDS];
        self.old_log_e2 = self.old_log_e;
        self.skip_plc = true;
    }

    fn mem(&mut self, c: usize) -> &mut [i32] {
        &mut self.decode_mem[c * MEM..(c + 1) * MEM]
    }

    /// Decodes one CELT frame of `frame_size` samples per channel into
    /// `pcm` (interleaved, `channels` wide), or conceals a lost one if
    /// `data` is `None` or too short. `len` is the frame's length in bytes;
    /// `rd`, if given, is already partway through the frame (hybrid mode).
    /// With `accum`, the output is added to what `pcm` holds.
    pub fn decode(&mut self, data: Option<&[u8]>, len: usize, pcm: &mut [i16], frame_size: usize, rd: Option<&mut RangeDecoder>, accum: bool) -> Result<usize, ()> {
        let mut lm = 0;
        while lm <= MAX_LM {
            if SHORT_MDCT_SIZE << lm == frame_size {
                break;
            }
            lm += 1;
        }
        if lm > MAX_LM {
            return Err(());
        }
        let m = 1i32 << lm;
        if len > 1275 {
            return Err(());
        }
        let n = m as usize * SHORT_MDCT_SIZE;
        let data = match data {
            Some(d) if len > 1 => d,
            _ => {
                self.decode_lost(n, lm);
                self.deemphasis(pcm, n, accum);
                return Ok(frame_size);
            }
        };
        if self.loss_duration == 0 {
            self.skip_plc = false;
        }
        match rd {
            Some(rd) => self.decode_frame(rd, len, pcm, n, lm, accum),
            None => {
                let mut local = RangeDecoder::new(&data[..len]);
                self.decode_frame(&mut local, len, pcm, n, lm, accum)
            }
        }?;
        Ok(frame_size)
    }

    fn decode_frame(&mut self, rd: &mut RangeDecoder, len: usize, pcm: &mut [i16], n: usize, lm: i32, accum: bool) -> Result<(), ()> {
        let cc = self.channels;
        let m = 1i32 << lm;
        let start = self.start;
        let end = self.end;
        let eff_end = end.min(NB_EBANDS);
        let c = self.stream_channels;
        if c == 1 {
            for i in 0..NB_EBANDS {
                self.old_band_e[i] = self.old_band_e[i].max(self.old_band_e[NB_EBANDS + i]);
            }
        }
        let mut total_bits = len as i32 * 8;
        let mut tell = rd.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            rd.bit_logp(15)
        } else {
            false
        };
        if silence {
            tell = len as i32 * 8;
            rd.skip_to(tell);
        }
        let mut postfilter_gain = 0i16;
        let mut postfilter_pitch = 0i32;
        let mut postfilter_tapset = 0i32;
        if start == 0 && tell + 16 <= total_bits {
            if rd.bit_logp(1) {
                let octave = rd.uint(6) as i32;
                postfilter_pitch = (16 << octave) + rd.bits((4 + octave) as u32) as i32 - 1;
                let qg = rd.bits(3) as i32;
                if rd.tell() + 2 <= total_bits {
                    postfilter_tapset = rd.icdf(&TAPSET_ICDF, 2) as i32;
                }
                postfilter_gain = (const { qconst16(0.09375, 15) } as i32 * (qg + 1)) as i16;
            }
            tell = rd.tell();
        }
        let is_transient = if lm > 0 && tell + 3 <= total_bits {
            let t = rd.bit_logp(3);
            tell = rd.tell();
            t
        } else {
            false
        };
        let short_blocks = is_transient;
        let intra_ener = if tell + 3 <= total_bits { rd.bit_logp(3) } else { false };
        if !intra_ener && self.loss_duration != 0 {
            for ch in 0..2 {
                let missing = 10.min(self.loss_duration >> lm);
                let safety = match lm {
                    0 => const { qconst16(1.5, DB_SHIFT as u32) },
                    1 => const { qconst16(0.5, DB_SHIFT as u32) },
                    _ => 0,
                } as i32;
                for i in start..end {
                    let k = ch * NB_EBANDS + i;
                    if self.old_band_e[k] < self.old_log_e[k].max(self.old_log_e2[k]) {
                        let mut e0 = self.old_band_e[k] as i32;
                        let e1 = self.old_log_e[k] as i32;
                        let e2 = self.old_log_e2[k] as i32;
                        let slope = (e1 - e0).max((e2 - e0) >> 1);
                        e0 -= 0.max((1 + missing) * slope);
                        self.old_band_e[k] = (-const { qconst16(20.0, DB_SHIFT as u32) } as i32).max(e0) as i16;
                    } else {
                        self.old_band_e[k] = self.old_band_e[k].min(self.old_log_e[k]).min(self.old_log_e2[k]);
                    }
                    self.old_band_e[k] = (self.old_band_e[k] as i32 - safety) as i16;
                }
            }
        }
        unquant_coarse_energy(start, end, &mut self.old_band_e, intra_ener, rd, c, lm);
        let mut tf_res = [0i32; NB_EBANDS];
        tf_decode(start, end, is_transient, &mut tf_res, lm, rd);
        tell = rd.tell();
        let spread_decision = if tell + 4 <= total_bits { rd.icdf(&SPREAD_ICDF, 5) as i32 } else { SPREAD_NORMAL };
        let mut cap = [0i32; NB_EBANDS];
        init_caps(&mut cap, lm, c as i32);
        let mut offsets = [0i32; NB_EBANDS];
        let mut dynalloc_logp = 6;
        total_bits <<= BITRES;
        let mut tellf = rd.tell_frac() as i32;
        for i in start..end {
            let width = (c as i32 * (eband(i + 1) - eband(i))) << lm;
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut dynalloc_loop_logp = dynalloc_logp;
            let mut boost = 0;
            while tellf + (dynalloc_loop_logp << BITRES) < total_bits && boost < cap[i] {
                let flag = rd.bit_logp(dynalloc_loop_logp as u32);
                tellf = rd.tell_frac() as i32;
                if !flag {
                    break;
                }
                boost += quanta;
                total_bits -= quanta;
                dynalloc_loop_logp = 1;
            }
            offsets[i] = boost;
            if boost > 0 {
                dynalloc_logp = 2.max(dynalloc_logp - 1);
            }
        }
        let alloc_trim = if tellf + (6 << BITRES) <= total_bits { rd.icdf(&TRIM_ICDF, 7) as i32 } else { 5 };
        let mut bits = ((len as i32 * 8) << BITRES) - rd.tell_frac() as i32 - 1;
        let anti_collapse_rsv = if is_transient && lm >= 2 && bits >= (lm + 2) << BITRES { 1 << BITRES } else { 0 };
        bits -= anti_collapse_rsv;
        let alloc = compute_allocation(start, end, &offsets, &cap, alloc_trim, bits, c as i32, lm, rd);
        unquant_fine_energy(start, end, &mut self.old_band_e, &alloc.fine_quant, rd, c);
        for ch in 0..cc {
            self.mem(ch).copy_within(n.., 0);
        }
        let mut collapse_masks = [0u8; 2 * NB_EBANDS];
        let mut work = core::mem::take(&mut self.work);
        {
            let mut ctx = BandCtx {
                rd: &mut *rd,
                i: 0,
                intensity: alloc.intensity,
                spread: spread_decision,
                tf_change: 0,
                remaining_bits: 0,
                seed: self.rng,
                disable_inv: self.disable_inv,
            };
            quant_all_bands(
                &mut ctx,
                start,
                end,
                &mut work,
                c == 2,
                &mut collapse_masks,
                &alloc.pulses,
                short_blocks,
                alloc.dual_stereo,
                &tf_res,
                len as i32 * (8 << BITRES) - anti_collapse_rsv,
                alloc.balance,
                lm,
                alloc.coded_bands,
            );
            self.rng = ctx.seed;
        }
        let anti_collapse_on = anti_collapse_rsv > 0 && rd.bits(1) != 0;
        unquant_energy_finalise(
            start,
            end,
            &mut self.old_band_e,
            &alloc.fine_quant,
            &alloc.fine_priority,
            len as i32 * 8 - rd.tell(),
            rd,
            c,
        );
        if anti_collapse_on {
            anti_collapse(
                &mut work,
                &collapse_masks,
                lm,
                c,
                n,
                start,
                end,
                &self.old_band_e,
                &self.old_log_e,
                &self.old_log_e2,
                &alloc.pulses,
                self.rng,
            );
        }
        if silence {
            for v in self.old_band_e[..c * NB_EBANDS].iter_mut() {
                *v = -const { qconst16(28.0, DB_SHIFT as u32) };
            }
        }
        if self.prefilter_and_fold {
            self.prefilter_and_fold(n);
        }
        self.synthesis(&work, start, eff_end, c, is_transient, lm, silence);
        self.work = work;
        for ch in 0..cc {
            self.postfilter_period = self.postfilter_period.max(COMBFILTER_MINPERIOD);
            self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MINPERIOD);
            let (p_old, p, g_old, g, t_old, t) = (
                self.postfilter_period_old,
                self.postfilter_period,
                self.postfilter_gain_old,
                self.postfilter_gain,
                self.postfilter_tapset_old,
                self.postfilter_tapset,
            );
            let mem = self.mem(ch);
            let at = DECODE_BUFFER_SIZE - n;
            comb_filter(mem, at, at, p_old, p, SHORT_MDCT_SIZE, g_old, g, t_old, t, OVERLAP);
            if lm != 0 {
                let at = at + SHORT_MDCT_SIZE;
                comb_filter(mem, at, at, p, postfilter_pitch, n - SHORT_MDCT_SIZE, g, postfilter_gain, t, postfilter_tapset, OVERLAP);
            }
        }
        self.postfilter_period_old = self.postfilter_period;
        self.postfilter_gain_old = self.postfilter_gain;
        self.postfilter_tapset_old = self.postfilter_tapset;
        self.postfilter_period = postfilter_pitch;
        self.postfilter_gain = postfilter_gain;
        self.postfilter_tapset = postfilter_tapset;
        if lm != 0 {
            self.postfilter_period_old = self.postfilter_period;
            self.postfilter_gain_old = self.postfilter_gain;
            self.postfilter_tapset_old = self.postfilter_tapset;
        }
        if c == 1 {
            let (a, b) = self.old_band_e.split_at_mut(NB_EBANDS);
            b.copy_from_slice(a);
        }
        if !is_transient {
            self.old_log_e2 = self.old_log_e;
            self.old_log_e = self.old_band_e;
        } else {
            for i in 0..2 * NB_EBANDS {
                self.old_log_e[i] = self.old_log_e[i].min(self.old_band_e[i]);
            }
        }
        let max_background_increase = (160.min(self.loss_duration + m) * const { qconst16(0.001, DB_SHIFT as u32) } as i32) as i16;
        for i in 0..2 * NB_EBANDS {
            self.background_log_e[i] = (self.background_log_e[i] as i32 + max_background_increase as i32).min(self.old_band_e[i] as i32) as i16;
        }
        for ch in 0..2 {
            for i in (0..start).chain(end..NB_EBANDS) {
                self.old_band_e[ch * NB_EBANDS + i] = 0;
                self.old_log_e[ch * NB_EBANDS + i] = -const { qconst16(28.0, DB_SHIFT as u32) };
                self.old_log_e2[ch * NB_EBANDS + i] = -const { qconst16(28.0, DB_SHIFT as u32) };
            }
        }
        self.rng = rd.range();
        self.deemphasis(pcm, n, accum);
        self.loss_duration = 0;
        self.prefilter_and_fold = false;
        if rd.tell() > 8 * len as i32 {
            return Err(());
        }
        Ok(())
    }

    /// Inverse MDCTs of the decoded bands into the end of `decode_mem`.
    #[allow(clippy::too_many_arguments)]
    fn synthesis(&mut self, x: &[i16], start: usize, eff_end: usize, c: usize, is_transient: bool, lm: i32, silence: bool) {
        let cc = self.channels;
        let m = 1i32 << lm;
        let n = SHORT_MDCT_SIZE << lm;
        let (b, nb, shift) = if is_transient { (m as usize, SHORT_MDCT_SIZE, MAX_LM as usize) } else { (1, n, (MAX_LM - lm) as usize) };
        let mut freq = vec![0i32; n];
        let out_at = DECODE_BUFFER_SIZE - n;
        if cc == 2 && c == 1 {
            denormalise_bands(x, &mut freq, &self.old_band_e, start, eff_end, m, silence);
            for ch in 0..2 {
                let mem = self.mem(ch);
                for blk in 0..b {
                    mdct::imdct(&freq[blk..], b, &mut mem[out_at + nb * blk..], OVERLAP, shift);
                }
            }
        } else if cc == 1 && c == 2 {
            let mut freq2 = vec![0i32; n];
            denormalise_bands(&x[..n], &mut freq, &self.old_band_e, start, eff_end, m, silence);
            denormalise_bands(&x[n..], &mut freq2, &self.old_band_e[NB_EBANDS..], start, eff_end, m, silence);
            for i in 0..n {
                freq[i] = (freq[i] >> 1).wrapping_add(freq2[i] >> 1);
            }
            let mem = self.mem(0);
            for blk in 0..b {
                mdct::imdct(&freq[blk..], b, &mut mem[out_at + nb * blk..], OVERLAP, shift);
            }
        } else {
            for ch in 0..cc {
                denormalise_bands(&x[ch * n..], &mut freq, &self.old_band_e[ch * NB_EBANDS..], start, eff_end, m, silence);
                let mem = self.mem(ch);
                for blk in 0..b {
                    mdct::imdct(&freq[blk..], b, &mut mem[out_at + nb * blk..], OVERLAP, shift);
                }
            }
        }
        for ch in 0..cc {
            for v in &mut self.mem(ch)[out_at..out_at + n] {
                *v = saturate(*v, SIG_SAT);
            }
        }
    }

    fn deemphasis(&mut self, pcm: &mut [i16], n: usize, accum: bool) {
        let cc = self.channels;
        for ch in 0..cc {
            let mut m = self.preemph_mem[ch];
            let base = ch * MEM + DECODE_BUFFER_SIZE - n;
            for j in 0..n {
                let tmp = self.decode_mem[base + j].wrapping_add(m);
                m = mult16_32_q15(PREEMPH, tmp);
                let s = sig2word16(tmp);
                let y = &mut pcm[j * cc + ch];
                *y = if accum { sat16(*y as i32 + s as i32) } else { s };
            }
            self.preemph_mem[ch] = m;
        }
    }

    fn prefilter_and_fold(&mut self, n: usize) {
        let (p_old, p, g_old, g, t_old, t) = (
            self.postfilter_period_old,
            self.postfilter_period,
            self.postfilter_gain_old,
            self.postfilter_gain,
            self.postfilter_tapset_old,
            self.postfilter_tapset,
        );
        for ch in 0..self.channels {
            let mem = self.mem(ch);
            // The input with enough history for the longest period, then
            // room for the filtered overlap.
            let hist = MAX_PERIOD + 2;
            let at = DECODE_BUFFER_SIZE - n;
            let mut tmp = vec![0i32; hist + OVERLAP + 2 + OVERLAP];
            let from = at - hist;
            tmp[..hist + OVERLAP + 2].copy_from_slice(&mem[from..from + hist + OVERLAP + 2]);
            let y = hist + OVERLAP + 2;
            comb_filter(&mut tmp, y, hist, p_old, p, OVERLAP, -g_old, -g, t_old, t, 0);
            for i in 0..OVERLAP / 2 {
                mem[at + i] = mult16_32_q15(WINDOW[i], tmp[y + OVERLAP - 1 - i]).wrapping_add(mult16_32_q15(WINDOW[OVERLAP - i - 1], tmp[y + i]));
            }
        }
    }

    fn decode_lost(&mut self, n: usize, lm: i32) {
        let c = self.channels;
        let loss_duration = self.loss_duration;
        let start = self.start;
        let noise_based = loss_duration >= 40 || start != 0 || self.skip_plc;
        if noise_based {
            let end = self.end;
            let eff_end = start.max(end.min(NB_EBANDS));
            for ch in 0..c {
                self.mem(ch).copy_within(n.., 0);
            }
            if self.prefilter_and_fold {
                self.prefilter_and_fold(n);
            }
            let decay = if loss_duration == 0 { const { qconst16(1.5, DB_SHIFT as u32) } } else { const { qconst16(0.5, DB_SHIFT as u32) } };
            for ch in 0..c {
                for i in start..end {
                    let k = ch * NB_EBANDS + i;
                    self.old_band_e[k] = self.background_log_e[k].max((self.old_band_e[k] as i32 - decay as i32) as i16);
                }
            }
            let mut seed = self.rng;
            let mut x = vec![0i16; c * n];
            for ch in 0..c {
                for i in start..eff_end {
                    let boffs = n * ch + (eband(i) << lm) as usize;
                    let blen = ((eband(i + 1) - eband(i)) << lm) as usize;
                    for j in 0..blen {
                        seed = lcg_rand(seed);
                        x[boffs + j] = (seed as i32 >> 20) as i16;
                    }
                    renormalise_vector(&mut x[boffs..boffs + blen], Q15ONE);
                }
            }
            self.rng = seed;
            self.synthesis(&x, start, eff_end, c, false, lm, false);
            self.prefilter_and_fold = false;
            self.skip_plc = true;
        } else {
            let mut fade = Q15ONE;
            let pitch_index;
            if loss_duration == 0 {
                pitch_index = self.plc_pitch_search();
                self.last_pitch_index = pitch_index;
            } else {
                pitch_index = self.last_pitch_index;
                fade = const { qconst16(0.8, 15) };
            }
            let pitch_index_u = pitch_index as usize;
            let exc_length = (2 * pitch_index_u).min(MAX_PERIOD);
            let mut exc_buf = vec![0i16; MAX_PERIOD + LPC_ORDER];
            let mut fir_tmp = vec![0i16; exc_length];
            for ch in 0..c {
                let mut s1 = 0i32;
                {
                    let buf = &self.decode_mem[ch * MEM..(ch + 1) * MEM];
                    for i in 0..MAX_PERIOD + LPC_ORDER {
                        exc_buf[i] = sround16(buf[DECODE_BUFFER_SIZE - MAX_PERIOD - LPC_ORDER + i], SIG_SHIFT);
                    }
                }
                // exc[i] is exc_buf[LPC_ORDER + i].
                if loss_duration == 0 {
                    let mut ac = [0i32; LPC_ORDER + 1];
                    lpc::celt_autocorr(&exc_buf[LPC_ORDER..], &mut ac, Some(&WINDOW), OVERLAP, LPC_ORDER, MAX_PERIOD);
                    ac[0] = ac[0].wrapping_add(ac[0] >> 13);
                    for i in 1..=LPC_ORDER {
                        ac[i] -= mult16_32_q15((2 * i * i) as i32, ac[i]);
                    }
                    lpc::celt_lpc(&mut self.lpc[ch * LPC_ORDER..(ch + 1) * LPC_ORDER], &ac, LPC_ORDER);
                    loop {
                        let mut tmp = Q15ONE;
                        let mut sum = const { qconst16(1.0, SIG_SHIFT as u32) } as i32;
                        for i in 0..LPC_ORDER {
                            sum += (self.lpc[ch * LPC_ORDER + i] as i32).abs();
                        }
                        if sum < 65535 {
                            break;
                        }
                        for i in 0..LPC_ORDER {
                            tmp = mult16_16_q15(const { qconst16(0.99, 15) }, tmp) as i16;
                            self.lpc[ch * LPC_ORDER + i] = mult16_16_q15(self.lpc[ch * LPC_ORDER + i], tmp) as i16;
                        }
                    }
                }
                let lpc_c: [i16; LPC_ORDER] = self.lpc[ch * LPC_ORDER..(ch + 1) * LPC_ORDER].try_into().unwrap();
                lpc::celt_fir(&exc_buf, LPC_ORDER + MAX_PERIOD - exc_length, &lpc_c, &mut fir_tmp, exc_length, LPC_ORDER);
                exc_buf[LPC_ORDER + MAX_PERIOD - exc_length..LPC_ORDER + MAX_PERIOD].copy_from_slice(&fir_tmp);
                let exc = &exc_buf[LPC_ORDER..];
                let decay;
                {
                    let mut e1 = 1i32;
                    let mut e2 = 1i32;
                    let shift = 0.max(2 * celt_zlog2(celt_maxabs16(&exc[MAX_PERIOD - exc_length..MAX_PERIOD])) - 20);
                    let decay_length = exc_length >> 1;
                    for i in 0..decay_length {
                        let e = exc[MAX_PERIOD - decay_length + i];
                        e1 = e1.wrapping_add(mult16_16(e, e) >> shift);
                        let e = exc[MAX_PERIOD - 2 * decay_length + i];
                        e2 = e2.wrapping_add(mult16_16(e, e) >> shift);
                    }
                    e1 = e1.min(e2);
                    decay = celt_sqrt(frac_div32(e1 >> 1, e2)) as i16;
                }
                let buf = &mut self.decode_mem[ch * MEM..(ch + 1) * MEM];
                buf.copy_within(n..DECODE_BUFFER_SIZE, 0);
                let extrapolation_offset = MAX_PERIOD - pitch_index_u;
                let extrapolation_len = n + OVERLAP;
                let mut attenuation = mult16_16_q15(fade, decay) as i16;
                let mut j = 0usize;
                for i in 0..extrapolation_len {
                    if j >= pitch_index_u {
                        j -= pitch_index_u;
                        attenuation = mult16_16_q15(attenuation, decay) as i16;
                    }
                    buf[DECODE_BUFFER_SIZE - n + i] = shl32(mult16_16_q15(attenuation, exc[extrapolation_offset + j]), SIG_SHIFT);
                    let tmp = sround16(buf[DECODE_BUFFER_SIZE - MAX_PERIOD - n + extrapolation_offset + j], SIG_SHIFT);
                    s1 = s1.wrapping_add(mult16_16(tmp, tmp) >> 10);
                    j += 1;
                }
                let mut lpc_mem = [0i16; LPC_ORDER];
                for i in 0..LPC_ORDER {
                    lpc_mem[i] = sround16(buf[DECODE_BUFFER_SIZE - n - 1 - i], SIG_SHIFT);
                }
                lpc::celt_iir(&mut buf[DECODE_BUFFER_SIZE - n..DECODE_BUFFER_SIZE - n + extrapolation_len], &lpc_c, LPC_ORDER, &lpc_mem);
                for v in &mut buf[DECODE_BUFFER_SIZE - n..DECODE_BUFFER_SIZE - n + extrapolation_len] {
                    *v = saturate(*v, SIG_SAT);
                }
                let mut s2 = 0i32;
                for i in 0..extrapolation_len {
                    let tmp = sround16(buf[DECODE_BUFFER_SIZE - n + i], SIG_SHIFT);
                    s2 = s2.wrapping_add(mult16_16(tmp, tmp) >> 10);
                }
                if !(s1 > s2 >> 2) {
                    for v in &mut buf[DECODE_BUFFER_SIZE - n..DECODE_BUFFER_SIZE - n + extrapolation_len] {
                        *v = 0;
                    }
                } else if s1 < s2 {
                    let ratio = celt_sqrt(frac_div32((s1 >> 1) + 1, s2 + 1)) as i16;
                    for i in 0..OVERLAP {
                        let tmp_g = (Q15ONE as i32 - mult16_16_q15(WINDOW[i], Q15ONE as i32 - ratio as i32)) as i16;
                        buf[DECODE_BUFFER_SIZE - n + i] = mult16_32_q15(tmp_g, buf[DECODE_BUFFER_SIZE - n + i]);
                    }
                    for i in OVERLAP..extrapolation_len {
                        buf[DECODE_BUFFER_SIZE - n + i] = mult16_32_q15(ratio, buf[DECODE_BUFFER_SIZE - n + i]);
                    }
                }
            }
            self.prefilter_and_fold = true;
        }
        self.loss_duration = 10000.min(loss_duration + (1 << lm));
    }

    fn plc_pitch_search(&mut self) -> i32 {
        let mut lp = vec![0i16; DECODE_BUFFER_SIZE >> 1];
        {
            let chans: Vec<&[i32]> = (0..self.channels).map(|c| &self.decode_mem[c * MEM..c * MEM + DECODE_BUFFER_SIZE]).collect();
            lpc::pitch_downsample(&chans, &mut lp, DECODE_BUFFER_SIZE);
        }
        let pitch = lpc::pitch_search(
            &lp[PLC_PITCH_LAG_MAX >> 1..],
            &lp,
            DECODE_BUFFER_SIZE - PLC_PITCH_LAG_MAX,
            PLC_PITCH_LAG_MAX - PLC_PITCH_LAG_MIN,
        );
        PLC_PITCH_LAG_MAX as i32 - pitch
    }
}

#[inline]
fn sig2word16(x: i32) -> i16 {
    let x = pshr32(x, SIG_SHIFT);
    x.clamp(-32768, 32767) as i16
}

fn tf_decode(start: usize, end: usize, is_transient: bool, tf_res: &mut [i32; NB_EBANDS], lm: i32, rd: &mut RangeDecoder) {
    let mut budget = rd.storage() * 8;
    let mut tell = rd.tell() as u32;
    let mut logp = if is_transient { 2 } else { 4 };
    let tf_select_rsv = lm > 0 && tell + logp + 1 <= budget;
    budget -= tf_select_rsv as u32;
    let mut tf_changed = 0;
    let mut curr = 0;
    for i in start..end {
        if tell + logp <= budget {
            curr ^= rd.bit_logp(logp) as i32;
            tell = rd.tell() as u32;
            tf_changed |= curr;
        }
        tf_res[i] = curr;
        logp = if is_transient { 4 } else { 5 };
    }
    let mut tf_select = 0;
    let t = is_transient as usize;
    let row = &TF_SELECT_TABLE[lm as usize * 8..];
    if tf_select_rsv && row[4 * t + tf_changed as usize] != row[4 * t + 2 + tf_changed as usize] {
        tf_select = rd.bit_logp(1) as usize;
    }
    for v in tf_res[start..end].iter_mut() {
        *v = row[4 * t + 2 * tf_select + *v as usize] as i32;
    }
}

/// The pitch pre/post-filter: y[i] = x[i] + g*(taps around x[i-T]), in
/// `buf`, with `x` and `y` positions in it (equal for the in-place,
/// recursive post-filter). Crossfades from (t0, g0, tapset0) to the new
/// parameters over `overlap` samples.
#[allow(clippy::too_many_arguments)]
fn comb_filter(buf: &mut [i32], y: usize, x: usize, t0: i32, t1: i32, n: usize, g0: i16, g1: i16, tapset0: i32, tapset1: i32, overlap: usize) {
    if g0 == 0 && g1 == 0 {
        if x != y {
            buf.copy_within(x..x + n, y);
        }
        return;
    }
    let t0 = t0.max(COMBFILTER_MINPERIOD) as usize;
    let t1 = t1.max(COMBFILTER_MINPERIOD) as usize;
    let gains = |tapset: i32, k: usize| COMB_GAINS[tapset as usize * 3 + k];
    let g00 = mult16_16_p15(g0, gains(tapset0, 0)) as i16;
    let g01 = mult16_16_p15(g0, gains(tapset0, 1)) as i16;
    let g02 = mult16_16_p15(g0, gains(tapset0, 2)) as i16;
    let g10 = mult16_16_p15(g1, gains(tapset1, 0)) as i16;
    let g11 = mult16_16_p15(g1, gains(tapset1, 1)) as i16;
    let g12 = mult16_16_p15(g1, gains(tapset1, 2)) as i16;
    let mut x1 = buf[x - t1 + 1];
    let mut x2 = buf[x - t1];
    let mut x3 = buf[x - t1 - 1];
    let mut x4 = buf[x - t1 - 2];
    let overlap = if g0 == g1 && t0 == t1 && tapset0 == tapset1 { 0 } else { overlap };
    let mut i = 0;
    while i < overlap {
        let x0 = buf[x + i - t1 + 2];
        let f = mult16_16_q15(WINDOW[i], WINDOW[i]) as i16;
        let nf = (Q15ONE as i32 - f as i32) as i16;
        let mut v = buf[x + i]
            .wrapping_add(mult16_32_q15(mult16_16_q15(nf, g00) as i16, buf[x + i - t0]))
            .wrapping_add(mult16_32_q15(mult16_16_q15(nf, g01) as i16, buf[x + i - t0 + 1].wrapping_add(buf[x + i - t0 - 1])))
            .wrapping_add(mult16_32_q15(mult16_16_q15(nf, g02) as i16, buf[x + i - t0 + 2].wrapping_add(buf[x + i - t0 - 2])))
            .wrapping_add(mult16_32_q15(mult16_16_q15(f, g10) as i16, x2))
            .wrapping_add(mult16_32_q15(mult16_16_q15(f, g11) as i16, x1.wrapping_add(x3)))
            .wrapping_add(mult16_32_q15(mult16_16_q15(f, g12) as i16, x0.wrapping_add(x4)));
        v = saturate(v, SIG_SAT);
        buf[y + i] = v;
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
        i += 1;
    }
    if g1 == 0 {
        if x != y {
            buf.copy_within(x + overlap..x + n, y + overlap);
        }
        return;
    }
    // The constant part.
    let mut x4 = buf[x + i - t1 - 2];
    let mut x3 = buf[x + i - t1 - 1];
    let mut x2 = buf[x + i - t1];
    let mut x1 = buf[x + i - t1 + 1];
    while i < n {
        let x0 = buf[x + i - t1 + 2];
        let v = buf[x + i]
            .wrapping_add(mult16_32_q15(g10, x2))
            .wrapping_add(mult16_32_q15(g11, x1.wrapping_add(x3)))
            .wrapping_add(mult16_32_q15(g12, x0.wrapping_add(x4)));
        buf[y + i] = saturate(v, SIG_SAT);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
        i += 1;
    }
}
