//! Decoding what MSE buffered: frames read from the track buffers the way
//! playback reads them (a cursor from a random access point, in decode
//! order) go through Genesis's VP9 and Opus decoders, and must give exactly
//! what decoding the files directly gives — and, for libvpx's VP9
//! conformance vectors, the MD5 of every frame libvpx publishes.
//!
//! The media isn't in the repository (see tests/mse.rs and
//! video/tests/vp9_vectors.rs). Without it these tests say so and pass.
//! MSE_VECTORS limits the vectors to names containing it.
//!
//!   cargo test -p genesis-media --release --test decode -- --nocapture

mod common;

use common::*;
use genesis_audio::opus::{MultistreamDecoder, OpusHead, MAX_FRAME};
use genesis_media::parser::TrackKind;
use genesis_media::track::{Frame, TrackBuffer};
use genesis_media::*;
use genesis_video::vp9;

fn hex(d: [u8; 16]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// A page with a MediaSource and one SourceBuffer holding `stream`.
fn buffered(content_type: &str, stream: &[u8]) -> (Media, BufferId) {
    let mut m = Media::new();
    let el = m.create_element(ElementKind::Video);
    let s = m.create_source();
    m.set_src(el, Src::MediaSource(s));
    m.process();
    let b = m.add_source_buffer(s, content_type).expect("addSourceBuffer");
    m.append_buffer(b, stream).unwrap();
    m.process();
    let errors: Vec<_> = m.take_tasks().into_iter().filter(|t| matches!(t, Task::Event(_, Event::Error))).collect();
    assert!(errors.is_empty(), "append failed: {:?}", m.error(el));
    m.end_of_stream(s, None).unwrap();
    m.process();
    (m, b)
}

/// The frames in the order playback reads them: from the first random
/// access point, cursor by cursor.
fn playback_order(tb: &TrackBuffer) -> Vec<&Frame> {
    let start = tb.gops().first().map_or(Time::ZERO, |g| g.rap_pts());
    let mut out = Vec::new();
    let Some(mut cursor) = tb.seek(start) else { return out };
    while let Some((c, f)) = tb.next(cursor) {
        out.push(f);
        cursor = c;
    }
    out
}

fn decode_video<'a>(frames: impl Iterator<Item = &'a [u8]>) -> std::result::Result<Vec<String>, String> {
    let mut dec = vp9::Decoder::new();
    let mut out = Vec::new();
    for (i, f) in frames.enumerate() {
        match dec.decode(f) {
            Ok(Some(frame)) => out.push(hex(frame.md5())),
            Ok(None) => {}
            Err(e) => return Err(format!("frame {i}: {e}")),
        }
    }
    Ok(out)
}

fn samples(t: Time) -> usize {
    ((t.0 as i128 * 48000 + 500_000_000) / 1_000_000_000) as usize
}

/// Decodes Opus packets to 48 kHz stereo; each packet's (trim_start,
/// trim_end) in samples are dropped from its output.
fn decode_audio(head: &[u8], packets: &[(&[u8], usize, usize)]) -> Vec<i16> {
    let head = OpusHead::parse(head).expect("OpusHead");
    let mut dec = MultistreamDecoder::new(&head, 2).unwrap();
    let mut pcm = vec![0i16; MAX_FRAME * 2];
    let mut out = Vec::new();
    for &(p, front, back) in packets {
        let n = dec.decode(Some(p), &mut pcm).expect("an Opus packet");
        let end = n.saturating_sub(back);
        if front < end {
            out.extend_from_slice(&pcm[front * 2..end * 2]);
        }
    }
    out
}

#[test]
fn the_av_clip_decodes_the_same_through_mse() {
    let Some(data) = media_file("av-test-20s.webm") else {
        eprintln!("av-test-20s.webm not found: skipped");
        return;
    };
    let src = read_webm(&data);
    let v = src.video().unwrap();
    let a = src.audio().unwrap();
    let cuts = src.boundaries(0);

    // Directly from the file.
    let direct_video = decode_video(src.packets_of(v.number).iter().map(|p| &p.data[..])).unwrap();
    let pre_skip = u16::from_le_bytes([a.private[10], a.private[11]]) as usize;
    let direct_audio: Vec<(&[u8], usize, usize)> = src.packets_of(a.number).iter().map(|p| (&p.data[..], 0, 0)).collect();
    let mut direct_sound = decode_audio(&a.private, &direct_audio);
    direct_sound.drain(..pre_skip * 2);

    for (name, content, stream) in [
        ("WebM", "video/webm; codecs=\"vp9,opus\"", webm_stream(&src, &[v.number, a.number], &cuts, true).all()),
        ("MP4", "video/mp4; codecs=\"vp09.00.10.08,opus\"", mp4_stream(&src, &[v.number, a.number], &cuts).all()),
    ] {
        let (m, b) = buffered(content, &stream);
        let tracks = m.track_buffers(b);
        let vt = tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
        let at = tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
        let video = decode_video(playback_order(vt).iter().map(|f| &f.data[..])).unwrap();
        assert_eq!(video.len(), direct_video.len(), "{name}: pictures");
        assert_eq!(video, direct_video, "{name}: every picture's MD5");
        // Sound: the decoder configuration the track buffer gives, and each
        // frame's trims.
        let head = &at.info().config;
        let frames = playback_order(at);
        let packets: Vec<(&[u8], usize, usize)> =
            frames.iter().map(|f| (&f.data[..], samples(f.trim_start), samples(f.trim_end))).collect();
        let sound = decode_audio(head, &packets);
        assert_eq!(sound.len(), direct_sound.len(), "{name}: samples");
        assert!(sound == direct_sound, "{name}: the sound differs");
        eprintln!("{name}: {} pictures and {} samples, the same as the file decoded directly", video.len(), sound.len() / 2);
    }
}

/// Vectors MSE can't play from the start, and why (what Chrome does too):
/// what the test expects of each instead of libvpx's frames.
const EXCEPTIONS: [(&str, &str); 3] = [
    // The cluster's size is damaged (the vector is fuzzed): a block runs
    // past it. MSE's append error.
    ("vp90-2-15-fuzz-flicker.webm", "error: a WebM block runs past its cluster"),
    // No block is flagged as a keyframe (it starts with intra-only frames),
    // so MSE never finds a random access point to start from.
    ("vp90-2-16-intra-only.webm", "frames: 0"),
    // The track says frames last 1 ms (DefaultDuration) but they're 33 ms
    // apart: each gap is a discontinuity, and with a single keyframe in the
    // stream, everything after the first frame waits for another.
    ("vp90-2-22-svc_1280x720_1.webm", "frames: 1"),
];

/// libvpx's VP9 conformance vectors (the WebM ones), each appended through
/// MSE in pieces, read back in playback order and decoded: every frame's
/// MD5 must be libvpx's (but for the exceptions above).
#[test]
fn vp9_vectors_through_mse() {
    let Some(dir) = vectors_dir() else {
        eprintln!("VP9 vectors not found: skipped");
        return;
    };
    let filter = std::env::var("MSE_VECTORS").unwrap_or_default();
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".webm") && n.contains(&filter))
        .collect();
    names.sort();
    let mut failed = Vec::new();
    let mut frames_checked = 0;
    let mut excepted = 0;
    for (i, name) in names.iter().enumerate() {
        let data = std::fs::read(dir.join(name)).unwrap();
        let expected: Vec<String> = std::fs::read_to_string(dir.join(format!("{name}.md5")))
            .unwrap()
            .lines()
            .filter_map(|l| l.split_whitespace().next().map(str::to_string))
            .collect();
        let mut m = Media::new();
        let el = m.create_element(ElementKind::Video);
        let s = m.create_source();
        m.set_src(el, Src::MediaSource(s));
        m.process();
        let b = m.add_source_buffer(s, "video/webm; codecs=\"vp9\"").unwrap();
        // In pieces of different sizes per file.
        let piece = [997, 4096, 65536, 1 << 20][i % 4];
        for chunk in data.chunks(piece) {
            m.append_buffer(b, chunk).unwrap();
            m.process();
        }
        let exception = EXCEPTIONS.iter().find(|e| e.0 == name).map(|e| e.1);
        let outcome = match m.error(el) {
            Some(e) => format!("error: {}", e.message),
            None => format!("frames: {}", m.track_buffers(b)[0].frame_count()),
        };
        if let Some(expected) = exception {
            if outcome != expected {
                failed.push(format!("{name}: {outcome}, expected {expected}"));
            }
            excepted += 1;
            continue;
        }
        if outcome.starts_with("error") {
            failed.push(format!("{name}: {outcome}"));
            continue;
        }
        let tb = &m.track_buffers(b)[0];
        if tb.ranges().len() != 1 {
            eprintln!("  {name}: buffered {:?}", tb.ranges().to_secs());
        }
        let got = match decode_video(playback_order(tb).iter().map(|f| &f.data[..])) {
            Ok(g) => g,
            Err(e) => {
                failed.push(format!("{name}: {e}"));
                continue;
            }
        };
        if got != expected {
            let first = got.iter().zip(&expected).position(|(a, b)| a != b);
            failed.push(format!("{name}: {} frames, expected {}; first difference at {first:?}", got.len(), expected.len()));
            continue;
        }
        frames_checked += got.len();
    }
    eprintln!(
        "{} of {} WebM vectors match libvpx through MSE ({frames_checked} frames); {excepted} can't play through MSE, as expected",
        names.len() - failed.len() - excepted,
        names.len()
    );
    for f in &failed {
        eprintln!("  {f}");
    }
    assert!(failed.is_empty(), "{} vectors differ", failed.len());
}
