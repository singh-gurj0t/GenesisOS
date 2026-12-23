//! SILK, Opus's speech codec (RFC 6716 section 4.2), ported from
//! libopus's fixed-point decoder (`dec_API.c` and what it calls): linear
//! prediction with a pitch filter at 8, 12 or 16 kHz, mid/side stereo,
//! resampled to 48 kHz.

mod channel;
mod fix;
mod lpc;
mod resampler;
pub mod tables;

use channel::*;
use fix::*;
use tables::*;

use super::range::RangeDecoder;

/// What the Opus layer tells SILK about each frame (`silk_DecControlStruct`).
pub struct DecControl {
    pub n_channels_api: usize,
    pub n_channels_internal: usize,
    pub internal_sample_rate: i32,
    pub payload_size_ms: usize,
    pub prev_pitch_lag: i32,
}

const API_SAMPLE_RATE: i32 = 48000;
const STEREO_INTERP_LEN_MS: i32 = 8;

#[derive(Default)]
struct StereoState {
    pred_prev_q13: [i32; 2],
    s_mid: [i16; 2],
    s_side: [i16; 2],
}

pub struct SilkDecoder {
    channels: [Channel; 2],
    stereo: StereoState,
    n_channels_api: usize,
    n_channels_internal: usize,
    prev_decode_only_middle: bool,
}

impl Default for SilkDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SilkDecoder {
    pub fn new() -> Self {
        SilkDecoder { channels: [Channel::new(), Channel::new()], stereo: StereoState::default(), n_channels_api: 0, n_channels_internal: 0, prev_decode_only_middle: false }
    }

    /// `silk_ResetDecoder`.
    pub fn reset(&mut self) {
        for c in self.channels.iter_mut() {
            c.reset();
        }
        self.stereo = StereoState::default();
        self.prev_decode_only_middle = false;
    }

    /// `silk_Decode`: one SILK frame (10 or 20 ms) of the packet, at
    /// 48 kHz, interleaved `n_channels_api` wide into `out`. `lost_flag`:
    /// 0 decode, 1 conceal a lost frame, 2 decode the in-band FEC copy.
    /// Returns samples per channel.
    pub fn decode(&mut self, ctrl: &mut DecControl, lost_flag: i32, new_packet: bool, mut rd: Option<&mut RangeDecoder>, out: &mut [i16]) -> Result<usize, &'static str> {
        let n_int = ctrl.n_channels_internal;
        let mut decode_only_middle = false;
        let mut ms_pred_q13 = [0i32; 2];
        if new_packet {
            for n in 0..n_int {
                self.channels[n].n_frames_decoded = 0;
            }
        }
        if n_int > self.n_channels_internal {
            self.channels[1].reset();
        }
        let stereo_to_mono = n_int == 1 && self.n_channels_internal == 2 && ctrl.internal_sample_rate == 1000 * self.channels[0].fs_khz;
        if self.channels[0].n_frames_decoded == 0 {
            for n in 0..n_int {
                let (frames, subfr) = match ctrl.payload_size_ms {
                    0 | 10 => (1, 2),
                    20 => (1, 4),
                    40 => (2, 4),
                    60 => (3, 4),
                    _ => return Err("bad SILK frame size"),
                };
                self.channels[n].n_frames_per_packet = frames;
                self.channels[n].nb_subfr = subfr;
                let fs_khz_dec = (ctrl.internal_sample_rate >> 10) + 1;
                if fs_khz_dec != 8 && fs_khz_dec != 12 && fs_khz_dec != 16 {
                    return Err("bad SILK sample rate");
                }
                self.channels[n].set_fs(fs_khz_dec, API_SAMPLE_RATE);
            }
        }
        if ctrl.n_channels_api == 2 && n_int == 2 && (self.n_channels_api == 1 || self.n_channels_internal == 1) {
            self.stereo.pred_prev_q13 = [0; 2];
            self.stereo.s_side = [0; 2];
            self.channels[1].resampler = self.channels[0].resampler.clone();
        }
        self.n_channels_api = ctrl.n_channels_api;
        self.n_channels_internal = n_int;

        if lost_flag != FLAG_PACKET_LOST && self.channels[0].n_frames_decoded == 0 {
            let rd = rd.as_deref_mut().ok_or("no data")?;
            for n in 0..n_int {
                for i in 0..self.channels[n].n_frames_per_packet {
                    self.channels[n].vad_flags[i] = rd.bit_logp(1);
                }
                self.channels[n].lbrr_flag = rd.bit_logp(1);
            }
            for n in 0..n_int {
                let c = &mut self.channels[n];
                c.lbrr_flags = [false; MAX_FRAMES_PER_PACKET];
                if c.lbrr_flag {
                    if c.n_frames_per_packet == 1 {
                        c.lbrr_flags[0] = true;
                    } else {
                        let icdf: &[u8] = if c.n_frames_per_packet == 2 { &LBRR_FLAGS_2_ICDF } else { &LBRR_FLAGS_3_ICDF };
                        let sym = rd.icdf(icdf, 8) as i32 + 1;
                        for i in 0..c.n_frames_per_packet {
                            c.lbrr_flags[i] = (sym >> i) & 1 != 0;
                        }
                    }
                }
            }
            if lost_flag == FLAG_DECODE_NORMAL {
                // Skip over the in-band FEC (low bit-rate redundancy) frames.
                for i in 0..self.channels[0].n_frames_per_packet {
                    for n in 0..n_int {
                        if self.channels[n].lbrr_flags[i] {
                            let mut pulses = [0i16; MAX_FRAME_LENGTH + 16];
                            if n_int == 2 && n == 0 {
                                stereo_decode_pred(rd, &mut ms_pred_q13);
                                if !self.channels[1].lbrr_flags[i] {
                                    decode_only_middle = rd.icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0;
                                }
                            }
                            let cond = if i > 0 && self.channels[n].lbrr_flags[i - 1] { CODE_CONDITIONALLY } else { CODE_INDEPENDENTLY };
                            self.channels[n].decode_indices(rd, i, true, cond);
                            let c = &self.channels[n];
                            Channel::decode_pulses(rd, &mut pulses, c.indices.signal_type as i32, c.indices.quant_offset_type as i32, c.frame_length);
                        }
                    }
                }
            }
        }

        if n_int == 2 {
            let fd = self.channels[0].n_frames_decoded;
            if lost_flag == FLAG_DECODE_NORMAL || (lost_flag == FLAG_DECODE_LBRR && self.channels[0].lbrr_flags[fd]) {
                let rd = rd.as_deref_mut().ok_or("no data")?;
                stereo_decode_pred(rd, &mut ms_pred_q13);
                if (lost_flag == FLAG_DECODE_NORMAL && !self.channels[1].vad_flags[fd]) || (lost_flag == FLAG_DECODE_LBRR && !self.channels[1].lbrr_flags[fd]) {
                    decode_only_middle = rd.icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0;
                } else {
                    decode_only_middle = false;
                }
            } else {
                ms_pred_q13 = self.stereo.pred_prev_q13;
            }
        }
        if n_int == 2 && !decode_only_middle && self.prev_decode_only_middle {
            let c = &mut self.channels[1];
            c.out_buf.fill(0);
            c.slpc_q14_buf = [0; 16];
            c.lag_prev = 100;
            c.last_gain_index = 10;
            c.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
            c.first_frame_after_reset = true;
        }

        let frame_length = self.channels[0].frame_length;
        let mut tmp = [[0i16; MAX_FRAME_LENGTH + 2]; 2];
        let has_side = if lost_flag == FLAG_DECODE_NORMAL {
            !decode_only_middle
        } else {
            !self.prev_decode_only_middle || (n_int == 2 && lost_flag == FLAG_DECODE_LBRR && self.channels[1].lbrr_flags[self.channels[1].n_frames_decoded])
        };
        let mut n_samples_out_dec = 0usize;
        for n in 0..n_int {
            if n == 0 || has_side {
                let frame_index = self.channels[0].n_frames_decoded as isize - n as isize;
                let cond = if frame_index <= 0 {
                    CODE_INDEPENDENTLY
                } else if lost_flag == FLAG_DECODE_LBRR {
                    if self.channels[n].lbrr_flags[frame_index as usize - 1] { CODE_CONDITIONALLY } else { CODE_INDEPENDENTLY }
                } else if n > 0 && self.prev_decode_only_middle {
                    CODE_INDEPENDENTLY_NO_LTP_SCALING
                } else {
                    CODE_CONDITIONALLY
                };
                n_samples_out_dec = self.channels[n].decode_frame(rd.as_deref_mut(), &mut tmp[n][2..], lost_flag, cond);
            } else {
                tmp[n][2..2 + n_samples_out_dec].fill(0);
            }
            self.channels[n].n_frames_decoded += 1;
        }
        let _ = frame_length;

        if ctrl.n_channels_api == 2 && n_int == 2 {
            let (a, b) = tmp.split_at_mut(1);
            stereo_ms_to_lr(&mut self.stereo, &mut a[0], &mut b[0], &ms_pred_q13, self.channels[0].fs_khz, n_samples_out_dec);
        } else {
            tmp[0][..2].copy_from_slice(&self.stereo.s_mid);
            self.stereo.s_mid.copy_from_slice(&tmp[0][n_samples_out_dec..n_samples_out_dec + 2]);
        }
        let n_samples_out = n_samples_out_dec * API_SAMPLE_RATE as usize / (self.channels[0].fs_khz as usize * 1000);
        let api = ctrl.n_channels_api;
        let mut resampled = [0i16; 960];
        for n in 0..api.min(n_int) {
            let r = self.channels[n].resampler.as_mut().ok_or("SILK not set up")?;
            r.process(&mut resampled[..n_samples_out], &tmp[n][1..1 + n_samples_out_dec]);
            for i in 0..n_samples_out {
                out[n + api * i] = resampled[i];
            }
        }
        if api == 2 && n_int == 1 {
            if stereo_to_mono {
                let r = self.channels[1].resampler.as_mut().ok_or("SILK not set up")?;
                r.process(&mut resampled[..n_samples_out], &tmp[0][1..1 + n_samples_out_dec]);
                for i in 0..n_samples_out {
                    out[1 + 2 * i] = resampled[i];
                }
            } else {
                for i in 0..n_samples_out {
                    out[1 + 2 * i] = out[2 * i];
                }
            }
        }
        ctrl.prev_pitch_lag = if self.channels[0].prev_signal_type == TYPE_VOICED {
            const MULT: [i32; 3] = [6, 4, 3];
            self.channels[0].lag_prev * MULT[((self.channels[0].fs_khz - 8) >> 2) as usize]
        } else {
            0
        };
        if lost_flag == FLAG_PACKET_LOST {
            for n in 0..self.n_channels_internal {
                self.channels[n].last_gain_index = 10;
            }
        } else {
            self.prev_decode_only_middle = decode_only_middle;
        }
        Ok(n_samples_out)
    }
}

fn stereo_decode_pred(rd: &mut RangeDecoder, pred_q13: &mut [i32; 2]) {
    let n = rd.icdf(&STEREO_PRED_JOINT_ICDF, 8) as i32;
    let mut ix = [[0i32; 3]; 2];
    ix[0][2] = n / 5;
    ix[1][2] = n - 5 * ix[0][2];
    for v in ix.iter_mut() {
        v[0] = rd.icdf(&UNIFORM3_ICDF, 8) as i32;
        v[1] = rd.icdf(&UNIFORM5_ICDF, 8) as i32;
    }
    for n in 0..2 {
        ix[n][0] += 3 * ix[n][2];
        let low_q13 = STEREO_PRED_QUANT_Q13[ix[n][0] as usize] as i32;
        let step_q13 = smulwb(STEREO_PRED_QUANT_Q13[ix[n][0] as usize + 1] as i32 - low_q13, const { (0.5f64 / 5.0 * 65536.0 + 0.5) as i32 });
        pred_q13[n] = smlabb(low_q13, step_q13, 2 * ix[n][1] + 1);
    }
    pred_q13[0] -= pred_q13[1];
}

fn stereo_ms_to_lr(state: &mut StereoState, x1: &mut [i16], x2: &mut [i16], pred_q13: &[i32; 2], fs_khz: i32, frame_length: usize) {
    x1[..2].copy_from_slice(&state.s_mid);
    x2[..2].copy_from_slice(&state.s_side);
    state.s_mid.copy_from_slice(&x1[frame_length..frame_length + 2]);
    state.s_side.copy_from_slice(&x2[frame_length..frame_length + 2]);
    let mut pred0_q13 = state.pred_prev_q13[0];
    let mut pred1_q13 = state.pred_prev_q13[1];
    let denom_q16 = (1i32 << 16) / (STEREO_INTERP_LEN_MS * fs_khz);
    let delta0_q13 = rshift_round(smulbb(pred_q13[0] - state.pred_prev_q13[0], denom_q16), 16);
    let delta1_q13 = rshift_round(smulbb(pred_q13[1] - state.pred_prev_q13[1], denom_q16), 16);
    let interp = (STEREO_INTERP_LEN_MS * fs_khz) as usize;
    for n in 0..frame_length {
        if n < interp {
            pred0_q13 += delta0_q13;
            pred1_q13 += delta1_q13;
        } else if n == interp {
            pred0_q13 = pred_q13[0];
            pred1_q13 = pred_q13[1];
        }
        let mut sum = lshift((x1[n] as i32 + x1[n + 2] as i32).wrapping_add(lshift(x1[n + 1] as i32, 1)), 9);
        sum = smlawb(lshift(x2[n + 1] as i32, 8), sum, pred0_q13);
        sum = smlawb(sum, lshift(x1[n + 1] as i32, 11), pred1_q13);
        x2[n + 1] = sat16(rshift_round(sum, 8)) as i16;
    }
    state.pred_prev_q13 = *pred_q13;
    for n in 0..frame_length {
        let sum = x1[n + 1] as i32 + x2[n + 1] as i32;
        let diff = x1[n + 1] as i32 - x2[n + 1] as i32;
        x1[n + 1] = sat16(sum) as i16;
        x2[n + 1] = sat16(diff) as i16;
    }
}
