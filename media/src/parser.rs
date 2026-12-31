//! What the byte stream parsers ([`crate::webm`], [`crate::mp4`]) hand the
//! SourceBuffer: initialization segments (the tracks and how to decode
//! them), the start and end of media segments, and coded frames, each with
//! its presentation and decode times.
//!
//! Parsers are incremental: they're given the bytes not yet consumed, take
//! what they can, say how many bytes they consumed, and keep their place
//! (inside a cluster, a fragment's samples) for the next call. Frames'
//! bytes are copied into [`Output::payload`], so the input can be dropped.

use crate::codecs::{Codec, Container};
use crate::time::{Duration, Time};
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Audio,
    Video,
    Text,
    Other,
}

/// One track of an initialization segment.
#[derive(Clone, Debug)]
pub struct TrackInfo {
    /// WebM's TrackNumber, MP4's track_ID.
    pub id: u64,
    pub kind: TrackKind,
    pub codec: Codec,
    /// The container's own name for the codec ("V_VP9", "vp09", "A_OPUS",
    /// "Opus", "avc1"...), for messages.
    pub codec_name: String,
    /// What the decoder needs to start: VP9's vpcC or nothing, AV1's av1C
    /// (or WebM's CodecPrivate), Opus's identification header in OpusHead
    /// form (MP4's dOps is converted).
    pub config: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    /// Opus's pre-skip, as a length of time.
    pub codec_delay: Time,
    /// How far before a seek target decoding must start (Opus: 80 ms).
    pub seek_preroll: Time,
    pub default_duration: Option<Time>,
    pub language: String,
    pub name: String,
    /// The frames are encrypted (needs EME, which Genesis doesn't have).
    pub encrypted: bool,
}

impl TrackInfo {
    pub fn new(id: u64, kind: TrackKind) -> TrackInfo {
        TrackInfo {
            id,
            kind,
            codec: Codec::Unsupported,
            codec_name: String::new(),
            config: Vec::new(),
            width: 0,
            height: 0,
            sample_rate: 0,
            channels: 0,
            codec_delay: Time::ZERO,
            seek_preroll: Time::ZERO,
            default_duration: None,
            language: String::new(),
            name: String::new(),
            encrypted: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct InitSegment {
    pub container: Container,
    /// The presentation's length if the segment says (WebM's Duration,
    /// MP4's mehd or mvhd).
    pub duration: Duration,
    pub tracks: Vec<TrackInfo>,
}

/// A coded frame as the parser read it: times are the container's own,
/// before any timestampOffset.
#[derive(Clone, Debug)]
pub struct ParsedFrame {
    pub track: u64,
    pub pts: Time,
    pub dts: Time,
    pub duration: Time,
    /// A random access point: decoding can start here.
    pub key: bool,
    /// Audio to drop at the end (WebM's DiscardPadding).
    pub discard_end: Time,
    /// Which sample description (MP4) the frame uses; 0 for WebM.
    pub description: u32,
    /// Its bytes, in [`Output::payload`].
    pub data: Range<usize>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Init(InitSegment),
    MediaStart,
    Frame(ParsedFrame),
    MediaEnd,
}

#[derive(Default, Debug)]
pub struct Output {
    pub items: Vec<Item>,
    pub payload: Vec<u8>,
}

impl Output {
    pub fn push_frame(&mut self, mut frame: ParsedFrame, data: &[u8]) {
        let start = self.payload.len();
        self.payload.extend_from_slice(data);
        frame.data = start..self.payload.len();
        self.items.push(Item::Frame(frame));
    }
}

pub type ParseResult = Result<usize, &'static str>;

/// The parser for a SourceBuffer's byte stream format.
pub enum Parser {
    WebM(crate::webm::Parser),
    Mp4(crate::mp4::Parser),
}

impl Parser {
    pub fn new(container: Container) -> Parser {
        match container {
            Container::WebM => Parser::WebM(crate::webm::Parser::new()),
            Container::Mp4 => Parser::Mp4(crate::mp4::Parser::new()),
        }
    }

    /// Takes what it can from `input`; returns how many bytes it consumed.
    /// An error means the bytes break the format (MSE's append error).
    pub fn parse(&mut self, input: &[u8], out: &mut Output) -> ParseResult {
        match self {
            Parser::WebM(p) => p.parse(input, out),
            Parser::Mp4(p) => p.parse(input, out),
        }
    }

    /// Hands out the frames held back for lack of a duration (WebM keeps
    /// each track's last frame until the next one shows how long it is), as
    /// when the input is cut short (`abort()`, end of stream).
    pub fn flush(&mut self, out: &mut Output) {
        if let Parser::WebM(p) = self {
            p.flush(out);
        }
    }

    /// Forgets everything but the initialization segment's tracks (MSE's
    /// reset parser state).
    pub fn reset(&mut self) {
        match self {
            Parser::WebM(p) => p.reset(),
            Parser::Mp4(p) => p.reset(),
        }
    }

    /// True while in the middle of a media segment.
    pub fn in_media_segment(&self) -> bool {
        match self {
            Parser::WebM(p) => p.in_media_segment(),
            Parser::Mp4(p) => p.in_media_segment(),
        }
    }
}

/// How long an Opus packet plays, from its TOC byte (RFC 6716 3.1), at 48
/// kHz: None if the packet is malformed.
pub fn opus_packet_duration(packet: &[u8]) -> Option<Time> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    // Frame length in units of 2.5 ms (48 kHz samples / 120).
    let frame_samples: u32 = if config < 12 {
        // SILK: 10, 20, 40, 60 ms.
        [480, 960, 1920, 2880][(config & 3) as usize]
    } else if config < 16 {
        // Hybrid: 10, 20 ms.
        [480, 960][(config & 1) as usize]
    } else {
        // CELT: 2.5, 5, 10, 20 ms.
        [120, 240, 480, 960][(config & 3) as usize]
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*packet.get(1)? & 0x3F) as u32,
    };
    let samples = frame_samples * frames;
    if samples == 0 || samples > 5760 {
        return None;
    }
    Some(Time::from_ticks(samples as i64, 48_000))
}

/// MP4's dOps box (Opus in ISO BMFF) as an Ogg OpusHead, which is what
/// WebM's CodecPrivate holds and the Opus decoder reads.
pub fn ops_to_opushead(dops: &[u8]) -> Option<Vec<u8>> {
    if dops.len() < 11 || dops[0] != 0 {
        return None;
    }
    let channels = dops[1];
    let pre_skip = u16::from_be_bytes([dops[2], dops[3]]);
    let rate = u32::from_be_bytes([dops[4], dops[5], dops[6], dops[7]]);
    let gain = i16::from_be_bytes([dops[8], dops[9]]);
    let family = dops[10];
    let mut head = Vec::with_capacity(21 + channels as usize);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(channels);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&gain.to_le_bytes());
    head.push(family);
    if family != 0 {
        let table = dops.get(11..13 + channels as usize)?;
        head.extend_from_slice(table);
    }
    Some(head)
}

/// Opus's pre-skip (samples at 48 kHz) from an OpusHead.
pub fn opushead_pre_skip(head: &[u8]) -> Option<u16> {
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return None;
    }
    Some(u16::from_le_bytes([head[10], head[11]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_durations() {
        // CELT FB 20 ms, one frame.
        assert_eq!(opus_packet_duration(&[0xFC]), Some(Time::ms(20)));
        // SILK WB 60 ms, two frames (code 1) = 120 ms.
        assert_eq!(opus_packet_duration(&[(11 << 3) | 1]), Some(Time::ms(120)));
        // CELT 2.5 ms, code 3 with 4 frames = 10 ms.
        assert_eq!(opus_packet_duration(&[(16 << 3) | 3, 4]), Some(Time::ms(10)));
        // Code 3 claiming 60 frames of 20 ms: too long.
        assert_eq!(opus_packet_duration(&[(31 << 3) | 3, 60]), None);
        assert_eq!(opus_packet_duration(&[]), None);
    }

    #[test]
    fn dops() {
        let dops = [0, 2, 0x01, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0];
        let head = ops_to_opushead(&dops).unwrap();
        assert_eq!(&head[..8], b"OpusHead");
        assert_eq!(head.len(), 19);
        assert_eq!(opushead_pre_skip(&head), Some(312));
        assert_eq!(u32::from_le_bytes([head[12], head[13], head[14], head[15]]), 48000);
    }
}
