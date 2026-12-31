//! Video and sound in web pages, without the hardware: the model a browser
//! keeps behind `<video>`, `<audio>`, `MediaSource` and `SourceBuffer`.
//!
//! One [`Media`] per page holds every media element, MediaSource and
//! SourceBuffer, by handle ([`ElementId`], [`SourceId`], [`BufferId`]), so
//! the algorithms that cross between them (MSE sets the element's ready
//! state; seeking reads the SourceBuffers) can. Scripts' calls map onto its
//! methods one to one; what the spec says happens later comes out of
//! [`Media::take_tasks`] as events to fire, promises to settle and fetches
//! to start, in the order the HTML and MSE specs queue them.
//!
//! The host drives three things:
//! - [`Media::process`] after each script (or event) has run: the work the
//!   specs do "in parallel" — parsing appended bytes, removals, finishing
//!   seeks, choosing the resource.
//! - [`Media::tick`] with the time, while anything plays: the playback
//!   clock, `timeupdate`, `progress`, stalls and the end.
//! - bytes for elements playing a URL ([`Media::feed`]), when asked by a
//!   [`Task::Fetch`].
//!
//! Decoding is the host's: [`Media::playback_tracks`] gives the track
//! buffers to read frames from, starting at a random access point.
//!
//! Modules: [`time`] (times and ranges), [`codecs`] (types and what's
//! supported), [`parser`], [`webm`] and [`mp4`] (byte streams), [`track`]
//! (track buffers), and the element and MSE algorithms.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod codecs;
mod element;
pub mod mp4;
mod mse;
pub mod parser;
pub mod time;
pub mod track;
pub mod webm;

pub use codecs::Support;
pub use element::{ElementKind, MediaError, MediaErrorCode, NetworkState, Preload, ReadyState, Src};
pub use mse::{AppendMode, EndOfStreamError, SourceState};
pub use time::{Duration, Time, TimeRanges};

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use element::Element;
use mse::{MediaSource, SourceBuffer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BufferId(pub u32);

/// The exceptions (DOMException names, and TypeError) the APIs throw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomError {
    InvalidState,
    NotSupported,
    QuotaExceeded,
    NotFound,
    Type,
    IndexSize,
    Abort,
    NotAllowed,
}

impl DomError {
    pub fn name(self) -> &'static str {
        match self {
            DomError::InvalidState => "InvalidStateError",
            DomError::NotSupported => "NotSupportedError",
            DomError::QuotaExceeded => "QuotaExceededError",
            DomError::NotFound => "NotFoundError",
            DomError::Type => "TypeError",
            DomError::IndexSize => "IndexSizeError",
            DomError::Abort => "AbortError",
            DomError::NotAllowed => "NotAllowedError",
        }
    }
}

pub type Result<T> = core::result::Result<T, DomError>;

/// What an event is fired at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Element(ElementId),
    Source(SourceId),
    Buffer(BufferId),
    /// `mediaSource.sourceBuffers`.
    SourceBuffers(SourceId),
    /// `mediaSource.activeSourceBuffers`.
    ActiveSourceBuffers(SourceId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    // HTMLMediaElement.
    Abort,
    CanPlay,
    CanPlayThrough,
    DurationChange,
    Emptied,
    Ended,
    Error,
    LoadedData,
    LoadedMetadata,
    LoadStart,
    Pause,
    Play,
    Playing,
    Progress,
    RateChange,
    Resize,
    Seeked,
    Seeking,
    Stalled,
    Suspend,
    TimeUpdate,
    VolumeChange,
    Waiting,
    // MediaSource.
    SourceOpen,
    SourceEnded,
    SourceClose,
    // SourceBuffer (Abort and Error too).
    UpdateStart,
    Update,
    UpdateEnd,
    // SourceBufferList.
    AddSourceBuffer,
    RemoveSourceBuffer,
}

impl Event {
    /// The event's type, as scripts see it.
    pub fn name(self) -> &'static str {
        match self {
            Event::Abort => "abort",
            Event::CanPlay => "canplay",
            Event::CanPlayThrough => "canplaythrough",
            Event::DurationChange => "durationchange",
            Event::Emptied => "emptied",
            Event::Ended => "ended",
            Event::Error => "error",
            Event::LoadedData => "loadeddata",
            Event::LoadedMetadata => "loadedmetadata",
            Event::LoadStart => "loadstart",
            Event::Pause => "pause",
            Event::Play => "play",
            Event::Playing => "playing",
            Event::Progress => "progress",
            Event::RateChange => "ratechange",
            Event::Resize => "resize",
            Event::Seeked => "seeked",
            Event::Seeking => "seeking",
            Event::Stalled => "stalled",
            Event::Suspend => "suspend",
            Event::TimeUpdate => "timeupdate",
            Event::VolumeChange => "volumechange",
            Event::Waiting => "waiting",
            Event::SourceOpen => "sourceopen",
            Event::SourceEnded => "sourceended",
            Event::SourceClose => "sourceclose",
            Event::UpdateStart => "updatestart",
            Event::Update => "update",
            Event::UpdateEnd => "updateend",
            Event::AddSourceBuffer => "addsourcebuffer",
            Event::RemoveSourceBuffer => "removesourcebuffer",
        }
    }
}

/// Something queued for the host, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    Event(Target, Event),
    /// Resolve these `play()` promises.
    ResolvePlay(ElementId, Vec<u32>),
    /// Reject these `play()` promises with this exception.
    RejectPlay(ElementId, Vec<u32>, DomError),
    /// Start fetching a media resource for an element; hand its bytes to
    /// [`Media::feed`] (with this generation) as they arrive.
    Fetch { element: ElementId, url: String, generation: u32 },
    /// Stop the element's fetch: it loaded something else.
    CancelFetch(ElementId),
}

/// When `play()` may start sound without the user having asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoplayPolicy {
    Allowed,
    /// As Chrome: muted media may always play; with sound, only once the
    /// user has interacted with the page.
    UserGestureUnlessMuted,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Bytes a SourceBuffer may hold before evicting (Chrome's numbers).
    pub video_budget: usize,
    pub audio_budget: usize,
    /// How much must be buffered ahead for HAVE_ENOUGH_DATA.
    pub enough_ahead: Time,
    /// `timeupdate` while playing, at most this often.
    pub timeupdate_interval: Time,
    /// `progress` while data comes, at most this often.
    pub progress_interval: Time,
    pub autoplay: AutoplayPolicy,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            video_budget: 150 << 20,
            audio_budget: 12 << 20,
            enough_ahead: Time::SECOND,
            timeupdate_interval: Time::ms(250),
            progress_interval: Time::ms(350),
            autoplay: AutoplayPolicy::UserGestureUnlessMuted,
        }
    }
}

/// Work the specs run "in parallel", done in [`Media::process`].
#[derive(Clone, Copy, Debug)]
enum Job {
    /// The resource selection algorithm, after its "await a stable state".
    SelectResource(ElementId, u32),
    /// The buffer append algorithm.
    Append(BufferId, u64),
    /// The range removal algorithm's asynchronous part.
    Remove(BufferId, u64, Time, Time),
}

/// Every media element, MediaSource and SourceBuffer of a page.
pub struct Media {
    elements: Vec<Option<Element>>,
    sources: Vec<Option<MediaSource>>,
    buffers: Vec<Option<SourceBuffer>>,
    tasks: VecDeque<Task>,
    jobs: VecDeque<Job>,
    /// The time the host last gave [`Media::tick`].
    now: Time,
    next_promise: u32,
    next_op: u64,
    /// The user has interacted with the page (for the autoplay policy).
    activation: bool,
    pub support: Support,
    pub config: Config,
}

impl Default for Media {
    fn default() -> Self {
        Media::new()
    }
}

impl Media {
    pub fn new() -> Media {
        Media {
            elements: Vec::new(),
            sources: Vec::new(),
            buffers: Vec::new(),
            tasks: VecDeque::new(),
            jobs: VecDeque::new(),
            now: Time::ZERO,
            next_promise: 1,
            next_op: 1,
            activation: false,
            support: Support::default(),
            config: Config::default(),
        }
    }

    /// Everything queued for the host since the last call, in order.
    pub fn take_tasks(&mut self) -> Vec<Task> {
        self.tasks.drain(..).collect()
    }

    /// True if [`Media::process`] has work to do.
    pub fn has_work(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// The user has interacted with the page: sound may autoplay now.
    pub fn user_activation(&mut self) {
        self.activation = true;
    }

    /// `MediaSource.isTypeSupported(type)`.
    pub fn is_type_supported(&self, content_type: &str) -> bool {
        codecs::is_type_supported(content_type, &self.support)
    }

    /// `canPlayType(type)`.
    pub fn can_play_type(&self, content_type: &str) -> &'static str {
        codecs::can_play_type(content_type, &self.support)
    }

    fn fire(&mut self, target: Target, event: Event) {
        if let Target::Source(s) | Target::SourceBuffers(s) | Target::ActiveSourceBuffers(s) = target
            && self.sources.get(s.0 as usize).and_then(|x| x.as_ref()).is_some_and(|x| x.hidden) {
                return;
            }
        if let Target::Buffer(b) = target
            && self.buffers.get(b.0 as usize).and_then(|x| x.as_ref()).is_some_and(|x| x.hidden) {
                return;
            }
        self.tasks.push_back(Task::Event(target, event));
    }

    fn op(&mut self) -> u64 {
        self.next_op += 1;
        self.next_op
    }

    /// Runs the work the specs do in parallel with scripts, until none is
    /// left: call after each script or event handler has run.
    pub fn process(&mut self) {
        while let Some(job) = self.jobs.pop_front() {
            match job {
                Job::SelectResource(el, generation) => self.select_resource_stable(el, generation),
                Job::Append(buf, op) => self.buffer_append(buf, op),
                Job::Remove(buf, op, start, end) => self.range_removal(buf, op, start, end),
            }
        }
        self.after_changes();
    }

    /// After buffered data or states change: ready states, waiting seeks,
    /// the playback clocks.
    fn after_changes(&mut self) {
        for i in 0..self.elements.len() {
            if self.elements[i].is_some() {
                let el = ElementId(i as u32);
                self.monitor(el);
                self.try_finish_seek(el);
                self.sync_clock(el);
            }
        }
    }
}
