//! Where the video's frames and sound come from.
//!
//! A WebM is streamed: read through the streaming WebM reader a few
//! seconds ahead of what's playing, from the web as it arrives (with
//! `genesis::net::Stream`, a range at a time) or from a file on the drive
//! a piece at a time, so a video can be far bigger than memory. Jumping
//! elsewhere reads on from the Cluster that holds that moment (found in
//! the Cues, read from the end of the file if that's where they are, or by
//! a quick search of the Clusters' times if the file has none). Anything
//! else (IVF, say) is read whole, and its frames are places in it.
//!
//! Either way the player sees two tracks of packets, video and audio,
//! numbered in order; numbers keep counting up after a jump, so an old
//! number never means a new packet.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis::net::Stream;
use genesis_video::ivf::Ivf;
use genesis_video::webm::{WebM, WebMStream};

use crate::decoder::Codec;

/// Where a streamed video comes from.
#[derive(Clone)]
enum Origin {
    Web(String),
    Drive(String),
}

/// A video's bytes, from some point on.
enum Feed {
    Web(Stream),
    Drive(genesis::File),
}

impl Feed {
    fn read(&mut self, buffer: &mut [u8]) -> genesis::Result<usize> {
        match self {
            Feed::Web(stream) => stream.read(buffer),
            Feed::Drive(file) => file.read(buffer),
        }
    }

    /// What's arrived (waiting up to `wait_ms`), or None if nothing has.
    fn read_timeout(&mut self, buffer: &mut [u8], wait_ms: u64) -> genesis::Result<Option<usize>> {
        match self {
            Feed::Web(stream) => stream.read_timeout(buffer, wait_ms),
            Feed::Drive(file) => file.read(buffer).map(Some),
        }
    }

    /// Whether it can be read from anywhere in the file (a server that
    /// sends ranges; a file always can).
    fn ranges(&self) -> bool {
        match self {
            Feed::Web(stream) => stream.status() == 206,
            Feed::Drive(_) => true,
        }
    }

    fn total(&self) -> Option<u64> {
        match self {
            Feed::Web(stream) => stream.total_length(),
            Feed::Drive(file) => file.size().ok(),
        }
    }
}

/// The most a file read whole may be.
const MAX_WHOLE: usize = 64 << 20;
/// How far ahead (in media time) a stream is read.
const AHEAD_NS: i64 = 12_000_000_000;
/// How much is read from the network in one go before the player gets a
/// turn again.
const READ_BUDGET: usize = 1 << 20;

/// A frame (or a packet of sound).
pub struct Pkt {
    pub time_ns: i64,
    pub key: bool,
    body: Body,
}

enum Body {
    /// Bytes `start..end` of the whole file.
    Range(usize, usize),
    Owned(Vec<u8>),
}

/// Packets in order, each with a number.
pub struct Track {
    items: VecDeque<Pkt>,
    /// The number of `items[0]`.
    first: u64,
    /// No more packets are coming.
    pub done: bool,
}

impl Track {
    fn new() -> Track {
        Track { items: VecDeque::new(), first: 0, done: false }
    }

    fn push(&mut self, p: Pkt) {
        self.items.push_back(p);
    }

    pub fn get(&self, n: u64) -> Option<&Pkt> {
        n.checked_sub(self.first).and_then(|i| self.items.get(i as usize))
    }

    /// The first packet's number.
    pub fn start(&self) -> u64 {
        self.first
    }

    /// One past the last packet's number.
    pub fn end(&self) -> u64 {
        self.first + self.items.len() as u64
    }

    /// Forgets the packets before number `n`.
    fn forget_before(&mut self, n: u64) {
        while self.first < n && self.items.pop_front().is_some() {
            self.first += 1;
        }
    }

    /// Empties it (after a jump); numbering goes on.
    fn restart(&mut self) {
        self.first += self.items.len() as u64;
        self.items.clear();
        self.done = false;
    }

    /// The last packet at or before `time_ns`.
    pub fn last_at_or_before(&self, time_ns: i64) -> Option<u64> {
        self.items.iter().rposition(|p| p.time_ns <= time_ns).map(|i| self.first + i as u64)
    }

    /// The media time from this packet to the last one held.
    fn span_from(&self, n: u64) -> i64 {
        match (self.get(n.max(self.first)), self.items.back()) {
            (Some(a), Some(b)) => b.time_ns - a.time_ns,
            _ => 0,
        }
    }
}

/// The sound's setup, if the file has Opus sound.
pub struct AudioSetup {
    pub codec_private: Vec<u8>,
    pub codec_delay_ns: u64,
    pub seek_preroll_ns: u64,
}

pub struct Media {
    pub video: Track,
    /// The video's codec, and its CodecPrivate (AV1's av1C; empty for VP9
    /// and IVF).
    pub video_codec: Codec,
    pub video_private: Vec<u8>,
    pub audio: Track,
    pub audio_setup: Option<AudioSetup>,
    /// How long it lasts (0 if unknown).
    pub duration_ns: i64,
    source: Source,
}

enum Source {
    Whole(Vec<u8>),
    Streamed(Box<Streamed>),
}

struct Streamed {
    origin: Origin,
    /// The server sends ranges (so jumping works).
    ranges: bool,
    total: Option<u64>,
    stream: Option<Feed>,
    reader: WebMStream,
    piece: Vec<u8>,
    video_track: u64,
    audio_track: Option<u64>,
    /// What went wrong reading, for the player to show.
    problem: Option<String>,
}

impl Media {
    /// Opens a file on the drive, or a web address (http:// or https://).
    pub fn open(name: &str) -> Result<Media, String> {
        if name.starts_with("http://") || name.starts_with("https://") {
            return Media::open_streamed(Origin::Web(name.to_string()));
        }
        let mut start = [0u8; 4];
        let mut file = genesis::File::open(name).map_err(|e| e.message().to_string())?;
        if file.read_full(&mut start).ok() == Some(4) && start == [0x1A, 0x45, 0xDF, 0xA3] {
            return Media::open_streamed(Origin::Drive(name.to_string()));
        }
        drop(file);
        let data = genesis::read_file(name).map_err(|e| e.message().to_string())?;
        if data.len() > MAX_WHOLE {
            return Err("it's too big to read whole, and it isn't WebM".into());
        }
        Media::whole(data)
    }

    /// Whether frames come from the network.
    pub fn streamed(&self) -> bool {
        matches!(self.source, Source::Streamed(_))
    }

    /// A packet's bytes.
    pub fn bytes<'a>(&'a self, p: &'a Pkt) -> &'a [u8] {
        match (&p.body, &self.source) {
            (Body::Range(s, e), Source::Whole(data)) => &data[*s..*e],
            (Body::Owned(v), _) => v,
            _ => &[],
        }
    }

    /// A reason the stream stopped, if it did.
    pub fn problem(&self) -> Option<&str> {
        match &self.source {
            Source::Streamed(s) => s.problem.as_deref(),
            _ => None,
        }
    }

    fn whole(data: Vec<u8>) -> Result<Media, String> {
        let mut media = Media {
            video: Track::new(),
            video_codec: Codec::Vp9,
            video_private: Vec::new(),
            audio: Track::new(),
            audio_setup: None,
            duration_ns: 0,
            source: Source::Whole(Vec::new()),
        };
        let base = data.as_ptr() as usize;
        let at = |d: &[u8]| d.as_ptr() as usize - base;
        if data.starts_with(b"DKIF") {
            let ivf = Ivf::new(&data)?;
            let codec = Codec::from_ivf(&ivf.fourcc).ok_or("only VP9 and AV1 video are supported")?;
            media.video_codec = codec;
            let (num, den) = (ivf.timebase_num.max(1) as i64, ivf.timebase_den.max(1) as i64);
            for f in ivf {
                let key = match codec {
                    Codec::Vp9 => f.data.first().is_some_and(|b| b & 0x04 == 0 && b & 0x08 == 0),
                    Codec::Av1 => genesis_av1::is_keyframe(f.data),
                };
                let time_ns = f.timestamp as i64 * num * 1_000_000_000 / den;
                media.video.push(Pkt { time_ns, key, body: Body::Range(at(f.data), at(f.data) + f.data.len()) });
            }
        } else {
            let mut webm = WebM::new(&data)?;
            let track = webm.video_track().ok_or("there's no video in it")?.clone();
            media.video_codec = video_codec(&track.codec)?;
            media.video_private = track.codec_private.to_vec();
            let audio = webm.audio_track().filter(|t| t.codec == "A_OPUS").cloned();
            media.audio_setup = audio.as_ref().map(|a| AudioSetup {
                codec_private: a.codec_private.to_vec(),
                codec_delay_ns: a.codec_delay_ns,
                seek_preroll_ns: a.seek_preroll_ns,
            });
            while let Some(p) = webm.next_packet() {
                let body = Body::Range(at(p.data), at(p.data) + p.data.len());
                if p.track == track.number {
                    media.video.push(Pkt { time_ns: p.time_ns, key: p.keyframe, body });
                } else if audio.as_ref().is_some_and(|a| a.number == p.track) {
                    media.audio.push(Pkt { time_ns: p.time_ns, key: true, body });
                }
            }
            media.duration_ns = webm.duration_ns.unwrap_or(0) as i64;
        }
        if media.video.items.is_empty() {
            return Err("there are no video frames in it".into());
        }
        let n = media.video.items.len();
        let last = media.video.items[n - 1].time_ns;
        let step = if n > 1 { (last - media.video.items[0].time_ns) / (n as i64 - 1) } else { 33_000_000 };
        media.duration_ns = media.duration_ns.max(last + step);
        media.video.done = true;
        media.audio.done = true;
        media.source = Source::Whole(data);
        Ok(media)
    }

    fn open_streamed(origin: Origin) -> Result<Media, String> {
        let (origin, mut stream) = open_range(&origin, 0, None)?;
        let ranges = stream.ranges();
        let total = stream.total();
        let mut piece = vec![0u8; 256 * 1024];
        // The first bytes say what it is.
        let mut start = Vec::new();
        while start.len() < 4 {
            let n = stream.read(&mut piece).map_err(|e| e.message().to_string())?;
            if n == 0 {
                break;
            }
            start.extend_from_slice(&piece[..n]);
        }
        if !start.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            // Not WebM (IVF, say): read it all.
            let mut data = start;
            while data.len() <= MAX_WHOLE {
                let n = stream.read(&mut piece).map_err(|e| e.message().to_string())?;
                if n == 0 {
                    return Media::whole(data);
                }
                data.extend_from_slice(&piece[..n]);
            }
            return Err("it's too big to read whole, and it isn't WebM".into());
        }
        let mut reader = WebMStream::new();
        reader.push(&start);
        // Read up to the first frame.
        let mut early = Vec::new();
        loop {
            while let Some(p) = reader.next_packet() {
                early.push(p);
            }
            if let Some(problem) = reader.problem() {
                return Err(problem.into());
            }
            if reader.ready() && !early.is_empty() {
                break;
            }
            let n = stream.read(&mut piece).map_err(|e| e.message().to_string())?;
            if n == 0 {
                reader.finish();
                while let Some(p) = reader.next_packet() {
                    early.push(p);
                }
                break;
            }
            reader.push(&piece[..n]);
        }
        let video = reader.video_track().ok_or("there's no video in it")?.clone();
        let video_codec = video_codec(&video.codec)?;
        let audio = reader.audio_track().filter(|t| t.codec == "A_OPUS").cloned();
        // The Cues, if they're further on (at the end, usually).
        if ranges && reader.cues.is_empty() {
            if let Some(at) = reader.cues_offset {
                if let Ok(cues) = fetch_element(&origin, at) {
                    reader.read_cues_element(&cues);
                }
            }
        }
        let mut media = Media {
            video: Track::new(),
            video_codec,
            video_private: video.codec_private.clone(),
            audio: Track::new(),
            audio_setup: audio.as_ref().map(|a| AudioSetup {
                codec_private: a.codec_private.clone(),
                codec_delay_ns: a.codec_delay_ns,
                seek_preroll_ns: a.seek_preroll_ns,
            }),
            duration_ns: reader.duration_ns.unwrap_or(0) as i64,
            source: Source::Whole(Vec::new()),
        };
        let streamed = Streamed {
            origin,
            ranges,
            total,
            stream: Some(stream),
            reader,
            piece,
            video_track: video.number,
            audio_track: audio.map(|a| a.number),
            problem: None,
        };
        for p in early {
            streamed.route(&mut media.video, &mut media.audio, p);
        }
        media.source = Source::Streamed(Box::new(streamed));
        Ok(media)
    }

    /// Reads what has arrived (never waiting), as far as a little ahead of
    /// the video packet `next`. Forgets what's been played (keeping a few
    /// seconds of sound before `audio_next`, for pausing and going on).
    pub fn pump(&mut self, next: u64, audio_next: u64) {
        let Source::Streamed(s) = &mut self.source else { return };
        self.video.forget_before(next);
        self.audio.forget_before(audio_next.saturating_sub(250));
        s.read(&mut self.video, &mut self.audio, next, 0);
    }

    /// Waits until video packet `n` is here (or the video ends); false if
    /// it never will be.
    pub fn wait_for(&mut self, n: u64) -> bool {
        loop {
            if self.video.get(n).is_some() {
                return true;
            }
            if self.video.done {
                return false;
            }
            let Source::Streamed(s) = &mut self.source else { return false };
            if s.problem.is_some() {
                return false;
            }
            s.read(&mut self.video, &mut self.audio, n, 100);
        }
    }

    /// Gets ready to play from `target_ns`: returns the video packet to
    /// decode from (a keyframe at or before it).
    pub fn seek(&mut self, target_ns: i64) -> Result<u64, String> {
        // The sound starts decoding its pre-roll before the target, so a
        // jump fetches from the Cluster that holds that.
        let preroll_ns = self.audio_setup.as_ref().map_or(0, |a| if a.seek_preroll_ns > 0 { a.seek_preroll_ns } else { 80_000_000 }) as i64;
        match &mut self.source {
            Source::Whole(_) => {
                let target = self.video.last_at_or_before(target_ns).unwrap_or(self.video.start());
                let mut n = target;
                while n > self.video.start() && !self.video.get(n).is_some_and(|p| p.key) {
                    n -= 1;
                }
                Ok(n)
            }
            Source::Streamed(s) => {
                // Already here (a little way back or ahead)? Then no need to
                // fetch again.
                if let Some(target) = self.video.last_at_or_before(target_ns) {
                    if let Some(key) = (self.video.start()..=target).rev().find(|&n| self.video.get(n).is_some_and(|p| p.key)) {
                        if self.video.span_from(target) > 0 || self.video.done {
                            return Ok(key);
                        }
                    }
                }
                if !s.ranges {
                    return Err("this server can't send part of a file, so the video can't jump".into());
                }
                let offset = s.cluster_before((target_ns - preroll_ns).max(0))?;
                s.jump(offset)?;
                self.video.restart();
                self.audio.restart();
                // Decode from the first keyframe that comes (a Cluster
                // usually starts with one, but needn't).
                loop {
                    if let Some(i) = self.video.items.iter().position(|p| p.key) {
                        let key = self.video.first + i as u64;
                        self.video.forget_before(key);
                        return Ok(key);
                    }
                    if self.video.done {
                        return Err(s.problem.clone().unwrap_or_else(|| "there's no keyframe after that point".into()));
                    }
                    let end = self.video.end();
                    s.read(&mut self.video, &mut self.audio, end, 100);
                }
            }
        }
    }

    /// How far ahead the stream has been read, as media time (for the
    /// progress bar).
    pub fn buffered_until(&self) -> Option<i64> {
        match &self.source {
            Source::Streamed(_) => self.video.items.back().map(|p| p.time_ns),
            _ => None,
        }
    }
}

/// The codec of a WebM video track, if Genesis plays it.
fn video_codec(codec: &str) -> Result<Codec, String> {
    Codec::from_webm(codec).ok_or_else(|| "only VP9 and AV1 video are supported".into())
}

impl Streamed {
    fn route(&self, video: &mut Track, audio: &mut Track, p: genesis_video::webm::OwnedPacket) {
        if p.track == self.video_track {
            video.push(Pkt { time_ns: p.time_ns, key: p.keyframe, body: Body::Owned(p.data) });
        } else if Some(p.track) == self.audio_track {
            audio.push(Pkt { time_ns: p.time_ns, key: true, body: Body::Owned(p.data) });
        }
    }

    /// Reads what's there (waiting up to `wait_ms` for something), until the
    /// video is far enough past packet `next` or a megabyte has been read.
    fn read(&mut self, video: &mut Track, audio: &mut Track, next: u64, wait_ms: u64) {
        let mut budget = READ_BUDGET;
        let mut wait = wait_ms;
        while budget > 0 && !video.done && video.span_from(next) < AHEAD_NS {
            let Some(stream) = self.stream.as_mut() else { return };
            let n = match stream.read_timeout(&mut self.piece, wait) {
                Ok(None) => return,
                Ok(Some(n)) => n,
                Err(e) => {
                    self.problem = Some(format!("the download stopped: {}", e.message()));
                    video.done = true;
                    audio.done = true;
                    return;
                }
            };
            wait = 0;
            if n == 0 {
                self.reader.finish();
            } else {
                self.reader.push(&self.piece[..n]);
                budget = budget.saturating_sub(n);
            }
            while let Some(p) = self.reader.next_packet() {
                self.route(video, audio, p);
            }
            if let Some(problem) = self.reader.problem() {
                self.problem = Some(problem.to_string());
            }
            if n == 0 || self.reader.finished() || self.problem.is_some() {
                self.stream = None;
                video.done = true;
                audio.done = true;
                return;
            }
        }
    }

    /// Reads on from file offset `offset` (the start of a Cluster).
    fn jump(&mut self, offset: u64) -> Result<(), String> {
        self.stream = None;
        let (_, stream) = open_range(&self.origin, offset, None)?;
        if !stream.ranges() {
            return Err("the server sent the whole file rather than part of it".into());
        }
        self.stream = Some(stream);
        self.reader.seek(offset);
        self.problem = None;
        Ok(())
    }

    /// Where the Cluster holding `target_ns` starts: from the Cues, or the
    /// Clusters seen so far, or by looking.
    fn cluster_before(&mut self, target_ns: i64) -> Result<u64, String> {
        if let Some(cue) = self.reader.cue_before(self.video_track, target_ns) {
            return Ok(cue.offset);
        }
        // The last Cluster seen that starts at or before the target is the
        // one, if what follows it has been read too (no gap after it).
        let seen = &self.reader.clusters;
        let i = seen.partition_point(|c| c.time_ns <= target_ns);
        let before = i.checked_sub(1).map(|i| seen[i]);
        let after = seen.get(i).copied();
        if let Some(c) = before.filter(|c| c.next_seen) {
            return Ok(c.offset);
        }
        // Otherwise search the gap after it (to the next Cluster seen, or
        // the end) by the Clusters' times.
        let mut best = before.map(|c| c.offset);
        let mut lo = best.map_or(self.reader.segment_start, |at| at + 1);
        let mut hi = match after {
            Some(c) => c.offset,
            None => self.total.ok_or("the server didn't say how big the file is")?,
        };
        for _ in 0..14 {
            if lo >= hi {
                break;
            }
            let mid = lo + (hi - lo) / 2;
            match self.probe(mid) {
                Some((time, at)) if time <= target_ns => {
                    best = Some(at);
                    lo = at + 1;
                }
                _ => hi = mid,
            }
        }
        // (Before the first Cluster: the first.)
        best.or(after.map(|c| c.offset)).ok_or_else(|| "couldn't find that point in the file".into())
    }

    /// The first Cluster at or after `offset`: its time and where it
    /// starts. Reads until it finds one, up to 4 MB (a Cluster of 4K video
    /// can be megabytes long).
    fn probe(&self, offset: u64) -> Option<(i64, u64)> {
        const LOOK: u64 = 4 << 20;
        let (_, mut stream) = open_range(&self.origin, offset, Some(offset + LOOK - 1)).ok()?;
        let mut data = Vec::new();
        let mut piece = vec![0u8; 64 * 1024];
        while data.len() < LOOK as usize {
            let n = stream.read(&mut piece).ok()?;
            if n == 0 {
                break;
            }
            // Look through what's new, and a little before it (for a
            // Cluster's header cut in two).
            let from = data.len().saturating_sub(64);
            data.extend_from_slice(&piece[..n]);
            if let Some((at, time)) = self.reader.find_cluster(&data[from..]) {
                return Some((time, offset + (from + at) as u64));
            }
        }
        None
    }
}

/// Opens the video from byte `start` on (to `end`, inclusive, if given:
/// a server may send no more), following redirects; returns where it ended
/// up.
fn open_range(origin: &Origin, start: u64, end: Option<u64>) -> Result<(Origin, Feed), String> {
    let mut url = match origin {
        Origin::Web(url) => url.to_string(),
        Origin::Drive(path) => {
            let mut file = genesis::File::open(path).map_err(|e| e.message().to_string())?;
            file.seek(start).map_err(|e| e.message().to_string())?;
            return Ok((origin.clone(), Feed::Drive(file)));
        }
    };
    for _ in 0..5 {
        let stream = Stream::range(&url, start, end).map_err(|e| e.message().to_string())?;
        match stream.status() {
            200 | 206 => return Ok((Origin::Web(url), Feed::Web(stream))),
            301 | 302 | 303 | 307 | 308 => {
                let location = stream.header("location").ok_or("the server redirected without saying where")?.to_string();
                url = if location.starts_with("http://") || location.starts_with("https://") {
                    location
                } else {
                    // A path on the same server.
                    let host_end = url.find("://").map_or(0, |s| s + 3);
                    let path_at = url[host_end..].find('/').map_or(url.len(), |p| host_end + p);
                    format!("{}{}", &url[..path_at], if location.starts_with('/') { location } else { format!("/{location}") })
                };
            }
            status => return Err(format!("the server said {status}")),
        }
    }
    Err("too many redirects".into())
}

/// The EBML element at file offset `at`, whole.
fn fetch_element(origin: &Origin, at: u64) -> Result<Vec<u8>, String> {
    let (_, mut stream) = open_range(origin, at, None)?;
    let mut data = Vec::new();
    let mut piece = vec![0u8; 64 * 1024];
    loop {
        if let Some(len) = WebMStream::element_length(&data) {
            if data.len() >= len {
                data.truncate(len);
                return Ok(data);
            }
        }
        if data.len() > 16 << 20 {
            return Err("the Cues are too big".into());
        }
        let n = stream.read(&mut piece).map_err(|e| e.message().to_string())?;
        if n == 0 {
            return Ok(data);
        }
        data.extend_from_slice(&piece[..n]);
    }
}
