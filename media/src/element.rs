//! The HTML media element (`<video>`, `<audio>`): its states and the
//! algorithms of the HTML spec's "Media elements" section — load, resource
//! selection, play and pause, seeking, the ready state's events, the end of
//! playback — firing events in the order the spec queues them.
//!
//! Positions advance on a clock the host drives ([`Media::tick`]); while
//! playing, the position stops where buffered data runs out (the element
//! waits) and at the end of the media.

use crate::mse::{MediaSource, SourceBuffer, SourceState};
use crate::time::{duration_secs, Duration, Time, TimeRanges};
use crate::track::TrackBuffer;
use crate::{AutoplayPolicy, BufferId, DomError, ElementId, Event, Job, Media, Result, SourceId, Target, Task};
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementKind {
    Audio,
    Video,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NetworkState {
    Empty = 0,
    Idle = 1,
    Loading = 2,
    NoSource = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadyState {
    HaveNothing = 0,
    HaveMetadata = 1,
    HaveCurrentData = 2,
    HaveFutureData = 3,
    HaveEnoughData = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preload {
    None,
    Metadata,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaErrorCode {
    Aborted = 1,
    Network = 2,
    Decode = 3,
    SrcNotSupported = 4,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaError {
    pub code: MediaErrorCode,
    pub message: String,
}

/// What an element plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Src {
    None,
    /// A URL to fetch (the `src` attribute, or the chosen `<source>`).
    Url(String),
    /// A MediaSource, through its object URL or `srcObject`.
    MediaSource(SourceId),
}

/// What the element is playing from, once chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resource {
    None,
    /// A MediaSource the page feeds.
    Source(SourceId),
    /// A URL being fetched, read through a MediaSource of our own (None
    /// until the first bytes say what container it is).
    Url(Option<SourceId>),
}

pub(crate) struct Element {
    pub kind: ElementKind,
    pub network_state: NetworkState,
    pub ready_state: ReadyState,
    pub paused: bool,
    pub seeking: bool,
    /// The current playback position.
    pub position: Time,
    /// The official playback position: what scripts read; only moves when
    /// the spec says (stable states), not mid-script.
    pub official: Time,
    pub default_start: Time,
    pub duration: Duration,
    pub rate: f64,
    pub default_rate: f64,
    pub preserves_pitch: bool,
    pub volume: f64,
    pub muted: bool,
    pub autoplay: bool,
    pub looping: bool,
    pub controls: bool,
    pub preload: Preload,
    pub error: Option<MediaError>,
    pub pending_play: Vec<u32>,
    pub can_autoplay: bool,
    pub loaded_data_fired: bool,
    pub src: Src,
    pub current_src: String,
    pub resource: Resource,
    /// Counts loads, so stale work is dropped.
    pub generation: u32,
    pub video_size: (u32, u32),
    pub played: TimeRanges,
    /// Where the current stretch of playing started.
    pub played_from: Option<Time>,
    pub last_timeupdate: Time,
    pub last_progress: Time,
    /// Data arrived since the last `progress` event.
    pub progress_pending: bool,
    /// The playback clock: wall time and position when it last started.
    pub anchor: Option<(Time, Time)>,
    pub show_poster: bool,
    pub delaying_load: bool,
    /// preload=none: the fetch waits for play() or a seek.
    pub fetch_suspended: bool,
    /// Bytes fed before the container is known.
    pub sniff: Vec<u8>,
    /// The URL has been fetched whole.
    pub fetched: bool,
    /// Frames the player has shown and dropped (getVideoPlaybackQuality).
    pub frames_shown: u32,
    pub frames_dropped: u32,
    /// Counts the seeks (so the player knows to start over).
    pub seeks: u32,
}

impl Element {
    fn new(kind: ElementKind) -> Element {
        Element {
            kind,
            network_state: NetworkState::Empty,
            ready_state: ReadyState::HaveNothing,
            paused: true,
            seeking: false,
            position: Time::ZERO,
            official: Time::ZERO,
            default_start: Time::ZERO,
            duration: None,
            rate: 1.0,
            default_rate: 1.0,
            preserves_pitch: true,
            volume: 1.0,
            muted: false,
            autoplay: false,
            looping: false,
            controls: false,
            preload: Preload::Auto,
            error: None,
            pending_play: Vec::new(),
            can_autoplay: true,
            loaded_data_fired: false,
            src: Src::None,
            current_src: String::new(),
            resource: Resource::None,
            generation: 0,
            video_size: (0, 0),
            played: TimeRanges::new(),
            played_from: None,
            last_timeupdate: Time::ZERO,
            last_progress: Time::ZERO,
            progress_pending: false,
            anchor: None,
            show_poster: true,
            delaying_load: false,
            fetch_suspended: false,
            sniff: Vec::new(),
            fetched: false,
            frames_shown: 0,
            frames_dropped: 0,
            seeks: 0,
        }
    }
}

impl Media {
    pub(crate) fn el(&self, el: ElementId) -> &Element {
        self.elements[el.0 as usize].as_ref().expect("no such media element")
    }

    pub(crate) fn el_mut(&mut self, el: ElementId) -> &mut Element {
        self.elements[el.0 as usize].as_mut().expect("no such media element")
    }

    /// A new `<video>` or `<audio>`.
    pub fn create_element(&mut self, kind: ElementKind) -> ElementId {
        self.elements.push(Some(Element::new(kind)));
        ElementId(self.elements.len() as u32 - 1)
    }

    /// The element is gone (removed from the document and collected): its
    /// MediaSource closes and its fetch stops.
    pub fn drop_element(&mut self, el: ElementId) {
        self.forget_resource(el);
        self.elements[el.0 as usize] = None;
        self.tasks.retain(|t| !matches!(t, Task::Event(Target::Element(e), _) if *e == el));
    }

    // ---- Attributes ----

    pub fn set_autoplay(&mut self, el: ElementId, on: bool) {
        self.el_mut(el).autoplay = on;
    }

    pub fn set_loop(&mut self, el: ElementId, on: bool) {
        self.el_mut(el).looping = on;
    }

    pub fn set_controls(&mut self, el: ElementId, on: bool) {
        self.el_mut(el).controls = on;
    }

    pub fn controls(&self, el: ElementId) -> bool {
        self.el(el).controls
    }

    /// The `muted` content attribute: mutes when the element is created
    /// (as the parser sets attributes), as `defaultMuted`.
    pub fn set_default_muted(&mut self, el: ElementId, on: bool) {
        let e = self.el_mut(el);
        if e.network_state == NetworkState::Empty && e.generation == 0 {
            e.muted = on;
        }
    }

    pub fn set_preload(&mut self, el: ElementId, preload: Preload) {
        self.el_mut(el).preload = preload;
        if preload != Preload::None {
            self.resume_fetch(el);
        }
    }

    /// Setting the `src` attribute (or `srcObject`): loads it.
    pub fn set_src(&mut self, el: ElementId, src: Src) {
        self.el_mut(el).src = src;
        self.load(el);
    }

    // ---- Reading state ----

    pub fn kind(&self, el: ElementId) -> ElementKind {
        self.el(el).kind
    }

    pub fn network_state(&self, el: ElementId) -> NetworkState {
        self.el(el).network_state
    }

    pub fn ready_state(&self, el: ElementId) -> ReadyState {
        self.el(el).ready_state
    }

    pub fn paused(&self, el: ElementId) -> bool {
        self.el(el).paused
    }

    pub fn seeking(&self, el: ElementId) -> bool {
        self.el(el).seeking
    }

    pub fn error(&self, el: ElementId) -> Option<&MediaError> {
        self.el(el).error.as_ref()
    }

    pub fn current_src(&self, el: ElementId) -> &str {
        &self.el(el).current_src
    }

    /// `currentTime`, in seconds.
    pub fn current_time(&self, el: ElementId) -> f64 {
        let e = self.el(el);
        if e.default_start != Time::ZERO { e.default_start.as_secs_f64() } else { e.official.as_secs_f64() }
    }

    /// The current playback position, as the decoders should show it
    /// (between script turns it runs ahead of `currentTime`).
    pub fn position(&self, el: ElementId) -> Time {
        self.el(el).position
    }

    /// `duration`, in seconds (NaN while unknown).
    pub fn duration(&self, el: ElementId) -> f64 {
        duration_secs(self.el(el).duration)
    }

    pub fn duration_time(&self, el: ElementId) -> Duration {
        self.el(el).duration
    }

    pub fn video_size(&self, el: ElementId) -> (u32, u32) {
        self.el(el).video_size
    }

    pub fn volume(&self, el: ElementId) -> f64 {
        self.el(el).volume
    }

    pub fn muted(&self, el: ElementId) -> bool {
        self.el(el).muted
    }

    pub fn playback_rate(&self, el: ElementId) -> f64 {
        self.el(el).rate
    }

    pub fn default_playback_rate(&self, el: ElementId) -> f64 {
        self.el(el).default_rate
    }

    pub fn preserves_pitch(&self, el: ElementId) -> bool {
        self.el(el).preserves_pitch
    }

    pub fn set_preserves_pitch(&mut self, el: ElementId, on: bool) {
        self.el_mut(el).preserves_pitch = on;
    }

    /// `ended`: played to the end, forwards.
    pub fn ended(&self, el: ElementId) -> bool {
        self.ended_playback(el)
    }

    /// `played`: the ranges the element has played through.
    pub fn played(&self, el: ElementId) -> TimeRanges {
        let e = self.el(el);
        let mut r = e.played.clone();
        if let Some(from) = e.played_from {
            r.add(from, e.position);
        }
        r
    }

    /// `buffered`.
    pub fn buffered(&self, el: ElementId) -> TimeRanges {
        match self.el(el).resource {
            Resource::Source(s) | Resource::Url(Some(s)) => self.source_buffered(s),
            _ => TimeRanges::new(),
        }
    }

    /// `seekable`.
    pub fn seekable(&self, el: ElementId) -> TimeRanges {
        let e = self.el(el);
        match e.resource {
            Resource::Source(s) => self.source_seekable(s),
            Resource::Url(Some(s)) => match e.duration {
                // Bytes come in order, so a seek ahead waits for them.
                Some(d) if !d.is_infinite() => TimeRanges::single(Time::ZERO, d),
                _ => self.source_buffered(s),
            },
            _ => TimeRanges::new(),
        }
    }

    // ---- Volume and rate ----

    pub fn set_volume(&mut self, el: ElementId, volume: f64) -> Result<()> {
        if !(0.0..=1.0).contains(&volume) {
            return Err(DomError::IndexSize);
        }
        let e = self.el_mut(el);
        if e.volume != volume {
            e.volume = volume;
            self.fire(Target::Element(el), Event::VolumeChange);
        }
        Ok(())
    }

    pub fn set_muted(&mut self, el: ElementId, muted: bool) {
        let e = self.el_mut(el);
        if e.muted != muted {
            e.muted = muted;
            self.fire(Target::Element(el), Event::VolumeChange);
            // Unmuting media that autoplayed muted, without the user's say:
            // Chrome pauses it.
            if !muted && !self.allowed_to_play(el) && !self.el(el).paused {
                self.pause(el);
            }
        }
    }

    pub fn set_playback_rate(&mut self, el: ElementId, rate: f64) -> Result<()> {
        if !rate.is_finite() || rate < 0.0 || rate > 16.0 || (rate > 0.0 && rate < 0.0625) {
            return Err(DomError::NotSupported);
        }
        self.advance(el);
        let e = self.el_mut(el);
        if e.rate != rate {
            e.rate = rate;
            e.anchor = None;
            self.fire(Target::Element(el), Event::RateChange);
            self.sync_clock(el);
        }
        Ok(())
    }

    pub fn set_default_playback_rate(&mut self, el: ElementId, rate: f64) -> Result<()> {
        if !rate.is_finite() || rate < 0.0 || rate > 16.0 || (rate > 0.0 && rate < 0.0625) {
            return Err(DomError::NotSupported);
        }
        let e = self.el_mut(el);
        if e.default_rate != rate {
            e.default_rate = rate;
            self.fire(Target::Element(el), Event::RateChange);
        }
        Ok(())
    }

    // ---- Loading ----

    /// The media element load algorithm (`load()`, or a new `src`).
    pub fn load(&mut self, el: ElementId) {
        // 1-2. Abort resource selection; drop this element's queued events
        // (play promises still settle, in order).
        let e = self.el_mut(el);
        e.generation += 1;
        self.tasks.retain(|t| !matches!(t, Task::Event(Target::Element(x), _) if *x == el));
        let state = self.el(el).network_state;
        // 3.
        if matches!(state, NetworkState::Loading | NetworkState::Idle) {
            self.fire(Target::Element(el), Event::Abort);
        }
        // 4.
        if state != NetworkState::Empty {
            self.fire(Target::Element(el), Event::Emptied);
            self.forget_resource(el);
            let e = self.el_mut(el);
            e.ready_state = ReadyState::HaveNothing;
            let was_playing = !e.paused;
            e.paused = true;
            e.seeking = false;
            e.anchor = None;
            if let Some(from) = e.played_from.take() {
                let to = e.position;
                e.played.add(from, to);
            }
            if was_playing {
                let promises = core::mem::take(&mut e.pending_play);
                if !promises.is_empty() {
                    self.tasks.push_back(Task::RejectPlay(el, promises, DomError::Abort));
                }
            }
            let e = self.el_mut(el);
            e.position = Time::ZERO;
            let changed = e.official != Time::ZERO;
            e.official = Time::ZERO;
            e.duration = None;
            e.video_size = (0, 0);
            if changed {
                self.fire(Target::Element(el), Event::TimeUpdate);
            }
        }
        // 5-7.
        let e = self.el_mut(el);
        e.rate = e.default_rate;
        e.error = None;
        e.can_autoplay = true;
        e.loaded_data_fired = false;
        e.played = TimeRanges::new();
        e.default_start = Time::ZERO;
        e.frames_shown = 0;
        e.frames_dropped = 0;
        self.select_resource(el);
    }

    /// Stops using the current resource: closes its MediaSource, stops
    /// its fetch.
    fn forget_resource(&mut self, el: ElementId) {
        let e = self.el_mut(el);
        let resource = core::mem::replace(&mut e.resource, Resource::None);
        e.fetched = false;
        e.fetch_suspended = false;
        e.sniff.clear();
        match resource {
            Resource::Source(s) => self.detach(s),
            Resource::Url(hidden) => {
                self.tasks.push_back(Task::CancelFetch(el));
                if let Some(s) = hidden {
                    self.detach(s);
                    self.destroy_source(s);
                }
            }
            Resource::None => {}
        }
    }

    /// The resource selection algorithm, up to its "await a stable state".
    fn select_resource(&mut self, el: ElementId) {
        let e = self.el_mut(el);
        e.network_state = NetworkState::NoSource;
        e.show_poster = true;
        e.delaying_load = true;
        let generation = e.generation;
        self.jobs.push_back(Job::SelectResource(el, generation));
    }

    /// The resource selection algorithm, after the stable state.
    pub(crate) fn select_resource_stable(&mut self, el: ElementId, generation: u32) {
        let Some(Some(e)) = self.elements.get(el.0 as usize) else { return };
        if e.generation != generation {
            return;
        }
        let src = e.src.clone();
        if src == Src::None {
            let e = self.el_mut(el);
            e.network_state = NetworkState::Empty;
            e.delaying_load = false;
            return;
        }
        self.el_mut(el).network_state = NetworkState::Loading;
        self.fire(Target::Element(el), Event::LoadStart);
        match src {
            Src::MediaSource(s) => {
                self.el_mut(el).current_src = String::new();
                self.attach(el, s);
            }
            Src::Url(url) => {
                if url.is_empty() {
                    self.source_failure(el, "the media's address is empty");
                    return;
                }
                let e = self.el_mut(el);
                e.current_src = url.clone();
                e.resource = Resource::Url(None);
                if e.preload == Preload::None && !e.autoplay {
                    // Wait for play() or a seek before fetching.
                    e.fetch_suspended = true;
                    e.network_state = NetworkState::Idle;
                    e.delaying_load = false;
                    self.fire(Target::Element(el), Event::Suspend);
                } else {
                    let generation = e.generation;
                    self.tasks.push_back(Task::Fetch { element: el, url, generation });
                }
            }
            Src::None => {}
        }
    }

    fn resume_fetch(&mut self, el: ElementId) {
        let e = self.el_mut(el);
        if !e.fetch_suspended {
            return;
        }
        e.fetch_suspended = false;
        e.network_state = NetworkState::Loading;
        let (url, generation) = (e.current_src.clone(), e.generation);
        self.tasks.push_back(Task::Fetch { element: el, url, generation });
    }

    /// Attaching a MediaSource (MSE "attaching to a media element").
    fn attach(&mut self, el: ElementId, s: SourceId) {
        let usable = self.sources.get(s.0 as usize).and_then(|x| x.as_ref()).is_some_and(|x| x.state == SourceState::Closed);
        if !usable {
            self.source_failure(el, "the MediaSource is closed or in use");
            return;
        }
        let e = self.el_mut(el);
        e.delaying_load = false;
        e.resource = Resource::Source(s);
        let src = self.src_mut(s);
        src.state = SourceState::Open;
        src.element = Some(el);
        self.fire(Target::Source(s), Event::SourceOpen);
    }

    /// The "dedicated media source failure steps".
    pub(crate) fn source_failure(&mut self, el: ElementId, message: &str) {
        let e = self.el_mut(el);
        e.error = Some(MediaError { code: MediaErrorCode::SrcNotSupported, message: String::from(message) });
        e.video_size = (0, 0);
        e.network_state = NetworkState::NoSource;
        e.show_poster = true;
        e.delaying_load = false;
        let promises = core::mem::take(&mut e.pending_play);
        self.fire(Target::Element(el), Event::Error);
        if !promises.is_empty() {
            self.tasks.push_back(Task::RejectPlay(el, promises, DomError::NotSupported));
        }
    }

    /// Media data that was arriving fails (network) or turns out damaged
    /// (decode), after the element had metadata.
    pub(crate) fn fail_media(&mut self, el: ElementId, code: MediaErrorCode, message: &str) {
        if self.el(el).ready_state == ReadyState::HaveNothing {
            self.source_failure(el, message);
            return;
        }
        let e = self.el_mut(el);
        e.error = Some(MediaError { code, message: String::from(message) });
        e.network_state = NetworkState::Idle;
        e.delaying_load = false;
        e.anchor = None;
        if matches!(e.resource, Resource::Url(_)) && !e.fetched {
            self.tasks.push_back(Task::CancelFetch(el));
        }
        self.fire(Target::Element(el), Event::Error);
    }

    /// The decoders couldn't decode what they were given (for the host).
    pub fn decode_error(&mut self, el: ElementId, message: &str) {
        self.fail_media(el, crate::MediaErrorCode::Decode, message);
    }

    // ---- Bytes of a URL ----

    /// Bytes of the resource a [`Task::Fetch`] asked for. Returns false if
    /// they're for an old load (drop the fetch).
    pub fn feed(&mut self, el: ElementId, generation: u32, data: &[u8]) -> bool {
        let Some(Some(e)) = self.elements.get_mut(el.0 as usize) else { return false };
        if e.generation != generation || !matches!(e.resource, Resource::Url(_)) {
            return false;
        }
        e.progress_pending = true;
        let s = match e.resource {
            Resource::Url(Some(s)) => s,
            _ => {
                e.sniff.extend_from_slice(data);
                if e.sniff.len() < 12 {
                    return true;
                }
                let head = core::mem::take(&mut e.sniff);
                let container = if head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
                    crate::codecs::Container::WebM
                } else if matches!(&head[4..8], b"ftyp" | b"styp" | b"moov" | b"moof") {
                    crate::codecs::Container::Mp4
                } else {
                    self.source_failure(el, "the media isn't WebM or MP4");
                    self.tasks.push_back(Task::CancelFetch(el));
                    return false;
                };
                let s = self.create_hidden_source(el, container);
                self.el_mut(el).resource = Resource::Url(Some(s));
                self.feed_source(s, &head);
                return true;
            }
        };
        self.feed_source(s, data);
        true
    }

    /// The whole resource has been fetched.
    pub fn feed_end(&mut self, el: ElementId, generation: u32) {
        let Some(Some(e)) = self.elements.get_mut(el.0 as usize) else { return };
        if e.generation != generation {
            return;
        }
        if let Resource::Url(None) = e.resource {
            self.source_failure(el, "the media is too short");
            return;
        }
        e.fetched = true;
        if let Resource::Url(Some(s)) = e.resource {
            self.process();
            let _ = self.end_of_stream(s, None);
        }
    }

    /// False while the element's buffer is full: the host should stop
    /// reading the fetch until playback has used some of it.
    pub fn wants_data(&self, el: ElementId) -> bool {
        match self.el(el).resource {
            Resource::Url(Some(s)) => {
                let b = self.src(s).buffers[0];
                !self.buffer_full(b)
            }
            Resource::Url(None) => true,
            _ => false,
        }
    }

    /// The player showed (or, running late, dropped) video frames.
    pub fn count_frames(&mut self, el: ElementId, shown: u32, dropped: u32) {
        let e = self.el_mut(el);
        e.frames_shown = e.frames_shown.saturating_add(shown);
        e.frames_dropped = e.frames_dropped.saturating_add(dropped);
    }

    /// `getVideoPlaybackQuality()`: (totalVideoFrames, droppedVideoFrames).
    /// How many seeks the element has made: a player starts its decoders
    /// over when this changes.
    pub fn seek_count(&self, el: ElementId) -> u32 {
        self.el(el).seeks
    }

    pub fn playback_quality(&self, el: ElementId) -> (u32, u32) {
        let e = self.el(el);
        (e.frames_shown.saturating_add(e.frames_dropped), e.frames_dropped)
    }

    /// The fetch failed.
    pub fn feed_failed(&mut self, el: ElementId, generation: u32, message: &str) {
        let Some(Some(e)) = self.elements.get(el.0 as usize) else { return };
        if e.generation != generation {
            return;
        }
        self.fail_media(el, crate::MediaErrorCode::Network, message);
    }

    // ---- Ready state ----

    /// Sets the ready state, firing what the HTML spec fires for the change.
    pub(crate) fn set_ready_state(&mut self, el: ElementId, new: ReadyState) {
        let old = self.el(el).ready_state;
        if old == new {
            return;
        }
        let was_potentially_playing = self.potentially_playing(el);
        self.el_mut(el).ready_state = new;
        let target = Target::Element(el);
        if old == ReadyState::HaveNothing {
            // The media data processing steps' metadata part.
            let size = self.selected_video_size(el);
            let e = self.el_mut(el);
            if e.kind == ElementKind::Video && size != (0, 0) {
                e.video_size = size;
                self.fire(target, Event::Resize);
            }
            self.fire(target, Event::LoadedMetadata);
            let start = self.el(el).default_start;
            if start > Time::ZERO {
                self.el_mut(el).default_start = Time::ZERO;
                self.seek(el, start);
            }
        }
        if new >= ReadyState::HaveCurrentData && !self.el(el).loaded_data_fired {
            self.el_mut(el).loaded_data_fired = true;
            self.fire(target, Event::LoadedData);
        }
        if was_potentially_playing && new < ReadyState::HaveFutureData && !self.ended_playback(el) {
            self.advance(el);
            self.fire(target, Event::TimeUpdate);
            self.fire(target, Event::Waiting);
        }
        if old <= ReadyState::HaveCurrentData && new >= ReadyState::HaveFutureData {
            self.fire(target, Event::CanPlay);
            if !self.el(el).paused {
                self.notify_playing(el);
            }
        }
        if new == ReadyState::HaveEnoughData {
            let e = self.el(el);
            if e.can_autoplay && e.paused && e.autoplay && self.allowed_to_play(el) {
                let e = self.el_mut(el);
                e.paused = false;
                e.show_poster = false;
                self.fire(target, Event::Play);
                self.notify_playing(el);
            }
            self.fire(target, Event::CanPlayThrough);
        }
        self.sync_clock(el);
    }

    /// The ready state the buffered data supports at the current position
    /// (MSE's "SourceBuffer monitoring").
    fn target_ready_state(&self, el: ElementId) -> ReadyState {
        let e = self.el(el);
        if e.ready_state == ReadyState::HaveNothing {
            return ReadyState::HaveNothing;
        }
        let buffered = self.buffered(el);
        let complete = self.resource_complete(el);
        match buffered.find(e.position) {
            None => ReadyState::HaveMetadata,
            Some((_, end)) => {
                if (complete && Some(end) == buffered.last_end()) || end - e.position >= self.config.enough_ahead {
                    ReadyState::HaveEnoughData
                } else if end > e.position {
                    ReadyState::HaveFutureData
                } else {
                    ReadyState::HaveCurrentData
                }
            }
        }
    }

    /// Moves the ready state to what the data supports.
    pub(crate) fn monitor(&mut self, el: ElementId) {
        let target = self.target_ready_state(el);
        if target != ReadyState::HaveNothing {
            self.set_ready_state(el, target);
        }
    }

    /// Raises the ready state if new data supports more (MSE's coded frame
    /// processing, steps 2-4: never lowers it).
    pub(crate) fn raise_ready_state(&mut self, el: ElementId) {
        let target = self.target_ready_state(el);
        if target > self.el(el).ready_state {
            self.set_ready_state(el, target);
        }
    }

    /// All the media data is here (MSE ended, or the URL fetched whole).
    pub(crate) fn resource_complete(&self, el: ElementId) -> bool {
        match self.el(el).resource {
            Resource::Source(s) | Resource::Url(Some(s)) => self.src(s).state == SourceState::Ended,
            _ => false,
        }
    }

    fn selected_video_size(&self, el: ElementId) -> (u32, u32) {
        self.playback_tracks(el)
            .into_iter()
            .find_map(|(b, i)| {
                let t = &self.buf(b).tracks[i];
                (t.kind == crate::parser::TrackKind::Video).then(|| (t.info().width, t.info().height))
            })
            .unwrap_or((0, 0))
    }

    /// The video track's picture size changed (a new initialization
    /// segment, or the decoder found frames of another size).
    pub fn set_video_size(&mut self, el: ElementId, size: (u32, u32)) {
        let e = self.el_mut(el);
        if e.kind == ElementKind::Video && e.ready_state >= ReadyState::HaveMetadata && e.video_size != size {
            e.video_size = size;
            self.fire(Target::Element(el), Event::Resize);
        }
    }

    // ---- Playing ----

    fn allowed_to_play(&self, el: ElementId) -> bool {
        match self.config.autoplay {
            AutoplayPolicy::Allowed => true,
            AutoplayPolicy::UserGestureUnlessMuted => self.activation || self.el(el).muted || self.el(el).volume == 0.0,
        }
    }

    /// "Potentially playing": playing, not ended, not stopped by an error,
    /// and with data ahead.
    pub(crate) fn potentially_playing(&self, el: ElementId) -> bool {
        let e = self.el(el);
        !e.paused && !self.ended_playback(el) && e.error.is_none() && e.ready_state >= ReadyState::HaveFutureData
    }

    /// "Has ended playback": at the end of all the media, going forwards.
    pub(crate) fn ended_playback(&self, el: ElementId) -> bool {
        let e = self.el(el);
        e.ready_state >= ReadyState::HaveMetadata
            && !e.looping
            && e.rate >= 0.0
            && matches!(e.duration, Some(d) if !d.is_infinite() && e.position >= d)
            && self.resource_complete(el)
    }

    /// `play()`: the id of the promise it returns, or the exception it's
    /// rejected with straight away.
    pub fn play(&mut self, el: ElementId) -> Result<u32> {
        if !self.allowed_to_play(el) {
            return Err(DomError::NotAllowed);
        }
        if self.el(el).error.as_ref().is_some_and(|e| e.code == MediaErrorCode::SrcNotSupported) {
            return Err(DomError::NotSupported);
        }
        let id = self.next_promise;
        self.next_promise += 1;
        self.el_mut(el).pending_play.push(id);
        self.internal_play(el);
        Ok(id)
    }

    fn internal_play(&mut self, el: ElementId) {
        if self.el(el).network_state == NetworkState::Empty {
            self.select_resource(el);
        }
        self.resume_fetch(el);
        if self.ended_playback(el) {
            self.seek(el, Time::ZERO);
        }
        let target = Target::Element(el);
        if self.el(el).paused {
            let e = self.el_mut(el);
            e.paused = false;
            e.show_poster = false;
            self.fire(target, Event::Play);
            if self.el(el).ready_state <= ReadyState::HaveCurrentData {
                self.fire(target, Event::Waiting);
            } else {
                self.notify_playing(el);
            }
        } else if self.el(el).ready_state >= ReadyState::HaveFutureData {
            let promises = core::mem::take(&mut self.el_mut(el).pending_play);
            if !promises.is_empty() {
                self.tasks.push_back(Task::ResolvePlay(el, promises));
            }
        }
        self.el_mut(el).can_autoplay = false;
        self.sync_clock(el);
    }

    fn notify_playing(&mut self, el: ElementId) {
        let promises = core::mem::take(&mut self.el_mut(el).pending_play);
        self.fire(Target::Element(el), Event::Playing);
        if !promises.is_empty() {
            self.tasks.push_back(Task::ResolvePlay(el, promises));
        }
    }

    /// `pause()`.
    pub fn pause(&mut self, el: ElementId) {
        if self.el(el).network_state == NetworkState::Empty {
            self.select_resource(el);
        }
        self.advance(el);
        let e = self.el_mut(el);
        e.can_autoplay = false;
        if !e.paused {
            e.paused = true;
            let promises = core::mem::take(&mut e.pending_play);
            let target = Target::Element(el);
            self.fire(target, Event::TimeUpdate);
            self.fire(target, Event::Pause);
            if !promises.is_empty() {
                self.tasks.push_back(Task::RejectPlay(el, promises, DomError::Abort));
            }
            let e = self.el_mut(el);
            e.official = e.position;
        }
        self.sync_clock(el);
    }

    // ---- Seeking ----

    /// Setting `currentTime`.
    pub fn set_current_time(&mut self, el: ElementId, seconds: f64) {
        let Some(t) = Time::from_secs_f64(seconds) else { return };
        let e = self.el_mut(el);
        if e.ready_state == ReadyState::HaveNothing {
            e.default_start = t;
            self.resume_fetch(el);
            return;
        }
        e.official = t;
        self.seek(el, t);
    }

    /// `fastSeek()`: Genesis seeks exactly (frames are decoded from the
    /// random access point before the target anyway).
    pub fn fast_seek(&mut self, el: ElementId, seconds: f64) {
        self.set_current_time(el, seconds);
    }

    /// The seek algorithm, up to waiting for data.
    pub(crate) fn seek(&mut self, el: ElementId, target: Time) {
        let e = self.el_mut(el);
        e.show_poster = false;
        if e.ready_state == ReadyState::HaveNothing {
            return;
        }
        // Close the stretch played so far.
        self.advance(el);
        let e = self.el_mut(el);
        e.seeks = e.seeks.wrapping_add(1);
        if let Some(from) = e.played_from.take() {
            let to = e.position;
            e.played.add(from, to);
        }
        e.seeking = true;
        let mut t = target;
        if let Some(d) = e.duration
            && t > d {
                t = d;
            }
        if t < Time::ZERO {
            t = Time::ZERO;
        }
        let seekable = self.seekable(el);
        if !seekable.find(t).is_some_and(|(s, e)| t >= s && t <= e) {
            match seekable.nearest(t) {
                Some(n) => t = n,
                None => {
                    self.el_mut(el).seeking = false;
                    return;
                }
            }
        }
        self.fire(Target::Element(el), Event::Seeking);
        let e = self.el_mut(el);
        e.position = t;
        e.anchor = None;
        // MSE: without data at the new position, wait (HAVE_METADATA).
        if !self.buffered(el).contains(t) && self.el(el).ready_state > ReadyState::HaveMetadata {
            self.set_ready_state(el, ReadyState::HaveMetadata);
        }
    }

    /// Finishes a seek once there's data to show at the new position.
    pub(crate) fn try_finish_seek(&mut self, el: ElementId) {
        if !self.el(el).seeking {
            return;
        }
        self.monitor(el);
        if self.el(el).ready_state < ReadyState::HaveCurrentData {
            return;
        }
        let e = self.el_mut(el);
        e.seeking = false;
        e.official = e.position;
        let target = Target::Element(el);
        self.fire(target, Event::TimeUpdate);
        self.fire(target, Event::Seeked);
        let now = self.now;
        self.el_mut(el).last_timeupdate = now;
    }

    // ---- The clock ----

    /// Starts or stops the playback clock as the element starts or stops
    /// potentially playing.
    pub(crate) fn sync_clock(&mut self, el: ElementId) {
        let playing = self.potentially_playing(el) && !self.el(el).seeking;
        let now = self.now;
        let e = self.el_mut(el);
        if playing {
            if e.anchor.is_none() {
                e.anchor = Some((now, e.position));
                if e.played_from.is_none() {
                    e.played_from = Some(e.position);
                }
            }
        } else if e.anchor.is_some() {
            e.anchor = None;
            if let Some(from) = e.played_from.take() {
                let to = e.position;
                e.played.add(from, to);
            }
        }
    }

    /// Brings the position up to the clock's time, stopping where data
    /// runs out and at the end. True if it stopped there.
    pub(crate) fn advance(&mut self, el: ElementId) -> bool {
        let Some((wall, pos)) = self.el(el).anchor else { return false };
        let rate = self.el(el).rate;
        let mut t = pos + (self.now - wall).scale(rate);
        let mut stopped = false;
        if let Some((_, end)) = self.buffered(el).find(self.el(el).position)
            && t > end {
                t = end;
                stopped = true;
            }
        if let Some(d) = self.el(el).duration
            && t > d {
                t = d;
                stopped = true;
            }
        let now = self.now;
        let e = self.el_mut(el);
        if t > e.position {
            e.position = t;
        }
        if stopped {
            e.anchor = Some((now, e.position));
        }
        stopped
    }

    /// Lines the clock up with the sound card's (the host's audio clock is
    /// the one playback follows).
    pub fn set_clock(&mut self, el: ElementId, position: Time) {
        let now = self.now;
        let e = self.el_mut(el);
        if e.anchor.is_some() && !e.seeking {
            e.position = position;
            e.anchor = Some((now, position));
        }
    }

    /// The host's clock: advances playing elements to `now`, firing
    /// `timeupdate` (every 250 ms), `progress`, `waiting` where data runs
    /// out, and `ended`.
    pub fn tick(&mut self, now: Time) {
        if now > self.now {
            self.now = now;
        }
        self.process();
        for i in 0..self.elements.len() {
            if self.elements[i].is_none() {
                continue;
            }
            let el = ElementId(i as u32);
            if self.el(el).anchor.is_some() {
                self.advance(el);
                self.monitor(el);
                if self.at_end(el) {
                    self.reached_end(el);
                } else if self.el(el).anchor.is_some()
                    && self.now - self.el(el).last_timeupdate >= self.config.timeupdate_interval
                {
                    let e = self.el_mut(el);
                    e.last_timeupdate = now;
                    e.official = e.position;
                    self.fire(Target::Element(el), Event::TimeUpdate);
                }
            }
            let e = self.el(el);
            if e.progress_pending && self.now - e.last_progress >= self.config.progress_interval {
                let e = self.el_mut(el);
                e.progress_pending = false;
                e.last_progress = now;
                self.fire(Target::Element(el), Event::Progress);
            }
            self.sync_clock(el);
        }
    }

    fn at_end(&self, el: ElementId) -> bool {
        let e = self.el(el);
        !e.paused
            && matches!(e.duration, Some(d) if !d.is_infinite() && e.position >= d)
            && self.resource_complete(el)
            && e.rate > 0.0
    }

    /// Playback reached the end of the media, going forwards.
    fn reached_end(&mut self, el: ElementId) {
        if self.el(el).looping {
            self.seek(el, Time::ZERO);
            return;
        }
        let e = self.el_mut(el);
        e.official = e.position;
        e.anchor = None;
        if let Some(from) = e.played_from.take() {
            let to = e.position;
            e.played.add(from, to);
        }
        let target = Target::Element(el);
        self.fire(target, Event::TimeUpdate);
        if self.ended_playback(el) && !self.el(el).paused {
            let e = self.el_mut(el);
            e.paused = true;
            let promises = core::mem::take(&mut e.pending_play);
            self.fire(target, Event::Pause);
            if !promises.is_empty() {
                self.tasks.push_back(Task::RejectPlay(el, promises, DomError::Abort));
            }
        }
        self.fire(target, Event::Ended);
    }

    /// The duration changed (HTML's rule: a durationchange, and a seek to
    /// the end if the position is now past it).
    pub(crate) fn set_element_duration(&mut self, el: ElementId, d: Duration) {
        let e = self.el_mut(el);
        if e.duration == d {
            return;
        }
        e.duration = d;
        self.fire(Target::Element(el), Event::DurationChange);
        if let Some(d) = d
            && self.el(el).position > d {
                self.seek(el, d);
            }
    }

    // ---- For the decoders ----

    /// The track buffers playback reads: the enabled audio track and the
    /// selected video track of each active SourceBuffer, as (buffer, index
    /// in [`Media::track_buffers`]).
    pub fn playback_tracks(&self, el: ElementId) -> Vec<(BufferId, usize)> {
        let s = match self.el(el).resource {
            Resource::Source(s) | Resource::Url(Some(s)) => s,
            _ => return Vec::new(),
        };
        let mut out = Vec::new();
        for &b in &self.src(s).active {
            for (i, t) in self.buf(b).tracks.iter().enumerate() {
                if t.enabled {
                    out.push((b, i));
                }
            }
        }
        out
    }

    /// A SourceBuffer's track buffers.
    pub fn track_buffers(&self, b: BufferId) -> &[TrackBuffer] {
        &self.buf(b).tracks
    }

    pub(crate) fn src(&self, s: SourceId) -> &MediaSource {
        self.sources[s.0 as usize].as_ref().expect("no such MediaSource")
    }

    pub(crate) fn src_mut(&mut self, s: SourceId) -> &mut MediaSource {
        self.sources[s.0 as usize].as_mut().expect("no such MediaSource")
    }

    pub(crate) fn buf(&self, b: BufferId) -> &SourceBuffer {
        self.buffers[b.0 as usize].as_ref().expect("no such SourceBuffer")
    }

    pub(crate) fn buf_mut(&mut self, b: BufferId) -> &mut SourceBuffer {
        self.buffers[b.0 as usize].as_mut().expect("no such SourceBuffer")
    }
}
