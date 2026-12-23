//! Band energies (RFC 6716 section 4.3.2, libopus `quant_bands.c` and
//! `laplace.c`): a coarse value per band, predicted across time and
//! frequency, then finer bits.

use super::rate::NB_EBANDS;
use super::tables::*;
use crate::opus::fixed::*;
use crate::opus::range::RangeDecoder;

const LAPLACE_MINP: u32 = 1;
const LAPLACE_NMIN: u32 = 16;
const MAX_FINE_BITS: i32 = 8;

fn laplace_get_freq1(fs0: u32, decay: i32) -> u32 {
    let ft = 32768 - LAPLACE_MINP * (2 * LAPLACE_NMIN) - fs0;
    ((ft as i32 * (16384 - decay)) as u32) >> 15
}

fn laplace_decode(rd: &mut RangeDecoder, mut fs: u32, decay: i32) -> i32 {
    let mut val = 0i32;
    let fm = rd.decode_bin(15);
    let mut fl = 0u32;
    if fm >= fs {
        val += 1;
        fl = fs;
        fs = laplace_get_freq1(fs, decay) + LAPLACE_MINP;
        while fs > LAPLACE_MINP && fm >= fl + 2 * fs {
            fs *= 2;
            fl += fs;
            fs = (((fs - 2 * LAPLACE_MINP) as i32 * decay) >> 15) as u32;
            fs += LAPLACE_MINP;
            val += 1;
        }
        if fs <= LAPLACE_MINP {
            let di = (fm - fl) >> 1;
            val += di as i32;
            fl += 2 * di * LAPLACE_MINP;
        }
        if fm < fl + fs {
            val = -val;
        } else {
            fl += fs;
        }
    }
    rd.update(fl, (fl + fs).min(32768), 32768);
    val
}

pub fn unquant_coarse_energy(start: usize, end: usize, old: &mut [i16], intra: bool, rd: &mut RangeDecoder, c: usize, lm: i32) {
    let prob_model = &E_PROB_MODEL[(lm as usize * 2 + intra as usize) * 42..];
    let mut prev = [0i32; 2];
    let (coef, beta) = if intra { (0i16, BETA_INTRA) } else { (PRED_COEF[lm as usize], BETA_COEF[lm as usize]) };
    let budget = rd.storage() as i32 * 8;
    for i in start..end {
        for ch in 0..c {
            let tell = rd.tell();
            let qi = if budget - tell >= 15 {
                let pi = 2 * i.min(20);
                laplace_decode(rd, (prob_model[pi] as u32) << 7, (prob_model[pi + 1] as i32) << 6)
            } else if budget - tell >= 2 {
                let qi = rd.icdf(&SMALL_ENERGY_ICDF, 2) as i32;
                (qi >> 1) ^ -(qi & 1)
            } else if budget - tell >= 1 {
                -(rd.bit_logp(1) as i32)
            } else {
                -1
            };
            let q = shl32(qi, DB_SHIFT);
            let e = &mut old[i + ch * NB_EBANDS];
            *e = (*e).max(-const { qconst16(9.0, DB_SHIFT as u32) });
            let mut tmp = pshr32(mult16_16(coef, *e), 8).wrapping_add(prev[ch]).wrapping_add(shl32(q, 7));
            tmp = tmp.max(-const { qconst32(28.0, DB_SHIFT as u32 + 7) });
            *e = pshr32(tmp, 7) as i16;
            prev[ch] = prev[ch].wrapping_add(shl32(q, 7)).wrapping_sub(mult16_16(beta, pshr32(q, 8)));
        }
    }
}

pub fn unquant_fine_energy(start: usize, end: usize, old: &mut [i16], fine_quant: &[i32; NB_EBANDS], rd: &mut RangeDecoder, c: usize) {
    for i in start..end {
        if fine_quant[i] <= 0 {
            continue;
        }
        for ch in 0..c {
            let q2 = rd.bits(fine_quant[i] as u32) as i32;
            let offset = sub16(
                (shl32(q2, DB_SHIFT) + const { qconst16(0.5, DB_SHIFT as u32) } as i32) >> fine_quant[i],
                const { qconst16(0.5, DB_SHIFT as u32) },
            );
            let e = &mut old[i + ch * NB_EBANDS];
            *e = (*e as i32 + offset) as i16;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn unquant_energy_finalise(
    start: usize,
    end: usize,
    old: &mut [i16],
    fine_quant: &[i32; NB_EBANDS],
    fine_priority: &[i32; NB_EBANDS],
    mut bits_left: i32,
    rd: &mut RangeDecoder,
    c: usize,
) {
    for prio in 0..2 {
        let mut i = start;
        while i < end && bits_left >= c as i32 {
            if fine_quant[i] >= MAX_FINE_BITS || fine_priority[i] != prio {
                i += 1;
                continue;
            }
            for ch in 0..c {
                let q2 = rd.bits(1) as i32;
                let offset = ((shl16(q2, DB_SHIFT) as i32 - const { qconst16(0.5, DB_SHIFT as u32) } as i32) as i16) >> (fine_quant[i] + 1);
                let e = &mut old[i + ch * NB_EBANDS];
                *e = (*e as i32 + offset as i32) as i16;
                bits_left -= 1;
            }
            i += 1;
        }
    }
}
