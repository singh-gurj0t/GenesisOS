//! WebM, the Matroska subset the web uses for VP9/AV1 video and Opus/Vorbis
//! audio: reads the tracks and hands out each frame (a "block") in file order.
//!
//! Matroska is EBML: every element is an ID, a size and a body, IDs and sizes
//! being variable-length integers whose first byte's leading zeros give their
//! length. A file is an EBML header and a Segment holding Info (timing),
//! Tracks, Cues (an index for seeking) and Clusters of blocks.

use crate::Result;
use alloc::collections::VecDeque;
use alloc::string::String;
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

    /// Queues the frames of a (Simple)Block.
    fn block(&mut self, start: usize, end: usize, cluster_time: i64, keyframe: Option<bool>) {
        let data = self.data;
        let tracks = &self.tracks;
        let pending = &mut self.pending;
        let step = |track: u64| tracks.iter().find(|t| t.number == track).map_or(0, |t| t.default_duration_ns as i64);
        split_block(data, start, end, cluster_time, keyframe, self.timecode_scale, step, |track, time_ns, keyframe, from, to| {
            pending.push_back(Packet { track, time_ns, keyframe, data: &data[from..to] })
        });
    }
}

/// Splits a (Simple)Block at `data[start..end]` into its frames: track,
/// 16-bit relative time, flags, then the frame data, possibly several
/// frames laced together. Calls `out(track, time_ns, keyframe, from, to)`
/// for each frame (`data[from..to]`).
#[allow(clippy::too_many_arguments)]
fn split_block(
    data: &[u8],
    start: usize,
    end: usize,
    cluster_time: i64,
    keyframe: Option<bool>,
    timecode_scale: u64,
    step: impl Fn(u64) -> i64,
    mut out: impl FnMut(u64, i64, bool, usize, usize),
) {
    let Some((track, len, _)) = vint(data, start) else { return };
    let mut pos = start + len;
    let Some(header) = data.get(pos..pos + 3) else { return };
    let relative = i16::from_be_bytes([header[0], header[1]]) as i64;
    let flags = header[2];
    pos += 3;
    let time_ns = (cluster_time + relative).saturating_mul(timecode_scale as i64);
    let keyframe = keyframe.unwrap_or(flags & 0x80 != 0);
    let lacing = (flags >> 1) & 3;
    let step = step(track);
    if lacing == 0 {
        if pos <= end {
            out(track, time_ns, keyframe, pos, end);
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
        out(track, time_ns + step * i as i64, keyframe && i == 0, pos, pos + size);
        pos += size;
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

// ---- Streaming ----

const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;
const SEEK_HEAD: u32 = 0x114D9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;

/// A track, owning its strings (for [`WebMStream`], whose bytes come and go).
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub number: u64,
    pub kind: TrackKind,
    pub codec: String,
    pub codec_private: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub codec_delay_ns: u64,
    pub seek_preroll_ns: u64,
    pub default_duration_ns: u64,
    pub encoded: bool,
}

impl Track<'_> {
    pub fn to_info(&self) -> TrackInfo {
        TrackInfo {
            number: self.number,
            kind: self.kind,
            codec: String::from(self.codec),
            codec_private: self.codec_private.to_vec(),
            width: self.width,
            height: self.height,
            sample_rate: self.sample_rate,
            channels: self.channels,
            codec_delay_ns: self.codec_delay_ns,
            seek_preroll_ns: self.seek_preroll_ns,
            default_duration_ns: self.default_duration_ns,
            encoded: self.encoded,
        }
    }
}

/// A frame from a [`WebMStream`], with its own copy of the data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedPacket {
    pub track: u64,
    pub time_ns: i64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// An entry of the Cues: where in the file the Cluster holding a track's
/// frame at `time_ns` starts (a byte offset from the start of the file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cue {
    pub time_ns: i64,
    pub track: u64,
    pub offset: u64,
}

/// A Cluster the reader has passed: its time, where it starts, and
/// whether what follows it in the file (up to the next Cluster, or the
/// end) has been read too, so that nothing unseen lies between this one
/// and the next in [`WebMStream::clusters`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeenCluster {
    pub time_ns: i64,
    pub offset: u64,
    pub next_seen: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// Before the EBML header.
    Start,
    /// Looking for the Segment.
    BeforeSegment,
    /// In the Segment (and maybe a Cluster).
    Segment,
    /// Past the end of the Segment, or damaged.
    Done,
}

/// WebM read as it arrives: [`push`](WebMStream::push) the file's bytes in
/// order, in pieces of any size, and take frames out with
/// [`next_packet`](WebMStream::next_packet) as soon as whole blocks are in.
/// Segments and Clusters of unknown size (live streams) are fine. The
/// Cues, if the file has them where they're met, say where to
/// [`seek`](WebMStream::seek) to for a time.
pub struct WebMStream {
    /// Bytes from file offset `base` on.
    buf: Vec<u8>,
    base: u64,
    /// The next element to read.
    pos: u64,
    stage: Stage,
    segment_body: u64,
    segment_end: Option<u64>,
    /// In a Cluster: where it ends (None: unknown) and its timecode.
    cluster: Option<(Option<u64>, i64)>,
    /// Where the current Cluster's element starts (for `clusters`).
    cluster_starts: Vec<(i64, u64)>,
    pending: VecDeque<OwnedPacket>,
    pub tracks: Vec<TrackInfo>,
    /// Nanoseconds per timecode unit.
    pub timecode_scale: u64,
    pub duration_ns: Option<u64>,
    pub cues: Vec<Cue>,
    /// Where the Cues are (a file offset), if the SeekHead says and they
    /// haven't been read: files often put them at the end, to be fetched
    /// separately and given to [`read_cues_element`](WebMStream::read_cues_element).
    pub cues_offset: Option<u64>,
    /// The Clusters read so far, in file order (jumping about can leave
    /// gaps: see [`SeenCluster::next_seen`]).
    pub clusters: Vec<SeenCluster>,
    /// The Cluster before the current one in this run of reading (since
    /// the start or the last seek).
    previous_cluster: Option<u64>,
    /// Where the Segment's body starts.
    pub segment_start: u64,
    /// How many more bytes the next element needs (beyond what's here).
    need: usize,
    problem: Option<&'static str>,
    /// No more bytes are coming: elements cut short by the end are read
    /// as far as they go, as the whole-file reader does.
    eof: bool,
}

impl Default for WebMStream {
    fn default() -> Self {
        Self::new()
    }
}

/// What an element header at `data[pos..]` says, if it's all there:
/// (ID, body start, body end) relative to `data`.
type Header = Option<(u32, usize, Option<usize>)>;
fn header(data: &[u8], pos: usize) -> core::result::Result<Header, &'static str> {
    let Some(&first) = data.get(pos) else { return Ok(None) };
    if first == 0 || first.leading_zeros() > 3 {
        return Err("the WebM data is damaged");
    }
    let id_len = first.leading_zeros() as usize + 1;
    let Some(&size_first) = data.get(pos + id_len) else { return Ok(None) };
    if size_first == 0 {
        return Err("the WebM data is damaged");
    }
    let size_len = size_first.leading_zeros() as usize + 1;
    if data.len() < pos + id_len + size_len {
        return Ok(None);
    }
    Ok(element(data, pos))
}

impl WebMStream {
    pub fn new() -> WebMStream {
        WebMStream {
            buf: Vec::new(),
            base: 0,
            pos: 0,
            stage: Stage::Start,
            segment_body: 0,
            segment_end: None,
            cluster: None,
            cluster_starts: Vec::new(),
            pending: VecDeque::new(),
            tracks: Vec::new(),
            timecode_scale: 1_000_000,
            duration_ns: None,
            cues: Vec::new(),
            cues_offset: None,
            clusters: Vec::new(),
            previous_cluster: None,
            segment_start: 0,
            need: 1,
            problem: None,
            eof: false,
        }
    }

    /// Says no more bytes are coming (the end of the file).
    pub fn finish(&mut self) {
        self.eof = true;
    }

    /// Adds the next bytes of the file.
    pub fn push(&mut self, data: &[u8]) {
        // Drop what's been read, now and then.
        let used = (self.pos.saturating_sub(self.base) as usize).min(self.buf.len());
        if used > (1 << 20) && used * 2 > self.buf.len() {
            self.buf.drain(..used);
            self.base += used as u64;
        }
        self.buf.extend_from_slice(data);
    }

    /// The file offset the next pushed bytes should come from.
    pub fn wants_offset(&self) -> u64 {
        self.base + self.buf.len() as u64
    }

    /// How many more bytes are needed before the next element can be read.
    pub fn needs(&self) -> usize {
        self.need.max(1)
    }

    /// Bytes held that haven't been read into frames yet.
    pub fn buffered(&self) -> usize {
        self.buf.len().saturating_sub(self.pos.saturating_sub(self.base) as usize)
    }

    /// Whether the header (the tracks) has been read.
    pub fn ready(&self) -> bool {
        !self.tracks.is_empty() && self.stage != Stage::Start && self.stage != Stage::BeforeSegment
    }

    /// The reason reading stopped, if the data was damaged.
    pub fn problem(&self) -> Option<&'static str> {
        self.problem
    }

    /// Whether the Segment's end (of known size) has been reached.
    pub fn finished(&self) -> bool {
        self.stage == Stage::Done && self.pending.is_empty()
    }

    pub fn video_track(&self) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Video)
    }

    pub fn audio_track(&self) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Audio)
    }

    /// Where to fetch from to play `track` from `time_ns`: the last Cue for
    /// the track at or before that time (the first one if none is).
    pub fn cue_before(&self, track: u64, time_ns: i64) -> Option<Cue> {
        let ours: Vec<&Cue> = self.cues.iter().filter(|c| c.track == track).collect();
        let all: Vec<&Cue> = if ours.is_empty() { self.cues.iter().collect() } else { ours };
        all.iter().filter(|c| c.time_ns <= time_ns).max_by_key(|c| c.time_ns).or_else(|| all.iter().min_by_key(|c| c.time_ns)).map(|c| **c)
    }

    /// Restarts reading at file offset `offset`, which must be where an
    /// element of the Segment (a Cluster) starts; push bytes from there on.
    /// Keeps the tracks and Cues.
    pub fn seek(&mut self, offset: u64) {
        self.buf.clear();
        self.base = offset;
        self.pos = offset;
        self.cluster = None;
        self.previous_cluster = None;
        self.pending.clear();
        self.need = 1;
        self.eof = false;
        if self.stage == Stage::Done && self.problem.is_none() {
            self.stage = Stage::Segment;
        }
    }

    /// The next frame, if one is whole; `None` means more bytes are needed
    /// (see [`needs`](WebMStream::needs)) or the file is done.
    pub fn next_packet(&mut self) -> Option<OwnedPacket> {
        loop {
            if let Some(p) = self.pending.pop_front() {
                return Some(p);
            }
            match self.step() {
                Ok(true) => {}
                Ok(false) => return None,
                Err(problem) => {
                    self.problem = Some(problem);
                    self.stage = Stage::Done;
                    return None;
                }
            }
        }
    }

    /// Notes a Cluster reached (keeping the list in file order), and that
    /// the one before it in this run of reading leads straight to it.
    fn seen_cluster(&mut self, time_ns: i64, offset: u64) {
        let i = self.clusters.partition_point(|c| c.offset < offset);
        if self.clusters.get(i).is_none_or(|c| c.offset != offset) {
            self.clusters.insert(i, SeenCluster { time_ns, offset, next_seen: false });
        }
        if i > 0 && self.previous_cluster == Some(self.clusters[i - 1].offset) {
            self.clusters[i - 1].next_seen = true;
        }
        self.previous_cluster = Some(offset);
    }

    /// The end of the Segment was read: nothing follows the last Cluster.
    fn clusters_end(&mut self) {
        if let Some(at) = self.previous_cluster.take() {
            if let Some(c) = self.clusters.iter_mut().find(|c| c.offset == at) {
                c.next_seen = true;
            }
        }
    }

    /// Reads one element (or goes one level into one); false if it needs
    /// more bytes or there's nothing more.
    fn step(&mut self) -> core::result::Result<bool, &'static str> {
        if self.stage == Stage::Done {
            return Ok(false);
        }
        if self.pos < self.base {
            return Err("the WebM data is out of order");
        }
        let rel = (self.pos - self.base) as usize;
        if rel > self.buf.len() || (self.eof && rel == self.buf.len()) {
            if self.eof {
                self.stage = Stage::Done;
                self.clusters_end();
                return Ok(false);
            }
            // Skipping an element whose bytes haven't all come yet.
            self.need = rel - self.buf.len();
            return Ok(false);
        }
        if self.stage == Stage::Segment {
            if let Some(end) = self.segment_end {
                if self.pos >= end {
                    self.stage = Stage::Done;
                    self.clusters_end();
                    return Ok(false);
                }
            }
            if let Some((Some(end), _)) = self.cluster {
                if self.pos >= end {
                    self.cluster = None;
                    return Ok(true);
                }
            }
        }
        let Some((id, body, end)) = header(&self.buf, rel)? else {
            if self.eof {
                self.stage = Stage::Done;
            }
            self.need = 12;
            return Ok(false);
        };
        // An element ends no later than the Cluster and Segment it's in (as
        // the whole-file reader has it), nor, at the end of the data, than
        // the data.
        let base = self.base;
        let rel_of = |x: u64| x.saturating_sub(base) as usize;
        let mut end = end;
        if self.stage == Stage::Segment {
            if let (Some(e), Some(s)) = (end, self.segment_end) {
                end = Some(e.min(rel_of(s)));
            }
            if let (Some(e), Some((Some(c), _))) = (end, self.cluster) {
                end = Some(e.min(rel_of(c)));
            }
        }
        if self.eof {
            end = end.map(|e| e.min(self.buf.len()));
        }
        if self.eof && body > self.buf.len() {
            self.stage = Stage::Done;
            return Ok(false);
        }
        let base = self.base;
        let abs = |x: usize| base + x as u64;
        // The element's whole body, if it's here.
        let whole = end.filter(|&e| e <= self.buf.len()).map(|e| (body, e));
        if whole.is_none() {
            self.need = end.map_or(4096, |e| e - self.buf.len());
        }
        match self.stage {
            Stage::Start => {
                if id != EBML {
                    return Err("it isn't a WebM file");
                }
                let Some((_, e)) = whole else { return Ok(false) };
                self.pos = abs(e);
                self.stage = Stage::BeforeSegment;
            }
            Stage::BeforeSegment => {
                if id == SEGMENT {
                    self.segment_body = abs(body);
                    self.segment_start = abs(body);
                    self.segment_end = end.map(abs);
                    self.pos = abs(body);
                    self.stage = Stage::Segment;
                } else {
                    self.pos = abs(end.ok_or("the WebM data is damaged")?);
                }
            }
            Stage::Segment => {
                if let Some((cluster_end, timecode)) = self.cluster {
                    if cluster_end.is_none() && SEGMENT_CHILDREN.contains(&id) {
                        // A Cluster of unknown size ends where the next
                        // Segment-level element starts.
                        self.cluster = None;
                        return Ok(true);
                    }
                    match id {
                        TIMECODE | SIMPLE_BLOCK | BLOCK_GROUP => {
                            let Some((b, e)) = whole else { return Ok(false) };
                            match id {
                                TIMECODE => {
                                    let time = uint(&self.buf[b..e]) as i64;
                                    self.cluster = Some((cluster_end, time));
                                    // (The Cluster's header starts at most 12
                                    // bytes before its first child.)
                                    if let Some(&(_, at)) = self.cluster_starts.last() {
                                        self.seen_cluster(time.saturating_mul(self.timecode_scale as i64), at);
                                    }
                                }
                                SIMPLE_BLOCK => self.block(b, e, timecode, None),
                                _ => {
                                    let mut block = None;
                                    let mut referenced = false;
                                    for (id, value) in children(&self.buf, b, e) {
                                        match id {
                                            BLOCK => {
                                                let s = value.as_ptr() as usize - self.buf.as_ptr() as usize;
                                                block = Some((s, s + value.len()));
                                            }
                                            REFERENCE_BLOCK => referenced = true,
                                            _ => {}
                                        }
                                    }
                                    if let Some((s, t)) = block {
                                        self.block(s, t, timecode, Some(!referenced));
                                    }
                                }
                            }
                            self.pos = abs(e);
                        }
                        _ => self.pos = abs(end.ok_or("the WebM data is damaged")?),
                    }
                    return Ok(true);
                }
                match id {
                    CLUSTER => {
                        self.cluster = Some((end.map(abs), 0));
                        self.cluster_starts.clear();
                        self.cluster_starts.push((0, abs(rel)));
                        self.pos = abs(body);
                    }
                    SEEK_HEAD => {
                        let Some((b, e)) = whole else { return Ok(false) };
                        for (id, seek) in children(&self.buf, b, e) {
                            if id != SEEK {
                                continue;
                            }
                            let s = seek.as_ptr() as usize - self.buf.as_ptr() as usize;
                            let (mut target, mut position) = (0u32, None);
                            for (id, value) in children(&self.buf, s, s + seek.len()) {
                                match id {
                                    SEEK_ID => target = uint(value) as u32,
                                    SEEK_POSITION => position = Some(uint(value)),
                                    _ => {}
                                }
                            }
                            if let (CUES, Some(p)) = (target, position) {
                                if self.cues.is_empty() {
                                    self.cues_offset = Some(self.segment_body + p);
                                }
                            }
                        }
                        self.pos = abs(e);
                    }
                    INFO | TRACKS | CUES => {
                        let Some((b, e)) = whole else { return Ok(false) };
                        match id {
                            INFO => {
                                let mut duration = None;
                                for (id, value) in children(&self.buf, b, e) {
                                    match id {
                                        TIMECODE_SCALE => self.timecode_scale = uint(value).max(1),
                                        DURATION => duration = Some(float(value)),
                                        _ => {}
                                    }
                                }
                                if let Some(d) = duration.filter(|d| *d > 0.0) {
                                    self.duration_ns = Some((d * self.timecode_scale as f64) as u64);
                                }
                            }
                            TRACKS => {
                                self.tracks.clear();
                                for (id, entry) in children(&self.buf, b, e) {
                                    if id == TRACK_ENTRY {
                                        let start = entry.as_ptr() as usize - self.buf.as_ptr() as usize;
                                        self.tracks.push(track(&self.buf, start, start + entry.len()).to_info());
                                    }
                                }
                            }
                            _ => {
                                self.read_cues(b, e);
                                self.cues_offset = None;
                            }
                        }
                        self.pos = abs(e);
                    }
                    _ => self.pos = abs(end.ok_or("the WebM data is damaged")?),
                }
            }
            Stage::Done => return Ok(false),
        }
        Ok(true)
    }

    /// Reads a Cues element fetched on its own (`data` starting at its
    /// header, as far as it goes). Returns whether it was whole.
    pub fn read_cues_element(&mut self, data: &[u8]) -> bool {
        let Ok(Some((id, body, Some(end)))) = header(data, 0) else { return false };
        if id != CUES || end > data.len() {
            return false;
        }
        // (read_cues works on the buffer: borrow it for a moment.)
        let saved = core::mem::replace(&mut self.buf, data.to_vec());
        self.read_cues(body, end);
        self.buf = saved;
        self.cues_offset = None;
        true
    }

    /// The first Cluster that starts in `data` (bytes from anywhere in the
    /// file, for finding a moment in a file without Cues): where it starts
    /// in `data`, and its time (by this file's TimecodeScale). A Cluster is
    /// recognised by its ID, a size, and its Timecode (after a CRC-32 or
    /// Void, if there is one), all whole in `data`.
    pub fn find_cluster(&self, data: &[u8]) -> Option<(usize, i64)> {
        const CRC32: u32 = 0xBF;
        const VOID: u32 = 0xEC;
        let mut i = 0;
        while i + 4 <= data.len() {
            if data[i..i + 4] == [0x1F, 0x43, 0xB6, 0x75] {
                if let Some((CLUSTER, body, _)) = element(data, i) {
                    let mut pos = body;
                    for _ in 0..3 {
                        let Some((id, b, Some(e))) = element(data, pos) else { break };
                        if e > data.len() {
                            break;
                        }
                        if id == TIMECODE {
                            if e - b <= 8 {
                                return Some((i, (uint(&data[b..e]) as i64).saturating_mul(self.timecode_scale as i64)));
                            }
                            break;
                        }
                        if id != CRC32 && id != VOID {
                            break;
                        }
                        pos = e;
                    }
                }
            }
            i += 1;
        }
        None
    }

    /// How long the element starting `data` is, header and all, once its
    /// header is in.
    pub fn element_length(data: &[u8]) -> Option<usize> {
        match header(data, 0) {
            Ok(Some((_, _, Some(end)))) => Some(end),
            _ => None,
        }
    }

    fn read_cues(&mut self, start: usize, end: usize) {
        let mut cues = Vec::new();
        for (id, point) in children(&self.buf, start, end) {
            if id != CUE_POINT {
                continue;
            }
            let p = point.as_ptr() as usize - self.buf.as_ptr() as usize;
            let mut time = 0i64;
            let mut positions = Vec::new();
            for (id, value) in children(&self.buf, p, p + point.len()) {
                match id {
                    CUE_TIME => time = uint(value) as i64,
                    CUE_TRACK_POSITIONS => {
                        let v = value.as_ptr() as usize - self.buf.as_ptr() as usize;
                        let (mut track, mut cluster) = (0, None);
                        for (id, x) in children(&self.buf, v, v + value.len()) {
                            match id {
                                CUE_TRACK => track = uint(x),
                                CUE_CLUSTER_POSITION => cluster = Some(uint(x)),
                                _ => {}
                            }
                        }
                        if let Some(c) = cluster {
                            positions.push((track, c));
                        }
                    }
                    _ => {}
                }
            }
            for (track, cluster) in positions {
                cues.push(Cue { time_ns: time.saturating_mul(self.timecode_scale as i64), track, offset: self.segment_body + cluster });
            }
        }
        cues.sort_by_key(|c| (c.track, c.time_ns));
        self.cues = cues;
    }

    fn block(&mut self, start: usize, end: usize, cluster_time: i64, keyframe: Option<bool>) {
        let buf = &self.buf;
        let tracks = &self.tracks;
        let pending = &mut self.pending;
        let step = |track: u64| tracks.iter().find(|t| t.number == track).map_or(0, |t| t.default_duration_ns as i64);
        split_block(buf, start, end, cluster_time, keyframe, self.timecode_scale, step, |track, time_ns, keyframe, from, to| {
            pending.push_back(OwnedPacket { track, time_ns, keyframe, data: buf[from..to].to_vec() })
        });
    }
}
