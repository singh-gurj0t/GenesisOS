//! Opus (RFC 6716, with the RFC 8251 updates): a decoder for mono and
//! stereo streams at 48 kHz, 16-bit, following libopus's fixed-point
//! decoder so its output stays within the RFC's conformance tolerances.
//!
//! An Opus frame is SILK (speech, coded at 8 to 16 kHz and resampled),
//! CELT (a transform codec), or both at once ("hybrid": SILK below 8 kHz,
//! CELT above). [`Decoder`] takes packets and handles switching between
//! the modes; [`OpusHead`] reads the setup WebM and Ogg carry, and
//! [`MultistreamDecoder`] decodes the streams of a surround
//! (mapping family 1) file and mixes them down to stereo.

pub mod celt;
mod fixed;
mod multistream;
pub mod packet;
pub mod range;
pub mod silk;

use alloc::vec;
use alloc::vec::Vec;

use celt::CeltDecoder;
use fixed::*;
pub use multistream::{MultistreamDecoder, OpusHead};
use packet::{Bandwidth, Mode, toc};
use range::RangeDecoder;
use silk::{DecControl, SilkDecoder};

pub type Result<T> = core::result::Result<T, &'static str>;

/// The most samples per channel one packet can hold (120 ms at 48 kHz).
pub const MAX_FRAME: usize = 5760;

pub struct Decoder {
    channels: usize,
    celt: CeltDecoder,
    silk: SilkDecoder,
    dec_control: DecControl,
    decode_gain: i32,
    stream_channels: usize,
    bandwidth: Option<Bandwidth>,
    mode: Option<Mode>,
    prev_mode: Option<Mode>,
    frame_size: usize,
    prev_redundancy: bool,
    last_packet_duration: usize,
    range_final: u32,
}

const F20: usize = 960;
const F10: usize = 480;
const F5: usize = 240;
const F2_5: usize = 120;

impl Decoder {
    /// A decoder giving `channels` (1 or 2) channels of 48 kHz audio,
    /// whatever the stream has (stereo is mixed down; mono is copied to
    /// both sides).
    pub fn new(channels: usize) -> Self {
        assert!(channels == 1 || channels == 2);
        let mut celt = CeltDecoder::new(channels);
        celt.reset();
        Decoder {
            channels,
            celt,
            silk: SilkDecoder::new(),
            dec_control: DecControl { n_channels_api: channels, n_channels_internal: channels, internal_sample_rate: 0, payload_size_ms: 0, prev_pitch_lag: 0 },
            decode_gain: 0,
            stream_channels: channels,
            bandwidth: None,
            mode: None,
            prev_mode: None,
            frame_size: 960 / 2,
            prev_redundancy: false,
            last_packet_duration: 0,
            range_final: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// How many samples (per channel) the last packet held.
    pub fn last_packet_duration(&self) -> usize {
        self.last_packet_duration
    }

    /// The output gain in Q8 dB (from OpusHead).
    pub fn set_gain(&mut self, q8_db: i32) {
        self.decode_gain = q8_db;
    }

    /// Back to the state of a new decoder (for seeking).
    pub fn reset(&mut self) {
        self.celt.reset();
        self.silk.reset();
        self.stream_channels = self.channels;
        self.bandwidth = None;
        self.mode = None;
        self.prev_mode = None;
        self.frame_size = 480;
        self.prev_redundancy = false;
        self.last_packet_duration = 0;
        self.range_final = 0;
    }

    /// The range coder's final state for the last packet: equal to the
    /// encoder's when every symbol was decoded right (the test vectors
    /// record it).
    pub fn final_range(&self) -> u32 {
        self.range_final
    }

    /// Decodes one packet (or conceals a lost one, `None`) into `pcm`,
    /// interleaved; returns samples per channel. `pcm` must hold
    /// `max_samples * channels` values.
    pub fn decode(&mut self, packet: Option<&[u8]>, pcm: &mut [i16], max_samples: usize) -> Result<usize> {
        self.decode_native(packet, pcm, max_samples, false, false).map(|(n, _)| n)
    }

    /// Like [`Decoder::decode`], but for multistream packets where every
    /// stream but the last is self-delimited; also returns the packet's
    /// length.
    pub(crate) fn decode_native(&mut self, packet: Option<&[u8]>, pcm: &mut [i16], frame_size: usize, decode_fec: bool, self_delimited: bool) -> Result<(usize, usize)> {
        let packet = match packet {
            Some(p) if !p.is_empty() => p,
            _ => {
                if frame_size % (48000 / 400) != 0 {
                    return Err("bad frame size");
                }
                let mut count = 0;
                while count < frame_size {
                    let n = self.decode_frame(None, &mut pcm[count * self.channels..], frame_size - count, false)?;
                    count += n;
                }
                self.last_packet_duration = count;
                return Ok((count, 0));
            }
        };
        let t = toc(packet[0]);
        let frames = packet::parse(packet, self_delimited).ok_or("invalid packet")?;
        let _ = decode_fec;
        if frames.count * t.frame_size > frame_size {
            return Err("buffer too small");
        }
        self.mode = Some(t.mode);
        self.bandwidth = Some(t.bandwidth);
        self.frame_size = t.frame_size;
        self.stream_channels = if t.stereo { 2 } else { 1 };
        let mut nb_samples = 0;
        for i in 0..frames.count {
            let data = &packet[frames.offsets[i]..frames.offsets[i] + frames.sizes[i]];
            let n = self.decode_frame(Some(data), &mut pcm[nb_samples * self.channels..], frame_size - nb_samples, false)?;
            nb_samples += n;
        }
        self.last_packet_duration = nb_samples;
        Ok((nb_samples, frames.packet_len))
    }

    fn decode_frame(&mut self, data: Option<&[u8]>, pcm: &mut [i16], frame_size: usize, decode_fec: bool) -> Result<usize> {
        let ch = self.channels;
        let mut frame_size = frame_size.min(MAX_FRAME);
        let data = match data {
            Some(d) if d.len() > 1 => Some(d),
            _ => {
                frame_size = frame_size.min(self.frame_size);
                None
            }
        };
        let mut audiosize;
        let mode;
        let bandwidth;
        let mut rd_storage;
        let mut rd: Option<&mut RangeDecoder> = None;
        if let Some(d) = data {
            audiosize = self.frame_size;
            mode = self.mode.unwrap();
            bandwidth = self.bandwidth;
            rd_storage = RangeDecoder::new(d);
            rd = Some(&mut rd_storage);
        } else {
            audiosize = frame_size;
            mode = match if self.prev_redundancy { Some(Mode::Celt) } else { self.prev_mode } {
                Some(m) => m,
                None => {
                    pcm[..audiosize * ch].fill(0);
                    return Ok(audiosize);
                }
            };
            bandwidth = None;
            if audiosize > F20 {
                let mut done = 0;
                while done < audiosize {
                    let n = self.decode_frame(None, &mut pcm[done * ch..], (audiosize - done).min(F20), false)?;
                    done += n;
                }
                return Ok(frame_size);
            } else if audiosize < F20 {
                if audiosize > F10 {
                    audiosize = F10;
                } else if mode != Mode::Silk && audiosize > F5 && audiosize < F10 {
                    audiosize = F5;
                }
            }
        }
        let celt_accum = mode != Mode::Celt && frame_size >= F10;
        let mut transition = false;
        let mut pcm_transition: Vec<i16> = Vec::new();
        if data.is_some()
            && self.prev_mode.is_some()
            && ((mode == Mode::Celt && self.prev_mode != Some(Mode::Celt) && !self.prev_redundancy)
                || (mode != Mode::Celt && self.prev_mode == Some(Mode::Celt)))
        {
            transition = true;
            if mode == Mode::Celt {
                pcm_transition = vec![0; F5 * ch];
                self.decode_frame(None, &mut pcm_transition, F5.min(audiosize), false)?;
            }
        }
        if audiosize > frame_size {
            return Err("bad argument");
        }
        frame_size = audiosize;

        // SILK.
        let mut pcm_silk: Vec<i16> = Vec::new();
        if mode != Mode::Celt {
            if !celt_accum {
                pcm_silk = vec![0; F10.max(frame_size) * ch];
            }
            if self.prev_mode == Some(Mode::Celt) {
                self.silk.reset();
            }
            self.dec_control.payload_size_ms = 10.max(1000 * audiosize / 48000);
            if data.is_some() {
                self.dec_control.n_channels_internal = self.stream_channels;
                self.dec_control.internal_sample_rate = if mode == Mode::Silk {
                    match bandwidth {
                        Some(Bandwidth::Narrow) => 8000,
                        Some(Bandwidth::Medium) => 12000,
                        _ => 16000,
                    }
                } else {
                    16000
                };
            }
            let lost_flag = if data.is_none() { 1 } else if decode_fec { 2 } else { 0 };
            let mut decoded = 0;
            let out: &mut [i16] = if celt_accum { &mut pcm[..] } else { &mut pcm_silk[..] };
            while decoded < frame_size {
                let first_frame = decoded == 0;
                let res = self.silk.decode(&mut self.dec_control, lost_flag, first_frame, rd.as_deref_mut(), &mut out[decoded * ch..]);
                let n = match res {
                    Ok(n) => n,
                    Err(e) => {
                        if lost_flag != 0 {
                            out[decoded * ch..(decoded + frame_size) * ch].fill(0);
                            frame_size
                        } else {
                            return Err(e);
                        }
                    }
                };
                decoded += n;
            }
        }

        let mut start_band = 0;
        let mut redundancy = false;
        let mut redundancy_bytes = 0usize;
        let mut celt_to_silk = false;
        let mut len = data.map_or(0, |d| d.len());
        if !decode_fec && mode != Mode::Celt {
            if let Some(r) = rd.as_deref_mut() {
                if r.tell() + 17 + 20 * (mode == Mode::Hybrid) as i32 <= 8 * len as i32 {
                    redundancy = if mode == Mode::Hybrid { r.bit_logp(12) } else { true };
                    if redundancy {
                        celt_to_silk = r.bit_logp(1);
                        redundancy_bytes = if mode == Mode::Hybrid { r.uint(256) as usize + 2 } else { len - ((r.tell() as usize + 7) >> 3) };
                        if redundancy_bytes > len || (len - redundancy_bytes) * 8 < r.tell() as usize {
                            len = 0;
                            redundancy_bytes = 0;
                            redundancy = false;
                        } else {
                            len -= redundancy_bytes;
                        }
                        let storage = r.storage();
                        r.shrink(storage - redundancy_bytes as u32);
                    }
                }
            }
        }
        if mode != Mode::Celt {
            start_band = 17;
        }
        if redundancy {
            transition = false;
        }
        if transition && mode != Mode::Celt {
            pcm_transition = vec![0; F5 * ch];
            self.decode_frame(None, &mut pcm_transition, F5.min(audiosize), false)?;
        }
        if let Some(bw) = bandwidth {
            self.celt.end = match bw {
                Bandwidth::Narrow => 13,
                Bandwidth::Medium | Bandwidth::Wide => 17,
                Bandwidth::SuperWide => 19,
                Bandwidth::Full => 21,
            };
        }
        self.celt.stream_channels = self.stream_channels;
        let mut redundant_audio: Vec<i16> = Vec::new();
        let mut redundant_rng = 0u32;
        let redundant_data = data.map(|d| &d[len..len + redundancy_bytes]);
        if redundancy {
            redundant_audio = vec![0; F5 * ch];
        }
        if redundancy && celt_to_silk {
            self.celt.start = 0;
            let _ = self.celt.decode(redundant_data, redundancy_bytes, &mut redundant_audio, F5, None, false);
            redundant_rng = self.celt.rng;
        }
        self.celt.start = start_band;
        let mut celt_ret = Ok(0);
        if mode != Mode::Silk {
            let celt_frame_size = F20.min(frame_size);
            if Some(mode) != self.prev_mode && self.prev_mode.is_some() && !self.prev_redundancy {
                self.celt.reset();
            }
            let celt_data = if decode_fec { None } else { data };
            celt_ret = self.celt.decode(celt_data, len, pcm, celt_frame_size, rd.as_deref_mut(), celt_accum);
        } else {
            if !celt_accum {
                pcm[..frame_size * ch].fill(0);
            }
            if self.prev_mode == Some(Mode::Hybrid) && !(redundancy && celt_to_silk && self.prev_redundancy) {
                self.celt.start = 0;
                let silence = [0xffu8, 0xff];
                let _ = self.celt.decode(Some(&silence), 2, pcm, F2_5, None, celt_accum);
            }
        }
        if mode != Mode::Celt && !celt_accum {
            for i in 0..frame_size * ch {
                pcm[i] = sat16(pcm[i] as i32 + pcm_silk[i] as i32);
            }
        }
        let window = &celt::tables::WINDOW;
        if redundancy && !celt_to_silk {
            self.celt.reset();
            self.celt.start = 0;
            let _ = self.celt.decode(redundant_data, redundancy_bytes, &mut redundant_audio, F5, None, false);
            redundant_rng = self.celt.rng;
            let at = ch * (frame_size - F2_5);
            let mut faded = vec![0i16; F2_5 * ch];
            smooth_fade(&pcm[at..], &redundant_audio[ch * F2_5..], &mut faded, F2_5, ch, window);
            pcm[at..at + F2_5 * ch].copy_from_slice(&faded);
        }
        if redundancy && celt_to_silk && (self.prev_mode != Some(Mode::Silk) || self.prev_redundancy) {
            pcm[..F2_5 * ch].copy_from_slice(&redundant_audio[..F2_5 * ch]);
            let mut faded = vec![0i16; F2_5 * ch];
            smooth_fade(&redundant_audio[ch * F2_5..], &pcm[ch * F2_5..], &mut faded, F2_5, ch, window);
            pcm[ch * F2_5..ch * 2 * F2_5].copy_from_slice(&faded);
        }
        if transition {
            let mut faded = vec![0i16; F2_5 * ch];
            if audiosize >= F5 {
                pcm[..F2_5 * ch].copy_from_slice(&pcm_transition[..F2_5 * ch]);
                smooth_fade(&pcm_transition[ch * F2_5..], &pcm[ch * F2_5..], &mut faded, F2_5, ch, window);
                pcm[ch * F2_5..ch * 2 * F2_5].copy_from_slice(&faded);
            } else {
                smooth_fade(&pcm_transition, pcm, &mut faded, F2_5, ch, window);
                pcm[..F2_5 * ch].copy_from_slice(&faded);
            }
        }
        if self.decode_gain != 0 {
            let gain = celt_exp2(mult16_16_p15(const { qconst16(6.48814081e-4, 25) }, self.decode_gain) as i16);
            for v in pcm[..frame_size * ch].iter_mut() {
                let x = mult16_32_p16(*v, gain);
                *v = saturate(x, 32767) as i16;
            }
        }
        self.range_final = if len <= 1 { 0 } else { rd.as_ref().map_or(0, |r| r.range()) ^ redundant_rng };
        self.prev_mode = Some(mode);
        self.prev_redundancy = redundancy && !celt_to_silk;
        celt_ret.map_err(|_| "corrupt frame")?;
        Ok(audiosize)
    }
}

fn smooth_fade(in1: &[i16], in2: &[i16], out: &mut [i16], overlap: usize, channels: usize, window: &[i16]) {
    for c in 0..channels {
        for i in 0..overlap {
            let w = mult16_16_q15(window[i], window[i]) as i16;
            out[i * channels + c] =
                (mac16_16(mult16_16(w, in2[i * channels + c]), (Q15ONE as i32 - w as i32) as i16, in1[i * channels + c]) >> 15) as i16;
        }
    }
}
