//! `<video>`, `<audio>` and Media Source Extensions as pages' scripts see
//! them: real WebM segments appended by a script through `MediaSource`
//! and `SourceBuffer`, a `<video src>` fed as if fetched, and the events,
//! states and promises scripts get, in order.
//!
//! The segments aren't in the repository: `cargo run -p genesis-media
//! --example segment -- av-test-20s.webm DIR` makes them (see
//! docs/media.md), into %LOCALAPPDATA%\genesis-os\media-test\av-test-20s
//! (or MEDIA_SEGMENTS). Without them those tests say so and pass.
//!
//!   cargo test -p genesis-web --test media

use genesis_web::dom;
use genesis_web::media::Fetch;
use genesis_web::script::Scripts;
use std::path::PathBuf;

fn segments_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("MEDIA_SEGMENTS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/media-test/av-test-20s"),
    };
    if dir.join("video-webm-init.webm").is_file() {
        Some(dir)
    } else {
        eprintln!("test segments not found (see web/tests/media.rs): skipped");
        None
    }
}

fn page(html: &str) -> Scripts {
    let mut s = Scripts::new(dom::parse(html), "https://example.com/watch.html");
    s.run_page(&mut |_| None);
    // (Elements by id, as browsers give them.)
    s.interp.run("for (const el of document.querySelectorAll('[id]')) globalThis[el.id] = el;").unwrap();
    s
}

/// Runs code, then the media's work.
fn run(s: &mut Scripts, code: &str) {
    s.interp.run(code).unwrap_or_else(|e| panic!("{code}: {e}"));
    s.media_pump();
}

/// An expression's value as JSON (after running the media's work).
fn json(s: &mut Scripts, code: &str) -> String {
    s.media_pump();
    let value = s.interp.run(&format!("JSON.stringify({code})")).unwrap_or_else(|e| panic!("{code}: {e}"));
    s.interp.display(&value)
}

/// Puts the named segment files into the page as ArrayBuffers, in a global
/// array `segs`.
fn give_segments(s: &mut Scripts, dir: &PathBuf, names: &[String]) {
    let mut values = Vec::new();
    for n in names {
        let bytes = std::fs::read(dir.join(n)).unwrap();
        values.push(s.interp.array_buffer(bytes));
    }
    let array = s.interp.array(values);
    s.interp.global.define("segs", array, true);
}

#[test]
fn types_and_objects() {
    let mut s = page("<body><video id=v></video><audio id=a controls></audio></body>");
    assert_eq!(json(&mut s, "MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"')"), "true");
    assert_eq!(json(&mut s, "MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.42E01E\"')"), "false");
    assert_eq!(json(&mut s, "MediaSource.isTypeSupported('audio/webm; codecs=\"opus\"')"), "true");
    assert_eq!(json(&mut s, "document.createElement('video').canPlayType('video/webm; codecs=\"vp9, opus\"')"), "\"probably\"");
    assert_eq!(json(&mut s, "document.createElement('audio').canPlayType('audio/mpeg')"), "\"\"");
    assert_eq!(json(&mut s, "v instanceof HTMLVideoElement && v instanceof HTMLMediaElement && a instanceof HTMLAudioElement && v instanceof HTMLElement"), "true");
    assert_eq!(json(&mut s, "[v.readyState, v.networkState, v.paused, isNaN(v.duration), v.currentTime, v.buffered.length, v.HAVE_ENOUGH_DATA]"), "[0,0,true,true,0,0,4]");
    assert_eq!(json(&mut s, "[v.autoplay, v.controls, a.controls, v.preload, v.volume, v.muted, v.playbackRate]"), "[false,false,true,\"auto\",1,false,1]");
    run(&mut s, "v.controls = true");
    assert_eq!(json(&mut s, "[v.controls, v.hasAttribute('controls')]"), "[true,true]");
    assert_eq!(json(&mut s, "(() => { try { v.volume = 2 } catch (e) { return e.name } })()"), "\"IndexSizeError\"");
    run(&mut s, "var ms = new MediaSource()");
    assert_eq!(json(&mut s, "[ms.readyState, isNaN(ms.duration), ms.sourceBuffers.length]"), "[\"closed\",true,0]");
    assert_eq!(json(&mut s, "(() => { try { ms.addSourceBuffer('video/webm') } catch (e) { return e.name } })()"), "\"InvalidStateError\"");
    assert_eq!(json(&mut s, "URL.createObjectURL(ms).startsWith('blob:https://example.com/')"), "true");
    run(&mut s, "var au = new Audio('x.webm')");
    assert_eq!(json(&mut s, "[au instanceof HTMLAudioElement, au.src, au.preload]"), "[true,\"https://example.com/x.webm\",\"auto\"]");
}

#[test]
fn a_script_appends_segments_through_media_source() {
    let Some(dir) = segments_dir() else { return };
    let mut s = page("<body><video id=v muted></video></body>");
    let names: Vec<String> = (-1..7).map(|n| if n < 0 { "video-webm-init.webm".into() } else { format!("video-webm-{n}.webm") }).collect();
    give_segments(&mut s, &dir, &names);
    run(
        &mut s,
        r#"
        var log = [];
        for (const e of ['loadstart', 'durationchange', 'resize', 'loadedmetadata', 'loadeddata', 'canplay', 'canplaythrough', 'play', 'playing', 'waiting', 'pause', 'ended', 'seeking', 'seeked', 'error'])
            v.addEventListener(e, () => log.push(e));
        var ms = new MediaSource();
        var sb;
        var appended = 0;
        ms.addEventListener('sourceopen', () => {
            log.push('sourceopen');
            if (sb) return;
            sb = ms.addSourceBuffer('video/webm; codecs="vp9"');
            sb.addEventListener('updatestart', () => log.push('updatestart'));
            sb.onupdateend = () => {
                log.push('updateend');
                appended++;
                if (appended < segs.length) sb.appendBuffer(segs[appended]);
                else ms.endOfStream();
            };
            ms.addEventListener('sourceended', () => log.push('sourceended'));
            sb.appendBuffer(segs[0]);
        });
        v.src = URL.createObjectURL(ms);
        "#,
    );
    // The appends run one after another through the event loop.
    for _ in 0..20 {
        s.media_pump();
    }
    let log = json(&mut s, "log.join(' ')");
    assert!(
        log.starts_with("\"loadstart sourceopen updatestart durationchange resize loadedmetadata updateend updatestart loadeddata canplay canplaythrough updateend"),
        "{log}"
    );
    assert!(log.ends_with("updateend sourceended\""), "{log}");
    assert_eq!(json(&mut s, "[ms.readyState, sb.updating, appended, v.readyState, v.videoWidth, v.videoHeight]"), "[\"ended\",false,8,4,352,288]");
    assert_eq!(json(&mut s, "[v.buffered.length, v.buffered.start(0), v.buffered.end(0) > 19.9, v.duration > 19.9, ms.duration == v.duration]"), "[1,0,true,true,true]");
    assert_eq!(json(&mut s, "(() => { try { v.buffered.end(1) } catch (e) { return e.name } })()"), "\"IndexSizeError\"");
    assert_eq!(json(&mut s, "[ms.sourceBuffers.length, ms.sourceBuffers[0] === sb, ms.activeSourceBuffers.length]"), "[1,true,1]");
    // play() (muted, so allowed) resolves; the clock runs; it ends.
    run(&mut s, "var played; log = []; v.play().then(() => played = 'resolved', e => played = e.name)");
    assert_eq!(json(&mut s, "[played, log.join(' ')]"), "[\"resolved\",\"play playing\"]");
    let mut now = 0.0;
    s.media_tick(now);
    for _ in 0..1200 {
        now += 20.0;
        s.media_tick(now);
    }
    assert_eq!(json(&mut s, "[v.ended, v.paused, v.currentTime == v.duration]"), "[true,true,true]");
    assert_eq!(json(&mut s, "log.slice(-2).join(' ')"), "\"pause ended\"");
    // Seeking back: seeking, then seeked.
    run(&mut s, "log = []; v.currentTime = 5");
    assert_eq!(json(&mut s, "[log.join(' '), v.currentTime, v.seeking]"), "[\"seeking seeked\",5,false]");
    // remove() works from scripts too (and opens the ended source again).
    run(&mut s, "sb.onupdateend = null; sb.remove(0, 3)");
    assert_eq!(json(&mut s, "[ms.readyState, v.buffered.start(0) > 3]"), "[\"open\",true]");
    assert_eq!(json(&mut s, "(() => { try { sb.appendBuffer('nope') } catch (e) { return e.name } })()"), "\"TypeError\"");
}

#[test]
fn a_video_with_a_src_is_fetched_and_fed() {
    let Some(dir) = segments_dir() else { return };
    let mut s = page("<body><video id=v src='clip.webm' controls muted autoplay></video></body>");
    run(&mut s, "var log = []; for (const e of ['loadstart', 'loadedmetadata', 'canplaythrough', 'play', 'playing']) v.addEventListener(e, () => log.push(e))");
    let fetches = s.take_media_fetches();
    let (element, generation) = match &fetches[..] {
        [Fetch::Start { element, url, generation }] => {
            assert_eq!(url, "https://example.com/clip.webm");
            (*element, *generation)
        }
        other => panic!("{other:?}"),
    };
    // A whole WebM file: here the video stream's segments one after another.
    let mut file = std::fs::read(dir.join("video-webm-init.webm")).unwrap();
    for n in 0..7 {
        file.extend(std::fs::read(dir.join(format!("video-webm-{n}.webm"))).unwrap());
    }
    for chunk in file.chunks(32 * 1024) {
        assert!(s.media().media.feed(element, generation, chunk));
        s.media_pump();
    }
    s.media().media.feed_end(element, generation);
    s.media_pump();
    // (loadstart came before the script was listening.)
    assert_eq!(json(&mut s, "log.join(' ')"), "\"loadedmetadata play playing canplaythrough\"");
    assert_eq!(json(&mut s, "[v.readyState, v.paused, v.currentSrc, v.networkState]"), "[4,false,\"https://example.com/clip.webm\",1]");
    // The picture's size goes to layout.
    let node = s.media().node(element).unwrap();
    assert_eq!(s.page.borrow().tree.media_sizes.get(&node), Some(&(352, 288)));
    // A new src: the old fetch is cancelled, a new one starts.
    run(&mut s, "v.src = 'other.webm'");
    let fetches = s.take_media_fetches();
    assert!(matches!(&fetches[..], [Fetch::Cancel(_), Fetch::Start { url, .. }] if url == "https://example.com/other.webm"), "{fetches:?}");
}

#[test]
fn autoplay_with_sound_needs_the_user() {
    let mut s = page("<body><video id=v></video></body>");
    run(&mut s, "var got; v.play().then(() => got = 'played', e => got = e.name)");
    assert_eq!(json(&mut s, "got"), "\"NotAllowedError\"");
    s.media_user_activation();
    run(&mut s, "v.play().then(() => got = 'played', e => got = e.name); v.pause()");
    assert_eq!(json(&mut s, "got"), "\"AbortError\"");
}

#[test]
fn fullscreen() {
    let mut s = page("<body><div id=d><video id=v></video></div></body>");
    run(&mut s, "var changed = 0; document.addEventListener('fullscreenchange', () => changed++); d.requestFullscreen()");
    assert_eq!(json(&mut s, "[document.fullscreenElement === d, changed]"), "[true,1]");
    run(&mut s, "document.exitFullscreen()");
    assert_eq!(json(&mut s, "[document.fullscreenElement, changed]"), "[null,2]");
}

#[test]
fn videos_and_audios_take_their_room() {
    use genesis_web::css::{self, Env};
    use genesis_web::{boxes, html, layout};
    let mut tree = dom::parse("<body style='margin:0'><video id=a></video><br><video id=b></video><br><video id=c width=400></video><br><audio id=d controls></audio><audio id=e></audio></body>");
    let id = |t: &dom::Tree, s: &str| t.by_id(dom::DOCUMENT, s).unwrap();
    let (b, c) = (id(&tree, "b"), id(&tree, "c"));
    // b and c know their picture's size.
    tree.media_sizes.insert(b, (352, 288));
    tree.media_sizes.insert(c, (352, 288));
    let styles = css::compute(&tree, &[], &Env { width: 1000.0, height: 700.0, dark: false });
    let document = html::document_whole(&tree, &styles);
    let page = boxes::layout(&tree, &styles, &document, 1000, &|_| layout::Shown::Waiting);
    let size = |s: &str| page.frame(id(&tree, s)).map(|f| (f.width as i32, f.height as i32));
    // Before metadata: 300 by 150.
    assert_eq!(size("a"), Some((300, 150)));
    // After: the picture's own size, or its shape at the width given.
    assert_eq!(size("b"), Some((352, 288)));
    assert_eq!(size("c"), Some((400, 327)));
    // An audio's controls: 300 by 54; without controls, nothing.
    assert_eq!(size("d"), Some((300, 54)));
    assert!(size("e").is_none_or(|(w, h)| w == 0 || h == 0), "{:?}", size("e"));
}
