//! SILK's resampler (libopus `resampler.c`, `resampler_private_IIR_FIR.c`,
//! `resampler_private_up2_HQ.c`), only the decoder's direction: up from
//! 8, 12 or 16 kHz to 48 kHz, by 2x all-pass upsampling then a 12-phase
//! FIR interpolator.

use super::fix::*;
use super::tables::*;

const ORDER_FIR_12: usize = 8;
const MAX_BATCH_SIZE_MS: i32 = 10;

#[derive(Clone)]
pub struct Resampler {
    s_iir: [i32; 6],
    s_fir: [i16; ORDER_FIR_12],
    delay_buf: [i16; 48],
    batch_size: i32,
    inv_ratio_q16: i32,
    fs_in_khz: i32,
    fs_out_khz: i32,
    input_delay: i32,
}

fn rate_id(r: i32) -> usize {
    ((((r >> 12) - (r > 16000) as i32) >> (r > 24000) as i32) - 1) as usize
}

impl Resampler {
    pub fn new(fs_in: i32, fs_out: i32) -> Self {
        let up2x = 1; // fs_out (48 kHz) is never exactly twice fs_in here.
        let mut inv_ratio_q16 = lshift(lshift(fs_in, 14 + up2x) / fs_out, 2);
        while smulww(inv_ratio_q16, fs_out) < lshift(fs_in, up2x) {
            inv_ratio_q16 += 1;
        }
        Resampler {
            s_iir: [0; 6],
            s_fir: [0; ORDER_FIR_12],
            delay_buf: [0; 48],
            batch_size: fs_in / 1000 * MAX_BATCH_SIZE_MS,
            inv_ratio_q16,
            fs_in_khz: fs_in / 1000,
            fs_out_khz: fs_out / 1000,
            input_delay: RESAMPLER_DELAY_MATRIX_DEC[rate_id(fs_in) * 5 + rate_id(fs_out)] as i32,
        }
    }

    /// Resamples `input` (at least 1 ms) into `out`.
    pub fn process(&mut self, out: &mut [i16], input: &[i16]) {
        let in_len = input.len() as i32;
        let n_samples = (self.fs_in_khz - self.input_delay) as usize;
        let delay = self.input_delay as usize;
        self.delay_buf[delay..delay + n_samples].copy_from_slice(&input[..n_samples]);
        let first: [i16; 48] = self.delay_buf;
        let fs_in = self.fs_in_khz as usize;
        let fs_out = self.fs_out_khz as usize;
        self.iir_fir(&mut out[..], &first[..fs_in]);
        self.iir_fir(&mut out[fs_out..], &input[n_samples..n_samples + (in_len as usize - fs_in)]);
        self.delay_buf[..delay].copy_from_slice(&input[in_len as usize - delay..]);
    }

    fn up2_hq(&mut self, out: &mut [i16], input: &[i16]) {
        let s = &mut self.s_iir;
        for (k, &x) in input.iter().enumerate() {
            let in32 = lshift(x as i32, 10);
            let y = in32.wrapping_sub(s[0]);
            let xx = smulwb(y, RESAMPLER_UP2_HQ_0[0] as i32);
            let mut out32_1 = s[0].wrapping_add(xx);
            s[0] = in32.wrapping_add(xx);
            let y = out32_1.wrapping_sub(s[1]);
            let xx = smulwb(y, RESAMPLER_UP2_HQ_0[1] as i32);
            let out32_2 = s[1].wrapping_add(xx);
            s[1] = out32_1.wrapping_add(xx);
            let y = out32_2.wrapping_sub(s[2]);
            let xx = smlawb(y, y, RESAMPLER_UP2_HQ_0[2] as i32);
            out32_1 = s[2].wrapping_add(xx);
            s[2] = out32_2.wrapping_add(xx);
            out[2 * k] = sat16(rshift_round(out32_1, 10)) as i16;

            let y = in32.wrapping_sub(s[3]);
            let xx = smulwb(y, RESAMPLER_UP2_HQ_1[0] as i32);
            let mut out32_1 = s[3].wrapping_add(xx);
            s[3] = in32.wrapping_add(xx);
            let y = out32_1.wrapping_sub(s[4]);
            let xx = smulwb(y, RESAMPLER_UP2_HQ_1[1] as i32);
            let out32_2 = s[4].wrapping_add(xx);
            s[4] = out32_1.wrapping_add(xx);
            let y = out32_2.wrapping_sub(s[5]);
            let xx = smlawb(y, y, RESAMPLER_UP2_HQ_1[2] as i32);
            out32_1 = s[5].wrapping_add(xx);
            s[5] = out32_2.wrapping_add(xx);
            out[2 * k + 1] = sat16(rshift_round(out32_1, 10)) as i16;
        }
    }

    fn iir_fir(&mut self, out: &mut [i16], mut input: &[i16]) {
        let mut buf = [0i16; 2 * 160 + ORDER_FIR_12];
        buf[..ORDER_FIR_12].copy_from_slice(&self.s_fir);
        let index_increment_q16 = self.inv_ratio_q16;
        let mut o = 0usize;
        let mut n_samples_in;
        loop {
            n_samples_in = (input.len() as i32).min(self.batch_size) as usize;
            let (head, tail) = buf.split_at_mut(ORDER_FIR_12);
            let _ = head;
            self.up2_hq(&mut tail[..2 * n_samples_in], &input[..n_samples_in]);
            let max_index_q16 = lshift(n_samples_in as i32, 16 + 1);
            let mut index_q16 = 0i32;
            while index_q16 < max_index_q16 {
                let table_index = smulwb(index_q16 & 0xffff, 12) as usize;
                let b = &buf[(index_q16 >> 16) as usize..];
                let f = |r: usize, c: usize| RESAMPLER_FRAC_FIR_12[r * 4 + c] as i32;
                let mut res_q15 = smulbb(b[0] as i32, f(table_index, 0));
                res_q15 = smlabb(res_q15, b[1] as i32, f(table_index, 1));
                res_q15 = smlabb(res_q15, b[2] as i32, f(table_index, 2));
                res_q15 = smlabb(res_q15, b[3] as i32, f(table_index, 3));
                res_q15 = smlabb(res_q15, b[4] as i32, f(11 - table_index, 3));
                res_q15 = smlabb(res_q15, b[5] as i32, f(11 - table_index, 2));
                res_q15 = smlabb(res_q15, b[6] as i32, f(11 - table_index, 1));
                res_q15 = smlabb(res_q15, b[7] as i32, f(11 - table_index, 0));
                out[o] = sat16(rshift_round(res_q15, 15)) as i16;
                o += 1;
                index_q16 += index_increment_q16;
            }
            input = &input[n_samples_in..];
            if !input.is_empty() {
                buf.copy_within(n_samples_in << 1..(n_samples_in << 1) + ORDER_FIR_12, 0);
            } else {
                break;
            }
        }
        self.s_fir.copy_from_slice(&buf[n_samples_in << 1..(n_samples_in << 1) + ORDER_FIR_12]);
    }
}
