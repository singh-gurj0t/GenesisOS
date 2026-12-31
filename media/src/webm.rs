//! The WebM byte stream format for Media Source Extensions: an
//! initialization segment is the EBML header, the Segment's header, Info and
//! Tracks; a media segment is a Cluster. Read incrementally, as bytes come:
//! a Cluster's blocks are handed out as each arrives, and a Cluster of
//! unknown size (live streams, YouTube's) ends where the next top-level
//! element starts. Cues, SeekHead, Tags and the like are skipped.
//!
//! A SimpleBlock doesn't say how long it plays. In order: a BlockGroup's
//! BlockDuration, an Opus packet's own length, the track's DefaultDuration,
//! or the gap to the track's next block (so each track's last block waits
//! for the next); at a Cluster's end, the track's longest so far.
//!
//! Matroska's CodecDelay (Opus's pre-skip) is taken off every block's time,
//! as the format says, so a stream's first sound starts before zero and the
//! append window trims the pre-skip away.
//!
//! (`genesis-video`'s `webm` reads whole files; this one is for streams,
//! and the two share nothing on purpose: that one is changing for streaming
//! playback in the Video app.)

use crate::codecs::{Codec, Container};
use crate::parser::{opus_packet_duration, opushead_pre_skip, InitSegment, Item, Output, ParseResult, ParsedFrame, TrackInfo, TrackKind};
use crate::time::Time;
use alloc::string::String;
use alloc::vec::Vec;

const EBML: u32 = 0x1A45DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x18538067;
const SEEK_HEAD: u32 = 0x114D9B74;
const INFO: u32 = 0x1549A966;
const TIMECODE_SCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
const TRACKS: u32 = 0x1654AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const DEFAULT_DURATION: u32 = 0x23E383;
const CODEC_DELAY: u32 = 0x56AA;
const SEEK_PRE_ROLL: u32 = 0x56BB;
const LANGUAGE: u32 = 0x22B59C;
const NAME: u32 = 0x536E;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CONTENT_ENCODING: u32 = 0x6240;
const CONTENT_ENCRYPTION: u32 = 0x5035;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const CHANNELS: u32 = 0x9F;
const CLUSTER: u32 = 0x1F43B675;
const TIMECODE: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE_BLOCK: u32 = 0xFB;
const DISCARD_PADDING: u32 = 0x75A2;
const CUES: u32 = 0x1C53BB6B;
const CHAPTERS: u32 = 0x1043A770;
const TAGS: u32 = 0x1254C367;
const ATTACHMENTS: u32 = 0x1941A469;

/// Elements that sit directly in a Segment (or start a new stream): one of
/// these ends a Cluster of unknown size.
const TOP_LEVEL: [u32; 10] = [EBML, SEGMENT, SEEK_HEAD, INFO, TRACKS, CUES, CLUSTER, CHAPTERS, TAGS, ATTACHMENTS];

/// The largest element read whole (a block, Tracks): more is damage.
const MAX_ELEMENT: u64 = 256 << 20;

/// A frame waiting for the next one on its track to learn its duration.
struct Held {
    frame: ParsedFrame,
    data: Vec<u8>,
}

struct Cluster {
    /// Bytes of the Cluster's body still to come (None: unknown size).
    remaining: Option<u64>,
    timecode: Option<i64>,
}

pub struct Parser {
    /// An EBML header has been read; a Segment, Info and Tracks follow.
    header_seen: bool,
    in_segment: bool,
    timecode_scale: u64,
    /// Info's Duration, in timecode units.
    duration: Option<f64>,
    /// The tracks of the last initialization segment.
    tracks: Vec<TrackInfo>,
    have_init: bool,
    cluster: Option<Cluster>,
    /// Bytes of an ignored element still to skip.
    skip: u64,
    held: Vec<Held>,
    /// Each track's longest frame so far, for estimating the last ones.
    longest: Vec<(u64, Time)>,
}

/// Reads a variable-length integer: value (marker removed), length, and
/// whether it's the reserved "unknown" value. None if cut short; Err if the
/// first byte can't start one.
fn vint(data: &[u8]) -> Result<Option<(u64, usize, bool)>, &'static str> {
    let Some(&first) = data.first() else { return Ok(None) };
    if first == 0 {
        return Err("a WebM size is damaged");
    }
    let len = first.leading_zeros() as usize + 1;
    let Some(bytes) = data.get(..len) else { return Ok(None) };
    let mut value = (first as u64) & (0xFF >> len);
    for &b in &bytes[1..] {
        value = (value << 8) | b as u64;
    }
    let unknown = value == (1u64 << (7 * len)) - 1;
    Ok(Some((value, len, unknown)))
}

/// An element header: ID, header length, body size (None: unknown).
fn header(data: &[u8]) -> Result<Option<(u32, usize, Option<u64>)>, &'static str> {
    let Some(&first) = data.first() else { return Ok(None) };
    if first == 0 || first.leading_zeros() > 3 {
        return Err("a WebM element ID is damaged");
    }
    let id_len = first.leading_zeros() as usize + 1;
    let Some(id_bytes) = data.get(..id_len) else { return Ok(None) };
    let id = id_bytes.iter().fold(0u32, |v, &b| (v << 8) | b as u32);
    let Some((size, size_len, unknown)) = vint(&data[id_len..])? else { return Ok(None) };
    Ok(Some((id, id_len + size_len, if unknown { None } else { Some(size) })))
}

fn uint(body: &[u8]) -> u64 {
    body.iter().take(8).fold(0, |v, &b| (v << 8) | b as u64)
}

fn sint(body: &[u8]) -> i64 {
    if body.is_empty() {
        return 0;
    }
    let v = uint(body);
    let bits = 8 * body.len().min(8) as u32;
    if bits < 64 && v & (1 << (bits - 1)) != 0 { (v | (!0u64 << bits)) as i64 } else { v as i64 }
}

fn float(body: &[u8]) -> f64 {
    match body.len() {
        4 => f32::from_bits(uint(body) as u32) as f64,
        8 => f64::from_bits(uint(body)),
        _ => 0.0,
    }
}

fn string(body: &[u8]) -> String {
    String::from(core::str::from_utf8(body).unwrap_or("").trim_end_matches('\0'))
}

/// The children of an element's body, as (ID, body).
fn children(data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> + '_ {
    let mut pos = 0;
    core::iter::from_fn(move || {
        let (id, hlen, size) = header(data.get(pos..)?).ok()??;
        let start = pos + hlen;
        let end = match size {
            Some(s) => start.checked_add(s as usize)?.min(data.len()),
            None => data.len(),
        };
        pos = end;
        Some((id, data.get(start..end)?))
    })
}

impl Default for Parser {
    fn default() -> Self {
        Parser::new()
    }
}

impl Parser {
    pub fn new() -> Parser {
        Parser {
            header_seen: false,
            in_segment: false,
            timecode_scale: 1_000_000,
            duration: None,
            tracks: Vec::new(),
            have_init: false,
            cluster: None,
            skip: 0,
            held: Vec::new(),
            longest: Vec::new(),
        }
    }

    pub fn in_media_segment(&self) -> bool {
        self.cluster.is_some()
    }

    pub fn reset(&mut self) {
        self.cluster = None;
        self.skip = 0;
        self.held.clear();
    }

    pub fn flush(&mut self, out: &mut Output) {
        let held: Vec<Held> = core::mem::take(&mut self.held);
        for h in held {
            let mut frame = h.frame;
            frame.duration = self.estimate(frame.track);
            out.push_frame(frame, &h.data);
        }
    }

    pub fn parse(&mut self, input: &[u8], out: &mut Output) -> ParseResult {
        let mut pos = 0;
        loop {
            if self.skip > 0 {
                let n = self.skip.min((input.len() - pos) as u64);
                pos += n as usize;
                self.skip -= n;
                if self.skip > 0 {
                    return Ok(pos);
                }
            }
            if let Some(Cluster { remaining: Some(0), .. }) = self.cluster {
                self.end_cluster(out);
            }
            if pos == input.len() {
                return Ok(pos);
            }
            let Some((id, hlen, size)) = header(&input[pos..])? else { return Ok(pos) };
            if self.cluster.is_some() {
                if TOP_LEVEL.contains(&id) {
                    if self.cluster.as_ref().is_some_and(|c| c.remaining.is_some()) {
                        return Err("a WebM cluster is cut short");
                    }
                    self.end_cluster(out);
                    continue;
                }
                let size = size.ok_or("a WebM block has no size")?;
                let total = hlen as u64 + size;
                if let Some(Cluster { remaining: Some(r), .. }) = self.cluster
                    && total > r {
                        return Err("a WebM block runs past its cluster");
                    }
                match id {
                    TIMECODE | SIMPLE_BLOCK | BLOCK_GROUP => {
                        if size > MAX_ELEMENT {
                            return Err("a WebM block is too big");
                        }
                        let end = pos + total as usize;
                        if end > input.len() {
                            return Ok(pos);
                        }
                        let body = &input[pos + hlen..end];
                        match id {
                            TIMECODE => {
                                if let Some(c) = self.cluster.as_mut() {
                                    c.timecode = Some(uint(body) as i64);
                                }
                            }
                            SIMPLE_BLOCK => self.block(body, true, None, false, 0, out)?,
                            _ => {
                                let mut block = None;
                                let mut duration = None;
                                let mut referenced = false;
                                let mut padding = 0;
                                for (cid, value) in children(body) {
                                    match cid {
                                        BLOCK => block = Some(value),
                                        BLOCK_DURATION => duration = Some(uint(value)),
                                        REFERENCE_BLOCK => referenced = true,
                                        DISCARD_PADDING => padding = sint(value),
                                        _ => {}
                                    }
                                }
                                if let Some(b) = block {
                                    self.block(b, false, duration, !referenced, padding, out)?;
                                }
                            }
                        }
                        pos = end;
                    }
                    _ => {
                        // Void, CRC-32, Position, PrevSize, ... skipped.
                        pos += hlen;
                        self.skip = size;
                    }
                }
                if let Some(Cluster { remaining: Some(r), .. }) = self.cluster.as_mut() {
                    *r -= total;
                }
                continue;
            }
            // Top level: a stream starts with an EBML header.
            if !self.header_seen && id != EBML {
                return Err("it isn't a WebM stream");
            }
            match id {
                EBML | INFO | TRACKS => {
                    let size = size.ok_or("a WebM header has no size")?;
                    if size > MAX_ELEMENT {
                        return Err("a WebM header is too big");
                    }
                    let end = pos + hlen + size as usize;
                    if end > input.len() {
                        return Ok(pos);
                    }
                    let body = &input[pos + hlen..end];
                    match id {
                        EBML => {
                            let doc_type = children(body).find(|c| c.0 == DOC_TYPE).map(|c| string(c.1));
                            if !matches!(doc_type.as_deref(), Some("webm") | Some("matroska")) {
                                return Err("it isn't a WebM stream");
                            }
                            self.header_seen = true;
                            self.in_segment = false;
                            self.timecode_scale = 1_000_000;
                            self.duration = None;
                        }
                        INFO => {
                            if !self.in_segment {
                                return Err("WebM Info outside a Segment");
                            }
                            for (cid, value) in children(body) {
                                match cid {
                                    TIMECODE_SCALE => self.timecode_scale = uint(value).max(1),
                                    DURATION => self.duration = Some(float(value)),
                                    _ => {}
                                }
                            }
                        }
                        _ => {
                            if !self.in_segment {
                                return Err("WebM Tracks outside a Segment");
                            }
                            self.tracks = children(body).filter(|c| c.0 == TRACK_ENTRY).map(|c| track(c.1)).collect();
                            self.longest.clear();
                            self.have_init = true;
                            let duration = self.duration.filter(|d| *d > 0.0).map(|d| {
                                Time::from_secs_f64(d * self.timecode_scale as f64 / 1e9).unwrap_or(Time::INFINITY)
                            });
                            out.items.push(Item::Init(InitSegment {
                                container: Container::WebM,
                                duration,
                                tracks: self.tracks.clone(),
                            }));
                        }
                    }
                    pos = end;
                }
                SEGMENT => {
                    if !self.header_seen {
                        return Err("a WebM Segment without its EBML header");
                    }
                    self.in_segment = true;
                    pos += hlen;
                }
                CLUSTER => {
                    out.items.push(Item::MediaStart);
                    self.cluster = Some(Cluster { remaining: size, timecode: None });
                    pos += hlen;
                }
                _ => {
                    let size = size.ok_or("a WebM element of unknown size")?;
                    pos += hlen;
                    self.skip = size;
                }
            }
        }
    }

    fn end_cluster(&mut self, out: &mut Output) {
        self.flush(out);
        self.cluster = None;
        out.items.push(Item::MediaEnd);
    }

    fn track(&self, number: u64) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.id == number)
    }

    /// How long a frame plays when nothing says: the track's longest so far,
    /// its DefaultDuration, or a typical frame.
    fn estimate(&self, track: u64) -> Time {
        if let Some(&(_, d)) = self.longest.iter().find(|l| l.0 == track) {
            return d;
        }
        match self.track(track) {
            Some(t) if t.default_duration.is_some() => t.default_duration.unwrap(),
            Some(t) if t.kind == TrackKind::Audio => Time::ms(20),
            _ => Time::ms(33),
        }
    }

    fn note_duration(&mut self, track: u64, d: Time) {
        match self.longest.iter_mut().find(|l| l.0 == track) {
            Some(l) => {
                if d > l.1 {
                    l.1 = d;
                }
            }
            None => self.longest.push((track, d)),
        }
    }

    /// Hands out a frame whose duration is known, or holds it until the
    /// next frame on its track arrives; either way, first lets go of the
    /// frame held for that track.
    fn emit(&mut self, mut frame: ParsedFrame, data: &[u8], known: bool, out: &mut Output) {
        if let Some(i) = self.held.iter().position(|h| h.frame.track == frame.track) {
            let h = self.held.remove(i);
            let mut prev = h.frame;
            let gap = frame.dts - prev.dts;
            prev.duration = if gap > Time::ZERO { gap } else { self.estimate(prev.track) };
            self.note_duration(prev.track, prev.duration);
            out.push_frame(prev, &h.data);
        }
        if known {
            self.note_duration(frame.track, frame.duration);
            out.push_frame(frame, data);
        } else {
            frame.duration = Time::ZERO;
            self.held.push(Held { frame, data: Vec::from(data) });
        }
    }

    /// A (Simple)Block: track, 16-bit relative time, flags, then one frame
    /// or several laced together. A SimpleBlock's flags say whether it's a
    /// keyframe; a BlockGroup's Block is one if it references nothing.
    fn block(
        &mut self,
        b: &[u8],
        simple: bool,
        block_duration: Option<u64>,
        unreferenced: bool,
        padding: i64,
        out: &mut Output,
    ) -> Result<(), &'static str> {
        let (track_number, len, _) = vint(b)?.ok_or("a WebM block is damaged")?;
        let head = b.get(len..len + 3).ok_or("a WebM block is damaged")?;
        let relative = i16::from_be_bytes([head[0], head[1]]) as i64;
        let flags = head[2];
        let mut pos = len + 3;
        let cluster_time = self.cluster.as_ref().and_then(|c| c.timecode).ok_or("a WebM cluster has no timecode")?;
        let Some(info) = self.track(track_number) else {
            // A track the initialization segment didn't declare.
            return Err("a WebM block for an unknown track");
        };
        let (kind, codec, delay, default) = (info.kind, info.codec, info.codec_delay, info.default_duration);
        if !matches!(kind, TrackKind::Audio | TrackKind::Video) {
            return Ok(());
        }
        let scale = self.timecode_scale as i64;
        let time = Time((cluster_time + relative).saturating_mul(scale)) - delay;
        // Audio frames are all random access points; a SimpleBlock says so
        // for video in its flags.
        let key = kind == TrackKind::Audio || if simple { flags & 0x80 != 0 } else { unreferenced };
        let lacing = (flags >> 1) & 3;
        let mut sizes: Vec<usize> = Vec::new();
        if lacing != 0 {
            let count = *b.get(pos).ok_or("a WebM block is damaged")? as usize + 1;
            pos += 1;
            match lacing {
                1 => {
                    for _ in 0..count - 1 {
                        let mut size = 0usize;
                        loop {
                            let v = *b.get(pos).ok_or("a WebM block is damaged")?;
                            pos += 1;
                            size += v as usize;
                            if v != 255 {
                                break;
                            }
                        }
                        sizes.push(size);
                    }
                }
                3 => {
                    let (first, l, _) = vint(&b[pos..])?.ok_or("a WebM block is damaged")?;
                    pos += l;
                    let mut size = first as i64;
                    sizes.push(first as usize);
                    for _ in 1..count - 1 {
                        let (raw, l, _) = vint(&b[pos..])?.ok_or("a WebM block is damaged")?;
                        pos += l;
                        size += raw as i64 - ((1i64 << (7 * l - 1)) - 1);
                        if size < 0 {
                            return Err("a WebM block is damaged");
                        }
                        sizes.push(size as usize);
                    }
                }
                _ => {
                    let each = (b.len().saturating_sub(pos)) / count;
                    sizes.resize(count - 1, each);
                }
            }
            let used: usize = sizes.iter().sum();
            if pos + used > b.len() {
                return Err("a WebM block is damaged");
            }
            sizes.push(b.len() - pos - used);
        } else {
            sizes.push(b.len() - pos);
        }
        let count = sizes.len();
        let mut t = time;
        for (i, size) in sizes.into_iter().enumerate() {
            let data = &b[pos..pos + size];
            pos += size;
            let own = if codec == Codec::Opus { opus_packet_duration(data) } else { None };
            let duration = if let (Some(d), 1) = (block_duration, count) {
                Some(Time(d as i64 * scale))
            } else {
                own.or(default)
            };
            let frame = ParsedFrame {
                track: track_number,
                pts: t,
                dts: t,
                duration: duration.unwrap_or(Time::ZERO),
                key: key && (i == 0 || kind == TrackKind::Audio),
                discard_end: if i + 1 == count && padding > 0 { Time(padding) } else { Time::ZERO },
                description: 0,
                data: 0..0,
            };
            self.emit(frame, data, duration.is_some(), out);
            if let Some(d) = duration {
                t += d;
            } else if let Some(d) = default {
                t += d;
            }
        }
        Ok(())
    }
}

fn track(entry: &[u8]) -> TrackInfo {
    let mut t = TrackInfo::new(0, TrackKind::Other);
    t.channels = 1;
    t.language = String::from("eng");
    let mut compressed = false;
    for (id, value) in children(entry) {
        match id {
            TRACK_NUMBER => t.id = uint(value),
            TRACK_TYPE => {
                t.kind = match uint(value) {
                    1 => TrackKind::Video,
                    2 => TrackKind::Audio,
                    0x11 => TrackKind::Text,
                    _ => TrackKind::Other,
                }
            }
            CODEC_ID => t.codec_name = string(value),
            CODEC_PRIVATE => t.config = Vec::from(value),
            DEFAULT_DURATION => t.default_duration = Some(Time(uint(value) as i64)).filter(|d| d.0 > 0),
            CODEC_DELAY => t.codec_delay = Time(uint(value) as i64),
            SEEK_PRE_ROLL => t.seek_preroll = Time(uint(value) as i64),
            LANGUAGE => t.language = string(value),
            NAME => t.name = string(value),
            CONTENT_ENCODINGS => {
                for (_, encoding) in children(value).filter(|c| c.0 == CONTENT_ENCODING) {
                    if children(encoding).any(|c| c.0 == CONTENT_ENCRYPTION) {
                        t.encrypted = true;
                    } else {
                        compressed = true;
                    }
                }
            }
            VIDEO => {
                for (cid, v) in children(value) {
                    match cid {
                        PIXEL_WIDTH => t.width = uint(v) as u32,
                        PIXEL_HEIGHT => t.height = uint(v) as u32,
                        _ => {}
                    }
                }
            }
            AUDIO => {
                for (cid, v) in children(value) {
                    match cid {
                        SAMPLING_FREQUENCY => t.sample_rate = float(v) as u32,
                        CHANNELS => t.channels = uint(v) as u32,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    t.codec = match t.codec_name.as_str() {
        "V_VP9" if t.kind == TrackKind::Video => Codec::Vp9,
        "V_AV1" if t.kind == TrackKind::Video => Codec::Av1,
        "A_OPUS" if t.kind == TrackKind::Audio => Codec::Opus,
        _ => Codec::Unsupported,
    };
    if compressed {
        t.codec = Codec::Unsupported;
    }
    if t.codec == Codec::Opus && t.codec_delay == Time::ZERO
        && let Some(skip) = opushead_pre_skip(&t.config) {
            t.codec_delay = Time::from_ticks(skip as i64, 48_000);
        }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vints_and_ints() {
        assert_eq!(vint(&[0x81]).unwrap(), Some((1, 1, false)));
        assert_eq!(vint(&[0x40, 0x02]).unwrap(), Some((2, 2, false)));
        assert_eq!(vint(&[0xFF]).unwrap(), Some((127, 1, true)));
        assert_eq!(vint(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).unwrap().unwrap().2, true);
        assert_eq!(vint(&[0x40]).unwrap(), None);
        assert!(vint(&[0x00]).is_err());
        assert_eq!(sint(&[0xFF, 0xFE]), -2);
        assert_eq!(sint(&[0x7F]), 127);
    }
}
