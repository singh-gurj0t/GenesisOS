//! Media Source Extensions: `MediaSource` and `SourceBuffer`, following the
//! W3C spec's algorithms by name — prepare append, the buffer append and
//! segment parser loop, the initialization segment received algorithm, the
//! coded frame processing algorithm, range removal and coded frame removal,
//! eviction, reset parser state, end of stream, and the duration change
//! algorithm.
//!
//! Where the spec leaves it to the browser, this does what Chrome does:
//! audio frames that straddle the append window's start or end are trimmed
//! rather than dropped (that's how Opus's pre-skip and gapless audio come
//! out right), the sound frame just before the window is kept as the next
//! one's preroll, SourceBuffers hold up to 150 MB of video or 12 MB of audio
//! before evicting, and only audio and video tracks are buffered.

use crate::codecs::{self, Codec, Container, ContentType};
use crate::element::{ElementKind, MediaErrorCode, ReadyState, Resource};
use crate::parser::{InitSegment, Item, Output, ParsedFrame, Parser, TrackKind};
use crate::time::{duration_secs, Duration, Time, TimeRanges};
use crate::track::{Bytes, Frame, TrackBuffer};
use crate::{BufferId, DomError, ElementId, Event, Job, Media, Result, SourceId, Target};
use alloc::sync::Arc;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceState {
    Closed,
    Open,
    Ended,
}

impl SourceState {
    pub fn name(self) -> &'static str {
        match self {
            SourceState::Closed => "closed",
            SourceState::Open => "open",
            SourceState::Ended => "ended",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendMode {
    Segments,
    Sequence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndOfStreamError {
    Network,
    Decode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppendState {
    WaitingForSegment,
    ParsingInitSegment,
    ParsingMediaSegment,
}

pub(crate) struct MediaSource {
    pub state: SourceState,
    pub duration: Duration,
    pub element: Option<ElementId>,
    pub buffers: Vec<BufferId>,
    pub active: Vec<BufferId>,
    pub live_seekable: Option<(Time, Time)>,
    /// Ours, for an element playing a URL: fires no events.
    pub hidden: bool,
}

pub(crate) struct SourceBuffer {
    pub source: SourceId,
    pub removed: bool,
    pub hidden: bool,
    content: ContentType,
    allowed: Option<Vec<Codec>>,
    pub mode: AppendMode,
    pub updating: bool,
    /// The append or removal running (so `abort()` can stop it).
    op: Option<u64>,
    pub timestamp_offset: Time,
    pub append_window_start: Time,
    pub append_window_end: Time,
    generate_timestamps: bool,
    group_start: Option<Time>,
    group_end: Time,
    input: Vec<u8>,
    parser: Parser,
    append_state: AppendState,
    first_init_received: bool,
    pending_change_type: bool,
    buffer_full: bool,
    pub tracks: Vec<TrackBuffer>,
}

impl SourceBuffer {
    fn budget(&self, media: &Media) -> usize {
        if self.tracks.iter().any(|t| t.kind == TrackKind::Video) || (!self.content.audio_only && self.tracks.is_empty()) {
            media.config.video_budget
        } else {
            media.config.audio_budget
        }
    }

    fn bytes(&self) -> usize {
        self.tracks.iter().map(|t| t.bytes()).sum()
    }

    fn highest_end(&self) -> Option<Time> {
        self.tracks.iter().filter_map(|t| t.ranges().last_end()).max()
    }

    /// MSE's `SourceBuffer.buffered`: the tracks' ranges intersected, the
    /// last one stretched to the end once the stream has ended.
    fn buffered(&self, ended: bool) -> TimeRanges {
        let Some(highest) = self.highest_end() else { return TimeRanges::new() };
        let mut out = TimeRanges::single(Time::ZERO.min(self.lowest_start()), highest);
        for t in &self.tracks {
            let mut r = t.ranges().clone();
            if ended {
                r.extend_last(highest);
            }
            out = out.intersection(&r);
        }
        out
    }

    fn lowest_start(&self) -> Time {
        self.tracks.iter().filter_map(|t| t.ranges().first_start()).min().unwrap_or(Time::ZERO)
    }
}

impl Media {
    // ---- MediaSource ----

    /// `new MediaSource()`.
    pub fn create_source(&mut self) -> SourceId {
        self.sources.push(Some(MediaSource {
            state: SourceState::Closed,
            duration: None,
            element: None,
            buffers: Vec::new(),
            active: Vec::new(),
            live_seekable: None,
            hidden: false,
        }));
        SourceId(self.sources.len() as u32 - 1)
    }

    /// A MediaSource of our own, already open, for an element playing a
    /// URL: one SourceBuffer, fed straight from the fetch.
    pub(crate) fn create_hidden_source(&mut self, el: ElementId, container: Container) -> SourceId {
        let s = self.create_source();
        let src = self.src_mut(s);
        src.hidden = true;
        src.state = SourceState::Open;
        src.element = Some(el);
        let t = match container {
            Container::WebM => "video/webm",
            Container::Mp4 => "video/mp4",
        };
        let b = self.add_source_buffer(s, t).expect("our own SourceBuffer");
        self.buf_mut(b).hidden = true;
        s
    }

    /// Bytes for a hidden source's SourceBuffer: appended and parsed now.
    pub(crate) fn feed_source(&mut self, s: SourceId, data: &[u8]) {
        let b = self.src(s).buffers[0];
        if self.buf(b).updating {
            self.process();
        }
        // Make room the way prepare append would; a full buffer waits.
        self.evict(b, data.len());
        let sb = self.buf_mut(b);
        sb.input.extend_from_slice(data);
        sb.updating = true;
        let op = self.op();
        self.buf_mut(b).op = Some(op);
        self.jobs.push_back(Job::Append(b, op));
        self.process();
    }

    pub(crate) fn destroy_source(&mut self, s: SourceId) {
        for b in core::mem::take(&mut self.src_mut(s).buffers) {
            self.buffers[b.0 as usize] = None;
        }
        self.sources[s.0 as usize] = None;
    }

    /// The MediaSource is gone (collected): drops its buffers.
    pub fn drop_source(&mut self, s: SourceId) {
        if self.src(s).element.is_none() {
            self.destroy_source(s);
        }
    }

    /// Whether a MediaSource is still there.
    pub fn has_source(&self, s: SourceId) -> bool {
        self.sources.get(s.0 as usize).is_some_and(|x| x.is_some())
    }

    /// `mediaSource.readyState`.
    pub fn source_state(&self, s: SourceId) -> SourceState {
        self.src(s).state
    }

    /// `mediaSource.duration` in seconds (NaN when closed or unknown).
    pub fn source_duration(&self, s: SourceId) -> f64 {
        let src = self.src(s);
        if src.state == SourceState::Closed { f64::NAN } else { duration_secs(src.duration) }
    }

    /// `mediaSource.sourceBuffers`.
    pub fn source_buffers(&self, s: SourceId) -> Vec<BufferId> {
        self.src(s).buffers.clone()
    }

    /// `mediaSource.activeSourceBuffers`.
    pub fn active_source_buffers(&self, s: SourceId) -> Vec<BufferId> {
        self.src(s).active.clone()
    }

    /// Setting `mediaSource.duration`.
    pub fn set_source_duration(&mut self, s: SourceId, seconds: f64) -> Result<()> {
        if seconds.is_nan() || seconds < 0.0 {
            return Err(DomError::Type);
        }
        if self.src(s).state != SourceState::Open {
            return Err(DomError::InvalidState);
        }
        if self.src(s).buffers.iter().any(|&b| self.buf(b).updating) {
            return Err(DomError::InvalidState);
        }
        self.duration_change(s, Time::from_secs_f64(seconds))
    }

    /// The duration change algorithm.
    fn duration_change(&mut self, s: SourceId, new: Duration) -> Result<()> {
        if self.src(s).duration == new {
            return Ok(());
        }
        let buffers = self.src(s).buffers.clone();
        let highest_pts = buffers.iter().flat_map(|&b| self.buf(b).tracks.iter().filter_map(|t| t.highest_pts())).max();
        if let (Some(n), Some(h)) = (new, highest_pts)
            && n < h {
                return Err(DomError::InvalidState);
            }
        let highest_end = buffers.iter().filter_map(|&b| self.buf(b).highest_end()).max();
        let mut new = new;
        if let (Some(n), Some(h)) = (new, highest_end)
            && n < h {
                new = Some(h);
            }
        self.src_mut(s).duration = new;
        if let Some(el) = self.src(s).element {
            self.set_element_duration(el, new);
        }
        Ok(())
    }

    /// `addSourceBuffer(type)`.
    pub fn add_source_buffer(&mut self, s: SourceId, content_type: &str) -> Result<BufferId> {
        if content_type.trim().is_empty() {
            return Err(DomError::Type);
        }
        if !codecs::is_type_supported(content_type, &self.support) {
            return Err(DomError::NotSupported);
        }
        let content = codecs::parse(content_type).ok_or(DomError::NotSupported)?;
        if self.src(s).buffers.len() >= 8 {
            return Err(DomError::QuotaExceeded);
        }
        if self.src(s).state != SourceState::Open {
            return Err(DomError::InvalidState);
        }
        let allowed = codecs::allowed(&content, &self.support);
        let sb = SourceBuffer {
            source: s,
            removed: false,
            hidden: false,
            parser: Parser::new(content.container),
            content,
            allowed,
            // Both formats here carry timestamps.
            mode: AppendMode::Segments,
            updating: false,
            op: None,
            timestamp_offset: Time::ZERO,
            append_window_start: Time::ZERO,
            append_window_end: Time::INFINITY,
            generate_timestamps: false,
            group_start: None,
            group_end: Time::ZERO,
            input: Vec::new(),
            append_state: AppendState::WaitingForSegment,
            first_init_received: false,
            pending_change_type: false,
            buffer_full: false,
            tracks: Vec::new(),
        };
        self.buffers.push(Some(sb));
        let b = BufferId(self.buffers.len() as u32 - 1);
        self.src_mut(s).buffers.push(b);
        self.fire(Target::SourceBuffers(s), Event::AddSourceBuffer);
        Ok(b)
    }

    /// `removeSourceBuffer(sourceBuffer)`.
    pub fn remove_source_buffer(&mut self, s: SourceId, b: BufferId) -> Result<()> {
        if !self.src(s).buffers.contains(&b) {
            return Err(DomError::NotFound);
        }
        if self.buf(b).updating {
            self.stop_operation(b);
        }
        let src = self.src_mut(s);
        if let Some(i) = src.active.iter().position(|&x| x == b) {
            src.active.remove(i);
            self.fire(Target::ActiveSourceBuffers(s), Event::RemoveSourceBuffer);
        }
        let src = self.src_mut(s);
        src.buffers.retain(|&x| x != b);
        self.fire(Target::SourceBuffers(s), Event::RemoveSourceBuffer);
        let sb = self.buf_mut(b);
        sb.removed = true;
        sb.tracks.clear();
        sb.input = Vec::new();
        self.reselect_tracks(s);
        Ok(())
    }

    /// Stops a running append or removal: `updating` goes false, with
    /// `abort` and `updateend`.
    fn stop_operation(&mut self, b: BufferId) {
        let sb = self.buf_mut(b);
        sb.op = None;
        sb.updating = false;
        self.fire(Target::Buffer(b), Event::Abort);
        self.fire(Target::Buffer(b), Event::UpdateEnd);
    }

    /// `endOfStream(error)`.
    pub fn end_of_stream(&mut self, s: SourceId, error: Option<EndOfStreamError>) -> Result<()> {
        if self.src(s).state != SourceState::Open {
            return Err(DomError::InvalidState);
        }
        if self.src(s).buffers.iter().any(|&b| self.buf(b).updating) {
            return Err(DomError::InvalidState);
        }
        self.end_of_stream_algorithm(s, error, None);
        Ok(())
    }

    fn end_of_stream_algorithm(&mut self, s: SourceId, error: Option<EndOfStreamError>, why: Option<&str>) {
        self.src_mut(s).state = SourceState::Ended;
        self.fire(Target::Source(s), Event::SourceEnded);
        let el = self.src(s).element;
        match error {
            None => {
                let highest = self.src(s).buffers.iter().filter_map(|&b| self.buf(b).highest_end()).max();
                if let Some(h) = highest {
                    let _ = self.duration_change(s, Some(h));
                }
                if let Some(el) = el {
                    // All the media data is here.
                    let e = self.el_mut(el);
                    e.network_state = crate::NetworkState::Idle;
                    e.progress_pending = false;
                    self.fire(Target::Element(el), Event::Progress);
                    self.fire(Target::Element(el), Event::Suspend);
                    self.monitor(el);
                }
            }
            Some(EndOfStreamError::Network) => {
                if let Some(el) = el {
                    self.fail_media(el, MediaErrorCode::Network, why.unwrap_or("the media stopped coming"));
                }
            }
            Some(EndOfStreamError::Decode) => {
                if let Some(el) = el {
                    self.fail_media(el, MediaErrorCode::Decode, why.unwrap_or("the media is damaged"));
                }
            }
        }
    }

    /// `setLiveSeekableRange(start, end)`.
    pub fn set_live_seekable_range(&mut self, s: SourceId, start: f64, end: f64) -> Result<()> {
        if self.src(s).state != SourceState::Open {
            return Err(DomError::InvalidState);
        }
        let (Some(a), Some(b)) = (Time::from_secs_f64(start), Time::from_secs_f64(end)) else {
            return Err(DomError::Type);
        };
        if a < Time::ZERO || b < a {
            return Err(DomError::Type);
        }
        self.src_mut(s).live_seekable = Some((a, b));
        Ok(())
    }

    pub fn clear_live_seekable_range(&mut self, s: SourceId) -> Result<()> {
        if self.src(s).state != SourceState::Open {
            return Err(DomError::InvalidState);
        }
        self.src_mut(s).live_seekable = None;
        Ok(())
    }

    /// Detaching from a media element.
    pub(crate) fn detach(&mut self, s: SourceId) {
        let src = self.src_mut(s);
        src.state = SourceState::Closed;
        src.duration = None;
        src.element = None;
        let had_active = !src.active.is_empty();
        src.active.clear();
        let buffers = core::mem::take(&mut src.buffers);
        if had_active {
            self.fire(Target::ActiveSourceBuffers(s), Event::RemoveSourceBuffer);
        }
        if !buffers.is_empty() {
            self.fire(Target::SourceBuffers(s), Event::RemoveSourceBuffer);
        }
        for b in buffers {
            let sb = self.buf_mut(b);
            sb.removed = true;
            sb.op = None;
            sb.updating = false;
            sb.tracks.clear();
            sb.input = Vec::new();
        }
        self.fire(Target::Source(s), Event::SourceClose);
    }

    /// The element's `buffered`, from its MediaSource.
    pub(crate) fn source_buffered(&self, s: SourceId) -> TimeRanges {
        let src = self.src(s);
        if src.active.is_empty() {
            return TimeRanges::new();
        }
        let ended = src.state == SourceState::Ended;
        let all: Vec<TimeRanges> = src.active.iter().map(|&b| self.buf(b).buffered(ended)).collect();
        let Some(highest) = all.iter().filter_map(|r| r.last_end()).max() else { return TimeRanges::new() };
        let lowest = all.iter().filter_map(|r| r.first_start()).min().unwrap_or(Time::ZERO).min(Time::ZERO);
        let mut out = TimeRanges::single(lowest, highest);
        for mut r in all {
            if ended {
                r.extend_last(highest);
            }
            out = out.intersection(&r);
        }
        out
    }

    /// The element's `seekable`, from its MediaSource.
    pub(crate) fn source_seekable(&self, s: SourceId) -> TimeRanges {
        let src = self.src(s);
        match src.duration {
            None => TimeRanges::new(),
            Some(d) if d.is_infinite() => {
                let buffered = self.source_buffered(s);
                if let Some((a, b)) = src.live_seekable {
                    let u = buffered.union(&TimeRanges::single(a, b));
                    match (u.first_start(), u.last_end()) {
                        (Some(x), Some(y)) => TimeRanges::single(x, y),
                        _ => TimeRanges::new(),
                    }
                } else {
                    match buffered.last_end() {
                        Some(end) => TimeRanges::single(Time::ZERO, end),
                        None => TimeRanges::new(),
                    }
                }
            }
            Some(d) => TimeRanges::single(Time::ZERO, d),
        }
    }

    // ---- SourceBuffer attributes ----

    pub fn updating(&self, b: BufferId) -> bool {
        self.buf(b).updating
    }

    pub fn mode(&self, b: BufferId) -> AppendMode {
        self.buf(b).mode
    }

    pub fn timestamp_offset(&self, b: BufferId) -> f64 {
        self.buf(b).timestamp_offset.as_secs_f64()
    }

    pub fn append_window_start(&self, b: BufferId) -> f64 {
        self.buf(b).append_window_start.as_secs_f64()
    }

    pub fn append_window_end(&self, b: BufferId) -> f64 {
        self.buf(b).append_window_end.as_secs_f64()
    }

    /// `sourceBuffer.buffered`.
    pub fn buffer_buffered(&self, b: BufferId) -> Result<TimeRanges> {
        let sb = self.buf(b);
        if sb.removed {
            return Err(DomError::InvalidState);
        }
        Ok(sb.buffered(self.src(sb.source).state == SourceState::Ended))
    }

    /// The common checks of the attribute setters: removed, updating, and
    /// reopening an ended source.
    fn setter_checks(&mut self, b: BufferId, parsing_media_forbidden: bool) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        self.reopen_if_ended(b);
        if parsing_media_forbidden && self.buf(b).append_state == AppendState::ParsingMediaSegment {
            return Err(DomError::InvalidState);
        }
        Ok(())
    }

    fn reopen_if_ended(&mut self, b: BufferId) {
        let s = self.buf(b).source;
        if self.src(s).state == SourceState::Ended {
            self.src_mut(s).state = SourceState::Open;
            self.fire(Target::Source(s), Event::SourceOpen);
            if let Some(el) = self.src(s).element {
                self.el_mut(el).network_state = crate::NetworkState::Loading;
            }
        }
    }

    pub fn set_mode(&mut self, b: BufferId, mode: AppendMode) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        if mode == AppendMode::Segments && sb.generate_timestamps {
            return Err(DomError::Type);
        }
        self.setter_checks(b, true)?;
        let sb = self.buf_mut(b);
        if mode == AppendMode::Sequence {
            sb.group_start = Some(sb.group_end);
        }
        sb.mode = mode;
        Ok(())
    }

    pub fn set_timestamp_offset(&mut self, b: BufferId, seconds: f64) -> Result<()> {
        let t = Time::from_secs_f64(seconds).filter(|t| !t.is_infinite()).ok_or(DomError::Type)?;
        self.setter_checks(b, true)?;
        let sb = self.buf_mut(b);
        if sb.mode == AppendMode::Sequence {
            sb.group_start = Some(t);
        }
        sb.timestamp_offset = t;
        Ok(())
    }

    pub fn set_append_window_start(&mut self, b: BufferId, seconds: f64) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        let t = Time::from_secs_f64(seconds).ok_or(DomError::Type)?;
        if t < Time::ZERO || t >= sb.append_window_end || t.is_infinite() {
            return Err(DomError::Type);
        }
        self.buf_mut(b).append_window_start = t;
        Ok(())
    }

    pub fn set_append_window_end(&mut self, b: BufferId, seconds: f64) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        let t = Time::from_secs_f64(seconds).ok_or(DomError::Type)?;
        if t <= sb.append_window_start {
            return Err(DomError::Type);
        }
        self.buf_mut(b).append_window_end = t;
        Ok(())
    }

    // ---- SourceBuffer methods ----

    /// `appendBuffer(data)`.
    pub fn append_buffer(&mut self, b: BufferId, data: &[u8]) -> Result<()> {
        self.prepare_append(b, data.len())?;
        let op = self.op();
        let sb = self.buf_mut(b);
        sb.input.extend_from_slice(data);
        sb.updating = true;
        sb.op = Some(op);
        self.fire(Target::Buffer(b), Event::UpdateStart);
        self.jobs.push_back(Job::Append(b, op));
        if let Some(el) = self.src(self.buf(b).source).element {
            self.el_mut(el).progress_pending = true;
        }
        Ok(())
    }

    /// The prepare append algorithm.
    fn prepare_append(&mut self, b: BufferId, new_bytes: usize) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        let s = sb.source;
        if let Some(el) = self.src(s).element
            && self.el(el).error.is_some() {
                return Err(DomError::InvalidState);
            }
        self.reopen_if_ended(b);
        self.evict(b, new_bytes);
        if self.buf(b).buffer_full {
            return Err(DomError::QuotaExceeded);
        }
        Ok(())
    }

    /// True if a SourceBuffer holds more than its budget and can't free any
    /// of it (nothing played past yet).
    pub(crate) fn buffer_full(&self, b: BufferId) -> bool {
        let sb = self.buf(b);
        sb.bytes() >= sb.budget(self)
    }

    /// The coded frame eviction algorithm: if `new_bytes` more would go
    /// over budget, removes what playback has passed (whole GOPs before the
    /// one playing), then what's furthest ahead.
    fn evict(&mut self, b: BufferId, new_bytes: usize) {
        let budget = self.buf(b).budget(self);
        let held = self.buf(b).bytes();
        if held + new_bytes <= budget {
            self.buf_mut(b).buffer_full = false;
            return;
        }
        let mut need = held + new_bytes - budget;
        let s = self.buf(b).source;
        let position = self.src(s).element.map_or(Time::ZERO, |el| self.el(el).position);
        // GOPs of the first track (the video, if there's one) decide.
        let mut spans: Vec<(Time, Time, usize)> = Vec::new();
        for t in &self.buf(b).tracks {
            spans.extend(t.gop_spans());
        }
        spans.sort_by_key(|s| s.0);
        let mut removals: Vec<(Time, Time)> = Vec::new();
        // Behind the position: GOPs that end before it.
        let mut front_end: Option<Time> = None;
        for &(_, end, bytes) in &spans {
            if need == 0 || end > position {
                break;
            }
            front_end = Some(front_end.map_or(end, |f| f.max(end)));
            need = need.saturating_sub(bytes);
        }
        if let Some(end) = front_end {
            removals.push((Time(i64::MIN / 2), end));
        }
        // Then from the far end, back towards the position, but never what
        // was appended last (the stream being added to): a player appending
        // ahead gets QuotaExceededError and removes what it wants itself.
        if need > 0 {
            let keep = position.max(self.buf(b).group_end);
            let mut back_start = None;
            for &(start, _end, bytes) in spans.iter().rev() {
                if need == 0 || start < keep {
                    break;
                }
                back_start = Some(start);
                need = need.saturating_sub(bytes);
            }
            if let Some(start) = back_start {
                removals.push((start, Time::INFINITY));
            }
        }
        for (start, end) in removals {
            self.coded_frame_removal(b, start, end);
        }
        let full = self.buf(b).bytes() + new_bytes > budget;
        self.buf_mut(b).buffer_full = full;
    }

    /// `abort()`.
    pub fn abort(&mut self, b: BufferId) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed {
            return Err(DomError::InvalidState);
        }
        let s = sb.source;
        if self.src(s).state != SourceState::Open {
            return Err(DomError::InvalidState);
        }
        if self.jobs.iter().any(|j| matches!(j, Job::Remove(x, ..) if *x == b)) {
            return Err(DomError::InvalidState);
        }
        if self.buf(b).updating {
            self.stop_operation(b);
        }
        self.reset_parser_state(b);
        let sb = self.buf_mut(b);
        sb.append_window_start = Time::ZERO;
        sb.append_window_end = Time::INFINITY;
        Ok(())
    }

    /// `remove(start, end)`.
    pub fn remove(&mut self, b: BufferId, start: f64, end: f64) -> Result<()> {
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        let s = sb.source;
        let Some(duration) = self.src(s).duration else { return Err(DomError::Type) };
        let a = Time::from_secs_f64(start).ok_or(DomError::Type)?;
        if a < Time::ZERO || a > duration {
            return Err(DomError::Type);
        }
        let z = Time::from_secs_f64(end).ok_or(DomError::Type)?;
        if z <= a {
            return Err(DomError::Type);
        }
        self.reopen_if_ended(b);
        let op = self.op();
        let sb = self.buf_mut(b);
        sb.updating = true;
        sb.op = Some(op);
        self.fire(Target::Buffer(b), Event::UpdateStart);
        self.jobs.push_back(Job::Remove(b, op, a, z));
        Ok(())
    }

    /// `changeType(type)`.
    pub fn change_type(&mut self, b: BufferId, content_type: &str) -> Result<()> {
        if content_type.trim().is_empty() {
            return Err(DomError::Type);
        }
        let sb = self.buf(b);
        if sb.removed || sb.updating {
            return Err(DomError::InvalidState);
        }
        if !codecs::is_type_supported(content_type, &self.support) {
            return Err(DomError::NotSupported);
        }
        let content = codecs::parse(content_type).ok_or(DomError::NotSupported)?;
        self.reopen_if_ended(b);
        self.reset_parser_state(b);
        let allowed = codecs::allowed(&content, &self.support);
        let sb = self.buf_mut(b);
        if sb.content.container != content.container {
            sb.parser = Parser::new(content.container);
        }
        sb.content = content;
        sb.allowed = allowed;
        sb.generate_timestamps = false;
        sb.pending_change_type = true;
        Ok(())
    }

    /// The reset parser state algorithm.
    fn reset_parser_state(&mut self, b: BufferId) {
        // Complete coded frames already read go into the buffers.
        if self.buf(b).append_state == AppendState::ParsingMediaSegment {
            let mut out = Output::default();
            let sb = self.buf_mut(b);
            let input = core::mem::take(&mut sb.input);
            if sb.parser.parse(&input, &mut out).is_ok() {
                sb.parser.flush(&mut out);
                let frames: Vec<ParsedFrame> = out
                    .items
                    .drain(..)
                    .filter_map(|i| if let Item::Frame(f) = i { Some(f) } else { None })
                    .collect();
                let block = Arc::new(core::mem::take(&mut out.payload));
                for f in frames {
                    self.coded_frame(b, f, &block);
                }
                self.after_coded_frames(b);
            }
        }
        let sb = self.buf_mut(b);
        for t in &mut sb.tracks {
            t.last_dts = None;
            t.last_duration = None;
            t.highest_end = None;
            t.need_rap = true;
        }
        if sb.mode == AppendMode::Sequence {
            sb.group_start = Some(sb.group_end);
        }
        sb.input.clear();
        sb.parser.reset();
        sb.append_state = AppendState::WaitingForSegment;
    }

    /// The append error algorithm; `why` becomes the element's error
    /// message (for the console).
    fn append_error(&mut self, b: BufferId, why: &str) {
        let sb = self.buf_mut(b);
        sb.input.clear();
        sb.parser.reset();
        for t in &mut sb.tracks {
            t.last_dts = None;
            t.last_duration = None;
            t.highest_end = None;
            t.need_rap = true;
        }
        sb.append_state = AppendState::WaitingForSegment;
        sb.updating = false;
        sb.op = None;
        let s = sb.source;
        self.fire(Target::Buffer(b), Event::Error);
        self.fire(Target::Buffer(b), Event::UpdateEnd);
        if self.src(s).state == SourceState::Open {
            self.end_of_stream_algorithm(s, Some(EndOfStreamError::Decode), Some(why));
        }
    }

    // ---- The buffer append algorithm ----

    pub(crate) fn buffer_append(&mut self, b: BufferId, op: u64) {
        let Some(Some(sb)) = self.buffers.get(b.0 as usize) else { return };
        if sb.op != Some(op) || sb.removed {
            return;
        }
        if let Err(why) = self.segment_parser_loop(b) {
            self.append_error(b, why);
            return;
        }
        let sb = self.buf_mut(b);
        sb.updating = false;
        sb.op = None;
        self.fire(Target::Buffer(b), Event::Update);
        self.fire(Target::Buffer(b), Event::UpdateEnd);
    }

    /// The segment parser loop: hands what the parser finds to the
    /// initialization segment received and coded frame processing
    /// algorithms.
    fn segment_parser_loop(&mut self, b: BufferId) -> core::result::Result<(), &'static str> {
        loop {
            let mut out = Output::default();
            let sb = self.buf_mut(b);
            let input = core::mem::take(&mut sb.input);
            let result = sb.parser.parse(&input, &mut out);
            let consumed = *result.as_ref().unwrap_or(&0);
            self.buf_mut(b).input = input;
            let block = Arc::new(core::mem::take(&mut out.payload));
            let mut frames_seen = false;
            for item in out.items {
                match item {
                    Item::Init(init) => {
                        if frames_seen {
                            self.after_coded_frames(b);
                            frames_seen = false;
                        }
                        self.buf_mut(b).append_state = AppendState::ParsingInitSegment;
                        self.init_segment_received(b, init)?;
                        self.buf_mut(b).append_state = AppendState::WaitingForSegment;
                    }
                    Item::MediaStart => {
                        let sb = self.buf_mut(b);
                        if !sb.first_init_received {
                            return Err("a media segment came before any initialization segment");
                        }
                        if sb.pending_change_type {
                            return Err("a media segment came before the initialization segment changeType() needs");
                        }
                        sb.append_state = AppendState::ParsingMediaSegment;
                    }
                    Item::Frame(f) => {
                        frames_seen = true;
                        self.coded_frame(b, f, &block);
                    }
                    Item::MediaEnd => {
                        self.buf_mut(b).append_state = AppendState::WaitingForSegment;
                    }
                }
            }
            if frames_seen {
                self.after_coded_frames(b);
            }
            result?;
            self.buf_mut(b).input.drain(..consumed);
            if consumed == 0 {
                return Ok(());
            }
        }
    }

    /// The initialization segment received algorithm.
    fn init_segment_received(&mut self, b: BufferId, init: InitSegment) -> core::result::Result<(), &'static str> {
        let s = self.buf(b).source;
        // 1. The duration, if not known yet.
        if self.src(s).duration.is_none() {
            let _ = self.duration_change(s, Some(init.duration.unwrap_or(Time::INFINITY)));
        }
        // 2. Audio and video tracks only.
        let tracks: Vec<_> = init.tracks.into_iter().filter(|t| matches!(t.kind, TrackKind::Audio | TrackKind::Video)).collect();
        if tracks.is_empty() {
            return Err("the initialization segment has no audio or video track");
        }
        // Every track must be one we can decode, and one the type allows.
        let support = self.support.clone();
        let sb = self.buf(b);
        for t in &tracks {
            let decodable = match t.codec {
                Codec::Vp9 => support.vp9,
                Codec::Opus => support.opus,
                Codec::Av1 => support.av1 && (support.av1_10bit || !av1_high_bitdepth(&t.config)),
                Codec::Unsupported => false,
            };
            if t.encrypted {
                return Err("the media is encrypted (Genesis has no Encrypted Media Extensions)");
            }
            if !decodable {
                return Err(match t.kind {
                    TrackKind::Video => "the video is in a format Genesis can't decode",
                    _ => "the sound is in a format Genesis can't decode",
                });
            }
            if let Some(allowed) = &sb.allowed
                && !allowed.contains(&t.codec) {
                    return Err("a track's codec isn't one the SourceBuffer's type names");
                }
            if sb.content.audio_only && t.kind == TrackKind::Video {
                return Err("video in an audio SourceBuffer");
            }
        }
        let mut active = false;
        if sb.first_init_received {
            // 3. The same tracks as before.
            let count = |k| tracks.iter().filter(|t| t.kind == k).count();
            let had = |k| sb.tracks.iter().filter(|t| t.kind == k).count();
            if count(TrackKind::Audio) != had(TrackKind::Audio) || count(TrackKind::Video) != had(TrackKind::Video) {
                return Err("an initialization segment with different tracks from the first");
            }
            let pending_change = sb.pending_change_type;
            let sb = self.buf_mut(b);
            for t in tracks {
                let same_kind: Vec<usize> = (0..sb.tracks.len()).filter(|&i| sb.tracks[i].kind == t.kind).collect();
                let i = if same_kind.len() == 1 {
                    same_kind[0]
                } else {
                    match sb.tracks.iter().position(|x| x.id == t.id) {
                        Some(i) => i,
                        None => return Err("an initialization segment with different track IDs from the first"),
                    }
                };
                if !pending_change && sb.tracks[i].info().codec != t.codec {
                    return Err("a new codec without changeType()");
                }
                // Frames carry the track's id from this segment on.
                sb.tracks[i].id = t.id;
                sb.tracks[i].set_info(t);
            }
            for t in &mut sb.tracks {
                t.need_rap = true;
            }
        } else {
            // 5. The first one: track buffers, and which tracks play.
            let el = self.src(s).element;
            let (mut has_audio, mut has_video) = self.enabled_kinds(s);
            let sb = self.buf_mut(b);
            for t in tracks {
                let mut tb = TrackBuffer::new(t);
                if el.is_some() {
                    if tb.kind == TrackKind::Audio && !has_audio {
                        tb.enabled = true;
                        has_audio = true;
                        active = true;
                    } else if tb.kind == TrackKind::Video && !has_video {
                        tb.enabled = true;
                        has_video = true;
                        active = true;
                    }
                }
                sb.tracks.push(tb);
            }
            sb.first_init_received = true;
        }
        let sb = self.buf_mut(b);
        sb.pending_change_type = false;
        if active && !self.src(s).active.contains(&b) {
            self.src_mut(s).active.push(b);
            self.fire(Target::ActiveSourceBuffers(s), Event::AddSourceBuffer);
        }
        // The element's ready state.
        if let Some(el) = self.src(s).element {
            let ready = self.el(el).ready_state;
            if ready == ReadyState::HaveNothing {
                if self.src(s).buffers.iter().all(|&x| self.buf(x).first_init_received) {
                    self.set_ready_state(el, ReadyState::HaveMetadata);
                }
            } else {
                if active && ready > ReadyState::HaveCurrentData {
                    self.set_ready_state(el, ReadyState::HaveMetadata);
                }
                // A new picture size from a new initialization segment.
                let size = self.selected_size(s);
                if size != (0, 0) {
                    self.set_video_size(el, size);
                }
            }
        }
        Ok(())
    }

    fn enabled_kinds(&self, s: SourceId) -> (bool, bool) {
        let mut audio = false;
        let mut video = false;
        for &b in &self.src(s).buffers {
            for t in &self.buf(b).tracks {
                if t.enabled {
                    audio |= t.kind == TrackKind::Audio;
                    video |= t.kind == TrackKind::Video;
                }
            }
        }
        (audio, video)
    }

    fn selected_size(&self, s: SourceId) -> (u32, u32) {
        for &b in &self.src(s).active {
            for t in &self.buf(b).tracks {
                if t.enabled && t.kind == TrackKind::Video {
                    return (t.info().width, t.info().height);
                }
            }
        }
        (0, 0)
    }

    /// After a SourceBuffer goes: its tracks' roles pass to the next ones.
    fn reselect_tracks(&mut self, s: SourceId) {
        let (mut has_audio, mut has_video) = self.enabled_kinds(s);
        for b in self.src(s).buffers.clone() {
            let mut became_active = false;
            for t in &mut self.buf_mut(b).tracks {
                if !t.enabled && t.kind == TrackKind::Audio && !has_audio {
                    t.enabled = true;
                    has_audio = true;
                    became_active = true;
                } else if !t.enabled && t.kind == TrackKind::Video && !has_video {
                    t.enabled = true;
                    has_video = true;
                    became_active = true;
                }
            }
            if became_active && !self.src(s).active.contains(&b) {
                self.src_mut(s).active.push(b);
                self.fire(Target::ActiveSourceBuffers(s), Event::AddSourceBuffer);
            }
        }
    }

    /// The coded frame processing algorithm, for one frame (step 1).
    fn coded_frame(&mut self, b: BufferId, f: ParsedFrame, block: &Arc<Vec<u8>>) {
        let sb = self.buf_mut(b);
        let Some(ti) = sb.tracks.iter().position(|t| t.id == f.track) else { return };
        let duration = f.duration;
        let (mut pts, mut dts);
        // 1.1-1.6, with "jump to the loop top" as the loop.
        loop {
            (pts, dts) = if sb.generate_timestamps { (Time::ZERO, Time::ZERO) } else { (f.pts, f.dts) };
            if sb.mode == AppendMode::Sequence
                && let Some(g) = sb.group_start.take() {
                    sb.timestamp_offset = g - pts;
                    sb.group_end = g;
                    for t in &mut sb.tracks {
                        t.need_rap = true;
                    }
                }
            if sb.timestamp_offset != Time::ZERO {
                pts += sb.timestamp_offset;
                dts += sb.timestamp_offset;
            }
            let t = &sb.tracks[ti];
            let discontinuous = match (t.last_dts, t.last_duration) {
                (Some(last), Some(d)) => dts < last || dts - last > Time(d.0.saturating_mul(2)),
                _ => false,
            };
            if !discontinuous {
                break;
            }
            match sb.mode {
                AppendMode::Segments => sb.group_end = pts,
                AppendMode::Sequence => sb.group_start = Some(sb.group_end),
            }
            for t in &mut sb.tracks {
                t.last_dts = None;
                t.last_duration = None;
                t.highest_end = None;
                t.need_rap = true;
            }
        }
        // 1.7-1.9: the append window.
        let mut duration = duration;
        let mut end = pts + duration;
        let mut trim_start = Time::ZERO;
        let audio = sb.tracks[ti].kind == TrackKind::Audio;
        let untrimmed = pts;
        let preroll = sb.tracks[ti].preroll.take();
        if pts < sb.append_window_start {
            if audio && end > sb.append_window_start {
                // Trim the sound before the window, keep the rest.
                trim_start = sb.append_window_start - pts;
                pts = sb.append_window_start;
                dts += trim_start;
                duration = end - pts;
            } else {
                sb.tracks[ti].need_rap = true;
                if audio {
                    // Kept in case the next frame starts inside the window.
                    sb.tracks[ti].preroll = Some((end, Bytes::new(block.clone(), f.data.start, f.data.len())));
                }
                return;
            }
        }
        end = pts + duration;
        let mut trim_end = f.discard_end;
        if end > sb.append_window_end {
            if audio && pts < sb.append_window_end {
                // As Chrome: the sound inside the window stays.
                trim_end += end - sb.append_window_end;
                duration = sb.append_window_end - pts;
                end = sb.append_window_end;
            } else {
                sb.tracks[ti].need_rap = true;
                return;
            }
        }
        // The dropped frame is a preroll only if it ran right up to this one
        // (within a sample at 48 kHz).
        let preroll = preroll.filter(|p| (p.0 - untrimmed).0.abs() < 21_000).map(|p| p.1);
        // 1.10.
        let t = &mut sb.tracks[ti];
        if t.need_rap {
            if !f.key {
                return;
            }
            t.need_rap = false;
        }
        // 1.12: a new coded frame group starting inside a frame already
        // there replaces that frame if they start (almost) together.
        if t.last_dts.is_none()
            && let Some(at) = t.frame_at(pts) {
                let overlapped = t.frame(at);
                if t.kind == TrackKind::Video && pts < overlapped.pts + Time::MICROSECOND {
                    t.remove_from(at);
                }
            }
        // 1.13-1.14: frames this one covers go, with what depends on them.
        match t.highest_end {
            None => {
                t.remove_pts(pts, end);
            }
            Some(h) if h <= pts => {
                t.remove_pts(h, end);
            }
            _ => {}
        }
        // 1.15.
        let frame = Frame {
            pts,
            dts,
            duration,
            key: f.key,
            trim_start,
            trim_end,
            config: t.config,
            data: Bytes::new(block.clone(), f.data.start, f.data.len()),
            preroll,
        };
        if !t.push(frame) {
            t.need_rap = true;
            return;
        }
        // 1.16-1.20.
        t.last_dts = Some(dts);
        t.last_duration = Some(duration);
        if t.highest_end.is_none_or(|h| end > h) {
            t.highest_end = Some(end);
        }
        if end > sb.group_end {
            sb.group_end = end;
        }
        if sb.generate_timestamps {
            sb.timestamp_offset = end;
        }
    }

    /// The coded frame processing algorithm's steps 2-5, after a batch of
    /// frames: the ready state, and the duration if the media now runs
    /// past it.
    fn after_coded_frames(&mut self, b: BufferId) {
        for t in &mut self.buf_mut(b).tracks {
            t.update_ranges();
        }
        let s = self.buf(b).source;
        if let Some(el) = self.src(s).element
            && self.el(el).ready_state >= ReadyState::HaveMetadata {
                self.raise_ready_state(el);
            }
        let group_end = self.buf(b).group_end;
        if let Some(d) = self.src(s).duration
            && group_end > d {
                let _ = self.duration_change(s, Some(group_end));
            }
    }

    // ---- Removal ----

    pub(crate) fn range_removal(&mut self, b: BufferId, op: u64, start: Time, end: Time) {
        let Some(Some(sb)) = self.buffers.get(b.0 as usize) else { return };
        if sb.op != Some(op) || sb.removed {
            return;
        }
        self.coded_frame_removal(b, start, end);
        let sb = self.buf_mut(b);
        sb.updating = false;
        sb.op = None;
        self.fire(Target::Buffer(b), Event::Update);
        self.fire(Target::Buffer(b), Event::UpdateEnd);
    }

    /// The coded frame removal algorithm.
    fn coded_frame_removal(&mut self, b: BufferId, start: Time, end: Time) {
        let s = self.buf(b).source;
        let duration = self.src(s).duration.unwrap_or(Time::INFINITY);
        let el = self.src(s).element;
        let position = el.map(|el| self.el(el).position);
        let active = self.src(s).active.contains(&b);
        let mut stall = false;
        for t in &mut self.buf_mut(b).tracks {
            let mut remove_end = duration.max(end);
            if let Some(rap) = t.next_rap_at_or_after(end) {
                remove_end = rap;
            }
            let removed = t.remove_pts(start, remove_end);
            if t.last_dts.is_some_and(|d| removed.contains(&d)) {
                t.last_dts = None;
                t.last_duration = None;
                t.highest_end = None;
                t.need_rap = true;
            }
            t.update_ranges();
            if active && position.is_some_and(|p| p >= start && p < remove_end) {
                stall = true;
            }
        }
        if let Some(el) = el
            && stall && self.el(el).ready_state > ReadyState::HaveMetadata {
                self.set_ready_state(el, ReadyState::HaveMetadata);
            }
        let budget = self.buf(b).budget(self);
        let sb = self.buf_mut(b);
        if sb.buffer_full && sb.bytes() < budget {
            sb.buffer_full = false;
        }
    }

    /// The tracks a SourceBuffer holds, for scripts' `audioTracks` and
    /// `videoTracks` and for messages: (kind, codec name, id).
    pub fn buffer_tracks(&self, b: BufferId) -> Vec<(TrackKind, alloc::string::String, u64)> {
        self.buf(b).tracks.iter().map(|t| (t.kind, t.info().codec_name.clone(), t.id)).collect()
    }

    /// True for an element whose MediaSource or URL is a `<video>`'s.
    pub fn is_video(&self, el: ElementId) -> bool {
        self.el(el).kind == ElementKind::Video
    }

    /// Whether an element is playing from a MediaSource (as opposed to a
    /// URL), and which.
    pub fn attached_source(&self, el: ElementId) -> Option<SourceId> {
        match self.el(el).resource {
            Resource::Source(s) => Some(s),
            _ => None,
        }
    }
}

/// An AV1 configuration record (av1C) at 10 or 12 bits.
fn av1_high_bitdepth(av1c: &[u8]) -> bool {
    av1c.get(2).is_some_and(|b| b & 0x40 != 0)
}
