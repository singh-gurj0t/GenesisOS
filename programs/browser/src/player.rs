//! Playing a page's `<video>` and `<audio>`: the browser's half of
//! `genesis_web::media`. For each media element in the page's model:
//!
//! - Pictures are decoded (VP9 or AV1) on a thread of their own, a few
//!   ahead of the playback position, from the frames in the model's track
//!   buffers (read in decode order from the random access point before
//!   where playback is; the decoders spread tiles and loop filtering over a
//!   shared pool of threads, as the Video app's do). The picture shown is
//!   the latest whose time has come.
//! - Sound (Opus) is decoded here, a little ahead, and queued to the sound
//!   card; the card's clock is the one playback follows (`Media::set_clock`).
//!   Only one element's sound plays at a time.
//! - Drawing: the picture in the element's box (letterboxed, as `<video>`
//!   is by default), and controls for elements with `controls`.
//!
//! Seeks are seen as the position jumping: decoders restart from the random
//! access point before the new position, and sound from its pre-roll.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use genesis::Window;
use genesis::gui::Color;
use genesis::sync::{Condvar, Mutex};
use genesis::thread;
use genesis_audio::opus::{MAX_FRAME, MultistreamDecoder, OpusHead};
use genesis_media::codecs::Codec;
use genesis_media::parser::TrackKind;
use genesis_media::track::{Bytes, Cursor};
use genesis_media::{BufferId, ElementId, Media, Time};
use genesis_video::vp9::{self, Pool};
use genesis_video::yuv::{self, Planes16};
use genesis_web::script::Scripts;

/// Pictures decoded ahead of the position.
const AHEAD: usize = 6;
/// Sound queued ahead of what's heard (300 ms at 48 kHz).
const SOUND_AHEAD: usize = 14_400;
const RATE: i64 = 48_000;

// The decoders' thread pool (as the Video app's).

#[derive(Clone, Copy)]
struct Job(*const (dyn Fn(usize) + Sync + 'static));
// SAFETY: the job is `Sync`, and outlives every use: `run` doesn't return
// until every call of it has.
unsafe impl Send for Job {}

struct PoolState {
    job: Option<Job>,
    count: usize,
    next: usize,
    running: usize,
}

struct PoolInner {
    state: Mutex<PoolState>,
    work: Condvar,
    done: Condvar,
}

pub struct GenesisPool {
    inner: Arc<PoolInner>,
}

static POOL: Mutex<Option<Arc<GenesisPool>>> = Mutex::new(None);

fn pool() -> Arc<GenesisPool> {
    POOL.lock()
        .get_or_insert_with(|| {
            let threads = thread::cores().clamp(1, 8);
            let inner = Arc::new(PoolInner {
                state: Mutex::new(PoolState { job: None, count: 0, next: 0, running: 0 }),
                work: Condvar::new(),
                done: Condvar::new(),
            });
            for _ in 1..threads {
                let inner = inner.clone();
                if thread::Builder::new().stack_size(512 * 1024).spawn(move || pool_worker(&inner)).is_err() {
                    break;
                }
            }
            Arc::new(GenesisPool { inner })
        })
        .clone()
}

fn pool_worker(inner: &PoolInner) {
    let mut state = inner.state.lock();
    loop {
        match state.job {
            Some(job) if state.next < state.count => {
                let i = state.next;
                state.next += 1;
                state.running += 1;
                drop(state);
                // SAFETY: see `Job`.
                unsafe { (*job.0)(i) };
                state = inner.state.lock();
                state.running -= 1;
                if state.next >= state.count && state.running == 0 {
                    inner.done.notify_all();
                }
            }
            _ => state = inner.work.wait(state),
        }
    }
}

impl Pool for GenesisPool {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        // SAFETY: this doesn't return until every call has (see `Job`).
        let erased: &'static (dyn Fn(usize) + Sync) = unsafe { core::mem::transmute(job) };
        let mut state = self.inner.state.lock();
        state.job = Some(Job(erased));
        state.count = count;
        state.next = 0;
        state.running = 0;
        self.inner.work.notify_all();
        while state.next < state.count {
            let i = state.next;
            state.next += 1;
            state.running += 1;
            drop(state);
            job(i);
            state = self.inner.state.lock();
            state.running -= 1;
        }
        while state.running > 0 {
            state = self.inner.done.wait(state);
        }
        state.job = None;
    }

    fn relax(&self) {
        thread::yield_now();
    }
}

impl genesis_av1::Pool for GenesisPool {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        Pool::run(self, count, job);
    }
}

// Pictures.

#[derive(Clone)]
pub enum Picture {
    Vp9(Arc<vp9::Frame>),
    Av1(Arc<genesis_av1::Frame>),
}

impl Picture {
    pub fn size(&self) -> (usize, usize) {
        match self {
            Picture::Vp9(f) => (f.width, f.height),
            Picture::Av1(f) => (f.width, f.height),
        }
    }

    /// Scaled to `w` by `h` (0x00RRGGBB).
    pub fn to_rgb(&self, w: usize, h: usize) -> Vec<u32> {
        match self {
            Picture::Vp9(f) => yuv::to_rgb(f, w, h),
            Picture::Av1(f) => {
                let planes = Planes16 {
                    planes: [f.plane(0), f.plane(1), f.plane(2)],
                    strides: [f.stride(0), f.stride(1), f.stride(2)],
                    width: f.width,
                    height: f.height,
                    bit_depth: f.bit_depth,
                    subsampling_x: f.subsampling_x,
                    subsampling_y: f.subsampling_y,
                    mono_chrome: f.mono_chrome,
                    matrix_coefficients: f.matrix_coefficients,
                    full_range: f.full_range,
                };
                yuv::planes_to_rgb(&planes, w, h)
            }
        }
    }
}

enum Decoder {
    Vp9(vp9::Decoder),
    Av1(genesis_av1::Decoder),
}

impl Decoder {
    fn new(codec: Codec, config: &[u8]) -> Option<Decoder> {
        match codec {
            Codec::Vp9 => {
                let mut d = vp9::Decoder::new();
                d.set_pool(pool());
                Some(Decoder::Vp9(d))
            }
            Codec::Av1 => {
                let mut d = genesis_av1::Decoder::new();
                d.set_pool(pool());
                // (av1C: its sequence header comes with the first frame too.)
                if config.len() > 4 {
                    let _ = d.set_codec_private(config);
                }
                Some(Decoder::Av1(d))
            }
            _ => None,
        }
    }

    fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>, &'static str> {
        match self {
            Decoder::Vp9(d) => Ok(d.decode(data)?.map(Picture::Vp9)),
            Decoder::Av1(d) => Ok(d.decode(data)?.map(|f| Picture::Av1(Arc::new(f)))),
        }
    }
}

// The decoding thread.

enum Work {
    /// A new decoder (a new stream, or a seek).
    Start { codec: Codec, config: Vec<u8>, serial: u32 },
    Frame { data: Bytes, pts: Time, serial: u32 },
}

struct Decoded {
    pts: Time,
    serial: u32,
    picture: Result<Option<Picture>, &'static str>,
}

#[derive(Default)]
struct Queues {
    work: VecDeque<Work>,
    done: VecDeque<Decoded>,
    stop: bool,
}

struct Worker {
    queues: Arc<(Mutex<Queues>, Condvar)>,
}

impl Worker {
    fn start() -> Option<Worker> {
        let queues: Arc<(Mutex<Queues>, Condvar)> = Arc::new((Mutex::new(Queues::default()), Condvar::new()));
        let theirs = queues.clone();
        thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let mut decoder: Option<Decoder> = None;
                let mut serial = 0;
                loop {
                    let work = {
                        let (lock, cv) = &*theirs;
                        let mut q = lock.lock();
                        loop {
                            if q.stop {
                                return;
                            }
                            if let Some(w) = q.work.pop_front() {
                                break w;
                            }
                            q = cv.wait(q);
                        }
                    };
                    match work {
                        Work::Start { codec, config, serial: s } => {
                            decoder = Decoder::new(codec, &config);
                            serial = s;
                        }
                        Work::Frame { data, pts, serial: s } => {
                            if s != serial {
                                continue;
                            }
                            let picture = match &mut decoder {
                                Some(d) => d.decode(&data),
                                None => Err("no decoder for this video"),
                            };
                            let (lock, _) = &*theirs;
                            lock.lock().done.push_back(Decoded { pts, serial: s, picture });
                        }
                    }
                }
            })
            .ok()?;
        Some(Worker { queues })
    }

    fn send(&self, work: Work) {
        let (lock, cv) = &*self.queues;
        lock.lock().work.push_back(work);
        cv.notify_all();
    }

    fn take(&self) -> Vec<Decoded> {
        self.queues.0.lock().done.drain(..).collect()
    }

    /// Drops what's queued (before a restart).
    fn clear(&self) {
        let mut q = self.queues.0.lock();
        q.work.clear();
        q.done.clear();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queues;
        lock.lock().stop = true;
        cv.notify_all();
    }
}

struct Video {
    buffer: BufferId,
    track: usize,
    worker: Worker,
    /// The decoder configuration (and codec) frames are being sent with.
    config: Option<u32>,
    serial: u32,
    cursor: Option<Cursor>,
    /// Frames sent, and the times of those decoded and waiting.
    in_flight: usize,
    ready: VecDeque<(Time, Picture)>,
    /// Pictures before this time are decoded but not shown (after a seek).
    show_from: Time,
    shown: Option<(Time, Picture)>,
    /// The picture converted for drawing: its time, size and pixels.
    rgb: Option<(Time, usize, usize, Vec<u32>)>,
    failed: bool,
}

struct Sound {
    buffer: BufferId,
    track: usize,
    decoder: MultistreamDecoder,
    cursor: Option<Cursor>,
    /// Samples before this media time are dropped (after a seek).
    keep_from: Time,
    /// The media time of the first sample queued, and the frames queued.
    start: Option<Time>,
    queued: u64,
    pcm: Vec<i16>,
    playing: bool,
    working: bool,
    /// The track had nothing more to give last time (its end, or data not
    /// here yet): the sound card's clock stops there, so it doesn't lead.
    starved: bool,
}

impl Sound {
    fn stop(&mut self) {
        if self.playing {
            genesis::audio::flush();
        }
        self.playing = false;
        self.start = None;
        self.queued = 0;
    }

    /// The media time being heard.
    fn clock(&self) -> Option<Time> {
        let start = self.start?;
        let pending = (genesis::audio::pending().ok()? / 2) as u64;
        let heard = self.queued.saturating_sub(pending);
        Some(start + Time::from_ticks(heard as i64, RATE as u32))
    }
}

struct Player {
    video: Option<Video>,
    sound: Option<Sound>,
    /// Where the position was last time, and the model's count of seeks
    /// then (a new seek, or the position jumping, starts over).
    last: Option<Time>,
    seeks: u32,
    was_paused: bool,
}

/// Every media element's player, for one tab.
#[derive(Default)]
pub struct Players {
    players: BTreeMap<u32, Player>,
    /// Whose sound is going to the card.
    sounding: Option<ElementId>,
    /// The tab's clock started at (uptime ms).
    epoch: Option<u64>,
}

fn new_video(media: &Media, buffer: BufferId, track: usize) -> Option<Video> {
    let worker = Worker::start()?;
    let _ = media;
    Some(Video {
        buffer,
        track,
        worker,
        config: None,
        serial: 0,
        cursor: None,
        in_flight: 0,
        ready: VecDeque::new(),
        show_from: Time::ZERO,
        shown: None,
        rgb: None,
        failed: false,
    })
}

fn new_sound(media: &Media, buffer: BufferId, track: usize) -> Option<Sound> {
    let info = media.track_buffers(buffer).get(track)?.info();
    let head = OpusHead::parse(&info.config).ok()?;
    let decoder = MultistreamDecoder::new(&head, 2).ok()?;
    Some(Sound {
        buffer,
        track,
        decoder,

        cursor: None,
        keep_from: Time::ZERO,
        start: None,
        queued: 0,
        pcm: vec![0; MAX_FRAME * 2],
        playing: false,
        working: true,
        starved: false,
    })
}

impl Players {
    /// Moves every media element on: feeds decoders and the sound card,
    /// moves the model's clock, and fires its events. Returns whether
    /// anything shows differently.
    pub fn update(&mut self, scripts: &mut Scripts) -> bool {
        let now = genesis::uptime_ms();
        let epoch = *self.epoch.get_or_insert(now);
        let mut changed = false;
        {
            let mut host = scripts.media();
            let elements = host.all();
            let media = &mut host.media;
            // Players come and go with the elements' tracks.
            self.players.retain(|e, _| elements.iter().any(|(_, x)| x.0 == *e));
            for (_, e) in &elements {
                let tracks = media.playback_tracks(*e);
                let player = self.players.entry(e.0).or_insert(Player { video: None, sound: None, last: None, seeks: 0, was_paused: true });
                // Tracks that went away (a new load) drop their pipes.
                if player.video.as_ref().is_some_and(|v| !tracks.contains(&(v.buffer, v.track))) {
                    player.video = None;
                }
                if player.sound.as_ref().is_some_and(|s| !tracks.contains(&(s.buffer, s.track))) {
                    if let Some(s) = &mut player.sound {
                        s.stop();
                    }
                    player.sound = None;
                }
                for &(b, t) in &tracks {
                    let Some(tb) = media.track_buffers(b).get(t) else { continue };
                    match tb.kind {
                        TrackKind::Video if player.video.is_none() => player.video = new_video(media, b, t),
                        TrackKind::Audio if player.sound.is_none() => player.sound = new_sound(media, b, t),
                        _ => {}
                    }
                }
                changed |= step(player, media, *e, &mut self.sounding);
            }
            // The sound card's clock leads the element whose sound it plays.
            if let Some(e) = self.sounding {
                if let Some(Player { sound: Some(s), .. }) = self.players.get(&e.0) {
                    if let (false, Some(t)) = (s.starved, s.clock()) {
                        media.set_clock(e, t);
                    }
                }
            }
        }
        scripts.media_tick(now.saturating_sub(epoch) as f64);
        changed
    }

    /// Whether any element is playing (the browser keeps redrawing).
    pub fn playing(&self, scripts: &Scripts) -> bool {
        let host = scripts.media();
        host.all().iter().any(|&(_, e)| !host.media.paused(e))
    }

    /// The picture to show for an element, converted to `w` by `h`.
    pub fn picture(&mut self, element: ElementId, w: usize, h: usize) -> Option<(&[u32], usize, usize)> {
        let video = self.players.get_mut(&element.0)?.video.as_mut()?;
        let (pts, picture) = video.shown.as_ref()?;
        let (pw, ph) = picture.size();
        // Letterboxed: the picture's shape in the box.
        let scale = (w as f32 / pw.max(1) as f32).min(h as f32 / ph.max(1) as f32);
        let (dw, dh) = (((pw as f32 * scale) as usize).max(1), ((ph as f32 * scale) as usize).max(1));
        let fresh = video.rgb.as_ref().is_some_and(|(t, rw, rh, _)| *t == *pts && *rw == dw && *rh == dh);
        if !fresh {
            video.rgb = Some((*pts, dw, dh, picture.to_rgb(dw, dh)));
        }
        let (_, rw, rh, pixels) = video.rgb.as_ref()?;
        Some((pixels.as_slice(), *rw, *rh))
    }

    /// Stops all sound (the tab is closed or hidden).
    pub fn silence(&mut self) {
        for p in self.players.values_mut() {
            if let Some(s) = &mut p.sound {
                s.stop();
            }
        }
        self.sounding = None;
    }
}

/// One element's turn: decoding, sound, the picture to show. Returns
/// whether its picture changed.
fn step(player: &mut Player, media: &mut Media, e: ElementId, sounding: &mut Option<ElementId>) -> bool {
    let position = media.position(e);
    let paused = media.paused(e);
    let seeking = media.seeking(e);
    // A jump of the position is a seek: start over from there.
    let seeks = media.seek_count(e);
    let jumped = match player.last {
        // (The sound card's clock nudges the position back a little now and
        // then: that isn't a seek.)
        Some(last) => seeking || seeks != player.seeks || position + Time::ms(250) < last || position - last > Time::secs(1),
        None => true,
    };
    player.last = Some(position);
    player.seeks = seeks;
    let mut changed = false;
    if let Some(video) = &mut player.video {
        if jumped {
            restart_video(video, media, position);
        }
        changed |= run_video(video, media, e, position);
    }
    if let Some(sound) = &mut player.sound {
        let mine = sounding.is_none_or(|s| s == e);
        let should_play = !paused && !seeking && mine && media.ready_state(e) >= genesis_media::ReadyState::HaveFutureData;
        if should_play && (!sound.playing || jumped && !player.was_paused) {
            start_sound(sound, media, position);
            *sounding = Some(e);
        } else if !should_play && sound.playing {
            sound.stop();
            if *sounding == Some(e) {
                *sounding = None;
            }
        }
        if sound.playing {
            feed_sound(sound, media, e);
        }
    }
    player.was_paused = paused || seeking;
    changed
}

fn restart_video(video: &mut Video, media: &Media, position: Time) {
    video.worker.clear();
    video.serial = video.serial.wrapping_add(1);
    video.in_flight = 0;
    video.ready.clear();
    video.config = None;
    let tb = &media.track_buffers(video.buffer)[video.track];
    video.cursor = tb.seek(position);
    // Pictures before the position are decoded (they're needed) but not
    // shown; but keep what's shown until the new one comes.
    video.show_from = position;
}

/// Keeps the decoder busy, takes in what it made, and picks the picture
/// for `position`. Returns whether the shown picture changed.
fn run_video(video: &mut Video, media: &mut Media, e: ElementId, position: Time) -> bool {
    // Send frames until enough are on their way.
    let mut sizes = Vec::new();
    {
        let tb = &media.track_buffers(video.buffer)[video.track];
        if video.cursor.is_none() {
            video.cursor = tb.seek(position);
        }
        while !video.failed && video.in_flight + video.ready.len() < AHEAD {
            let Some(cursor) = video.cursor else { break };
            let Some((next, frame)) = tb.next(cursor) else { break };
            video.cursor = Some(next);
            if video.config != Some(frame.config) {
                let info = &tb.configs[frame.config as usize];
                video.serial = video.serial.wrapping_add(1);
                video.worker.send(Work::Start { codec: info.codec, config: info.config.clone(), serial: video.serial });
                video.config = Some(frame.config);
                if info.width > 0 && info.height > 0 {
                    sizes.push((info.width, info.height));
                }
            }
            video.worker.send(Work::Frame { data: frame.data.clone(), pts: frame.pts, serial: video.serial });
            video.in_flight += 1;
        }
    }
    for size in sizes {
        media.set_video_size(e, size);
    }
    for d in video.worker.take() {
        if d.serial != video.serial {
            continue;
        }
        video.in_flight = video.in_flight.saturating_sub(1);
        match d.picture {
            Ok(Some(p)) => video.ready.push_back((d.pts, p)),
            Ok(None) => {}
            Err(problem) => {
                video.failed = true;
                media.decode_error(e, problem);
            }
        }
    }
    // The picture to show: the latest whose time has come (the first
    // one, before playback has reached any).
    let mut changed = false;
    let mut dropped = 0;
    while let Some((pts, _)) = video.ready.front() {
        let due = *pts <= position;
        let before_seek = *pts < video.show_from && video.ready.get(1).is_some_and(|(next, _)| *next <= video.show_from);
        if before_seek {
            video.ready.pop_front();
            continue;
        }
        if due || video.shown.is_none() || video.show_from > Time::ZERO && video.shown.as_ref().is_some_and(|(t, _)| *t < video.show_from) {
            let next_due = video.ready.get(1).is_some_and(|(next, _)| *next <= position);
            let item = video.ready.pop_front().unwrap();
            if next_due {
                // Running late: skipped without showing (but pictures on
                // the way to a seek's target aren't dropped ones).
                if item.0 >= video.show_from {
                    dropped += 1;
                }
                continue;
            }
            if let Some((size_w, size_h)) = Some(item.1.size()) {
                media.set_video_size(e, (size_w as u32, size_h as u32));
            }
            video.shown = Some(item);
            changed = true;
            continue;
        }
        break;
    }
    if changed || dropped > 0 {
        media.count_frames(e, changed as u32, dropped);
    }
    changed
}

fn start_sound(sound: &mut Sound, media: &Media, position: Time) {
    sound.stop();
    sound.decoder.reset();
    let tb = &media.track_buffers(sound.buffer)[sound.track];
    // From the pre-roll before the position, so the decoder has settled.
    let preroll = tb.info().seek_preroll.max(Time::ms(80));
    sound.cursor = tb.seek(position - preroll).or_else(|| tb.seek(position));
    sound.keep_from = position;
    sound.playing = true;
}

fn feed_sound(sound: &mut Sound, media: &Media, e: ElementId) {
    if !sound.working {
        return;
    }
    let tb = &media.track_buffers(sound.buffer)[sound.track];
    let gain = if media.muted(e) { 0.0 } else { media.volume(e) };
    let gain_q15 = (gain * 32768.0) as i32;
    loop {
        let Ok(pending) = genesis::audio::pending() else {
            sound.working = false;
            return;
        };
        if pending / 2 >= SOUND_AHEAD {
            return;
        }
        let Some(cursor) = sound.cursor else { return };
        let Some((next, frame)) = tb.next(cursor) else {
            sound.starved = true;
            return;
        };
        sound.starved = false;
        sound.cursor = Some(next);
        if let Some(pre) = &frame.preroll {
            let _ = sound.decoder.decode(Some(pre), &mut sound.pcm);
        }
        let n = match sound.decoder.decode(Some(&frame.data), &mut sound.pcm) {
            Ok(n) => n,
            Err(_) => sound.decoder.decode(None, &mut sound.pcm).unwrap_or(0),
        };
        let samples = |t: Time| ((t.0 as i128 * RATE as i128) / 1_000_000_000) as usize;
        let trim = samples(frame.trim_start).min(n);
        let mut from = trim;
        let to = n.saturating_sub(samples(frame.trim_end));
        // Before where playback starts (the pre-roll): dropped. (Sample
        // `trim` is at the frame's time.)
        if frame.pts < sound.keep_from {
            from = from.max(trim + samples(sound.keep_from - frame.pts));
        }
        if from >= to {
            continue;
        }
        if sound.start.is_none() {
            sound.start = Some(frame.pts + Time::from_ticks((from - trim) as i64, RATE as u32));
        }
        let out = &mut sound.pcm[from * 2..to * 2];
        if gain_q15 != 32768 {
            for s in out.iter_mut() {
                *s = ((*s as i32 * gain_q15) >> 15) as i16;
            }
        }
        if genesis::audio::play(out).is_err() {
            sound.working = false;
            return;
        }
        sound.queued += (to - from) as u64;
    }
}

// Drawing.

/// Where an element's controls are, for clicks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    PlayPause,
    Bar,
    Mute,
    Fullscreen,
    Picture,
}

pub const BAR_HEIGHT: i32 = 36;

/// Which control is at (x, y) in a box at (bx, by, bw, bh).
pub fn control_at(x: i32, y: i32, bx: i32, by: i32, bw: i32, bh: i32, video: bool) -> Option<Control> {
    if x < bx || y < by || x >= bx + bw || y >= by + bh {
        return None;
    }
    let bar_top = by + bh - BAR_HEIGHT;
    if y < bar_top {
        return video.then_some(Control::Picture);
    }
    let rx = x - bx;
    Some(if rx < 40 {
        Control::PlayPause
    } else if rx >= bw - 40 && video {
        Control::Fullscreen
    } else if rx >= bw - if video { 80 } else { 40 } {
        Control::Mute
    } else {
        Control::Bar
    })
}

/// The bar's track, across the box: (x, width).
fn track_span(bx: i32, bw: i32, video: bool) -> (i32, i32) {
    let right = if video { 80 } else { 40 };
    let left = bx + 40 + 96;
    (left, (bx + bw - right - 8 - left).max(10))
}

/// The time a click on the bar at `x` goes to (seconds).
pub fn bar_time(x: i32, bx: i32, bw: i32, video: bool, duration: f64) -> f64 {
    let (left, width) = track_span(bx, bw, video);
    let f = ((x - left) as f64 / width as f64).clamp(0.0, 1.0);
    if duration.is_finite() { f * duration } else { 0.0 }
}

fn clock(seconds: f64) -> String {
    if !seconds.is_finite() {
        return String::from("--:--");
    }
    let s = seconds.max(0.0) as u64;
    if s >= 3600 { alloc::format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { alloc::format!("{}:{:02}", s / 60, s % 60) }
}

/// The controls along the bottom of a box: play or pause, the time, the
/// bar (what's buffered, where it is), mute, full screen.
pub fn draw_controls(window: &mut Window, media: &Media, e: ElementId, bx: i32, by: i32, bw: i32, bh: i32, video: bool) {
    let y = by + bh - BAR_HEIGHT;
    window.blend_rect(bx, y, bw, BAR_HEIGHT, Color(0, 0, 0), 150);
    let white = Color(255, 255, 255);
    let faint = Color(160, 160, 170);
    let cy = y + BAR_HEIGHT / 2;
    // Play (a triangle) or pause (two bars).
    if media.paused(e) {
        for row in 0..14 {
            let w = if row < 7 { row + 1 } else { 14 - row };
            window.fill_rect(bx + 15, cy - 7 + row, w, 1, white);
        }
    } else {
        window.fill_rect(bx + 14, cy - 7, 4, 14, white);
        window.fill_rect(bx + 22, cy - 7, 4, 14, white);
    }
    let duration = media.duration(e);
    let text = alloc::format!("{} / {}", clock(media.current_time(e)), clock(duration));
    window.draw_text(bx + 42, cy - 8, &text, white);
    let (tx, tw) = track_span(bx, bw, video);
    window.fill_rect(tx, cy - 2, tw, 4, Color(90, 90, 100));
    if duration.is_finite() && duration > 0.0 {
        for (s, end) in media.buffered(e).to_secs() {
            let x0 = tx + (s / duration * tw as f64) as i32;
            let x1 = tx + (end / duration * tw as f64) as i32;
            window.fill_rect(x0, cy - 2, (x1 - x0).max(1), 4, faint);
        }
        let at = tx + (media.current_time(e) / duration * tw as f64) as i32;
        window.fill_rect(tx, cy - 2, (at - tx).max(0), 4, Color(255, 64, 64));
        window.fill_rect(at - 5, cy - 5, 10, 10, white);
    }
    // Mute: a speaker, crossed out when muted.
    let mx = bx + bw - if video { 72 } else { 32 };
    window.fill_rect(mx, cy - 3, 5, 6, white);
    for row in 0..12 {
        let reach = (row as i32 - 6).abs();
        window.fill_rect(mx + 5, cy - 6 + row, 6 - reach.min(5), 1, white);
    }
    if media.muted(e) || media.volume(e) == 0.0 {
        for d in 0..10 {
            window.fill_rect(mx + 13 + d, cy - 5 + d, 2, 1, Color(255, 80, 80));
        }
    }
    if video {
        // Full screen: four corners.
        let fx = bx + bw - 30;
        for (dx, dy) in [(0, 0), (12, 0), (0, 10), (12, 10)] {
            window.fill_rect(fx + dx, cy - 6 + dy, 6, 2, white);
            let vx = if dx == 0 { fx } else { fx + 16 };
            window.fill_rect(vx, cy - 6 + dy.min(6), 2, 6, white);
        }
    }
}
