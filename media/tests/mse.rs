//! Media Source Extensions with real media: local WebM files are cut into
//! DASH-style segments (and rewritten as fragmented MP4) by tests/common,
//! appended the way a site's player appends them, and what comes out of
//! the track buffers is checked against the files' own packets — and
//! decoded, against decoding the files directly.
//!
//! The media isn't in the repository: av-test-20s.webm is made by
//! audio/tools/make_test_webm.py from the official VP9 and Opus vectors
//! (see docs/video.md), into %LOCALAPPDATA%\genesis-os\opus\avtest (or
//! MEDIA_TEST_DIR). Without it these tests say so and pass.
//!
//!   cargo test -p genesis-media --release --test mse -- --nocapture

mod common;

use common::*;
use genesis_media::parser::TrackKind;
use genesis_media::track::{Frame, TrackBuffer};
use genesis_media::*;

const CLIP: &str = "av-test-20s.webm";

fn clip() -> Option<Source> {
    match media_file(CLIP) {
        Some(d) => Some(read_webm(&d)),
        None => {
            eprintln!("{CLIP} not found (see tests/mse.rs): skipped");
            None
        }
    }
}

/// A page with one `<video>` playing a MediaSource, and a log of what it
/// fired, as "target:event".
struct Page {
    m: Media,
    el: ElementId,
    src: SourceId,
    log: Vec<String>,
    bufs: Vec<BufferId>,
}

impl Page {
    fn new() -> Page {
        let mut m = Media::new();
        m.config.autoplay = AutoplayPolicy::Allowed;
        let el = m.create_element(ElementKind::Video);
        let src = m.create_source();
        m.set_src(el, Src::MediaSource(src));
        let mut p = Page { m, el, src, log: Vec::new(), bufs: Vec::new() };
        p.run();
        assert_eq!(p.m.source_state(src), SourceState::Open);
        p
    }

    /// Runs the parallel work and collects what was queued.
    fn run(&mut self) {
        self.m.process();
        for t in self.m.take_tasks() {
            let s = match t {
                Task::Event(target, e) => {
                    let who = match target {
                        Target::Element(_) => "el".to_string(),
                        Target::Source(_) => "ms".to_string(),
                        Target::Buffer(b) => format!("sb{}", self.bufs.iter().position(|&x| x == b).unwrap_or(99)),
                        Target::SourceBuffers(_) => "sbl".to_string(),
                        Target::ActiveSourceBuffers(_) => "active".to_string(),
                    };
                    format!("{who}:{}", e.name())
                }
                Task::ResolvePlay(_, ids) => format!("resolve{ids:?}"),
                Task::RejectPlay(_, ids, e) => format!("reject{ids:?}:{}", e.name()),
                Task::Fetch { url, .. } => format!("fetch:{url}"),
                Task::CancelFetch(_) => "cancel-fetch".to_string(),
            };
            self.log.push(s);
        }
    }

    fn take_log(&mut self) -> Vec<String> {
        self.run();
        std::mem::take(&mut self.log)
    }

    fn add(&mut self, t: &str) -> BufferId {
        let b = self.m.add_source_buffer(self.src, t).expect("addSourceBuffer");
        self.bufs.push(b);
        b
    }

    fn append(&mut self, b: BufferId, data: &[u8]) {
        self.m.append_buffer(b, data).expect("appendBuffer");
        assert!(self.m.updating(b));
        self.run();
        assert!(!self.m.updating(b), "still updating");
    }

    fn buffered(&self) -> Vec<(f64, f64)> {
        self.m.buffered(self.el).to_secs()
    }
}

fn frames(tb: &TrackBuffer) -> Vec<&Frame> {
    tb.gops().iter().flat_map(|g| g.frames.iter()).collect()
}

fn track<'a>(m: &'a Media, b: BufferId, kind: TrackKind) -> &'a TrackBuffer {
    m.track_buffers(b).iter().find(|t| t.kind == kind).expect("track")
}

fn ms(t: Time) -> f64 {
    t.0 as f64 / 1e6
}

/// Every frame of the source track is in the track buffer, in order, with
/// its bytes, its keyframe flag and its time (less the codec delay, for
/// sound); and the frames follow each other without gaps.
fn check_frames(src: &Source, number: u64, tb: &TrackBuffer) {
    let want = src.packets_of(number);
    let got = frames(tb);
    assert_eq!(got.len(), want.len(), "frame count of track {number}");
    let delay = src.tracks.iter().find(|t| t.number == number).unwrap().codec_delay_ns as i64;
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(&*g.data, &w.data[..], "frame {i}'s bytes");
        assert_eq!(g.key, w.key || tb.kind == TrackKind::Audio, "frame {i}'s keyframe flag");
        let expect = (w.time_ns - delay).max(0);
        assert!((g.pts.0 - expect).abs() <= 1_000_000, "frame {i}: pts {} ms, expected {} ms", ms(g.pts), expect as f64 / 1e6);
        assert!(g.duration > Time::ZERO, "frame {i} has no duration");
        if let Some(n) = got.get(i + 1) {
            assert!((g.end().0 - n.pts.0).abs() <= 1_000_000, "gap after frame {i}: {} -> {}", ms(g.end()), ms(n.pts));
        }
    }
}

#[test]
fn whole_file_in_one_append() {
    let Some(src) = clip() else { return };
    let data = media_file(CLIP).unwrap();
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9, opus\"");
    p.take_log();
    p.append(b, &data);
    let log = p.take_log();
    assert_eq!(
        log,
        [
            "sb0:updatestart",
            // The initialization segment: the file's Duration (20 s).
            "el:durationchange",
            "active:addsourcebuffer",
            "el:resize",
            "el:loadedmetadata",
            // The frames.
            "el:loadeddata",
            "el:canplay",
            "el:canplaythrough",
            // The sound runs past 20 s, so the duration grows to its end.
            "el:durationchange",
            "sb0:update",
            "sb0:updateend"
        ],
        "events"
    );
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveEnoughData);
    assert_eq!(p.m.video_size(p.el), (352, 288));
    let end = last_end(&p.m, b);
    assert!(end > Time::secs(20));
    assert_eq!(p.m.duration(p.el), end.as_secs_f64());
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    check_frames(&src, v, track(&p.m, b, TrackKind::Video));
    check_frames(&src, a, track(&p.m, b, TrackKind::Audio));
    // The first sound starts 6.5 ms before zero: the append window trims
    // exactly the pre-skip.
    let first = frames(track(&p.m, b, TrackKind::Audio))[0];
    assert_eq!(first.pts, Time::ZERO);
    assert_eq!(first.trim_start, Time::from_ticks(312, 48000));
    // Buffered: where both tracks have frames.
    let buffered = p.buffered();
    assert_eq!(buffered.len(), 1, "{buffered:?}");
    assert_eq!(buffered[0].0, 0.0);
    let video_end = frames(track(&p.m, b, TrackKind::Video)).last().unwrap().end();
    assert_eq!(buffered[0].1, video_end.as_secs_f64(), "{buffered:?}");
    p.m.end_of_stream(p.src, None).unwrap();
    let log = p.take_log();
    assert_eq!(log, ["ms:sourceended", "el:progress", "el:suspend"]);
    assert_eq!(p.m.network_state(p.el), NetworkState::Idle);
    // Ended: the last range reaches the end of all the media.
    assert_eq!(p.buffered(), [(0.0, end.as_secs_f64())]);
}

/// The latest frame end in a SourceBuffer.
fn last_end(m: &Media, b: BufferId) -> Time {
    m.track_buffers(b).iter().flat_map(|t| frames(t).into_iter().map(|f| f.end())).max().unwrap()
}

#[test]
fn dash_streams_play_to_the_end() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(2_000_000_000);
    let video = webm_stream(&src, &[v], &cuts, false);
    let audio = webm_stream(&src, &[a], &cuts, true);
    eprintln!("{} video segments, {} audio segments (unknown-size clusters)", video.segments.len(), audio.segments.len());
    assert!(video.segments.len() >= 6);
    let mut p = Page::new();
    let vb = p.add("video/webm; codecs=\"vp09.00.10.08\"");
    let ab = p.add("audio/webm; codecs=\"opus\"");
    assert_eq!(p.take_log(), ["el:loadstart", "ms:sourceopen", "sbl:addsourcebuffer", "sbl:addsourcebuffer"]);
    p.append(vb, &video.init);
    // One SourceBuffer's initialization segment isn't enough.
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveNothing);
    p.append(ab, &audio.init);
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveMetadata);
    let log = p.take_log();
    assert_eq!(
        log,
        [
            "sb0:updatestart",
            "el:durationchange",
            "active:addsourcebuffer",
            "sb0:update",
            "sb0:updateend",
            "sb1:updatestart",
            "active:addsourcebuffer",
            "el:resize",
            "el:loadedmetadata",
            "sb1:update",
            "sb1:updateend"
        ]
    );
    // play() before there's data: it waits.
    let promise = p.m.play(p.el).unwrap();
    assert_eq!(p.take_log(), ["el:play", "el:waiting"]);
    // Video first, then audio, a segment at a time, as players do.
    p.append(vb, &video.segments[0]);
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveMetadata, "no sound yet");
    p.append(ab, &audio.segments[0]);
    let log = p.take_log();
    assert!(log.contains(&"el:loadeddata".to_string()) && log.contains(&"el:playing".to_string()), "{log:?}");
    assert!(log.contains(&format!("resolve[{promise}]")), "{log:?}");
    let first_end = video.starts[1] as f64 / 1e9;
    let b = p.buffered();
    assert!((b[0].1 - first_end).abs() < 0.05, "buffered {b:?}, segment ends at {first_end}");

    // Play through the first segment: the clock runs, then data runs out.
    let mut now = Time::ZERO;
    p.m.tick(now);
    let mut updates = 0;
    for _ in 0..400 {
        now += Time::ms(20);
        p.m.tick(now);
        let log = p.take_log();
        updates += log.iter().filter(|e| *e == "el:timeupdate").count();
        if log.contains(&"el:waiting".to_string()) {
            break;
        }
    }
    let pos = p.m.position(p.el);
    assert!((pos.as_secs_f64() - p.buffered()[0].1).abs() < 0.001, "stopped at {pos:?}, buffered {:?}", p.buffered());
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveCurrentData);
    assert!(updates >= (first_end / 0.25) as usize - 1, "{updates} timeupdates");
    // The rest arrives; playback resumes and reaches the end.
    for i in 1..video.segments.len().max(audio.segments.len()) {
        if let Some(s) = video.segments.get(i) {
            p.append(vb, s);
        }
        if let Some(s) = audio.segments.get(i) {
            p.append(ab, s);
        }
    }
    let log = p.take_log();
    assert!(log.contains(&"el:playing".to_string()), "resumes: {log:?}");
    p.m.end_of_stream(p.src, None).unwrap();
    p.take_log();
    let mut ended = false;
    for _ in 0..2000 {
        now += Time::ms(20);
        p.m.tick(now);
        let log = p.take_log();
        if log.contains(&"el:ended".to_string()) {
            assert_eq!(&log[log.len() - 3..], ["el:timeupdate", "el:pause", "el:ended"]);
            ended = true;
            break;
        }
        assert!(!log.contains(&"el:waiting".to_string()), "stalled at {:?}: {log:?}", p.m.position(p.el));
    }
    assert!(ended, "didn't end; at {:?} of {}", p.m.position(p.el), p.m.duration(p.el));
    assert!(p.m.ended(p.el) && p.m.paused(p.el));
    assert_eq!(p.m.current_time(p.el), p.m.duration(p.el));
    let played = p.m.played(p.el).to_secs();
    assert_eq!(played.len(), 1);
    assert!(played[0].0 == 0.0 && (played[0].1 - p.m.duration(p.el)).abs() < 1e-6, "{played:?}");
    check_frames(&src, v, track(&p.m, vb, TrackKind::Video));
    check_frames(&src, a, track(&p.m, ab, TrackKind::Audio));
    // play() again starts from the beginning.
    p.m.play(p.el).unwrap();
    let log = p.take_log();
    assert_eq!(&log[..3], ["el:seeking", "el:play", "el:playing"], "{log:?}");
    assert_eq!(p.m.current_time(p.el), 0.0);
}

#[test]
fn appends_cut_anywhere_give_the_same_frames() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    for unknown in [false, true] {
        let stream = webm_stream(&src, &[v, a], &cuts, unknown);
        let all = stream.all();
        let mut whole = Page::new();
        let wb = whole.add("video/webm; codecs=\"vp9,opus\"");
        whole.append(wb, &all);
        for seed in [1, 2, 3] {
            let mut p = Page::new();
            let b = p.add("video/webm; codecs=\"vp9,opus\"");
            let mut rng = Lcg(seed);
            let mut at = 0;
            let mut appends = 0;
            while at < all.len() {
                // Mostly small pieces, some single bytes, some large.
                let n = match rng.next(4) {
                    0 => 1,
                    1 => 1 + rng.next(16),
                    2 => 1 + rng.next(3000),
                    _ => 1 + rng.next(60000),
                };
                let end = (at + n).min(all.len());
                p.append(b, &all[at..end]);
                at = end;
                appends += 1;
            }
            for kind in [TrackKind::Video, TrackKind::Audio] {
                let x = frames(track(&p.m, b, kind));
                let y = frames(track(&whole.m, wb, kind));
                assert_eq!(x.len(), y.len(), "{kind:?} frames, seed {seed}, unknown sizes {unknown}");
                for (f, g) in x.iter().zip(&y) {
                    assert_eq!((f.pts, f.dts, f.duration, f.key), (g.pts, g.dts, g.duration, g.key));
                    assert_eq!(&*f.data, &*g.data);
                }
            }
            assert_eq!(p.buffered(), whole.buffered());
            eprintln!("seed {seed}, unknown sizes {unknown}: {appends} appends, same frames");
        }
        check_frames(&src, v, track(&whole.m, wb, TrackKind::Video));
        check_frames(&src, a, track(&whole.m, wb, TrackKind::Audio));
    }
}

#[test]
fn fragmented_mp4_gives_the_same_frames_as_webm() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let webm_v = webm_stream(&src, &[v], &cuts, false);
    let webm_a = webm_stream(&src, &[a], &cuts, false);
    let mp4_v = mp4_stream(&src, &[v], &cuts);
    let mp4_a = mp4_stream(&src, &[a], &cuts);
    let mp4_muxed = mp4_stream(&src, &[v, a], &cuts);
    let mut w = Page::new();
    let wv = w.add("video/webm; codecs=\"vp9\"");
    let wa = w.add("audio/webm; codecs=\"opus\"");
    w.append(wv, &webm_v.all());
    w.append(wa, &webm_a.all());
    let mut m = Page::new();
    let mv = m.add("video/mp4; codecs=\"vp09.00.10.08\"");
    let ma = m.add("audio/mp4; codecs=\"opus\"");
    m.append(mv, &mp4_v.init);
    m.append(ma, &mp4_a.init);
    assert_eq!(m.m.ready_state(m.el), ReadyState::HaveMetadata);
    assert_eq!(m.m.duration(m.el), 20.0);
    assert_eq!(m.m.video_size(m.el), (352, 288));
    for i in 0..mp4_v.segments.len() {
        m.append(mv, &mp4_v.segments[i]);
        m.append(ma, &mp4_a.segments[i]);
    }
    let mut x = Page::new();
    let xb = x.add("video/mp4; codecs=\"vp09.00.10.08, opus\"");
    // The muxed stream in odd pieces.
    let all = mp4_muxed.all();
    for chunk in all.chunks(777) {
        x.append(xb, chunk);
    }
    for (kind, wb, mb) in [(TrackKind::Video, wv, mv), (TrackKind::Audio, wa, ma)] {
        let fw = frames(track(&w.m, wb, kind));
        let fm = frames(track(&m.m, mb, kind));
        let fx = frames(track(&x.m, xb, kind));
        assert_eq!(fw.len(), fm.len(), "{kind:?}");
        assert_eq!(fw.len(), fx.len(), "{kind:?}");
        for (i, (a, b)) in fw.iter().zip(&fm).enumerate() {
            assert_eq!(&*a.data, &*b.data, "{kind:?} frame {i}");
            assert_eq!(a.key, b.key, "{kind:?} frame {i}");
            // WebM's millisecond timecodes against MP4's timescale.
            assert!((a.pts.0 - b.pts.0).abs() <= 1_000_000, "{kind:?} frame {i}: {} vs {}", ms(a.pts), ms(b.pts));
            assert!((a.duration.0 - b.duration.0).abs() <= 1_000_000, "{kind:?} frame {i} duration");
            assert_eq!(a.trim_start, b.trim_start, "{kind:?} frame {i} trim");
        }
        for (a, b) in fm.iter().zip(&fx) {
            assert_eq!((a.pts, a.dts, a.duration, a.key), (b.pts, b.dts, b.duration, b.key));
            assert_eq!(&*a.data, &*b.data);
        }
    }
    let (bw, bm) = (w.buffered(), m.buffered());
    assert_eq!(bw.len(), 1);
    assert_eq!(bm.len(), 1);
    assert!((bw[0].1 - bm[0].1).abs() < 0.002, "{bw:?} {bm:?}");
    eprintln!("WebM buffered {bw:?}, MP4 buffered {bm:?}");
    // What Chrome reported for these same MP4 segments (media/examples/
    // segment.rs's page, 1 Dec 2026): the edit list moves the sound back by
    // its pre-skip, and once ended the last range reaches the sound's end.
    m.m.end_of_stream(m.src, None).unwrap();
    m.run();
    assert_eq!(m.m.duration(m.el), 20.0735);
    assert_eq!(m.buffered(), [(0.0, 20.0735)]);
    assert_eq!(m.m.seekable(m.el).to_secs(), [(0.0, 20.0735)]);
}

#[test]
fn seeking_where_nothing_is_buffered_waits_for_data() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v, a], &cuts, false);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9,opus\"");
    p.append(b, &stream.init);
    p.append(b, &stream.segments[0]);
    p.m.play(p.el).unwrap();
    p.m.tick(Time::ZERO);
    p.m.tick(Time::ms(500));
    p.take_log();
    // Seek into the fourth segment, not appended yet.
    let target = (stream.starts[3] as f64 / 1e9) + 0.5;
    p.m.set_current_time(p.el, target);
    assert!(p.m.seeking(p.el));
    let log = p.take_log();
    assert_eq!(log, ["el:seeking", "el:timeupdate", "el:waiting"]);
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveMetadata);
    // A segment elsewhere doesn't finish it.
    p.append(b, &stream.segments[1]);
    assert!(p.m.seeking(p.el));
    let log = p.take_log();
    assert!(!log.contains(&"el:seeked".to_string()), "{log:?}");
    // The segment it's in does.
    p.append(b, &stream.segments[3]);
    let log = p.take_log();
    assert!(!p.m.seeking(p.el));
    let at = log.iter().position(|e| e == "el:seeked").expect("seeked");
    assert_eq!(log[at - 1], "el:timeupdate");
    assert!(log.contains(&"el:playing".to_string()), "{log:?}");
    assert!((p.m.current_time(p.el) - target).abs() < 1e-9);
    // Two ranges now: [0, s2), [s3, s4).
    let r = p.buffered();
    assert_eq!(r.len(), 2, "{r:?}");
    // The decoders start at the random access point before the target.
    let tb = track(&p.m, b, TrackKind::Video);
    let c = tb.seek(Time::from_secs_f64(target).unwrap()).expect("a GOP to start from");
    let (_, f) = tb.next(c).unwrap();
    assert!(f.key);
    assert!((f.pts.0 - stream.starts[3]).abs() <= 1_000_000);
}

#[test]
fn remove_takes_whole_gops_and_stalls_playback_inside() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v, a], &cuts, false);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9,opus\"");
    p.append(b, &stream.all());
    p.m.end_of_stream(p.src, None).unwrap();
    p.take_log();
    let s = |i: usize| stream.starts[i] as f64 / 1e9;
    // Remove from mid-GOP 1 to mid-GOP 2: video goes up to GOP 3's random
    // access point (what's left of GOP 2 can't be decoded).
    let (from, to) = (s(1) + 1.0, s(2) + 1.0);
    p.m.remove(b, from, to).unwrap();
    assert!(p.m.updating(b));
    assert_eq!(p.take_log(), ["ms:sourceopen", "sb0:updatestart", "sb0:update", "sb0:updateend"]);
    let vt = track(&p.m, b, TrackKind::Video);
    let vr = vt.ranges().to_secs();
    assert_eq!(vr.len(), 2, "{vr:?}");
    assert!((vr[0].1 - from).abs() < 0.04, "video kept to the cut: {vr:?}");
    assert!((vr[1].0 - s(3)).abs() < 0.002, "video resumes at the next keyframe: {vr:?}");
    // Sound: every frame is a random access point, so it's cut at the
    // frames around the range (this clip has 20 to 60 ms frames).
    let at = track(&p.m, b, TrackKind::Audio);
    let longest = frames(at).iter().map(|f| f.duration.as_secs_f64()).fold(0.0, f64::max);
    let ar = at.ranges().to_secs();
    assert!(ar[0].1 >= from && ar[0].1 - from < longest, "audio cut at {from}: {ar:?}");
    assert!(ar[1].0 >= to && ar[1].0 - to < longest, "audio resumes at {to}: {ar:?}");
    // The element's buffered is the intersection.
    assert_eq!(p.buffered().len(), 2);
    // Playing into the hole stops there.
    p.m.set_current_time(p.el, from - 0.5);
    p.m.play(p.el).unwrap();
    let mut now = Time::ZERO;
    p.m.tick(now);
    p.take_log();
    let mut waited = false;
    for _ in 0..100 {
        now += Time::ms(20);
        p.m.tick(now);
        if p.take_log().contains(&"el:waiting".to_string()) {
            waited = true;
            break;
        }
    }
    assert!(waited);
    assert!((p.m.position(p.el).as_secs_f64() - p.buffered()[0].1).abs() < 1e-6);
    // Removing where it's playing drops it to HAVE_METADATA.
    p.m.remove(b, from - 1.0, from).unwrap();
    p.run();
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveMetadata);
}

#[test]
fn sequence_mode_and_timestamp_offset() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v, a], &cuts, false);
    let video = webm_stream(&src, &[v], &cuts, false);
    let first = stream.starts[1] as f64 / 1e9;
    // Sequence mode: the same segment three times plays three times over.
    // (One track, as players use it: with two, each copy would start after
    // the longer track's end.)
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.m.set_mode(b, AppendMode::Sequence).unwrap();
    p.append(b, &video.init);
    for _ in 0..3 {
        p.append(b, &video.segments[0]);
    }
    let r = p.buffered();
    assert_eq!(r.len(), 1, "{r:?}");
    assert!((r[0].1 - 3.0 * first).abs() < 0.05, "{r:?} (segment is {first} s)");
    assert!((p.m.timestamp_offset(b) - 2.0 * first).abs() < 0.05);
    let n = frames(track(&p.m, b, TrackKind::Video)).len();
    assert_eq!(n, 3 * src.packets_of(v).iter().filter(|q| (q.time_ns as f64) < first * 1e9).count());
    // Segments mode with an offset: the media moves along the timeline.
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9,opus\"");
    p.m.set_timestamp_offset(b, 100.0).unwrap();
    p.append(b, &stream.init);
    p.append(b, &stream.segments[0]);
    let r = p.buffered();
    assert!((r[0].0 - 100.0).abs() < 1e-6 && (r[0].1 - 100.0 - first).abs() < 0.05, "{r:?}");
    // The duration grew to cover it.
    assert!(p.m.duration(p.el) >= r[0].1 - 1e-6);
    // timestampOffset can't change in the middle of a media segment.
    let cut = stream.segments[1].len() / 2;
    p.append(b, &stream.segments[1][..cut]);
    assert_eq!(p.m.set_timestamp_offset(b, 0.0), Err(DomError::InvalidState));
    // abort() ends the segment and resets the append window.
    p.m.abort(b).unwrap();
    p.m.set_timestamp_offset(b, 0.0).unwrap();
}

#[test]
fn append_window_trims_sound_and_drops_pictures() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v, a], &cuts, false);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9,opus\"");
    assert_eq!(p.m.set_append_window_start(b, 5.0), Ok(()));
    assert_eq!(p.m.set_append_window_end(b, 4.0), Err(DomError::Type));
    p.m.set_append_window_end(b, 12.01).unwrap();
    p.append(b, &stream.all());
    let ar = track(&p.m, b, TrackKind::Audio).ranges().to_secs();
    assert_eq!(ar.len(), 1);
    assert!((ar[0].0 - 5.0).abs() < 1e-9, "sound starts exactly at the window: {ar:?}");
    // ...and ends exactly at its end too (Chrome trims sound at both ends;
    // the spec would drop the frame that crosses the end).
    assert!((ar[0].1 - 12.01).abs() < 1e-9, "{ar:?}");
    let af = frames(track(&p.m, b, TrackKind::Audio));
    assert!(af[0].trim_start > Time::ZERO, "the first sound frame is trimmed");
    assert!(af.last().unwrap().trim_end > Time::ZERO, "and the last");
    assert!(af[0].preroll.is_some(), "the frame before the window is its preroll");
    // Pictures start at the first keyframe inside the window.
    let first_key = src.packets_of(v).iter().find(|q| q.key && q.time_ns >= 5_000_000_000).unwrap().time_ns;
    let vf = frames(track(&p.m, b, TrackKind::Video));
    assert!(vf[0].key && (vf[0].pts.0 - first_key).abs() <= 1_000_000, "video starts at {} ms", ms(vf[0].pts));
    assert!(vf.last().unwrap().end() <= Time::from_secs_f64(12.01).unwrap());
}

#[test]
fn appending_again_replaces_frames() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v, a], &cuts, false);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9,opus\"");
    p.append(b, &stream.all());
    let before: Vec<(Time, usize)> = frames(track(&p.m, b, TrackKind::Video)).iter().map(|f| (f.pts, f.data.len())).collect();
    let bytes = track(&p.m, b, TrackKind::Video).bytes();
    // A player re-fetching segments 2 and 1 (in that order).
    p.append(b, &stream.segments[2]);
    p.append(b, &stream.segments[1]);
    let after: Vec<(Time, usize)> = frames(track(&p.m, b, TrackKind::Video)).iter().map(|f| (f.pts, f.data.len())).collect();
    assert_eq!(before, after);
    assert_eq!(bytes, track(&p.m, b, TrackKind::Video).bytes());
    check_frames(&src, v, track(&p.m, b, TrackKind::Video));
    check_frames(&src, a, track(&p.m, b, TrackKind::Audio));
    assert_eq!(p.buffered().len(), 1);
}

#[test]
fn errors() {
    let mut m = Media::new();
    assert!(!m.is_type_supported("video/webm; codecs=\"vp8\""));
    let el = m.create_element(ElementKind::Video);
    let s = m.create_source();
    // Not attached yet: closed.
    assert_eq!(m.add_source_buffer(s, "video/webm"), Err(DomError::InvalidState));
    m.set_src(el, Src::MediaSource(s));
    m.process();
    assert_eq!(m.add_source_buffer(s, ""), Err(DomError::Type));
    assert_eq!(m.add_source_buffer(s, "video/webm; codecs=\"vp8\""), Err(DomError::NotSupported));
    assert_eq!(m.add_source_buffer(s, "video/mp4; codecs=\"avc1.42E01E\""), Err(DomError::NotSupported));
    let b = m.add_source_buffer(s, "video/webm; codecs=\"vp9\"").unwrap();
    m.append_buffer(b, b"not a webm stream at all").unwrap();
    assert_eq!(m.append_buffer(b, b"x"), Err(DomError::InvalidState), "updating");
    m.process();
    let tasks: Vec<String> = m
        .take_tasks()
        .into_iter()
        .filter_map(|t| if let Task::Event(_, e) = t { Some(e.name().to_string()) } else { None })
        .collect();
    assert_eq!(&tasks[tasks.len() - 5..], ["updatestart", "error", "updateend", "sourceended", "error"]);
    assert_eq!(m.error(el).unwrap().code, MediaErrorCode::SrcNotSupported);
    assert_eq!(m.source_state(s), SourceState::Ended);
    // Once the element has an error, appends are refused.
    assert_eq!(m.append_buffer(b, b"x"), Err(DomError::InvalidState));
    assert_eq!(m.play(el), Err(DomError::NotAllowed), "the autoplay policy is checked first");
    m.user_activation();
    assert_eq!(m.play(el), Err(DomError::NotSupported));
}

#[test]
fn media_segment_before_init_and_wrong_codecs_are_errors() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v, a], &cuts, false);
    // A cluster first.
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9,opus\"");
    p.take_log();
    p.m.append_buffer(b, &stream.segments[0]).unwrap();
    let log = p.take_log();
    assert!(log.contains(&"sb0:error".to_string()), "{log:?}");
    // Audio in a SourceBuffer made for video only.
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.take_log();
    p.m.append_buffer(b, &stream.init).unwrap();
    assert!(p.take_log().contains(&"sb0:error".to_string()));
    // A VP8 track.
    let mut src8 = src.clone();
    src8.tracks.iter_mut().find(|t| t.video).unwrap().codec = "V_VP8".into();
    let s8 = webm_stream(&src8, &[v], &cuts, false);
    let mut p = Page::new();
    let b = p.add("video/webm");
    p.take_log();
    p.m.append_buffer(b, &s8.init).unwrap();
    assert!(p.take_log().contains(&"sb0:error".to_string()));
}

#[test]
fn a_url_plays_through_the_same_machinery() {
    let Some(src) = clip() else { return };
    let data = media_file(CLIP).unwrap();
    let mut m = Media::new();
    m.config.autoplay = AutoplayPolicy::Allowed;
    let el = m.create_element(ElementKind::Video);
    m.set_autoplay(el, true);
    m.set_src(el, Src::Url("http://example.test/av-test-20s.webm".into()));
    m.process();
    let tasks = m.take_tasks();
    let generation = match &tasks[..] {
        [Task::Event(_, Event::LoadStart), Task::Fetch { generation, url, .. }] => {
            assert_eq!(url, "http://example.test/av-test-20s.webm");
            *generation
        }
        t => panic!("{t:?}"),
    };
    // The bytes come in pieces.
    for chunk in data.chunks(64 * 1024) {
        assert!(m.feed(el, generation, chunk));
    }
    m.feed_end(el, generation);
    m.process();
    let names: Vec<&str> = m.take_tasks().iter().filter_map(|t| if let Task::Event(_, e) = t { Some(e.name()) } else { None }).collect();
    assert_eq!(
        names,
        [
            "durationchange",
            "resize",
            "loadedmetadata",
            "loadeddata",
            "canplay",
            // HAVE_ENOUGH_DATA: autoplay starts it, then canplaythrough.
            "play",
            "playing",
            "canplaythrough",
            "durationchange",
            "progress",
            "suspend"
        ],
    );
    let d = m.duration(el);
    assert!(d > 20.0 && d < 20.1, "{d}");
    assert_eq!(m.seekable(el).to_secs(), [(0.0, d)]);
    let tracks = m.playback_tracks(el);
    assert_eq!(tracks.len(), 2);
    let (b, _) = tracks[0];
    check_frames(&src, src.video().unwrap().number, track(&m, b, TrackKind::Video));
    // Autoplayed: it runs to the end.
    let mut now = Time::ZERO;
    for _ in 0..1100 {
        now += Time::ms(20);
        m.tick(now);
    }
    assert!(m.ended(el));
    // A new src: abort, emptied, the fetch stops.
    m.take_tasks();
    m.set_src(el, Src::None);
    m.process();
    let t = m.take_tasks();
    assert!(matches!(&t[..], [Task::Event(_, Event::Abort), Task::Event(_, Event::Emptied), Task::CancelFetch(_), ..]), "{t:?}");
    assert_eq!(m.network_state(el), NetworkState::Empty);
    assert!(m.duration(el).is_nan());
}

#[test]
fn autoplay_policy_and_volume() {
    let mut m = Media::new();
    let el = m.create_element(ElementKind::Video);
    assert_eq!(m.play(el), Err(DomError::NotAllowed), "sound needs the user's say");
    m.set_muted(el, true);
    assert!(m.play(el).is_ok(), "muted media may play");
    m.user_activation();
    m.set_muted(el, false);
    assert!(!m.paused(el));
    assert_eq!(m.set_volume(el, 1.5), Err(DomError::IndexSize));
    assert_eq!(m.set_playback_rate(el, -1.0), Err(DomError::NotSupported));
    m.set_playback_rate(el, 2.0).unwrap();
    m.process();
    let names: Vec<&str> = m.take_tasks().iter().filter_map(|t| if let Task::Event(_, e) = t { Some(e.name()) } else { None }).collect();
    assert_eq!(names, ["volumechange", "play", "waiting", "volumechange", "ratechange"]);
}

#[test]
fn a_new_initialization_segment_switches_quality() {
    let Some(src) = clip() else { return };
    let Some(hd) = media_file("vp90-2-02-size-lf-1920x1080.webm") else {
        eprintln!("vp90-2-02-size-lf-1920x1080.webm not found: skipped");
        return;
    };
    let hd = read_webm(&hd);
    let v = src.video().unwrap().number;
    let low = webm_stream(&src, &[v], &src.boundaries(0), false);
    let hv = hd.video().unwrap().number;
    let high = webm_stream(&hd, &[hv], &hd.boundaries(0), false);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.append(b, &low.init);
    p.append(b, &low.segments[0]);
    let switch = low.starts[1] as f64 / 1e9;
    p.take_log();
    // The player switches to 1080p for what comes next.
    p.append(b, &high.init);
    assert_eq!(p.take_log(), ["sb0:updatestart", "el:resize", "sb0:update", "sb0:updateend"]);
    assert_eq!(p.m.video_size(p.el), (1920, 1080));
    p.m.set_timestamp_offset(b, switch).unwrap();
    p.append(b, &high.segments[0]);
    let tb = track(&p.m, b, TrackKind::Video);
    assert_eq!(tb.configs.len(), 2);
    assert_eq!((tb.configs[1].width, tb.configs[1].height), (1920, 1080));
    let all = frames(tb);
    let first_high = all.iter().position(|f| f.config == 1).unwrap();
    assert!(all[first_high].key && (all[first_high].pts.as_secs_f64() - switch).abs() < 0.002);
    assert!(all[..first_high].iter().all(|f| f.config == 0));
    assert_eq!(p.buffered().len(), 1, "{:?}", p.buffered());
}

#[test]
fn change_type_from_webm_to_mp4() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let cuts = src.boundaries(0);
    let webm = webm_stream(&src, &[v], &cuts, false);
    let mp4 = mp4_stream(&src, &[v], &cuts);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.append(b, &webm.init);
    p.append(b, &webm.segments[0]);
    assert_eq!(p.m.change_type(b, "video/mp4; codecs=\"avc1.64001f\""), Err(DomError::NotSupported));
    p.m.change_type(b, "video/mp4; codecs=\"vp09.00.10.08\"").unwrap();
    // A media segment before the new initialization segment is an error...
    let mut q = Page::new();
    let qb = q.add("video/webm; codecs=\"vp9\"");
    q.append(qb, &webm.init);
    q.m.change_type(qb, "video/mp4; codecs=\"vp09.00.10.08\"").unwrap();
    q.take_log();
    q.m.append_buffer(qb, &mp4.segments[0]).unwrap();
    assert!(q.take_log().contains(&"sb0:error".to_string()));
    // ...and after it, MP4 carries on where WebM left off.
    p.append(b, &mp4.init);
    for s in &mp4.segments[1..] {
        p.append(b, s);
    }
    check_frames(&src, v, track(&p.m, b, TrackKind::Video));
    assert_eq!(p.buffered().len(), 1);
}

#[test]
fn abort_in_the_middle_of_a_segment() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v], &cuts, false);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.append(b, &stream.init);
    p.append(b, &stream.segments[0]);
    // Half of segment 1: the frames that came are buffered already.
    let half = stream.segments[1].len() / 2;
    p.append(b, &stream.segments[1][..half]);
    let n = frames(track(&p.m, b, TrackKind::Video)).len();
    let in_seg0 = src.packets_of(v).iter().filter(|q| q.time_ns < stream.starts[1]).count();
    assert!(n > in_seg0 + 5, "frames as they come: {n}");
    // The player gives up on it (a seek, say) and appends segment 3.
    p.m.abort(b).unwrap();
    assert_eq!(p.m.append_window_end(b), f64::INFINITY);
    p.append(b, &stream.segments[3]);
    let r = p.buffered();
    assert_eq!(r.len(), 2, "{r:?}");
    assert!((r[1].0 - stream.starts[3] as f64 / 1e9).abs() < 0.002);
    // abort() during an append: abort and updateend, no update.
    p.take_log();
    p.m.append_buffer(b, &stream.segments[4]).unwrap();
    p.m.abort(b).unwrap();
    assert_eq!(p.take_log(), ["sb0:updatestart", "sb0:abort", "sb0:updateend"]);
    assert!(!p.m.updating(b));
}

#[test]
fn quota_and_eviction() {
    let Some(src) = clip() else { return };
    let v = src.video().unwrap().number;
    let cuts = src.boundaries(0);
    let stream = webm_stream(&src, &[v], &cuts, false);
    let sizes: Vec<usize> = stream.segments.iter().map(|s| s.len()).collect();
    let mut p = Page::new();
    // Room for about three segments.
    p.m.config.video_budget = sizes[..3].iter().sum::<usize>() + 1000;
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.append(b, &stream.init);
    let mut appended = 0;
    while appended < stream.segments.len() {
        match p.m.append_buffer(b, &stream.segments[appended]) {
            Ok(()) => {
                p.run();
                appended += 1;
            }
            Err(e) => {
                assert_eq!(e, DomError::QuotaExceeded);
                break;
            }
        }
    }
    assert!(appended >= 3 && appended < stream.segments.len(), "appended {appended}");
    // Nothing was thrown away to make room ahead of playback.
    let r = p.buffered();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].0, 0.0);
    // Once playback has moved past a segment, it goes to make room.
    p.m.set_current_time(p.el, stream.starts[2] as f64 / 1e9 + 0.1);
    p.run();
    p.m.append_buffer(b, &stream.segments[appended]).unwrap();
    p.run();
    let r = p.buffered();
    assert!(r[0].0 > 0.0, "the start was evicted: {r:?}");
    assert!(r[0].0 <= stream.starts[2] as f64 / 1e9 + 0.001, "but not where it plays: {r:?}");
}

#[test]
fn remove_source_buffer_and_load_again() {
    let Some(src) = clip() else { return };
    let cuts = src.boundaries(0);
    let v = src.video().unwrap().number;
    let a = src.audio().unwrap().number;
    let video = webm_stream(&src, &[v], &cuts, false);
    let audio = webm_stream(&src, &[a], &cuts, false);
    let mut p = Page::new();
    let vb = p.add("video/webm; codecs=\"vp9\"");
    let ab = p.add("audio/webm; codecs=\"opus\"");
    p.append(vb, &video.init);
    p.append(ab, &audio.init);
    p.append(vb, &video.segments[0]);
    p.append(ab, &audio.segments[0]);
    p.take_log();
    p.m.remove_source_buffer(p.src, ab).unwrap();
    assert_eq!(p.take_log(), ["active:removesourcebuffer", "sbl:removesourcebuffer"]);
    assert_eq!(p.m.source_buffers(p.src), [vb]);
    assert_eq!(p.m.append_buffer(ab, &audio.segments[1]), Err(DomError::InvalidState));
    assert_eq!(p.m.buffer_buffered(ab), Err(DomError::InvalidState));
    assert_eq!(p.m.remove_source_buffer(p.src, ab), Err(DomError::NotFound));
    // Without the sound, only the picture counts.
    assert!((p.buffered()[0].1 - video.starts[1] as f64 / 1e9).abs() < 0.04);
    // load(): the MediaSource closes.
    p.m.load(p.el);
    let log = p.take_log();
    assert_eq!(
        &log[..5],
        ["el:abort", "el:emptied", "active:removesourcebuffer", "sbl:removesourcebuffer", "ms:sourceclose"],
        "{log:?}"
    );
    // It reattaches (the src still names it) and opens again, empty.
    assert!(log.contains(&"ms:sourceopen".to_string()), "{log:?}");
    assert_eq!(p.m.source_state(p.src), SourceState::Open);
    assert!(p.m.source_buffers(p.src).is_empty());
    assert_eq!(p.m.ready_state(p.el), ReadyState::HaveNothing);
    assert!(p.m.duration(p.el).is_nan());
}

#[test]
fn duration_setter_and_live_streams() {
    let Some(mut src) = clip() else { return };
    let v = src.video().unwrap().number;
    let cuts = src.boundaries(0);
    // A live stream: no Duration in its Info.
    src.duration_ns = None;
    let stream = webm_stream(&src, &[v], &cuts, true);
    let mut p = Page::new();
    let b = p.add("video/webm; codecs=\"vp9\"");
    p.append(b, &stream.init);
    assert_eq!(p.m.duration(p.el), f64::INFINITY);
    p.append(b, &stream.segments[0]);
    p.append(b, &stream.segments[1]);
    let end = p.buffered()[0].1;
    // Seekable: from 0 to the end of what's buffered.
    assert_eq!(p.m.seekable(p.el).to_secs(), [(0.0, end)]);
    p.m.set_live_seekable_range(p.src, 1.0, 30.0).unwrap();
    assert_eq!(p.m.seekable(p.el).to_secs(), [(0.0, 30.0)]);
    p.m.clear_live_seekable_range(p.src).unwrap();
    // The duration can't cut into buffered media...
    assert_eq!(p.m.set_source_duration(p.src, 1.0), Err(DomError::InvalidState));
    assert_eq!(p.m.set_source_duration(p.src, f64::NAN), Err(DomError::Type));
    assert_eq!(p.m.set_source_duration(p.src, -1.0), Err(DomError::Type));
    // ...nor change while appending.
    p.m.append_buffer(b, &stream.segments[2]).unwrap();
    assert_eq!(p.m.set_source_duration(p.src, 100.0), Err(DomError::InvalidState));
    p.run();
    p.take_log();
    p.m.set_source_duration(p.src, 100.0).unwrap();
    assert_eq!(p.take_log(), ["el:durationchange"]);
    assert_eq!(p.m.seekable(p.el).to_secs(), [(0.0, 100.0)]);
    // A duration between the last frame's start and its end comes out at
    // its end.
    let last = frames(track(&p.m, b, TrackKind::Video)).last().unwrap().end();
    let last_start = frames(track(&p.m, b, TrackKind::Video)).last().unwrap().pts;
    p.m.set_source_duration(p.src, last_start.as_secs_f64() + 0.001).unwrap();
    assert_eq!(p.m.duration(p.el), last.as_secs_f64());
}

#[test]
fn pause_rejects_a_waiting_play() {
    let mut p = Page::new();
    p.take_log();
    let promise = p.m.play(p.el).unwrap();
    p.m.pause(p.el);
    let log = p.take_log();
    assert_eq!(log, ["el:play", "el:waiting", "el:timeupdate", "el:pause", &format!("reject[{promise}]:AbortError")]);
}
