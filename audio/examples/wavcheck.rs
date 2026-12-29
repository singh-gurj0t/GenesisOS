//! Checks what Genesis played against what it should have, sample by
//! sample: given the Opus packets of a test clip (the `.bit` file
//! tools/make_test_webm.py writes next to its WebM) and QEMU's recording
//! of the sound card (`target\audio.wav` from `run.ps1 -Headless`), it
//! follows the recording and says which part of the stream each stretch
//! of it is.
//!
//! Every time the Video app starts the sound (at the start, and after each
//! seek) it decodes from the packet the pre-roll reaches back to, with a
//! fresh decoder, and drops the samples before the start time; this does
//! the same on the build machine for every possible start time (to the
//! millisecond) and recognises which one the recording holds. So a match
//! means the right samples, in order, with the pre-skip and the pre-roll
//! handled exactly as intended. The mixer scales by the volume, so a
//! sample matches as `x * v / 10000` for the volume's v.
//!
//! Where a stretch stops matching without a restart, it looks for the same
//! stream going on (within a second back and ten seconds on) and says how
//! much was skipped or heard again. A skip of exactly 2048 samples with
//! nothing in between is QEMU's emulated sound card dropping its 8 KiB
//! buffer when its output falls behind (a busy host), not Genesis.
//!
//!     cargo run -p genesis-audio --example wavcheck --release -- <clip.webm.opus.bit> <audio.wav>

use std::collections::HashMap;

use genesis_audio::opus::Decoder;

const CODEC_DELAY_NS: i64 = 312 * 1_000_000_000 / 48000;
const PREROLL_NS: i64 = 80_000_000;
const KEY: usize = 32; // samples (16 stereo frames) to recognise a place by

struct Clip {
    packets: Vec<Vec<u8>>,
    /// Each packet's time as the WebM holds it (whole milliseconds).
    times_ns: Vec<i64>,
}

impl Clip {
    /// The sound as the Video app plays it when started at `at_ns`, at
    /// most `limit` stereo frames of it.
    fn played_from(&self, at_ns: i64, limit: usize) -> Vec<i16> {
        let from = at_ns - PREROLL_NS;
        let mut next = self.times_ns.iter().rposition(|&t| t - CODEC_DELAY_NS <= from).unwrap_or(0);
        let keep_from = at_ns.max(0);
        let mut dec = Decoder::new(2);
        let mut out = vec![0i16; 5760 * 2];
        let mut pcm = Vec::new();
        while next < self.packets.len() && pcm.len() / 2 < limit {
            let n = dec.decode(Some(&self.packets[next]), &mut out, 5760).unwrap();
            let first = self.times_ns[next] - CODEC_DELAY_NS;
            let skip = if first < keep_from { (((keep_from - first) * 48000 + 999_999_999) / 1_000_000_000).min(n as i64) as usize } else { 0 };
            pcm.extend_from_slice(&out[skip * 2..n * 2]);
            next += 1;
        }
        pcm
    }

    fn raw(&self) -> Vec<i16> {
        let mut dec = Decoder::new(2);
        let mut out = vec![0i16; 5760 * 2];
        let mut pcm = Vec::new();
        for p in &self.packets {
            let n = dec.decode(Some(p), &mut out, 5760).unwrap();
            pcm.extend_from_slice(&out[..n * 2]);
        }
        pcm
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bits = std::fs::read(&args[1]).expect("bit file");
    let wav = std::fs::read(&args[2]).expect("wav file");
    let mut clip = Clip { packets: Vec::new(), times_ns: Vec::new() };
    let mut pos = 0;
    let mut t = 0i64;
    while pos + 8 <= bits.len() {
        let len = u32::from_be_bytes(bits[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 8;
        let p = bits[pos..pos + len].to_vec();
        pos += len;
        clip.times_ns.push(t / 1_000_000 * 1_000_000);
        let toc = genesis_audio::opus::packet::toc(p[0]);
        let count = match p[0] & 3 {
            0 => 1,
            1 | 2 => 2,
            _ => (p[1] & 0x3f) as usize,
        };
        t += (toc.frame_size * count) as i64 * 1_000_000_000 / 48000;
        clip.packets.push(p);
    }
    let duration_ns = t;

    // The recording (16-bit stereo).
    assert_eq!(&wav[..4], b"RIFF");
    let mut i = 12;
    let (mut channels, mut rate) = (0, 0);
    let mut data: &[u8] = &[];
    while i + 8 <= wav.len() {
        let size = u32::from_le_bytes(wav[i + 4..i + 8].try_into().unwrap()) as usize;
        if &wav[i..i + 4] == b"fmt " {
            channels = u16::from_le_bytes([wav[i + 10], wav[i + 11]]);
            rate = u32::from_le_bytes(wav[i + 12..i + 16].try_into().unwrap());
        } else if &wav[i..i + 4] == b"data" {
            data = &wav[i + 8..]; // (QEMU may not have patched the size)
            break;
        }
        i += 8 + size;
    }
    let rec: Vec<i16> = data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    println!("recording: {channels} channels, {rate} Hz, {:.1} s", rec.len() as f64 / 2.0 / rate as f64);
    assert!(channels == 2 && rate == 48000, "the recording must be 48 kHz stereo (run.ps1 asks QEMU for that)");

    // The volume: find the loudest bit of the stream started at 0.
    let start0 = clip.played_from(0, usize::MAX);
    let probe = (0..start0.len() / 2 - 64).step_by(240).max_by_key(|&f| (0..32).map(|k| (start0[2 * f + k] as i64).abs()).sum::<i64>()).unwrap();
    let mut volume = None;
    'v: for vol in (1..=100).rev() {
        let v = vol * vol;
        let want: Vec<i16> = start0[2 * probe..2 * probe + KEY].iter().map(|&x| (x as i32 * v / 10_000) as i16).collect();
        for p in 0..rec.len() / 2 - KEY {
            if rec[2 * p..2 * p + KEY] == want[..] {
                volume = Some(v);
                break 'v;
            }
        }
    }
    let Some(v) = volume else {
        println!("the stream started at 0 isn't in the recording at any volume");
        std::process::exit(1);
    };
    println!("the mixer's volume: {}% (samples scaled by {v}/10000)", (v as f64).sqrt().round());
    let scale = |s: &[i16]| -> Vec<i16> { s.iter().map(|&x| (x as i32 * v / 10_000) as i16).collect() };

    // Where each possible start time's sound begins (its first non-silent
    // stretch), to recognise restarts by.
    let mut starts: HashMap<Vec<i16>, (i64, usize)> = HashMap::new();
    let mut at = 0;
    while at < duration_ns {
        let s = scale(&clip.played_from(at, 4800));
        if let Some(f) = (0..(s.len() / 2).saturating_sub(KEY / 2)).find(|&f| s[2 * f..2 * f + KEY].iter().any(|&x| x != 0)) {
            starts.entry(s[2 * f..2 * f + KEY].to_vec()).or_insert((at, f));
        }
        at += 1_000_000;
    }

    // Follow the recording.
    let frames = rec.len() / 2;
    let mut r = 0usize;
    let mut segments: Vec<(usize, usize, i64, usize, usize)> = Vec::new(); // (rec start, rec end, start time, stream start, stream end)
    // After a stretch ends without a restart, the same stream may go on
    // after a glitch (samples dropped, repeated or overwritten): its
    // stretches of sound from a second before to ten after, to recognise
    // that by.
    let mut going_on: HashMap<Vec<i16>, usize> = HashMap::new();
    let mut current: Option<(i64, Vec<i16>)> = None;
    while r + KEY / 2 < frames {
        // The next place a stream begins (or goes on).
        let found = (r..frames - KEY / 2).find_map(|p| {
            let w = &rec[2 * p..2 * p + KEY];
            if let Some(&(t, f)) = starts.get(w) {
                return Some((p, t, f, false));
            }
            match (going_on.get(w), &current) {
                (Some(&q), Some((t, _))) => Some((p, *t, q, true)),
                _ => None,
            }
        });
        let Some((rs, t, f, on)) = found else { break };
        let s = match (&current, on) {
            (Some((_, s)), true) => s.clone(),
            _ => scale(&clip.played_from(t, usize::MAX)),
        };
        // Back up over the silent start, then go as far as it matches.
        let mut a = rs;
        let mut j = f;
        while j > 0 && a > 0 && rec[2 * (a - 1)] == s[2 * (j - 1)] && rec[2 * (a - 1) + 1] == s[2 * (j - 1) + 1] {
            a -= 1;
            j -= 1;
        }
        let (mut b, mut k) = (rs, f);
        while b < frames && k < s.len() / 2 && rec[2 * b] == s[2 * k] && rec[2 * b + 1] == s[2 * k + 1] {
            b += 1;
            k += 1;
        }
        segments.push((a, b, t, j, k));
        r = b.max(rs + 1);
        going_on.clear();
        if k - j >= 4800 && k < s.len() / 2 {
            for q in k.saturating_sub(48_000)..(k + 480_000).min(s.len() / 2 - KEY / 2) {
                let w = &s[2 * q..2 * q + KEY];
                if w.iter().any(|&x| x.abs() > 4) {
                    going_on.entry(w.to_vec()).or_insert(q);
                }
            }
        }
        current = Some((t, s));
    }
    let raw = clip.raw();
    for (n, &(a, b, t, j, k)) in segments.iter().enumerate() {
        println!(
            "{:7.3}-{:7.3} s of the recording: the sound started at {:6.3} s, samples {j}..{k} of it ({:.3} s){}",
            a as f64 / 48000.0,
            b as f64 / 48000.0,
            t as f64 / 1e9,
            (k - j) as f64 / 48000.0,
            if k == clip.played_from(t, usize::MAX).len() / 2 { ", to the end" } else { "" }
        );
        if n > 0 {
            let (_, pb, pt, _, pk) = segments[n - 1];
            println!("          ({:+.1} ms after the previous stretch ended)", (a as f64 - pb as f64) / 48.0);
            if pt == t && j + 48_000 > pk && j < pk + 480_000 {
                // The same stream, going on after something else was heard.
                println!(
                    "          (the same stream going on: {} samples of other sound in between, and {} of the stream {}{})",
                    a - pb,
                    (j as i64 - pk as i64).abs(),
                    if j >= pk { "skipped" } else { "heard again" },
                    // QEMU's HD Audio device keeps 8192 bytes (2048 stereo
                    // samples) of what it took from the ring, and drops
                    // them all when its sound output falls behind
                    // (hw/audio/hda-codec.c, "drop buffer"): not Genesis.
                    if a == pb && j == pk + 2048 { ": QEMU's sound card dropping its buffer" } else { "" }
                );
            }
        }
    }
    // Was the pre-skip dropped? The stream started at 0 begins at the raw
    // decode's sample 312; if the recording had the 312 before it too, it
    // wasn't.
    if let Some(&(a, _, 0, 0, _)) = segments.first() {
        let pre: Vec<i16> = scale(&raw[..312 * 2]);
        let loud = pre.iter().any(|&x| x != 0);
        let before = a >= 312 && rec[2 * (a - 312)..2 * a] == pre[..];
        println!(
            "pre-skip: the 312 samples before the stream's start {} in the recording{}",
            if before { "ARE" } else { "are not" },
            if loud { "" } else { " (but they're silent, so this can't tell)" }
        );
    }
}
