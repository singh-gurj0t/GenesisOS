//! The Music app's formats against independent references, on files kept
//! outside the repository in `%LOCALAPPDATA%\genesis-os\music-test`:
//!
//! - `tone44.wav` (44.1 kHz, 16-bit) and `tone48-24.wav` (48 kHz, 24-bit),
//!   test signals (chords, a sweep, noise), and `tone44.flac` and
//!   `tone48-24.flac`, the same encoded by Windows' own FLAC encoder (Media
//!   Foundation, through WinRT's MediaTranscoder). FLAC is lossless, so
//!   decoding must give back the WAV's samples exactly.
//! - `tone44.mp3`, `tone44-low.mp3`, `bear48.mp3`: the same signals (and
//!   the bear clip) encoded to MP3 by Windows' encoder, and Edge's decodes
//!   of them (`*-mp3-edge44.s16`, `bear48-mp3-edge.s16`).
//! - `bear.opus`: Chromium's media/test/data/bear-opus.webm's Opus packets
//!   copied into Ogg pages (RFC 7845). Edge decodes it to the same length
//!   (131,208 samples), and Edge's float decoder and ours agree to ~59 dB.
//!
//! `audio/tools` makes them: make_tones.py writes the WAVs, transcode.ps1
//! drives Windows' encoder, webm2ogg.py copies the Opus packets, and
//! edge_decode.py decodes any of them with Edge for comparison. Without
//! the files, the tests say so and pass.

use std::path::PathBuf;

use genesis_audio::flac::Flac;
use genesis_audio::music::Song;

fn folder() -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/music-test");
    folder.join("tone44.flac").exists().then_some(folder)
}

/// A WAV's samples, read here independently of `genesis_audio::wav`.
fn wav_samples(path: &PathBuf) -> Vec<i32> {
    let data = std::fs::read(path).unwrap();
    let mut at = 12;
    let mut bits = 16;
    while at + 8 <= data.len() {
        let len = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
        match &data[at..at + 4] {
            b"fmt " => bits = u16::from_le_bytes([data[at + 22], data[at + 23]]) as usize,
            b"data" => {
                let body = &data[at + 8..at + 8 + len];
                return match bits {
                    16 => body.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as i32).collect(),
                    _ => body.chunks_exact(3).map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]])) >> 8).collect(),
                };
            }
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    panic!("no samples in {path:?}");
}

#[test]
fn flac_decodes_exactly() {
    let Some(folder) = folder() else {
        eprintln!("music test files not found (see tests/music_files.rs); skipping");
        return;
    };
    for name in ["tone44", "tone48-24"] {
        let want = wav_samples(&folder.join(format!("{name}.wav")));
        let mut flac = Flac::open(std::fs::read(folder.join(format!("{name}.flac"))).unwrap()).unwrap();
        let mut got = Vec::new();
        while let Some((_, n)) = flac.decode_frame().unwrap() {
            for i in 0..n {
                for channel in flac.channels() {
                    got.push(channel[i] as i32);
                }
            }
        }
        assert_eq!(got.len(), want.len(), "{name}: length");
        assert!(got == want, "{name}: samples differ");
    }
}

#[test]
fn seeking_lands_exactly() {
    let Some(folder) = folder() else { return };
    let data = std::fs::read(folder.join("tone48-24.flac")).unwrap();
    let decode = |seek: Option<u64>| {
        let mut song = Song::open(data.clone()).unwrap();
        if let Some(ms) = seek {
            song.seek_ms(ms);
        }
        let mut pcm = Vec::new();
        while song.decode(&mut pcm) {}
        pcm
    };
    let (whole, from_3s) = (decode(None), decode(Some(3000)));
    assert_eq!(from_3s.len(), whole.len() - 3 * 48_000 * 2);
    assert!(from_3s == whole[3 * 48_000 * 2..]);
}

#[test]
fn wav_and_flac_play_the_same() {
    let Some(folder) = folder() else { return };
    let play = |name: &str| {
        let mut song = Song::open(std::fs::read(folder.join(name)).unwrap()).unwrap();
        let mut pcm = Vec::new();
        while song.decode(&mut pcm) {}
        pcm
    };
    let flac = play("tone44.flac");
    // 8 seconds at 44.1 kHz becomes 8 seconds at 48 kHz.
    assert_eq!(flac.len(), 8 * 48_000 * 2);
    assert!(flac == play("tone44.wav"));
}

#[test]
fn ogg_opus_length_and_tags() {
    let Some(folder) = folder() else { return };
    let Ok(data) = std::fs::read(folder.join("bear.opus")) else { return };
    let mut song = Song::open(data).unwrap();
    assert_eq!(song.tags.title.as_deref(), Some("Bear (Ogg test)"));
    assert_eq!(song.tags.artist.as_deref(), Some("Chromium test data"));
    let mut pcm = Vec::new();
    while song.decode(&mut pcm) {}
    // 131,520 granule less the 312-sample pre-skip, as Edge decodes it.
    assert_eq!(pcm.len() / 2, 131_208);
}

/// MP3s made by Windows' own encoder (MPEG-1 Layer III, joint stereo: mid/
/// side and intensity stereo, short blocks; 320 and 96 kbit/s at 44.1 kHz
/// and 320 at 48 kHz), against Edge's decodeAudioData at the files' own
/// rates (`edge_decode.py song.mp3 out.s16 44100`): within 1 either way,
/// sample for sample, at the same length (iTunes' gapless note honoured).
#[test]
fn mp3_matches_edge() {
    let Some(folder) = folder() else { return };
    for (name, edge) in [("tone44.mp3", "tone44-mp3-edge44.s16"), ("tone44-low.mp3", "tone44-low-mp3-edge44.s16"), ("bear48.mp3", "bear48-mp3-edge.s16")] {
        let (Ok(data), Ok(reference)) = (std::fs::read(folder.join(name)), std::fs::read(folder.join(edge))) else { continue };
        let mut mp3 = genesis_audio::mp3::Mp3::open(data).unwrap();
        let mut ours = Vec::new();
        while mp3.read(&mut ours) {}
        let reference: Vec<i16> = reference.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(ours.len(), reference.len(), "{name}: length");
        let worst = ours.iter().zip(&reference).map(|(&a, &b)| (a as i32 - b as i32).abs()).max().unwrap();
        assert!(worst <= 1, "{name}: off by up to {worst}");
    }
}

#[test]
fn mp3_seeking_lands_exactly() {
    let Some(folder) = folder() else { return };
    let Ok(data) = std::fs::read(folder.join("bear48.mp3")) else { return };
    let decode = |seek: Option<u64>| {
        let mut song = Song::open(data.clone()).unwrap();
        if let Some(ms) = seek {
            song.seek_ms(ms);
        }
        let mut pcm = Vec::new();
        while song.decode(&mut pcm) {}
        pcm
    };
    let (whole, from_1s) = (decode(None), decode(Some(1000)));
    assert_eq!(whole.len() / 2, 131_208);
    assert!(from_1s == whole[48_000 * 2..]);
}
