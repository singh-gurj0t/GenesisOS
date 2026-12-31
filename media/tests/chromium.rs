//! Chromium's own MSE test files, muxed by other tools than Genesis's, and
//! checked against what Chromium's own tests expect of them
//! (media/test/pipeline_integration_test.cc in Chromium's source).
//!
//! The files aren't in the repository. They come from
//! https://chromium.googlesource.com/chromium/src/+/main/media/test/data/
//! (bear-vp9.webm, bear-vp9-blockgroup.webm, bear-vp9-opus.webm,
//! bear-320x240-v_frag-vp9.mp4, bear-320x240-v_frag-vp9-cenc.mp4,
//! bear-opus.webm, bear-opus.mp4, sfx-opus_frag.mp4,
//! opus-trimming-test.webm, opus-trimming-test.mp4), checked against the
//! Git blob hashes Chromium's tree lists, into
//! %LOCALAPPDATA%\genesis-os\media-test\chromium (or MEDIA_CHROMIUM_DIR).
//! Without them these tests say so and pass.
//!
//!   cargo test -p genesis-media --release --test chromium -- --nocapture

mod common;

use genesis_audio::opus::{MultistreamDecoder, OpusHead, MAX_FRAME};
use genesis_media::parser::TrackKind;
use genesis_media::track::{Frame, TrackBuffer};
use genesis_media::*;
use genesis_video::vp9;
use std::path::PathBuf;

fn file(name: &str) -> Option<Vec<u8>> {
    let dir = match std::env::var_os("MEDIA_CHROMIUM_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/media-test/chromium"),
    };
    let data = std::fs::read(dir.join(name)).ok();
    if data.is_none() {
        eprintln!("{name} not found (see tests/chromium.rs): skipped");
    }
    data
}

/// A MediaSource with one SourceBuffer of `content_type` holding `data`,
/// appended in pieces of `piece` bytes; ended unless the append failed.
struct Loaded {
    m: Media,
    el: ElementId,
    b: BufferId,
}

fn load(content_type: &str, data: &[u8], piece: usize, window_end: Option<f64>) -> Loaded {
    let mut m = Media::new();
    let el = m.create_element(ElementKind::Video);
    let s = m.create_source();
    m.set_src(el, Src::MediaSource(s));
    m.process();
    let b = m.add_source_buffer(s, content_type).expect("addSourceBuffer");
    if let Some(end) = window_end {
        m.set_append_window_end(b, end).unwrap();
    }
    for chunk in data.chunks(piece) {
        if m.append_buffer(b, chunk).is_err() {
            break;
        }
        m.process();
    }
    if m.error(el).is_none() {
        m.end_of_stream(s, None).unwrap();
        m.process();
    }
    Loaded { m, el, b }
}

fn track(l: &Loaded, kind: TrackKind) -> &TrackBuffer {
    l.m.track_buffers(l.b).iter().find(|t| t.kind == kind).expect("a track of that kind")
}

fn frames(t: &TrackBuffer) -> Vec<&Frame> {
    t.gops().iter().flat_map(|g| g.frames.iter()).collect()
}

/// Milliseconds, truncated, as Chromium's tests compare (InMilliseconds).
fn ms(seconds: f64) -> i64 {
    (seconds * 1000.0 + 1e-9).floor() as i64
}

/// The buffered ranges and durations Chromium's pipeline tests expect
/// (MSE_BasicPlayback_VP9_WebM, MSE_BasicPlayback_VP9_BlockGroup_WebM, the
/// kMediaSourceVideoFiles and kMediaSourceAudioFiles tables, MSE_OpusInMp4).
#[test]
fn buffered_and_duration_as_chromium_expects() {
    for (name, content_type, end_ms) in [
        ("bear-vp9.webm", "video/webm; codecs=\"vp9\"", 2736),
        ("bear-vp9-blockgroup.webm", "video/webm; codecs=\"vp9\"", 2736),
        ("bear-320x240-v_frag-vp9.mp4", "video/mp4; codecs=\"vp09.00.10.08\"", 2736),
        ("sfx-opus_frag.mp4", "audio/mp4; codecs=\"Opus\"", 301),
    ] {
        let Some(data) = file(name) else { continue };
        for piece in [data.len(), 1000, 7] {
            let l = load(content_type, &data, piece, None);
            assert!(l.m.error(l.el).is_none(), "{name}: {:?}", l.m.error(l.el));
            let r = l.m.buffered(l.el).to_secs();
            assert_eq!(r.len(), 1, "{name}: {r:?}");
            assert_eq!(ms(r[0].0), 0, "{name}");
            assert_eq!(ms(r[0].1), end_ms, "{name}: buffered {r:?}");
            assert_eq!(ms(l.m.duration(l.el)), end_ms, "{name}: duration");
        }
        eprintln!("{name}: buffered 0 to {end_ms} ms, as Chromium's tests expect");
    }
}

#[test]
fn encrypted_media_is_refused() {
    let Some(data) = file("bear-320x240-v_frag-vp9-cenc.mp4") else { return };
    let l = load("video/mp4; codecs=\"vp09.00.10.08\"", &data, data.len(), None);
    let e = l.m.error(l.el).expect("an error");
    assert_eq!(e.code, MediaErrorCode::SrcNotSupported);
    assert!(e.message.contains("encrypted"), "{}", e.message);
}

fn hex(d: [u8; 16]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_video(frames: &[&[u8]]) -> Vec<String> {
    let mut dec = vp9::Decoder::new();
    frames.iter().enumerate().filter_map(|(i, f)| dec.decode(f).unwrap_or_else(|e| panic!("frame {i}: {e}")).map(|p| hex(p.md5()))).collect()
}

/// The same VP9 stream muxed three ways (WebM SimpleBlocks, WebM
/// BlockGroups, fragmented MP4) by Chromium's tools: through MSE, the same
/// frames with the same bytes, decoding to the same pictures as the WebM
/// file read directly by genesis-video.
#[test]
fn one_vp9_stream_in_three_containers() {
    let (Some(simple), Some(group), Some(mp4)) =
        (file("bear-vp9.webm"), file("bear-vp9-blockgroup.webm"), file("bear-320x240-v_frag-vp9.mp4"))
    else {
        return;
    };
    let a = load("video/webm; codecs=\"vp9\"", &simple, 333, None);
    let b = load("video/webm; codecs=\"vp9\"", &group, 4096, None);
    let c = load("video/mp4; codecs=\"vp09.00.10.08\"", &mp4, 777, None);
    let fa = frames(track(&a, TrackKind::Video));
    let fb = frames(track(&b, TrackKind::Video));
    let fc = frames(track(&c, TrackKind::Video));
    assert_eq!(fa.len(), 82);
    assert_eq!(fb.len(), 82);
    assert_eq!(fc.len(), 82);
    for i in 0..82 {
        assert_eq!(&*fa[i].data, &*fb[i].data, "frame {i}: SimpleBlock vs BlockGroup");
        assert_eq!(&*fa[i].data, &*fc[i].data, "frame {i}: WebM vs MP4");
        assert_eq!((fa[i].key, fa[i].key), (fb[i].key, fc[i].key), "frame {i}: keyframe");
        assert!((fa[i].pts.0 - fc[i].pts.0).abs() <= 1_000_000, "frame {i}: {:?} vs {:?}", fa[i].pts, fc[i].pts);
        assert_eq!(fa[i].pts, fb[i].pts, "frame {i}");
    }
    assert_eq!(track(&c, TrackKind::Video).info().width, 320);
    let direct = {
        let mut w = genesis_video::webm::WebM::new(&simple).unwrap();
        let mut packets = Vec::new();
        while let Some(p) = w.next_packet() {
            packets.push(p.data.to_vec());
        }
        packets
    };
    let direct: Vec<&[u8]> = direct.iter().map(|p| &p[..]).collect();
    let want = decode_video(&direct);
    for (name, l) in [("SimpleBlock WebM", &a), ("BlockGroup WebM", &b), ("MP4", &c)] {
        let fs = frames(track(l, TrackKind::Video));
        let data: Vec<&[u8]> = fs.iter().map(|f| &f.data[..]).collect();
        assert_eq!(decode_video(&data), want, "{name}: pictures");
    }
    eprintln!("82 pictures, identical from all three containers and from the file read directly");
}

/// The same Opus packets in WebM and MP4 (Chromium's bear-opus and
/// opus-trimming-test files).
#[test]
fn one_opus_stream_in_two_containers() {
    for (webm, mp4) in [("bear-opus.webm", "bear-opus.mp4"), ("opus-trimming-test.webm", "opus-trimming-test.mp4")] {
        let (Some(w), Some(m)) = (file(webm), file(mp4)) else { continue };
        let lw = load("audio/webm; codecs=\"opus\"", &w, 500, None);
        let lm = load("audio/mp4; codecs=\"opus\"", &m, 500, None);
        let tw = track(&lw, TrackKind::Audio);
        let tm = track(&lm, TrackKind::Audio);
        // WebM's sound before zero (the pre-skip) was dropped by the append
        // window, all but the last one kept as preroll; Chromium's MP4s have
        // no edit list (its tests say so), so they keep everything.
        let fw = frames(tw);
        let fm = frames(tm);
        let dropped = fm.len() - fw.len();
        let mut packets: Vec<&[u8]> = Vec::new();
        if let Some(p) = &fw[0].preroll {
            packets.push(p);
        }
        packets.extend(fw.iter().map(|f| &f.data[..]));
        let mp4_packets: Vec<&[u8]> = fm.iter().map(|f| &f.data[..]).collect();
        let from = if fw[0].preroll.is_some() { dropped - 1 } else { dropped };
        assert_eq!(packets, mp4_packets[from..], "{webm} vs {mp4}");
        assert_eq!(tw.info().codec_delay, tm.info().codec_delay, "pre-skip");
        eprintln!(
            "{webm} and {mp4}: the same {} packets; pre-skip {:?}, {dropped} packets wholly inside it",
            fm.len(),
            tw.info().codec_delay
        );
    }
}

/// Chromium's AudioHash (media/base/audio_hash.cc): sums of the samples in
/// six buckets by sample index (and channel), plus a sine to tell silence
/// from nothing, in f32 as Chromium keeps them.
fn audio_hash(pcm: &[i16], channels: usize) -> [f32; 6] {
    let mut h = [0f32; 6];
    let pi = std::f64::consts::PI;
    for (n, s) in pcm.chunks(channels).enumerate() {
        let n = n as u32;
        for (ch, &v) in s.iter().enumerate() {
            let k = (n.wrapping_mul(ch as u32 + 1) % 6) as usize;
            let x = v as f32 / 32768.0;
            let add = if ch == 0 { x as f64 + (2.0 * pi * pi * n as f64).sin() } else { x as f64 };
            h[k] = (h[k] as f64 + add) as f32;
        }
    }
    h
}

fn parse_hash(s: &str) -> Vec<f32> {
    s.split(',').filter(|x| !x.is_empty()).map(|x| x.parse().unwrap()).collect()
}

/// Decodes a track buffer's sound as playback would: each frame's preroll
/// first (its output thrown away), then the frame, less its trims. In the
/// stream's own channels (one or two), as Chromium's hashed tests output.
fn decode_sound(t: &TrackBuffer, skip_start: usize) -> (Vec<i16>, usize) {
    decode_sound_with(t, skip_start, true)
}

fn decode_sound_with(t: &TrackBuffer, skip_start: usize, use_preroll: bool) -> (Vec<i16>, usize) {
    let head = OpusHead::parse(&t.info().config).expect("OpusHead");
    let ch = head.channels.min(2);
    let mut dec = MultistreamDecoder::new(&head, ch).unwrap();
    let mut pcm = vec![0i16; MAX_FRAME * 2];
    let mut out = Vec::new();
    let samples = |t: Time| ((t.0 as i128 * 48000 + 500_000_000) / 1_000_000_000) as usize;
    for f in frames(t) {
        if let (Some(p), true) = (&f.preroll, use_preroll) {
            dec.decode(Some(p), &mut pcm).unwrap();
        }
        let n = dec.decode(Some(&f.data), &mut pcm).unwrap();
        let (front, back) = (samples(f.trim_start), samples(f.trim_end));
        let end = n.saturating_sub(back);
        if front < end {
            out.extend_from_slice(&pcm[front * ch..end * ch]);
        }
    }
    out.drain(..(skip_start * ch).min(out.len()));
    (out, ch)
}

/// What Chromium's MSE_BasicPlaybackOpusWebmTrimmingHashed and
/// MSE_BasicPlaybackOpusPrerollExceedsCodecDelay hash a full playthrough
/// to (Chromium decodes Opus in floating point, Genesis in fixed point, so
/// within Chromium's own tolerance, 0.04, or close to it); and the MP4
/// version with the append window Chromium's MP4 test sets (its file has
/// no edit list, so the decoder drops the pre-skip itself).
#[test]
fn opus_trimming_matches_chromiums_audio_hash() {
    let cases = [
        // (file, type, window end, drop the pre-skip at the decoder, hash)
        ("opus-trimming-test.webm", "audio/webm; codecs=\"opus\"", None, false, "-4.57,-5.67,-6.52,-6.28,-4.34,-3.58,"),
        ("opus-trimming-test.mp4", "audio/mp4; codecs=\"opus\"", Some(12.720021), true, "-4.57,-5.67,-6.52,-6.28,-4.34,-3.58,"),
        ("bear-opus.webm", "audio/webm; codecs=\"opus\"", None, false, "-0.47,-0.09,1.28,1.07,1.55,-0.22,"),
        ("bear-opus.mp4", "audio/mp4; codecs=\"opus\"", Some(2.740834), true, "-0.47,-0.09,1.28,1.07,1.55,-0.22,"),
    ];
    let mut worst = 0f32;
    for (name, content_type, window_end, decoder_skip, chromium) in cases {
        let Some(data) = file(name) else { continue };
        let l = load(content_type, &data, data.len(), window_end);
        let t = track(&l, TrackKind::Audio);
        let skip = if decoder_skip { (t.info().codec_delay.0 as i128 * 48000 / 1_000_000_000) as usize } else { 0 };
        let (pcm, ch) = decode_sound(t, skip);
        let ours = audio_hash(&pcm, ch);
        let theirs = parse_hash(chromium);
        let diff = ours.iter().zip(&theirs).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        worst = worst.max(diff);
        let shown: Vec<String> = ours.iter().map(|v| format!("{v:.2}")).collect();
        eprintln!("{name}: {} samples x {ch}, hash {}, Chromium's {chromium} (largest difference {diff:.3})", pcm.len() / ch, shown.join(","));
        // (A one-sample shift moves every sum to the next bucket: tried on
        // opus-trimming-test.webm, the difference is 1.48.)
        assert!(diff <= 0.04, "{name}: {shown:?} vs {chromium} (Chromium's tolerance is 0.04)");
    }
    eprintln!("largest difference from Chromium's hashes: {worst:.3}");
}

/// The preroll is what makes the first sound after the append window's
/// start right: decoding the file from its first packet (as a file player
/// does) is the reference, and MSE's output with the preroll decoded first
/// must be closer to it than without. (Chrome keeps one frame as preroll;
/// Opus asks for 80 ms to settle fully, so this is an improvement, not
/// exactness.)
#[test]
fn preroll_settles_the_decoder() {
    // (what, its type, the file, where the append window starts)
    let mut cases: Vec<(&str, &str, Vec<u8>, f64)> = Vec::new();
    if let Some(d) = file("opus-trimming-test.webm") {
        cases.push(("opus-trimming-test.webm, after its 1.365 s pre-skip", "audio/webm; codecs=\"opus\"", d, 0.0));
    }
    if let Some(d) = common::media_file("av-test-20s.webm") {
        cases.push(("av-test-20s.webm, from 5.01 s (mid-music)", "video/webm; codecs=\"vp9,opus\"", d, 5.01));
    }
    for (name, content_type, data, start) in cases {
        let mut w = genesis_video::webm::WebM::new(&data).unwrap();
        let audio = w.audio_track().unwrap();
        let (number, head) = (audio.number, OpusHead::parse(audio.codec_private).unwrap());
        let ch = head.channels.min(2);
        let mut dec = MultistreamDecoder::new(&head, ch).unwrap();
        let mut pcm = vec![0i16; MAX_FRAME * 2];
        let mut reference = Vec::new();
        while let Some(p) = w.next_packet() {
            if p.track == number {
                let n = dec.decode(Some(p.data), &mut pcm).unwrap();
                reference.extend_from_slice(&pcm[..n * ch]);
            }
        }
        // Sample 0 of the timeline is the pre-skip's end.
        let from = head.pre_skip + (start * 48000.0).round() as usize;
        let reference = &reference[from * ch..];
        let l = load_window(content_type, &data, start);
        let t = track(&l, TrackKind::Audio);
        assert!(frames(t)[0].preroll.is_some(), "{name}: the first frame kept has a preroll");
        let n = ((frames(t)[0].duration.0 as i128 * 48000) / 1_000_000_000) as usize * ch;
        let error = |pcm: &[i16]| -> i64 { pcm[..n].iter().zip(&reference[..n]).map(|(a, b)| (*a as i64 - *b as i64).abs()).sum() };
        let (with, _) = decode_sound_with(t, 0, true);
        let (without, _) = decode_sound_with(t, 0, false);
        let (e_with, e_without) = (error(&with), error(&without));
        eprintln!("{name}: first frame's samples differ from decoding from the start by {e_with} in all with the preroll, {e_without} without");
        assert!(e_with < e_without, "{name}: the preroll helps ({e_with} vs {e_without})");
    }
}

fn load_window(content_type: &str, data: &[u8], start: f64) -> Loaded {
    let mut m = Media::new();
    let el = m.create_element(ElementKind::Audio);
    let s = m.create_source();
    m.set_src(el, Src::MediaSource(s));
    m.process();
    let b = m.add_source_buffer(s, content_type).unwrap();
    m.set_append_window_start(b, start).unwrap();
    m.append_buffer(b, data).unwrap();
    m.process();
    Loaded { m, el, b }
}
