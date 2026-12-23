//! One SILK channel (RFC 6716 section 4.2.7, libopus `decode_frame.c`,
//! `decode_indices.c`, `decode_pulses.c`, `shell_coder.c`,
//! `code_signs.c`, `decode_parameters.c`, `decode_pitch.c`,
//! `gain_quant.c`, `decode_core.c`, `PLC.c`, `CNG.c`): side information,
//! the excitation pulses, and the long-term (pitch) and short-term (LPC)
//! synthesis filters, at 8, 12 or 16 kHz.

use super::fix::*;
use super::lpc::*;
use super::resampler::Resampler;
use super::tables::*;
use crate::opus::range::RangeDecoder;

pub const MAX_NB_SUBFR: usize = 4;
pub const MAX_FRAMES_PER_PACKET: usize = 3;
pub const MAX_FRAME_LENGTH: usize = 320;
const MAX_SUB_FRAME_LENGTH: usize = 80;
const LTP_ORDER: usize = 5;
const SHELL_CODEC_FRAME_LENGTH: usize = 16;
const MAX_NB_SHELL_BLOCKS: usize = MAX_FRAME_LENGTH / SHELL_CODEC_FRAME_LENGTH;
const N_RATE_LEVELS: usize = 10;
const SILK_MAX_PULSES: i32 = 16;
const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;
const BWE_AFTER_LOSS_Q16: i32 = 63570;
const N_LEVELS_QGAIN: i32 = 64;
const MAX_DELTA_GAIN_QUANT: i32 = 36;
const MIN_DELTA_GAIN_QUANT: i32 = -4;
const OFFSET_GAIN: i32 = (2 * 128) / 6 + 16 * 128;
const INV_SCALE_Q16: i32 = (65536 * (((88 - 2) * 128) / 6)) / (N_LEVELS_QGAIN - 1);

pub const TYPE_NO_VOICE_ACTIVITY: i32 = 0;
pub const TYPE_VOICED: i32 = 2;
pub const CODE_INDEPENDENTLY: i32 = 0;
pub const CODE_INDEPENDENTLY_NO_LTP_SCALING: i32 = 1;
pub const CODE_CONDITIONALLY: i32 = 2;

pub const FLAG_DECODE_NORMAL: i32 = 0;
pub const FLAG_PACKET_LOST: i32 = 1;
pub const FLAG_DECODE_LBRR: i32 = 2;

// Packet loss concealment.
const NB_ATT: usize = 2;
const HARM_ATT_Q15: [i32; NB_ATT] = [32440, 31130];
const PLC_RAND_ATTENUATE_V_Q15: [i32; NB_ATT] = [31130, 26214];
const PLC_RAND_ATTENUATE_UV_Q15: [i32; NB_ATT] = [32440, 29491];
const V_PITCH_GAIN_START_MIN_Q14: i32 = 11469;
const V_PITCH_GAIN_START_MAX_Q14: i32 = 15565;
const MAX_PITCH_LAG_MS: i32 = 18;
const RAND_BUF_SIZE: i32 = 128;
const RAND_BUF_MASK: i32 = RAND_BUF_SIZE - 1;
const LOG2_INV_LPC_GAIN_HIGH_THRES: i32 = 3;
const LOG2_INV_LPC_GAIN_LOW_THRES: i32 = 8;
const PITCH_DRIFT_FAC_Q16: i32 = 655;
const BWE_COEF_Q16: i32 = (0.99f64 * 65536.0 + 0.5) as i32;

// Comfort noise.
const CNG_BUF_MASK_MAX: i32 = 255;
const CNG_GAIN_SMTH_Q16: i32 = 4634;
const CNG_GAIN_SMTH_THRESHOLD_Q16: i32 = 46396;
const CNG_NLSF_SMTH_Q16: i32 = 16348;

#[derive(Clone, Copy, Default)]
pub struct Indices {
    pub gains_indices: [i8; MAX_NB_SUBFR],
    pub ltp_index: [i8; MAX_NB_SUBFR],
    pub nlsf_indices: [i8; MAX_LPC_ORDER + 1],
    pub lag_index: i16,
    pub contour_index: i8,
    pub signal_type: i8,
    pub quant_offset_type: i8,
    pub nlsf_interp_coef_q2: i8,
    pub per_index: i8,
    pub ltp_scale_index: i8,
    pub seed: i8,
}

#[derive(Clone, Default)]
struct Plc {
    pitch_l_q8: i32,
    ltp_coef_q14: [i16; LTP_ORDER],
    prev_lpc_q12: [i16; MAX_LPC_ORDER],
    last_frame_lost: bool,
    rand_seed: i32,
    rand_scale_q14: i16,
    conc_energy: i32,
    conc_energy_shift: i32,
    prev_ltp_scale_q14: i16,
    prev_gain_q16: [i32; 2],
    fs_khz: i32,
    nb_subfr: usize,
    subfr_length: usize,
}

#[derive(Clone)]
struct Cng {
    exc_buf_q14: [i32; MAX_FRAME_LENGTH],
    smth_nlsf_q15: [i16; MAX_LPC_ORDER],
    synth_state: [i32; MAX_LPC_ORDER],
    smth_gain_q16: i32,
    rand_seed: i32,
    fs_khz: i32,
}

#[derive(Clone, Default)]
pub struct DecoderControl {
    pub pitch_l: [i32; MAX_NB_SUBFR],
    pub gains_q16: [i32; MAX_NB_SUBFR],
    pub pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub ltp_coef_q14: [i16; LTP_ORDER * MAX_NB_SUBFR],
    pub ltp_scale_q14: i32,
}

/// One channel's decoder state (`silk_decoder_state`).
#[derive(Clone)]
pub struct Channel {
    pub prev_gain_q16: i32,
    pub exc_q14: [i32; MAX_FRAME_LENGTH],
    pub slpc_q14_buf: [i32; MAX_LPC_ORDER],
    pub out_buf: [i16; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH],
    pub lag_prev: i32,
    pub last_gain_index: i32,
    pub fs_khz: i32,
    pub fs_api_hz: i32,
    pub nb_subfr: usize,
    pub frame_length: usize,
    pub subfr_length: usize,
    pub ltp_mem_length: usize,
    pub lpc_order: usize,
    pub prev_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub first_frame_after_reset: bool,
    pitch_lag_low_bits_icdf: &'static [u8],
    pitch_contour_icdf: &'static [u8],
    pub n_frames_decoded: usize,
    pub n_frames_per_packet: usize,
    ec_prev_signal_type: i32,
    ec_prev_lag_index: i16,
    pub vad_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub lbrr_flag: bool,
    pub lbrr_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub resampler: Option<Resampler>,
    nlsf_cb: &'static NlsfCodebook,
    pub indices: Indices,
    cng: Cng,
    pub loss_cnt: i32,
    pub prev_signal_type: i32,
    plc: Plc,
}

impl Channel {
    pub fn new() -> Self {
        let mut c = Channel {
            prev_gain_q16: 0,
            exc_q14: [0; MAX_FRAME_LENGTH],
            slpc_q14_buf: [0; MAX_LPC_ORDER],
            out_buf: [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH],
            lag_prev: 0,
            last_gain_index: 0,
            fs_khz: 0,
            fs_api_hz: 0,
            nb_subfr: 0,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            lpc_order: 0,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: false,
            pitch_lag_low_bits_icdf: &UNIFORM8_ICDF,
            pitch_contour_icdf: &PITCH_CONTOUR_ICDF,
            n_frames_decoded: 0,
            n_frames_per_packet: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            vad_flags: [false; MAX_FRAMES_PER_PACKET],
            lbrr_flag: false,
            lbrr_flags: [false; MAX_FRAMES_PER_PACKET],
            resampler: None,
            nlsf_cb: &NLSF_CB_NB_MB,
            indices: Indices::default(),
            cng: Cng { exc_buf_q14: [0; MAX_FRAME_LENGTH], smth_nlsf_q15: [0; MAX_LPC_ORDER], synth_state: [0; MAX_LPC_ORDER], smth_gain_q16: 0, rand_seed: 0, fs_khz: 0 },
            loss_cnt: 0,
            prev_signal_type: 0,
            plc: Plc::default(),
        };
        c.reset();
        c
    }

    /// `silk_reset_decoder`: everything back to zero, then the few
    /// non-zero starting values.
    pub fn reset(&mut self) {
        let fresh_cng = Cng { exc_buf_q14: [0; MAX_FRAME_LENGTH], smth_nlsf_q15: [0; MAX_LPC_ORDER], synth_state: [0; MAX_LPC_ORDER], smth_gain_q16: 0, rand_seed: 0, fs_khz: 0 };
        *self = Channel {
            prev_gain_q16: 65536,
            exc_q14: [0; MAX_FRAME_LENGTH],
            slpc_q14_buf: [0; MAX_LPC_ORDER],
            out_buf: [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH],
            lag_prev: 0,
            last_gain_index: 0,
            fs_khz: 0,
            fs_api_hz: 0,
            nb_subfr: 0,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            lpc_order: 0,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: true,
            pitch_lag_low_bits_icdf: &UNIFORM8_ICDF,
            pitch_contour_icdf: &PITCH_CONTOUR_ICDF,
            n_frames_decoded: 0,
            n_frames_per_packet: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            vad_flags: [false; MAX_FRAMES_PER_PACKET],
            lbrr_flag: false,
            lbrr_flags: [false; MAX_FRAMES_PER_PACKET],
            resampler: None,
            nlsf_cb: &NLSF_CB_NB_MB,
            indices: Indices::default(),
            cng: fresh_cng,
            loss_cnt: 0,
            prev_signal_type: 0,
            plc: Plc::default(),
        };
        self.cng_reset();
        self.plc_reset();
    }

    /// `silk_decoder_set_fs`.
    pub fn set_fs(&mut self, fs_khz: i32, fs_api_hz: i32) {
        self.subfr_length = 5 * fs_khz as usize;
        let frame_length = self.nb_subfr * self.subfr_length;
        if self.fs_khz != fs_khz || self.fs_api_hz != fs_api_hz {
            self.resampler = Some(Resampler::new(fs_khz * 1000, fs_api_hz));
            self.fs_api_hz = fs_api_hz;
        }
        if self.fs_khz != fs_khz || frame_length != self.frame_length {
            self.pitch_contour_icdf = match (fs_khz == 8, self.nb_subfr == MAX_NB_SUBFR) {
                (true, true) => &PITCH_CONTOUR_NB_ICDF,
                (true, false) => &PITCH_CONTOUR_10_MS_NB_ICDF,
                (false, true) => &PITCH_CONTOUR_ICDF,
                (false, false) => &PITCH_CONTOUR_10_MS_ICDF,
            };
            if self.fs_khz != fs_khz {
                self.ltp_mem_length = 20 * fs_khz as usize;
                if fs_khz == 8 || fs_khz == 12 {
                    self.lpc_order = 10;
                    self.nlsf_cb = &NLSF_CB_NB_MB;
                } else {
                    self.lpc_order = 16;
                    self.nlsf_cb = &NLSF_CB_WB;
                }
                self.pitch_lag_low_bits_icdf = match fs_khz {
                    16 => &UNIFORM8_ICDF,
                    12 => &UNIFORM6_ICDF,
                    _ => &UNIFORM4_ICDF,
                };
                self.first_frame_after_reset = true;
                self.lag_prev = 100;
                self.last_gain_index = 10;
                self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
                self.out_buf = [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH];
                self.slpc_q14_buf = [0; MAX_LPC_ORDER];
            }
            self.fs_khz = fs_khz;
            self.frame_length = frame_length;
        }
    }

    // ---- side information ----

    pub fn decode_indices(&mut self, rd: &mut RangeDecoder, frame_index: usize, decode_lbrr: bool, cond_coding: i32) {
        let ix = if decode_lbrr || self.vad_flags[frame_index] {
            rd.icdf(&TYPE_OFFSET_VAD_ICDF, 8) as i32 + 2
        } else {
            rd.icdf(&TYPE_OFFSET_NO_VAD_ICDF, 8) as i32
        };
        self.indices.signal_type = (ix >> 1) as i8;
        self.indices.quant_offset_type = (ix & 1) as i8;
        if cond_coding == CODE_CONDITIONALLY {
            self.indices.gains_indices[0] = rd.icdf(&DELTA_GAIN_ICDF, 8) as i8;
        } else {
            let st = self.indices.signal_type as usize;
            let msb = (rd.icdf(&GAIN_ICDF[st * 8..st * 8 + 8], 8) as i32) << 3;
            self.indices.gains_indices[0] = (msb + rd.icdf(&UNIFORM8_ICDF, 8) as i32) as i8;
        }
        for i in 1..self.nb_subfr {
            self.indices.gains_indices[i] = rd.icdf(&DELTA_GAIN_ICDF, 8) as i8;
        }
        let cb = self.nlsf_cb;
        let first = (self.indices.signal_type as usize >> 1) * cb.n_vectors;
        self.indices.nlsf_indices[0] = rd.icdf(&cb.cb1_icdf[first..], 8) as i8;
        let mut ec_ix = [0i16; MAX_LPC_ORDER];
        let mut pred_q8 = [0u8; MAX_LPC_ORDER];
        nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, self.indices.nlsf_indices[0] as usize);
        for i in 0..cb.order {
            let mut ix = rd.icdf(&cb.ec_icdf[ec_ix[i] as usize..], 8) as i32;
            if ix == 0 {
                ix -= rd.icdf(&NLSF_EXT_ICDF, 8) as i32;
            } else if ix == 2 * NLSF_QUANT_MAX_AMPLITUDE {
                ix += rd.icdf(&NLSF_EXT_ICDF, 8) as i32;
            }
            self.indices.nlsf_indices[i + 1] = (ix - NLSF_QUANT_MAX_AMPLITUDE) as i8;
        }
        self.indices.nlsf_interp_coef_q2 = if self.nb_subfr == MAX_NB_SUBFR { rd.icdf(&NLSF_INTERPOLATION_FACTOR_ICDF, 8) as i8 } else { 4 };
        if self.indices.signal_type as i32 == TYPE_VOICED {
            let mut decode_absolute = true;
            if cond_coding == CODE_CONDITIONALLY && self.ec_prev_signal_type == TYPE_VOICED {
                let delta = rd.icdf(&PITCH_DELTA_ICDF, 8) as i32;
                if delta > 0 {
                    self.indices.lag_index = (self.ec_prev_lag_index as i32 + delta - 9) as i16;
                    decode_absolute = false;
                }
            }
            if decode_absolute {
                let hi = rd.icdf(&PITCH_LAG_ICDF, 8) as i32 * (self.fs_khz >> 1);
                self.indices.lag_index = (hi + rd.icdf(self.pitch_lag_low_bits_icdf, 8) as i32) as i16;
            }
            self.ec_prev_lag_index = self.indices.lag_index;
            self.indices.contour_index = rd.icdf(self.pitch_contour_icdf, 8) as i8;
            self.indices.per_index = rd.icdf(&LTP_PER_INDEX_ICDF, 8) as i8;
            let gain_icdf: &[u8] = match self.indices.per_index {
                0 => &LTP_GAIN_ICDF_0,
                1 => &LTP_GAIN_ICDF_1,
                _ => &LTP_GAIN_ICDF_2,
            };
            for k in 0..self.nb_subfr {
                self.indices.ltp_index[k] = rd.icdf(gain_icdf, 8) as i8;
            }
            self.indices.ltp_scale_index = if cond_coding == CODE_INDEPENDENTLY { rd.icdf(&LTPSCALE_ICDF, 8) as i8 } else { 0 };
        }
        self.ec_prev_signal_type = self.indices.signal_type as i32;
        self.indices.seed = rd.icdf(&UNIFORM4_ICDF, 8) as i8;
    }

    // ---- pulses ----

    pub fn decode_pulses(rd: &mut RangeDecoder, pulses: &mut [i16], signal_type: i32, quant_offset_type: i32, frame_length: usize) {
        let rate_level_index = rd.icdf(&RATE_LEVELS_ICDF[(signal_type >> 1) as usize * 9..], 8);
        let mut iter = frame_length / SHELL_CODEC_FRAME_LENGTH;
        if iter * SHELL_CODEC_FRAME_LENGTH < frame_length {
            iter += 1;
        }
        let mut sum_pulses = [0i32; MAX_NB_SHELL_BLOCKS];
        let mut n_lshifts = [0i32; MAX_NB_SHELL_BLOCKS];
        let cdf = &PULSES_PER_BLOCK_ICDF[rate_level_index * 18..];
        for i in 0..iter {
            n_lshifts[i] = 0;
            sum_pulses[i] = rd.icdf(cdf, 8) as i32;
            while sum_pulses[i] == SILK_MAX_PULSES + 1 {
                n_lshifts[i] += 1;
                let shift = (n_lshifts[i] == 10) as usize;
                sum_pulses[i] = rd.icdf(&PULSES_PER_BLOCK_ICDF[(N_RATE_LEVELS - 1) * 18 + shift..], 8) as i32;
            }
        }
        for i in 0..iter {
            let block = &mut pulses[i * SHELL_CODEC_FRAME_LENGTH..(i + 1) * SHELL_CODEC_FRAME_LENGTH];
            if sum_pulses[i] > 0 {
                shell_decoder(block, rd, sum_pulses[i]);
            } else {
                block.fill(0);
            }
        }
        for i in 0..iter {
            if n_lshifts[i] > 0 {
                let nls = n_lshifts[i];
                for k in 0..SHELL_CODEC_FRAME_LENGTH {
                    let p = &mut pulses[i * SHELL_CODEC_FRAME_LENGTH + k];
                    let mut abs_q = *p as i32;
                    for _ in 0..nls {
                        abs_q = lshift(abs_q, 1);
                        abs_q += rd.icdf(&LSB_ICDF, 8) as i32;
                    }
                    *p = abs_q as i16;
                }
                sum_pulses[i] |= nls << 5;
            }
        }
        // Signs.
        let mut icdf = [0u8, 0];
        let base = smulbb(7, quant_offset_type + (signal_type << 1)) as usize;
        let sign_icdf = &SIGN_ICDF[base..];
        let length = (frame_length + SHELL_CODEC_FRAME_LENGTH / 2) >> 4;
        for i in 0..length {
            let p = sum_pulses[i];
            if p > 0 {
                icdf[0] = sign_icdf[(p & 0x1f).min(6) as usize];
                for j in 0..SHELL_CODEC_FRAME_LENGTH {
                    let q = &mut pulses[i * SHELL_CODEC_FRAME_LENGTH + j];
                    if *q > 0 {
                        let s = rd.icdf(&icdf, 8) as i32;
                        *q = (*q as i32 * (lshift(s, 1) - 1)) as i16;
                    }
                }
            }
        }
    }

    // ---- parameters ----

    fn gains_dequant(&mut self, gain_q16: &mut [i32; MAX_NB_SUBFR], conditional: bool) {
        let mut prev = self.last_gain_index;
        for k in 0..self.nb_subfr {
            let ind = self.indices.gains_indices[k] as i32;
            if k == 0 && !conditional {
                prev = ind.max(prev - 16);
            } else {
                let ind_tmp = ind + MIN_DELTA_GAIN_QUANT;
                let double_step_size_threshold = 2 * MAX_DELTA_GAIN_QUANT - N_LEVELS_QGAIN + prev;
                if ind_tmp > double_step_size_threshold {
                    prev += lshift(ind_tmp, 1) - double_step_size_threshold;
                } else {
                    prev += ind_tmp;
                }
            }
            prev = prev.clamp(0, N_LEVELS_QGAIN - 1);
            gain_q16[k] = log2lin((smulwb(INV_SCALE_Q16, prev) + OFFSET_GAIN).min(3967));
        }
        self.last_gain_index = prev;
    }

    fn decode_parameters(&mut self, ctrl: &mut DecoderControl, cond_coding: i32) {
        let mut gains = [0i32; MAX_NB_SUBFR];
        self.gains_dequant(&mut gains, cond_coding == CODE_CONDITIONALLY);
        ctrl.gains_q16 = gains;
        let order = self.lpc_order;
        let mut nlsf_q15 = [0i16; MAX_LPC_ORDER];
        nlsf_decode(&mut nlsf_q15, &self.indices.nlsf_indices, self.nlsf_cb);
        nlsf2a(&mut ctrl.pred_coef_q12[1], &nlsf_q15, order);
        if self.first_frame_after_reset {
            self.indices.nlsf_interp_coef_q2 = 4;
        }
        if self.indices.nlsf_interp_coef_q2 < 4 {
            let mut nlsf0 = [0i16; MAX_LPC_ORDER];
            for i in 0..order {
                nlsf0[i] = (self.prev_nlsf_q15[i] as i32
                    + ((self.indices.nlsf_interp_coef_q2 as i32 * (nlsf_q15[i] as i32 - self.prev_nlsf_q15[i] as i32)) >> 2))
                    as i16;
            }
            nlsf2a(&mut ctrl.pred_coef_q12[0], &nlsf0, order);
        } else {
            ctrl.pred_coef_q12[0] = ctrl.pred_coef_q12[1];
        }
        self.prev_nlsf_q15[..order].copy_from_slice(&nlsf_q15[..order]);
        if self.loss_cnt != 0 {
            bwexpander(&mut ctrl.pred_coef_q12[0][..order], BWE_AFTER_LOSS_Q16);
            bwexpander(&mut ctrl.pred_coef_q12[1][..order], BWE_AFTER_LOSS_Q16);
        }
        if self.indices.signal_type as i32 == TYPE_VOICED {
            decode_pitch(self.indices.lag_index, self.indices.contour_index, &mut ctrl.pitch_l, self.fs_khz, self.nb_subfr);
            let cbk: &[i8] = match self.indices.per_index {
                0 => &LTP_GAIN_VQ_0,
                1 => &LTP_GAIN_VQ_1,
                _ => &LTP_GAIN_VQ_2,
            };
            for k in 0..self.nb_subfr {
                let ix = self.indices.ltp_index[k] as usize;
                for i in 0..LTP_ORDER {
                    ctrl.ltp_coef_q14[k * LTP_ORDER + i] = lshift(cbk[ix * LTP_ORDER + i] as i32, 7) as i16;
                }
            }
            ctrl.ltp_scale_q14 = LTP_SCALES_TABLE_Q14[self.indices.ltp_scale_index as usize] as i32;
        } else {
            ctrl.pitch_l[..self.nb_subfr].fill(0);
            ctrl.ltp_coef_q14[..LTP_ORDER * self.nb_subfr].fill(0);
            self.indices.per_index = 0;
            ctrl.ltp_scale_q14 = 0;
        }
    }

    // ---- synthesis ----

    fn decode_core(&mut self, ctrl: &mut DecoderControl, xq: &mut [i16], pulses: &[i16]) {
        let mut s_ltp = [0i16; 2 * MAX_FRAME_LENGTH];
        let mut s_ltp_q15 = [0i32; 2 * MAX_FRAME_LENGTH + MAX_FRAME_LENGTH];
        let mut res_q14 = [0i32; MAX_SUB_FRAME_LENGTH];
        let mut slpc_q14 = [0i32; MAX_SUB_FRAME_LENGTH + MAX_LPC_ORDER];
        let offset_q10 =
            QUANTIZATION_OFFSETS_Q10[(self.indices.signal_type as usize >> 1) * 2 + self.indices.quant_offset_type as usize] as i32;
        let nlsf_interpolation_flag = (self.indices.nlsf_interp_coef_q2 as i32) < 1 << 2;
        let mut rand_seed = self.indices.seed as i32;
        for i in 0..self.frame_length {
            rand_seed = rand(rand_seed);
            let mut e = lshift(pulses[i] as i32, 14);
            if e > 0 {
                e -= QUANT_LEVEL_ADJUST_Q10 << 4;
            } else if e < 0 {
                e += QUANT_LEVEL_ADJUST_Q10 << 4;
            }
            e += offset_q10 << 4;
            if rand_seed < 0 {
                e = -e;
            }
            self.exc_q14[i] = e;
            rand_seed = rand_seed.wrapping_add(pulses[i] as i32);
        }
        slpc_q14[..MAX_LPC_ORDER].copy_from_slice(&self.slpc_q14_buf);
        let mut pexc = 0usize;
        let mut pxq = 0usize;
        let mut s_ltp_buf_idx = self.ltp_mem_length;
        let order = self.lpc_order;
        let sub = self.subfr_length;
        let mut lag = 0i32;
        for k in 0..self.nb_subfr {
            let a_q12 = ctrl.pred_coef_q12[k >> 1];
            let mut signal_type = self.indices.signal_type as i32;
            let gain_q10 = ctrl.gains_q16[k] >> 6;
            let mut inv_gain_q31 = inverse32_varq(ctrl.gains_q16[k], 47);
            let gain_adj_q16;
            if ctrl.gains_q16[k] != self.prev_gain_q16 {
                gain_adj_q16 = div32_varq(self.prev_gain_q16, ctrl.gains_q16[k], 16);
                for v in slpc_q14[..MAX_LPC_ORDER].iter_mut() {
                    *v = smulww(gain_adj_q16, *v);
                }
            } else {
                gain_adj_q16 = 1 << 16;
            }
            self.prev_gain_q16 = ctrl.gains_q16[k];
            if self.loss_cnt != 0 && self.prev_signal_type == TYPE_VOICED && self.indices.signal_type as i32 != TYPE_VOICED && k < MAX_NB_SUBFR / 2 {
                let b = &mut ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER];
                b.fill(0);
                b[LTP_ORDER / 2] = const { (0.25f64 * 16384.0 + 0.5) as i16 };
                signal_type = TYPE_VOICED;
                ctrl.pitch_l[k] = self.lag_prev;
            }
            let b_q14: [i16; LTP_ORDER] = ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER].try_into().unwrap();
            if signal_type == TYPE_VOICED {
                lag = ctrl.pitch_l[k];
                if k == 0 || (k == 2 && nlsf_interpolation_flag) {
                    let start_idx = self.ltp_mem_length - lag as usize - order - LTP_ORDER / 2;
                    if k == 2 {
                        let ml = self.ltp_mem_length;
                        self.out_buf[ml..ml + 2 * sub].copy_from_slice(&xq[..2 * sub]);
                    }
                    lpc_analysis_filter(&mut s_ltp[start_idx..self.ltp_mem_length], &self.out_buf[start_idx + k * sub..], &a_q12[..order], order);
                    if k == 0 {
                        inv_gain_q31 = lshift(smulwb(inv_gain_q31, ctrl.ltp_scale_q14), 2);
                    }
                    for i in 0..(lag as usize + LTP_ORDER / 2) {
                        s_ltp_q15[s_ltp_buf_idx - i - 1] = smulwb(inv_gain_q31, s_ltp[self.ltp_mem_length - i - 1] as i32);
                    }
                } else if gain_adj_q16 != 1 << 16 {
                    for i in 0..(lag as usize + LTP_ORDER / 2) {
                        s_ltp_q15[s_ltp_buf_idx - i - 1] = smulww(gain_adj_q16, s_ltp_q15[s_ltp_buf_idx - i - 1]);
                    }
                }
            }
            let pres: &[i32];
            if signal_type == TYPE_VOICED {
                let mut pred = s_ltp_buf_idx - lag as usize + LTP_ORDER / 2;
                for i in 0..sub {
                    let mut ltp_pred_q13 = 2i32;
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[pred], b_q14[0] as i32);
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[pred - 1], b_q14[1] as i32);
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[pred - 2], b_q14[2] as i32);
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[pred - 3], b_q14[3] as i32);
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[pred - 4], b_q14[4] as i32);
                    pred += 1;
                    res_q14[i] = self.exc_q14[pexc + i].wrapping_add(lshift(ltp_pred_q13, 1));
                    s_ltp_q15[s_ltp_buf_idx] = lshift(res_q14[i], 1);
                    s_ltp_buf_idx += 1;
                }
                pres = &res_q14[..sub];
            } else {
                pres = &self.exc_q14[pexc..pexc + sub];
            }
            for i in 0..sub {
                let mut lpc_pred_q10 = (order >> 1) as i32;
                for j in 0..order {
                    lpc_pred_q10 = smlawb(lpc_pred_q10, slpc_q14[MAX_LPC_ORDER + i - j - 1], a_q12[j] as i32);
                }
                slpc_q14[MAX_LPC_ORDER + i] = add_sat32(pres[i], lshift_sat32(lpc_pred_q10, 4));
                xq[pxq + i] = sat16(rshift_round(smulww(slpc_q14[MAX_LPC_ORDER + i], gain_q10), 8)) as i16;
            }
            slpc_q14.copy_within(sub..sub + MAX_LPC_ORDER, 0);
            pexc += sub;
            pxq += sub;
        }
        self.slpc_q14_buf.copy_from_slice(&slpc_q14[..MAX_LPC_ORDER]);
    }

    /// `silk_decode_frame`: one 10 or 20 ms frame into `out`.
    pub fn decode_frame(&mut self, rd: Option<&mut RangeDecoder>, out: &mut [i16], lost_flag: i32, cond_coding: i32) -> usize {
        let l = self.frame_length;
        let mut ctrl = DecoderControl::default();
        let normal = lost_flag == FLAG_DECODE_NORMAL || (lost_flag == FLAG_DECODE_LBRR && self.lbrr_flags[self.n_frames_decoded]);
        if let (true, Some(rd)) = (normal, rd) {
            let mut pulses = [0i16; MAX_FRAME_LENGTH + SHELL_CODEC_FRAME_LENGTH];
            self.decode_indices(rd, self.n_frames_decoded, lost_flag != 0, cond_coding);
            Self::decode_pulses(rd, &mut pulses, self.indices.signal_type as i32, self.indices.quant_offset_type as i32, l);
            self.decode_parameters(&mut ctrl, cond_coding);
            self.decode_core(&mut ctrl, &mut out[..l], &pulses);
            let mv_len = self.ltp_mem_length - l;
            self.out_buf.copy_within(l..l + mv_len, 0);
            self.out_buf[mv_len..mv_len + l].copy_from_slice(&out[..l]);
            self.plc(&mut ctrl, &mut out[..l], false);
            self.loss_cnt = 0;
            self.prev_signal_type = self.indices.signal_type as i32;
            self.first_frame_after_reset = false;
        } else {
            self.plc(&mut ctrl, &mut out[..l], true);
            let mv_len = self.ltp_mem_length - l;
            self.out_buf.copy_within(l..l + mv_len, 0);
            self.out_buf[mv_len..mv_len + l].copy_from_slice(&out[..l]);
        }
        self.cng(&ctrl, &mut out[..l]);
        self.plc_glue_frames(&mut out[..l]);
        self.lag_prev = ctrl.pitch_l[self.nb_subfr - 1];
        l
    }

    // ---- packet loss concealment ----

    fn plc_reset(&mut self) {
        self.plc.pitch_l_q8 = lshift(self.frame_length as i32, 8 - 1);
        self.plc.prev_gain_q16 = [1 << 16, 1 << 16];
        self.plc.subfr_length = 20;
        self.plc.nb_subfr = 2;
    }

    fn plc(&mut self, ctrl: &mut DecoderControl, frame: &mut [i16], lost: bool) {
        if self.fs_khz != self.plc.fs_khz {
            self.plc_reset();
            self.plc.fs_khz = self.fs_khz;
        }
        if lost {
            self.plc_conceal(ctrl, frame);
            self.loss_cnt += 1;
        } else {
            self.plc_update(ctrl);
        }
    }

    fn plc_update(&mut self, ctrl: &DecoderControl) {
        let nb = self.nb_subfr;
        self.prev_signal_type = self.indices.signal_type as i32;
        let mut ltp_gain_q14 = 0i32;
        if self.indices.signal_type as i32 == TYPE_VOICED {
            let mut j = 0;
            while j * self.subfr_length < ctrl.pitch_l[nb - 1] as usize {
                if j == nb {
                    break;
                }
                let mut temp = 0i32;
                for i in 0..LTP_ORDER {
                    temp += ctrl.ltp_coef_q14[(nb - 1 - j) * LTP_ORDER + i] as i32;
                }
                if temp > ltp_gain_q14 {
                    ltp_gain_q14 = temp;
                    self.plc.ltp_coef_q14.copy_from_slice(&ctrl.ltp_coef_q14[(nb - 1 - j) * LTP_ORDER..(nb - j) * LTP_ORDER]);
                    self.plc.pitch_l_q8 = lshift(ctrl.pitch_l[nb - 1 - j], 8);
                }
                j += 1;
            }
            self.plc.ltp_coef_q14 = [0; LTP_ORDER];
            self.plc.ltp_coef_q14[LTP_ORDER / 2] = ltp_gain_q14 as i16;
            if ltp_gain_q14 < V_PITCH_GAIN_START_MIN_Q14 {
                let tmp = lshift(V_PITCH_GAIN_START_MIN_Q14, 10);
                let scale_q10 = tmp / ltp_gain_q14.max(1);
                for v in self.plc.ltp_coef_q14.iter_mut() {
                    *v = (smulbb(*v as i32, scale_q10) >> 10) as i16;
                }
            } else if ltp_gain_q14 > V_PITCH_GAIN_START_MAX_Q14 {
                let tmp = lshift(V_PITCH_GAIN_START_MAX_Q14, 14);
                let scale_q14 = tmp / ltp_gain_q14.max(1);
                for v in self.plc.ltp_coef_q14.iter_mut() {
                    *v = (smulbb(*v as i32, scale_q14) >> 14) as i16;
                }
            }
        } else {
            self.plc.pitch_l_q8 = lshift(smulbb(self.fs_khz, 18), 8);
            self.plc.ltp_coef_q14 = [0; LTP_ORDER];
        }
        let order = self.lpc_order;
        self.plc.prev_lpc_q12[..order].copy_from_slice(&ctrl.pred_coef_q12[1][..order]);
        self.plc.prev_ltp_scale_q14 = ctrl.ltp_scale_q14 as i16;
        self.plc.prev_gain_q16 = [ctrl.gains_q16[nb - 2], ctrl.gains_q16[nb - 1]];
        self.plc.subfr_length = self.subfr_length;
        self.plc.nb_subfr = nb;
    }

    fn plc_energy(&self, prev_gain_q10: &[i32; 2]) -> (i32, i32, i32, i32) {
        let sub = self.subfr_length;
        let mut exc_buf = [0i16; 2 * MAX_SUB_FRAME_LENGTH];
        for k in 0..2 {
            for i in 0..sub {
                exc_buf[k * sub + i] = sat16(smulww(self.exc_q14[i + (k + self.nb_subfr - 2) * sub], prev_gain_q10[k]) >> 8) as i16;
            }
        }
        let (e1, s1) = sum_sqr_shift(&exc_buf[..sub]);
        let (e2, s2) = sum_sqr_shift(&exc_buf[sub..2 * sub]);
        (e1, s1, e2, s2)
    }

    fn plc_conceal(&mut self, ctrl: &mut DecoderControl, frame: &mut [i16]) {
        let mut s_ltp_q14 = [0i32; 2 * MAX_FRAME_LENGTH + MAX_FRAME_LENGTH];
        let mut s_ltp = [0i16; 2 * MAX_FRAME_LENGTH];
        let prev_gain_q10 = [self.plc.prev_gain_q16[0] >> 6, self.plc.prev_gain_q16[1] >> 6];
        if self.first_frame_after_reset {
            self.plc.prev_lpc_q12 = [0; MAX_LPC_ORDER];
        }
        let (energy1, shift1, energy2, shift2) = self.plc_energy(&prev_gain_q10);
        let rand_start = if (energy1 >> shift2) < (energy2 >> shift1) {
            0.max((self.plc.nb_subfr as i32 - 1) * self.plc.subfr_length as i32 - RAND_BUF_SIZE)
        } else {
            0.max(self.plc.nb_subfr as i32 * self.plc.subfr_length as i32 - RAND_BUF_SIZE)
        } as usize;
        let mut b_q14 = self.plc.ltp_coef_q14;
        let mut rand_scale_q14 = self.plc.rand_scale_q14;
        let att = (self.loss_cnt as usize).min(NB_ATT - 1);
        let harm_gain_q15 = HARM_ATT_Q15[att];
        let mut rand_gain_q15 = if self.prev_signal_type == TYPE_VOICED { PLC_RAND_ATTENUATE_V_Q15[att] } else { PLC_RAND_ATTENUATE_UV_Q15[att] };
        let order = self.lpc_order;
        bwexpander(&mut self.plc.prev_lpc_q12[..order], BWE_COEF_Q16);
        let a_q12 = self.plc.prev_lpc_q12;
        if self.loss_cnt == 0 {
            rand_scale_q14 = 1 << 14;
            if self.prev_signal_type == TYPE_VOICED {
                for v in b_q14.iter() {
                    rand_scale_q14 = (rand_scale_q14 as i32 - *v as i32) as i16;
                }
                rand_scale_q14 = rand_scale_q14.max(3277);
                rand_scale_q14 = (smulbb(rand_scale_q14 as i32, self.plc.prev_ltp_scale_q14 as i32) >> 14) as i16;
            } else {
                let inv_gain_q30 = lpc_inverse_pred_gain(&self.plc.prev_lpc_q12[..order]);
                let mut down_scale_q30 = ((1i32 << 30) >> LOG2_INV_LPC_GAIN_HIGH_THRES).min(inv_gain_q30);
                down_scale_q30 = ((1i32 << 30) >> LOG2_INV_LPC_GAIN_LOW_THRES).max(down_scale_q30);
                down_scale_q30 = lshift(down_scale_q30, LOG2_INV_LPC_GAIN_HIGH_THRES);
                rand_gain_q15 = smulwb(down_scale_q30, rand_gain_q15) >> 14;
            }
        }
        let mut rand_seed = self.plc.rand_seed;
        let mut lag = rshift_round(self.plc.pitch_l_q8, 8);
        let mut s_ltp_buf_idx = self.ltp_mem_length;
        let idx = self.ltp_mem_length - lag as usize - order - LTP_ORDER / 2;
        lpc_analysis_filter(&mut s_ltp[idx..self.ltp_mem_length], &self.out_buf[idx..], &a_q12[..order], order);
        let mut inv_gain_q30 = inverse32_varq(self.plc.prev_gain_q16[1], 46);
        inv_gain_q30 = inv_gain_q30.min(i32::MAX >> 1);
        for i in idx + order..self.ltp_mem_length {
            s_ltp_q14[i] = smulwb(inv_gain_q30, s_ltp[i] as i32);
        }
        for _ in 0..self.nb_subfr {
            let mut pred = s_ltp_buf_idx - lag as usize + LTP_ORDER / 2;
            for _ in 0..self.subfr_length {
                let mut ltp_pred_q12 = 2i32;
                for t in 0..LTP_ORDER {
                    ltp_pred_q12 = smlawb(ltp_pred_q12, s_ltp_q14[pred - t], b_q14[t] as i32);
                }
                pred += 1;
                rand_seed = rand(rand_seed);
                let ridx = ((rand_seed >> 25) & RAND_BUF_MASK) as usize;
                s_ltp_q14[s_ltp_buf_idx] = lshift(smlawb(ltp_pred_q12, self.exc_q14[rand_start + ridx], rand_scale_q14 as i32), 2);
                s_ltp_buf_idx += 1;
            }
            for v in b_q14.iter_mut() {
                *v = (smulbb(harm_gain_q15, *v as i32) >> 15) as i16;
            }
            rand_scale_q14 = (smulbb(rand_scale_q14 as i32, rand_gain_q15) >> 15) as i16;
            self.plc.pitch_l_q8 = smlawb(self.plc.pitch_l_q8, self.plc.pitch_l_q8, PITCH_DRIFT_FAC_Q16);
            self.plc.pitch_l_q8 = self.plc.pitch_l_q8.min(lshift(smulbb(MAX_PITCH_LAG_MS, self.fs_khz), 8));
            lag = rshift_round(self.plc.pitch_l_q8, 8);
        }
        let base = self.ltp_mem_length - MAX_LPC_ORDER;
        s_ltp_q14[base..base + MAX_LPC_ORDER].copy_from_slice(&self.slpc_q14_buf);
        for i in 0..self.frame_length {
            let mut lpc_pred_q10 = (order >> 1) as i32;
            for j in 0..order {
                lpc_pred_q10 = smlawb(lpc_pred_q10, s_ltp_q14[base + MAX_LPC_ORDER + i - j - 1], a_q12[j] as i32);
            }
            let v = add_sat32(s_ltp_q14[base + MAX_LPC_ORDER + i], lshift_sat32(lpc_pred_q10, 4));
            s_ltp_q14[base + MAX_LPC_ORDER + i] = v;
            frame[i] = sat16(sat16(rshift_round(smulww(v, prev_gain_q10[1]), 8))) as i16;
        }
        let fl = self.frame_length;
        self.slpc_q14_buf.copy_from_slice(&s_ltp_q14[base + fl..base + fl + MAX_LPC_ORDER]);
        self.plc.rand_seed = rand_seed;
        self.plc.rand_scale_q14 = rand_scale_q14;
        // (libopus attenuates the stored coefficients in place.)
        self.plc.ltp_coef_q14 = b_q14;
        ctrl.pitch_l = [lag; MAX_NB_SUBFR];
    }

    fn plc_glue_frames(&mut self, frame: &mut [i16]) {
        if self.loss_cnt != 0 {
            let (e, s) = sum_sqr_shift(frame);
            self.plc.conc_energy = e;
            self.plc.conc_energy_shift = s;
            self.plc.last_frame_lost = true;
        } else {
            if self.plc.last_frame_lost {
                let (mut energy, energy_shift) = sum_sqr_shift(frame);
                if energy_shift > self.plc.conc_energy_shift {
                    self.plc.conc_energy >>= energy_shift - self.plc.conc_energy_shift;
                } else if energy_shift < self.plc.conc_energy_shift {
                    energy >>= self.plc.conc_energy_shift - energy_shift;
                }
                if energy > self.plc.conc_energy {
                    let lz = clz32(self.plc.conc_energy) - 1;
                    self.plc.conc_energy = lshift(self.plc.conc_energy, lz);
                    energy >>= 0.max(24 - lz);
                    let frac_q24 = self.plc.conc_energy / energy.max(1);
                    let mut gain_q16 = lshift(sqrt_approx(frac_q24), 4);
                    let mut slope_q16 = ((1i32 << 16) - gain_q16) / frame.len() as i32;
                    slope_q16 = lshift(slope_q16, 2);
                    for v in frame.iter_mut() {
                        *v = smulwb(gain_q16, *v as i32) as i16;
                        gain_q16 += slope_q16;
                        if gain_q16 > 1 << 16 {
                            break;
                        }
                    }
                }
            }
            self.plc.last_frame_lost = false;
        }
    }

    // ---- comfort noise ----

    fn cng_reset(&mut self) {
        let step = i16::MAX as i32 / (self.lpc_order as i32 + 1);
        let mut acc = 0;
        for i in 0..self.lpc_order {
            acc += step;
            self.cng.smth_nlsf_q15[i] = acc as i16;
        }
        self.cng.smth_gain_q16 = 0;
        self.cng.rand_seed = 3176576;
    }

    fn cng(&mut self, ctrl: &DecoderControl, frame: &mut [i16]) {
        if self.fs_khz != self.cng.fs_khz {
            self.cng_reset();
            self.cng.fs_khz = self.fs_khz;
        }
        let order = self.lpc_order;
        if self.loss_cnt == 0 && self.prev_signal_type == TYPE_NO_VOICE_ACTIVITY {
            for i in 0..order {
                let d = self.prev_nlsf_q15[i] as i32 - self.cng.smth_nlsf_q15[i] as i32;
                self.cng.smth_nlsf_q15[i] = (self.cng.smth_nlsf_q15[i] as i32 + smulwb(d, CNG_NLSF_SMTH_Q16)) as i16;
            }
            let mut max_gain_q16 = 0;
            let mut subfr = 0;
            for i in 0..self.nb_subfr {
                if ctrl.gains_q16[i] > max_gain_q16 {
                    max_gain_q16 = ctrl.gains_q16[i];
                    subfr = i;
                }
            }
            let sub = self.subfr_length;
            self.cng.exc_buf_q14.copy_within(0..(self.nb_subfr - 1) * sub, sub);
            self.cng.exc_buf_q14[..sub].copy_from_slice(&self.exc_q14[subfr * sub..(subfr + 1) * sub]);
            for i in 0..self.nb_subfr {
                self.cng.smth_gain_q16 += smulwb(ctrl.gains_q16[i] - self.cng.smth_gain_q16, CNG_GAIN_SMTH_Q16);
                if smulww(self.cng.smth_gain_q16, CNG_GAIN_SMTH_THRESHOLD_Q16) > ctrl.gains_q16[i] {
                    self.cng.smth_gain_q16 = ctrl.gains_q16[i];
                }
            }
        }
        if self.loss_cnt != 0 {
            let length = frame.len();
            let mut sig = [0i32; MAX_FRAME_LENGTH + MAX_LPC_ORDER];
            let mut gain_q16 = smulww(self.plc.rand_scale_q14 as i32, self.plc.prev_gain_q16[1]);
            if gain_q16 >= 1 << 21 || self.cng.smth_gain_q16 > 1 << 23 {
                gain_q16 = smultt(gain_q16, gain_q16);
                gain_q16 = smultt(self.cng.smth_gain_q16, self.cng.smth_gain_q16).wrapping_sub(lshift(gain_q16, 5));
                gain_q16 = lshift(sqrt_approx(gain_q16), 16);
            } else {
                gain_q16 = smulww(gain_q16, gain_q16);
                gain_q16 = smulww(self.cng.smth_gain_q16, self.cng.smth_gain_q16).wrapping_sub(lshift(gain_q16, 5));
                gain_q16 = lshift(sqrt_approx(gain_q16), 8);
            }
            let gain_q10 = gain_q16 >> 6;
            // Excitation from the stored buffer, at random.
            let mut exc_mask = CNG_BUF_MASK_MAX;
            while exc_mask > length as i32 {
                exc_mask >>= 1;
            }
            let mut seed = self.cng.rand_seed;
            for i in 0..length {
                seed = rand(seed);
                let idx = ((seed >> 24) & exc_mask) as usize;
                sig[MAX_LPC_ORDER + i] = self.cng.exc_buf_q14[idx];
            }
            self.cng.rand_seed = seed;
            let mut a_q12 = [0i16; MAX_LPC_ORDER];
            nlsf2a(&mut a_q12, &self.cng.smth_nlsf_q15, order);
            sig[..MAX_LPC_ORDER].copy_from_slice(&self.cng.synth_state);
            for i in 0..length {
                let mut lpc_pred_q10 = (order >> 1) as i32;
                for j in 0..order {
                    lpc_pred_q10 = smlawb(lpc_pred_q10, sig[MAX_LPC_ORDER + i - j - 1], a_q12[j] as i32);
                }
                sig[MAX_LPC_ORDER + i] = add_sat32(sig[MAX_LPC_ORDER + i], lshift_sat32(lpc_pred_q10, 4));
                frame[i] = sat16(frame[i] as i32 + sat16(rshift_round(smulww(sig[MAX_LPC_ORDER + i], gain_q10), 8))) as i16;
            }
            self.cng.synth_state.copy_from_slice(&sig[length..length + MAX_LPC_ORDER]);
        } else {
            self.cng.synth_state[..order].fill(0);
        }
    }
}

fn decode_split(rd: &mut RangeDecoder, p: i32, table: &[u8]) -> (i16, i16) {
    if p > 0 {
        let c1 = rd.icdf(&table[SHELL_CODE_TABLE_OFFSETS[p as usize] as usize..], 8) as i32;
        (c1 as i16, (p - c1) as i16)
    } else {
        (0, 0)
    }
}

fn shell_decoder(p0: &mut [i16], rd: &mut RangeDecoder, pulses4: i32) {
    let mut p3 = [0i16; 2];
    let mut p2 = [0i16; 4];
    let mut p1 = [0i16; 8];
    (p3[0], p3[1]) = decode_split(rd, pulses4, &SHELL_CODE_TABLE3);
    (p2[0], p2[1]) = decode_split(rd, p3[0] as i32, &SHELL_CODE_TABLE2);
    (p1[0], p1[1]) = decode_split(rd, p2[0] as i32, &SHELL_CODE_TABLE1);
    (p0[0], p0[1]) = decode_split(rd, p1[0] as i32, &SHELL_CODE_TABLE0);
    (p0[2], p0[3]) = decode_split(rd, p1[1] as i32, &SHELL_CODE_TABLE0);
    (p1[2], p1[3]) = decode_split(rd, p2[1] as i32, &SHELL_CODE_TABLE1);
    (p0[4], p0[5]) = decode_split(rd, p1[2] as i32, &SHELL_CODE_TABLE0);
    (p0[6], p0[7]) = decode_split(rd, p1[3] as i32, &SHELL_CODE_TABLE0);
    (p2[2], p2[3]) = decode_split(rd, p3[1] as i32, &SHELL_CODE_TABLE2);
    (p1[4], p1[5]) = decode_split(rd, p2[2] as i32, &SHELL_CODE_TABLE1);
    (p0[8], p0[9]) = decode_split(rd, p1[4] as i32, &SHELL_CODE_TABLE0);
    (p0[10], p0[11]) = decode_split(rd, p1[5] as i32, &SHELL_CODE_TABLE0);
    (p1[6], p1[7]) = decode_split(rd, p2[3] as i32, &SHELL_CODE_TABLE1);
    (p0[12], p0[13]) = decode_split(rd, p1[6] as i32, &SHELL_CODE_TABLE0);
    (p0[14], p0[15]) = decode_split(rd, p1[7] as i32, &SHELL_CODE_TABLE0);
}

fn decode_pitch(lag_index: i16, contour_index: i8, pitch_lags: &mut [i32; MAX_NB_SUBFR], fs_khz: i32, nb_subfr: usize) {
    let (cb, cbk_size): (&[i8], usize) = if fs_khz == 8 {
        if nb_subfr == MAX_NB_SUBFR { (&CB_LAGS_STAGE2, 11) } else { (&CB_LAGS_STAGE2_10_MS, 3) }
    } else if nb_subfr == MAX_NB_SUBFR {
        (&CB_LAGS_STAGE3, 34)
    } else {
        (&CB_LAGS_STAGE3_10_MS, 12)
    };
    let min_lag = smulbb(2, fs_khz);
    let max_lag = smulbb(18, fs_khz);
    let lag = min_lag + lag_index as i32;
    for k in 0..nb_subfr {
        pitch_lags[k] = limit(lag + cb[k * cbk_size + contour_index as usize] as i32, min_lag, max_lag);
    }
}

/// out[i] = in[i] - sum(b[j] in[i-j-1]) for i >= d (the first d are 0).
fn lpc_analysis_filter(out: &mut [i16], input: &[i16], b: &[i16], d: usize) {
    let len = out.len();
    for ix in d..len {
        let mut out32_q12 = 0i32;
        for j in 0..d {
            out32_q12 = out32_q12.wrapping_add((input[ix - 1 - j] as i32) * (b[j] as i32));
        }
        out32_q12 = lshift(input[ix] as i32, 12).wrapping_sub(out32_q12);
        out[ix] = sat16(rshift_round(out32_q12, 12)) as i16;
    }
    out[..d].fill(0);
}
