//! Decodes a song as the Music app does, to compare with another decoder:
//! `cargo run -p genesis-audio --example songcheck -- song.flac out.raw
//! [--raw] [--seek ms]`.
//!
//! By default `out.raw` gets what the sound card would: 48 kHz, 16-bit
//! stereo, little-endian. With `--raw` (FLAC only) it gets the samples
//! exactly as decoded, at the file's own rate and channels, as 32-bit
//! little-endian numbers, to compare with the original bit for bit. With
//! `--native` (MP3 only) it gets 16-bit stereo at the file's own rate.

use genesis_audio::flac::Flac;
use genesis_audio::music::Song;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (input, output) = (&args[0], &args[1]);
    let raw = args.iter().any(|a| a == "--raw");
    let seek = args.iter().position(|a| a == "--seek").map(|i| args[i + 1].parse::<u64>().unwrap());
    let data = std::fs::read(input).unwrap();
    let mut out = Vec::new();
    let started = std::time::Instant::now();
    if args.iter().any(|a| a == "--native") {
        // An MP3 at its own rate (no resampling), 16-bit stereo.
        let mut mp3 = genesis_audio::mp3::Mp3::open(data).unwrap();
        let mut pcm = Vec::new();
        while mp3.read(&mut pcm) {}
        for s in &pcm {
            out.extend_from_slice(&s.to_le_bytes());
        }
        println!("MP3 at {} Hz: {} frames", mp3.sample_rate, pcm.len() / 2);
    } else if raw {
        let mut flac = Flac::open(data).unwrap();
        println!("{} total {}", flac.describe(), flac.info.total_samples);
        let mut samples = 0u64;
        while let Some((_, n)) = flac.decode_frame().unwrap() {
            let channels = flac.channels();
            for i in 0..n {
                for c in channels {
                    out.extend_from_slice(&(c[i] as i32).to_le_bytes());
                }
            }
            samples += n as u64;
        }
        println!("decoded {samples} samples per channel");
    } else {
        let mut song = Song::open(data).unwrap();
        println!("{}; {:?} ms; {:?}", song.describe(), song.duration_ms(), song.tags);
        if let Some(ms) = seek {
            song.seek_ms(ms);
        }
        let mut pcm = Vec::new();
        while song.decode(&mut pcm) {}
        for s in &pcm {
            out.extend_from_slice(&s.to_le_bytes());
        }
        println!("decoded {} frames at 48 kHz; ended at {} ms", pcm.len() / 2, song.position_ms());
    }
    std::fs::write(output, &out).unwrap();
    println!("took {} ms", started.elapsed().as_millis());
}
