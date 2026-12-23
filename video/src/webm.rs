//! WebM, the Matroska subset the web uses for VP9/AV1 video and Opus/Vorbis
//! audio: reads the tracks and hands out each frame (a "block") in file order.
//!
//! Matroska is EBML: every element is an ID, a size and a body, IDs and sizes
//! being variable-length integers whose first byte's leading zeros give their
//! length. A file is an EBML header and a Segment holding Info (timing),
//! Tracks, Cues (an index for seeking) and Clusters of blocks.

use crate::Result;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const EBML: u32 = 0x1A45DFA3;
const SEGMENT: u32 = 0x18538067;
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
const CONTENT_ENCODINGS: u32 = 0x6D80;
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
const REFERENCE_BLOCK: u32 = 0xFB;
const CUES: u32 = 0x1C53BB6B;

/// Elements that sit directly in a Segment: one of these ends a Cluster of
/// unknown size.
const SEGMENT_CHILDREN: [u32; 9] =
    [0x114D9B74, INFO, TRACKS, CUES, CLUSTER, 0x1043A770, 0x1254C367, 0x1941A469, 0xEC];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Other,
}

#[derive(Clone, Debug)]
pub struct Track<'a> {
    pub number: u64,
    pub kind: TrackKind,
    /// "V_VP9", "V_AV1", "A_OPUS", "A_VORBIS"...
    pub codec: &'a str,
    pub codec_private: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    /// Audio to drop at the start (Opus's pre-skip), in nanoseconds.
    pub codec_delay_ns: u64,
    pub seek_preroll_ns: u64,
    pub default_duration_ns: u64,
    /// The track's frames are compressed or encrypted (not supported).
    pub encoded: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub track: u64,
    /// Presentation time in nanoseconds.
    pub time_ns: i64,
    pub keyframe: bool,
    pub data: &'a [u8],
}

pub struct WebM<'a> {
    data: &'a [u8],
    pub tracks: Vec<Track<'a>>,
    /// Nanoseconds per timecode unit (1 ms unless the file says otherwise).
    pub timecode_scale: u64,
    pub duration_ns: Option<u64>,
    segment_end: usize,
    pos: usize,
    in_cluster: Option<(usize, i64)>,
    pending: VecDeque<Packet<'a>>,
}

/// Reads a variable-length integer: its value (marker bit removed), its
/// length, and whether it's the "unknown" value (all value bits set).
fn vint(data: &[u8], pos: usize) -> Option<(u64, usize, bool)> {
    let first = *data.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    let bytes = data.get(pos..pos + len)?;
    let mut value = (first as u64) & ((1u64 << (8 - len)) - 1);
    for &b in &bytes[1..] {
        value = (value << 8) | b as u64;
    }
    let unknown = value == (1u64 << (7 * len)) - 1;
    Some((value, len, unknown))
}

/// An element header: ID, where its body starts and ends (None: unknown
/// size), and the header's length.
fn element(data: &[u8], pos: usize) -> Option<(u32, usize, Option<usize>)> {
    let first = *data.get(pos)?;
    if first == 0 || first.leading_zeros() > 3 {
        return None;
    }
    let id_len = first.leading_zeros() as usize + 1;
    let mut id = 0u32;
    for &b in data.get(pos..pos + id_len)? {
        id = (id << 8) | b as u32;
    }
    let (size, size_len, unknown) = vint(data, pos + id_len)?;
    let body = pos + id_len + size_len;
    let end = if unknown { None } else { Some(body.checked_add(size as usize)?) };
    Some((id, body, end))
}

fn uint(body: &[u8]) -> u64 {
    body.iter().take(8).fold(0, |v, &b| (v << 8) | b as u64)
}

fn float(body: &[u8]) -> f64 {
    match body.len() {
        4 => f32::from_bits(uint(body) as u32) as f64,
        8 => f64::from_bits(uint(body)),
        _ => 0.0,
    }
}

/// The children of the element whose body is `data[start..end]`.
fn children(data: &[u8], start: usize, end: usize) -> impl Iterator<Item = (u32, &[u8])> + '_ {
    let mut pos = start;
    core::iter::from_fn(move || {
        if pos >= end {
            return None;
        }
        let (id, body, body_end) = element(data, pos)?;
        let body_end = body_end.unwrap_or(end).min(end);
        pos = body_end;
        Some((id, data.get(body..body_end)?))
    })
}

impl<'a> WebM<'a> {
    pub fn new(data: &'a [u8]) -> Result<WebM<'a>> {
        let (id, _, end) = element(data, 0).ok_or("it isn't a WebM file")?;
        if id != EBML {
            return Err("it isn't a WebM file");
        }
        let mut pos = end.ok_or("the WebM header is damaged")?;
        // Find the Segment.
        let (segment_body, segment_end) = loop {
            let (id, body, end) = element(data, pos).ok_or("the WebM file has no segment")?;
            if id == SEGMENT {
                break (body, end.unwrap_or(data.len()).min(data.len()));
            }
            pos = end.ok_or("the WebM file is damaged")?;
        };
        let mut file = WebM {
            data,
            tracks: Vec::new(),
            timecode_scale: 1_000_000,
            duration_ns: None,
            segment_end,
            pos: segment_body,
            in_cluster: None,
            pending: VecDeque::new(),
        };
        // Read the Segment's header elements up to the first Cluster.
        let mut duration = None;
        let mut pos = segment_body;
        while pos < segment_end {
            let Some((id, body, end)) = element(data, pos) else { break };
            if id == CLUSTER {
                file.pos = pos;
                break;
            }
            let end = end.ok_or("the WebM file is damaged")?.min(segment_end);
            match id {
                INFO => {
                    for (id, value) in children(data, body, end) {
                        match id {
                            TIMECODE_SCALE => file.timecode_scale = uint(value).max(1),
                            DURATION => duration = Some(float(value)),
                            _ => {}
                        }
                    }
                }
                TRACKS => {
                    for (id, entry) in children(data, body, end) {
                        if id == TRACK_ENTRY {
                            let start = entry.as_ptr() as usize - data.as_ptr() as usize;
                            file.tracks.push(track(data, start, start + entry.len()));
                        }
                    }
                }
                _ => {}
            }
            pos = end;
            file.pos = pos;
        }
        if let Some(d) = duration {
            if d > 0.0 {
                file.duration_ns = Some((d * file.timecode_scale as f64) as u64);
            }
        }
        if file.tracks.is_empty() {
            return Err("the WebM file has no tracks");
        }
        Ok(file)
    }

    pub fn video_track(&self) -> Option<&Track<'a>> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Video)
    }

    pub fn audio_track(&self) -> Option<&Track<'a>> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Audio)
    }

    /// The next frame of any track, in file order.
    pub fn next_packet(&mut self) -> Option<Packet<'a>> {
        loop {
            if let Some(p) = self.pending.pop_front() {
                return Some(p);
            }
            if let Some((cluster_end, timecode)) = self.in_cluster {
                if self.pos >= cluster_end {
                    self.in_cluster = None;
                    continue;
                }
                let (id, body, end) = element(self.data, self.pos)?;
                if SEGMENT_CHILDREN.contains(&id) {
                    // A Cluster of unknown size ends where the next one starts.
                    self.in_cluster = None;
                    continue;
                }
                let end = end?.min(cluster_end);
                self.pos = end;
                match id {
                    TIMECODE => {
                        self.in_cluster = Some((cluster_end, uint(&self.data[body..end]) as i64));
                    }
                    SIMPLE_BLOCK => self.block(body, end, timecode, None),
                    BLOCK_GROUP => {
                        let mut block = None;
                        let mut referenced = false;
                        for (id, value) in children(self.data, body, end) {
                            match id {
                                BLOCK => block = Some(value),
                                REFERENCE_BLOCK => referenced = true,
                                _ => {}
                            }
                        }
                        if let Some(b) = block {
                            let start = b.as_ptr() as usize - self.data.as_ptr() as usize;
                            self.block(start, start + b.len(), timecode, Some(!referenced));
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if self.pos >= self.segment_end {
                return None;
            }
            let (id, body, end) = element(self.data, self.pos)?;
            if id == CLUSTER {
                let end = end.unwrap_or(self.segment_end).min(self.segment_end);
                self.in_cluster = Some((end, 0));
                self.pos = body;
            } else {
                self.pos = end?;
            }
        }
    }

    /// Queues the frames of a (Simple)Block: track, 16-bit relative time,
    /// flags, then the frame data, possibly several frames laced together.
    fn block(&mut self, start: usize, end: usize, cluster_time: i64, keyframe: Option<bool>) {
        let data = self.data;
        let Some((track, len, _)) = vint(data, start) else { return };
        let mut pos = start + len;
        let Some(header) = data.get(pos..pos + 3) else { return };
        let relative = i16::from_be_bytes([header[0], header[1]]) as i64;
        let flags = header[2];
        pos += 3;
        let time_ns = (cluster_time + relative).saturating_mul(self.timecode_scale as i64);
        let keyframe = keyframe.unwrap_or(flags & 0x80 != 0);
        let lacing = (flags >> 1) & 3;
        let step = self.tracks.iter().find(|t| t.number == track).map_or(0, |t| t.default_duration_ns as i64);
        if lacing == 0 {
            if pos <= end {
                self.pending.push_back(Packet { track, time_ns, keyframe, data: &data[pos..end] });
            }
            return;
        }
        let Some(&count) = data.get(pos) else { return };
        let count = count as usize + 1;
        pos += 1;
        let mut sizes = Vec::with_capacity(count);
        match lacing {
            1 => {
                // Xiph: each size is a run of 255s and a final smaller byte.
                for _ in 0..count - 1 {
                    let mut size = 0usize;
                    loop {
                        let Some(&b) = data.get(pos) else { return };
                        pos += 1;
                        size += b as usize;
                        if b != 255 {
                            break;
                        }
                    }
                    sizes.push(size);
                }
            }
            3 => {
                // EBML: the first size, then signed differences.
                let Some((first, len, _)) = vint(data, pos) else { return };
                pos += len;
                let mut size = first as i64;
                sizes.push(first as usize);
                for _ in 1..count - 1 {
                    let Some((raw, len, _)) = vint(data, pos) else { return };
                    pos += len;
                    size += raw as i64 - ((1i64 << (7 * len - 1)) - 1);
                    if size < 0 {
                        return;
                    }
                    sizes.push(size as usize);
                }
            }
            _ => {
                // Fixed: equal sizes.
                let each = end.saturating_sub(pos) / count;
                sizes.resize(count - 1, each);
            }
        }
        let used: usize = sizes.iter().sum();
        if pos + used > end {
            return;
        }
        sizes.push(end - pos - used);
        for (i, size) in sizes.into_iter().enumerate() {
            let frame = &data[pos..pos + size];
            pos += size;
            self.pending.push_back(Packet {
                track,
                time_ns: time_ns + step * i as i64,
                keyframe: keyframe && i == 0,
                data: frame,
            });
        }
    }
}

fn track(data: &[u8], start: usize, end: usize) -> Track<'_> {
    let mut t = Track {
        number: 0,
        kind: TrackKind::Other,
        codec: "",
        codec_private: &[],
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 1,
        codec_delay_ns: 0,
        seek_preroll_ns: 0,
        default_duration_ns: 0,
        encoded: false,
    };
    for (id, value) in children(data, start, end) {
        match id {
            TRACK_NUMBER => t.number = uint(value),
            TRACK_TYPE => {
                t.kind = match uint(value) {
                    1 => TrackKind::Video,
                    2 => TrackKind::Audio,
                    _ => TrackKind::Other,
                }
            }
            CODEC_ID => t.codec = core::str::from_utf8(value).unwrap_or("").trim_end_matches('\0'),
            CODEC_PRIVATE => t.codec_private = value,
            DEFAULT_DURATION => t.default_duration_ns = uint(value),
            CODEC_DELAY => t.codec_delay_ns = uint(value),
            SEEK_PRE_ROLL => t.seek_preroll_ns = uint(value),
            CONTENT_ENCODINGS => t.encoded = true,
            VIDEO => {
                let s = value.as_ptr() as usize - data.as_ptr() as usize;
                for (id, v) in children(data, s, s + value.len()) {
                    match id {
                        PIXEL_WIDTH => t.width = uint(v) as u32,
                        PIXEL_HEIGHT => t.height = uint(v) as u32,
                        _ => {}
                    }
                }
            }
            AUDIO => {
                let s = value.as_ptr() as usize - data.as_ptr() as usize;
                for (id, v) in children(data, s, s + value.len()) {
                    match id {
                        SAMPLING_FREQUENCY => t.sample_rate = float(v) as u32,
                        CHANNELS => t.channels = uint(v) as u32,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    t
}
