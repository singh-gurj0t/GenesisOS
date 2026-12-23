//! How fast the Opus decoder runs on the build machine: decodes each
//! official test vector in stereo and reports how many times faster than
//! real time it went.
//!
//!     cargo run -p genesis-audio --example opusbench --release [vector dir]

use std::time::Instant;

use genesis_audio::opus::Decoder;

fn main() {
    let dir = std::env::args().nth(1).map(std::path::PathBuf::from).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA")).join("genesis-os/opus/vectors/opus_newvectors")
    });
    let mut total_audio = 0f64;
    let mut total_time = 0f64;
    for v in 1..=12 {
        let bytes = std::fs::read(dir.join(format!("testvector{v:02}.bit"))).expect("vector");
        let mut packets = Vec::new();
        let mut pos = 0;
        while pos + 8 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 8;
            packets.push(&bytes[pos..pos + len]);
            pos += len;
        }
        let mut dec = Decoder::new(2);
        let mut out = vec![0i16; 5760 * 2];
        let start = Instant::now();
        let mut samples = 0usize;
        for p in &packets {
            samples += dec.decode(Some(p), &mut out, 5760).unwrap();
        }
        let secs = start.elapsed().as_secs_f64();
        let audio = samples as f64 / 48000.0;
        total_audio += audio;
        total_time += secs;
        println!("testvector{v:02}: {audio:5.1} s of audio in {:6.1} ms ({:5.0}x real time)", secs * 1000.0, audio / secs);
    }
    println!("all: {total_audio:.1} s in {:.1} ms ({:.0}x real time, {:.2}% of one core)", total_time * 1000.0, total_audio / total_time, 100.0 * total_time / total_audio);
}
