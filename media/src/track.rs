//! Track buffers: the coded frames a SourceBuffer holds for one track.
//!
//! Frames are kept in groups of pictures (GOPs): a random access point and
//! the frames after it in decode order that depend on it. That's the shape
//! MSE's removals have: taking out a frame takes out everything after it
//! up to the next random access point, which here is cutting its GOP short.
//! GOPs are in decode order, so playback reads them front to back.
//!
//! Frames' bytes live in shared blocks ([`Bytes`]): one block per batch of
//! frames parsed, not one allocation per frame.

use crate::parser::{TrackInfo, TrackKind};
use crate::time::{Time, TimeRanges};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// A frame's bytes: a slice of a shared block.
#[derive(Clone)]
pub struct Bytes {
    block: Arc<Vec<u8>>,
    start: u32,
    len: u32,
}

impl Bytes {
    pub fn new(block: Arc<Vec<u8>>, start: usize, len: usize) -> Bytes {
        Bytes { block, start: start as u32, len: len as u32 }
    }
}

impl core::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.block[self.start as usize..(self.start + self.len) as usize]
    }
}

impl core::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Bytes({})", self.len)
    }
}

/// A coded frame in a track buffer, on the presentation timeline (after
/// timestampOffset and the append window).
#[derive(Clone, Debug)]
pub struct Frame {
    pub pts: Time,
    pub dts: Time,
    pub duration: Time,
    pub key: bool,
    /// Sound at the start and end to drop after decoding (the append
    /// window cut the frame, or the container said so).
    pub trim_start: Time,
    pub trim_end: Time,
    /// Which of the track buffer's configurations decodes it.
    pub config: u32,
    pub data: Bytes,
    /// Sound only: the frame before it, which the append window dropped.
    /// Decode it first and throw its output away, so the decoder has
    /// settled by this frame's first sample (as Chrome's preroll buffer).
    pub preroll: Option<Bytes>,
}

impl Frame {
    pub fn end(&self) -> Time {
        self.pts + self.duration
    }
}

#[derive(Clone, Debug)]
pub struct Gop {
    /// Never reused, so a reader can tell its GOP is gone.
    pub serial: u64,
    pub frames: Vec<Frame>,
    min_pts: Time,
    max_end: Time,
}

impl Gop {
    fn update(&mut self) {
        self.min_pts = self.frames.iter().map(|f| f.pts).min().unwrap_or(Time::ZERO);
        self.max_end = self.frames.iter().map(|f| f.end()).max().unwrap_or(Time::ZERO);
    }

    pub fn start_dts(&self) -> Time {
        self.frames.first().map_or(Time::ZERO, |f| f.dts)
    }

    /// The random access point's presentation time.
    pub fn rap_pts(&self) -> Time {
        self.frames.first().map_or(Time::ZERO, |f| f.pts)
    }
}

/// Where a reader is in a track buffer: the frame it read last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub serial: u64,
    pub index: usize,
    pub dts: Time,
}

pub struct TrackBuffer {
    pub id: u64,
    pub kind: TrackKind,
    /// The track's decoder configurations, one per initialization segment
    /// (or sample description) that changed it.
    pub configs: Vec<Arc<TrackInfo>>,
    pub(crate) config: u32,
    gops: Vec<Gop>,
    next_serial: u64,
    /// The GOP frames are being appended to.
    current: Option<u64>,
    // MSE's per-track state.
    pub(crate) last_dts: Option<Time>,
    pub(crate) last_duration: Option<Time>,
    pub(crate) highest_end: Option<Time>,
    pub(crate) need_rap: bool,
    /// Sound dropped just before the append window (its end, its bytes),
    /// waiting to be the next frame's preroll.
    pub(crate) preroll: Option<(Time, Bytes)>,
    bytes: usize,
    longest: Time,
    /// The latest presentation time held (None: no frames).
    max_pts: Option<Time>,
    ranges: TimeRanges,
    dirty: bool,
    /// Enabled (audio) or selected (video) on the media element.
    pub enabled: bool,
}

impl TrackBuffer {
    pub fn new(info: TrackInfo) -> TrackBuffer {
        TrackBuffer {
            id: info.id,
            kind: info.kind,
            configs: alloc::vec![Arc::new(info)],
            config: 0,
            gops: Vec::new(),
            next_serial: 1,
            current: None,
            last_dts: None,
            last_duration: None,
            highest_end: None,
            need_rap: true,
            bytes: 0,
            longest: Time::ZERO,
            max_pts: None,
            ranges: TimeRanges::new(),
            dirty: false,
            enabled: false,
            preroll: None,
        }
    }

    /// The configuration frames appended from now on use.
    pub fn info(&self) -> &TrackInfo {
        &self.configs[self.config as usize]
    }

    /// Takes a new initialization segment's description of the track;
    /// returns its configuration's index.
    pub(crate) fn set_info(&mut self, info: TrackInfo) -> u32 {
        let same = {
            let cur = self.info();
            cur.codec == info.codec
                && cur.config == info.config
                && cur.width == info.width
                && cur.height == info.height
                && cur.sample_rate == info.sample_rate
                && cur.channels == info.channels
        };
        if !same {
            self.configs.push(Arc::new(info));
            self.config = (self.configs.len() - 1) as u32;
        }
        self.config
    }

    pub fn gops(&self) -> &[Gop] {
        &self.gops
    }

    pub fn frame_count(&self) -> usize {
        self.gops.iter().map(|g| g.frames.len()).sum()
    }

    /// Bytes of frame data held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// MSE's "track buffer ranges": where frames cover the presentation
    /// timeline. Gaps shorter than the track's longest frame don't count
    /// (rounding in containers leaves slivers between frames).
    pub fn ranges(&self) -> &TimeRanges {
        debug_assert!(!self.dirty, "ranges read before update");
        &self.ranges
    }

    pub(crate) fn update_ranges(&mut self) {
        if !self.dirty {
            return;
        }
        let mut spans: Vec<(Time, Time)> = self.gops.iter().flat_map(|g| g.frames.iter().map(|f| (f.pts, f.end()))).collect();
        spans.sort_unstable();
        let mut r = TimeRanges::new();
        let gap = self.longest.min(Time::SECOND);
        for (s, e) in spans {
            r.push_sorted(s, e, gap);
        }
        self.ranges = r;
        self.dirty = false;
    }

    /// The latest presentation time of any frame held.
    pub fn highest_pts(&self) -> Option<Time> {
        self.max_pts
    }

    fn recount_max_pts(&mut self) {
        self.max_pts = self.gops.iter().flat_map(|g| g.frames.iter().map(|f| f.pts)).max();
    }

    /// The frame whose presentation interval holds `t`, if any.
    pub(crate) fn frame_at(&self, t: Time) -> Option<(usize, usize)> {
        for (gi, g) in self.gops.iter().enumerate() {
            if t < g.min_pts || t >= g.max_end {
                continue;
            }
            if let Some(fi) = g.frames.iter().position(|f| f.pts <= t && t < f.end()) {
                return Some((gi, fi));
            }
        }
        None
    }

    pub(crate) fn frame(&self, at: (usize, usize)) -> &Frame {
        &self.gops[at.0].frames[at.1]
    }

    /// Adds a frame after those already appended: a random access point
    /// starts a GOP of its own. False if a frame that needs earlier ones has
    /// lost them (its GOP was removed); the caller drops it.
    pub(crate) fn push(&mut self, frame: Frame) -> bool {
        let len = frame.data.len();
        if frame.duration > self.longest {
            self.longest = frame.duration;
        }
        let pts = frame.pts;
        if frame.key {
            let serial = self.next_serial;
            self.next_serial += 1;
            let at = self.gops.partition_point(|g| g.start_dts() <= frame.dts);
            let mut gop = Gop { serial, frames: alloc::vec![frame], min_pts: Time::ZERO, max_end: Time::ZERO };
            gop.update();
            self.gops.insert(at, gop);
            self.current = Some(serial);
        } else {
            let Some(serial) = self.current else { return false };
            let Some(g) = self.gops.iter_mut().rev().find(|g| g.serial == serial) else {
                self.current = None;
                return false;
            };
            if frame.pts < g.min_pts {
                g.min_pts = frame.pts;
            }
            if frame.end() > g.max_end {
                g.max_end = frame.end();
            }
            g.frames.push(frame);
        }
        self.bytes += len;
        self.dirty = true;
        if self.max_pts.is_none_or(|m| pts > m) {
            self.max_pts = Some(pts);
        }
        true
    }

    /// Removes the frames whose presentation time is in `[start, end)`,
    /// and with each, the frames after it in its GOP (they depend on it).
    /// Returns the removed frames' decode times.
    pub(crate) fn remove_pts(&mut self, start: Time, end: Time) -> Vec<Time> {
        let mut removed = Vec::new();
        // Appending after everything held (the usual case) removes nothing.
        if end <= start || self.max_pts.is_none_or(|m| m < start) {
            return removed;
        }
        let mut gi = 0;
        while gi < self.gops.len() {
            let g = &mut self.gops[gi];
            if g.max_end < start || g.min_pts >= end {
                gi += 1;
                continue;
            }
            match g.frames.iter().position(|f| f.pts >= start && f.pts < end) {
                None => gi += 1,
                Some(cut) => {
                    for f in g.frames.drain(cut..) {
                        self.bytes -= f.data.len();
                        removed.push(f.dts);
                    }
                    if g.frames.is_empty() {
                        let serial = g.serial;
                        self.gops.remove(gi);
                        if self.current == Some(serial) {
                            self.current = None;
                        }
                    } else {
                        g.update();
                        gi += 1;
                    }
                }
            }
        }
        if !removed.is_empty() {
            self.dirty = true;
            self.recount_max_pts();
        }
        removed
    }

    /// Removes one frame (and the rest of its GOP).
    pub(crate) fn remove_from(&mut self, at: (usize, usize)) {
        let g = &mut self.gops[at.0];
        for f in g.frames.drain(at.1..) {
            self.bytes -= f.data.len();
        }
        if g.frames.is_empty() {
            let serial = g.serial;
            self.gops.remove(at.0);
            if self.current == Some(serial) {
                self.current = None;
            }
        } else {
            g.update();
        }
        self.dirty = true;
        self.recount_max_pts();
    }

    /// The earliest random access point at or after `t`.
    pub fn next_rap_at_or_after(&self, t: Time) -> Option<Time> {
        self.gops.iter().map(|g| g.rap_pts()).filter(|&p| p >= t).min()
    }

    /// GOP spans (RAP time, end), in decode order: what eviction picks from.
    pub(crate) fn gop_spans(&self) -> Vec<(Time, Time, usize)> {
        self.gops.iter().map(|g| (g.min_pts, g.max_end, g.frames.iter().map(|f| f.data.len()).sum())).collect()
    }

    /// Where to start decoding to show time `t`: the last random access
    /// point at or before it in a GOP that reaches `t` or continues to it.
    /// The cursor is just before that GOP's first frame.
    pub fn seek(&self, t: Time) -> Option<Cursor> {
        let mut best: Option<&Gop> = None;
        for g in &self.gops {
            if g.rap_pts() <= t && best.is_none_or(|b| g.rap_pts() >= b.rap_pts()) {
                best = Some(g);
            }
        }
        let g = best?;
        // The time must be covered: by this GOP or ones after it without a
        // gap (the ranges say).
        if !self.ranges.contains(t) && g.max_end <= t {
            return None;
        }
        Some(Cursor { serial: g.serial, index: usize::MAX, dts: g.start_dts() - Time(1) })
    }

    /// The frame to decode after `cursor`, in decode order. If the frames
    /// the cursor was reading have been removed or replaced, decoding picks
    /// up at the next random access point.
    pub fn next(&self, cursor: Cursor) -> Option<(Cursor, &Frame)> {
        if let Some(gi) = self.gops.iter().position(|g| g.serial == cursor.serial) {
            let g = &self.gops[gi];
            let next = if cursor.index == usize::MAX { 0 } else { cursor.index + 1 };
            if let Some(f) = g.frames.get(next) {
                return Some((Cursor { serial: g.serial, index: next, dts: f.dts }, f));
            }
            let g = self.gops.get(gi + 1)?;
            return Some((Cursor { serial: g.serial, index: 0, dts: g.start_dts() }, &g.frames[0]));
        }
        let g = self.gops.iter().find(|g| g.start_dts() > cursor.dts)?;
        Some((Cursor { serial: g.serial, index: 0, dts: g.start_dts() }, &g.frames[0]))
    }
}
