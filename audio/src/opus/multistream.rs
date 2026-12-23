//! Opus files' setup and multichannel streams (RFC 7845 sections 5.1 and
//! 5.1.1; libopus `opus_multistream_decoder.c`).
//!
//! WebM puts the Ogg identification header, "OpusHead", in the track's
//! CodecPrivate. It says how many channels there are, how many samples to
//! drop at the start (pre-skip), an output gain, and for mapping family 1
//! (surround, up to 8 channels) how the channels sit in the packet's
//! streams. Each packet then holds one Opus packet per stream, all but
//! the last self-delimited.

use alloc::vec;
use alloc::vec::Vec;

use super::{Decoder, MAX_FRAME, Result};

/// The OpusHead identification header.
#[derive(Clone, Debug)]
pub struct OpusHead {
    pub channels: usize,
    /// Samples (at 48 kHz) to drop from the start of the decoded audio.
    pub pre_skip: usize,
    /// The original input's sample rate (informational only).
    pub input_sample_rate: u32,
    /// Output gain in dB, Q7.8.
    pub output_gain: i16,
    pub mapping_family: u8,
    pub streams: usize,
    pub coupled_streams: usize,
    /// For each output channel, its decoded channel (255: silent).
    pub mapping: Vec<u8>,
}

impl OpusHead {
    pub fn parse(data: &[u8]) -> Result<OpusHead> {
        if data.len() < 19 || &data[..8] != b"OpusHead" {
            return Err("not an OpusHead");
        }
        if data[8] >> 4 != 0 {
            return Err("unsupported OpusHead version");
        }
        let channels = data[9] as usize;
        if channels == 0 {
            return Err("no channels");
        }
        let pre_skip = u16::from_le_bytes([data[10], data[11]]) as usize;
        let input_sample_rate = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        let output_gain = i16::from_le_bytes([data[16], data[17]]);
        let mapping_family = data[18];
        let (streams, coupled_streams, mapping) = if mapping_family == 0 {
            if channels > 2 {
                return Err("family 0 has at most two channels");
            }
            (1, channels - 1, (0..channels as u8).collect())
        } else {
            if data.len() < 21 + channels {
                return Err("OpusHead too short");
            }
            let streams = data[19] as usize;
            let coupled = data[20] as usize;
            if streams == 0 || coupled > streams || streams + coupled > 255 {
                return Err("bad stream counts");
            }
            let mapping: Vec<u8> = data[21..21 + channels].to_vec();
            if mapping.iter().any(|&m| m != 255 && m as usize >= streams + coupled) {
                return Err("bad channel mapping");
            }
            if mapping_family == 1 && channels > 8 {
                return Err("family 1 has at most eight channels");
            }
            (streams, coupled, mapping)
        };
        Ok(OpusHead { channels, pre_skip, input_sample_rate, output_gain, mapping_family, streams, coupled_streams, mapping })
    }

    /// A plain stereo (or mono) stream's header, for files with no setup.
    pub fn simple(channels: usize) -> OpusHead {
        OpusHead {
            channels,
            pre_skip: 0,
            input_sample_rate: 48000,
            output_gain: 0,
            mapping_family: 0,
            streams: 1,
            coupled_streams: channels - 1,
            mapping: (0..channels as u8).collect(),
        }
    }
}

/// Decodes a stream as described by its OpusHead, always to `out_channels`
/// (1 or 2) channels at 48 kHz, mixing surround down.
pub struct MultistreamDecoder {
    head: OpusHead,
    out_channels: usize,
    decoders: Vec<Decoder>,
    /// Per input channel, its (left, right) share in Q14.
    downmix: Vec<(i32, i32)>,
    /// Per stream, its decoded samples (1 or 2 channels interleaved).
    scratch: Vec<i16>,
    /// Every decoded channel, planar.
    planar: Vec<i32>,
}

impl MultistreamDecoder {
    pub fn new(head: &OpusHead, out_channels: usize) -> Result<Self> {
        if out_channels != 1 && out_channels != 2 {
            return Err("one or two output channels");
        }
        let simple = head.streams == 1 && head.channels <= 2 && head.mapping_family == 0;
        let decoders: Vec<Decoder> = if simple {
            vec![Decoder::new(out_channels)]
        } else {
            (0..head.streams).map(|s| Decoder::new(if s < head.coupled_streams { 2 } else { 1 })).collect()
        };
        let mut d = MultistreamDecoder {
            head: head.clone(),
            out_channels,
            decoders,
            downmix: downmix_weights(head.channels, head.mapping_family),
            scratch: if simple { Vec::new() } else { vec![0; MAX_FRAME * 2] },
            planar: if simple { Vec::new() } else { vec![0; MAX_FRAME * head.channels] },
        };
        for dec in d.decoders.iter_mut() {
            dec.set_gain(head.output_gain as i32);
        }
        Ok(d)
    }

    pub fn head(&self) -> &OpusHead {
        &self.head
    }

    pub fn reset(&mut self) {
        for d in self.decoders.iter_mut() {
            d.reset();
        }
    }

    /// Decodes one packet (or conceals a lost one with `None`, as long as
    /// the last packet was) into `pcm`, interleaved; returns samples per
    /// channel. `pcm` must hold `MAX_FRAME * out_channels` values.
    pub fn decode(&mut self, packet: Option<&[u8]>, pcm: &mut [i16]) -> Result<usize> {
        // A lost packet is concealed for as long as the last one lasted.
        let plc = packet.is_none_or(|p| p.is_empty());
        let mut frame_size = if plc { self.decoders[0].last_packet_duration().clamp(120, 960) } else { MAX_FRAME };
        if self.planar.is_empty() {
            return self.decoders[0].decode(packet, pcm, frame_size);
        }
        let head = &self.head;
        let mut data = packet.unwrap_or(&[]);
        for s in 0..head.streams {
            let last = s == head.streams - 1;
            let dec = &mut self.decoders[s];
            let (n, used) = dec.decode_native(if plc { None } else { Some(data) }, &mut self.scratch, frame_size, false, !last)?;
            if !plc {
                data = data.get(used..).ok_or("short packet")?;
            }
            frame_size = n;
            let stride = dec.channels();
            // Copy to every output channel that takes this stream's audio.
            for (chan, &m) in head.mapping.iter().enumerate() {
                let m = m as usize;
                let src = if s < head.coupled_streams {
                    if m == 2 * s { Some(0) } else if m == 2 * s + 1 { Some(1) } else { None }
                } else if m == s + head.coupled_streams {
                    Some(0)
                } else {
                    None
                };
                if let Some(off) = src {
                    for i in 0..n {
                        self.planar[chan * MAX_FRAME + i] = self.scratch[i * stride + off] as i32;
                    }
                }
            }
        }
        for (chan, &m) in head.mapping.iter().enumerate() {
            if m == 255 {
                self.planar[chan * MAX_FRAME..chan * MAX_FRAME + frame_size].fill(0);
            }
        }
        for i in 0..frame_size {
            let (mut l, mut r) = (0i32, 0i32);
            for (chan, &(wl, wr)) in self.downmix.iter().enumerate() {
                let x = self.planar[chan * MAX_FRAME + i];
                l += x * wl;
                r += x * wr;
            }
            let (l, r) = ((l + 8192) >> 14, (r + 8192) >> 14);
            if self.out_channels == 2 {
                pcm[2 * i] = l.clamp(-32768, 32767) as i16;
                pcm[2 * i + 1] = r.clamp(-32768, 32767) as i16;
            } else {
                pcm[i] = ((l + r) >> 1).clamp(-32768, 32767) as i16;
            }
        }
        Ok(frame_size)
    }
}

/// How much of each channel goes left and right (Q14), for the Vorbis
/// channel orders mapping family 1 uses: front left/right go to their
/// side, centres to both at -3 dB, surrounds to their side at -3 dB, LFE
/// nowhere; then everything is scaled so a full-scale signal in every
/// channel can't clip. (A plain downmix of our own, not RFC 7845's
/// suggested matrices.)
fn downmix_weights(channels: usize, family: u8) -> Vec<(i32, i32)> {
    const F: (i32, i32) = (16384, 0); // left
    const G: (i32, i32) = (0, 16384); // right
    const C: (i32, i32) = (11585, 11585); // centre, -3 dB each
    const SL: (i32, i32) = (11585, 0);
    const SR: (i32, i32) = (0, 11585);
    const LFE: (i32, i32) = (0, 0);
    let roles: Vec<(i32, i32)> = match (family, channels) {
        (_, 1) => vec![(16384, 16384)],
        (_, 2) => vec![F, G],
        (1, 3) => vec![F, C, G],
        (1, 4) => vec![F, G, SL, SR],
        (1, 5) => vec![F, C, G, SL, SR],
        (1, 6) => vec![F, C, G, SL, SR, LFE],
        (1, 7) => vec![F, C, G, SL, SR, (8192, 8192), LFE],
        (1, 8) => vec![F, C, G, SL, SR, SL, SR, LFE],
        // Unknown layouts: the first two channels as left and right.
        (_, n) => {
            let mut v = vec![(0, 0); n];
            v[0] = F;
            v[1] = G;
            v
        }
    };
    let sum_l: i32 = roles.iter().map(|r| r.0).sum();
    let sum_r: i32 = roles.iter().map(|r| r.1).sum();
    let peak = sum_l.max(sum_r);
    if peak > 16384 {
        roles.iter().map(|&(l, r)| ((l as i64 * 16384 / peak as i64) as i32, (r as i64 * 16384 / peak as i64) as i32)).collect()
    } else {
        roles
    }
}
