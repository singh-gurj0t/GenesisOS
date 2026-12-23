//! Damaged VP9 data must be refused with an error, never crash the program
//! playing it. Corrupts bytes of the conformance vectors (see
//! vp9_vectors.rs for where they come from) in a repeatable pseudo-random
//! way and decodes them; skipped without the vectors.

use genesis_video::{ivf::Ivf, vp9, webm::WebM};
use std::path::PathBuf;

fn packets(data: &[u8]) -> Vec<Vec<u8>> {
    if data.starts_with(b"DKIF") {
        return Ivf::new(data).map(|i| i.map(|f| f.data.to_vec()).collect()).unwrap_or_default();
    }
    let Ok(mut w) = WebM::new(data) else { return Vec::new() };
    let Some(track) = w.video_track().map(|t| t.number) else { return Vec::new() };
    let mut out = Vec::new();
    while let Some(p) = w.next_packet() {
        if p.track == track {
            out.push(p.data.to_vec());
        }
    }
    out
}

/// xorshift64*: repeatable "random" numbers.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
}

#[test]
fn damaged_streams_dont_crash() {
    let dir = match std::env::var_os("VP9_VECTORS") {
        Some(d) => PathBuf::from(d),
        None => match std::env::var_os("LOCALAPPDATA") {
            Some(d) => PathBuf::from(d).join("genesis-os/vp9/vectors"),
            None => return,
        },
    };
    if !dir.is_dir() {
        eprintln!("VP9 test vectors not found; skipping");
        return;
    }
    let names = [
        "vp90-2-00-quantizer-30.webm",
        "vp90-2-02-size-66x66.webm",
        "vp90-2-03-deltaq.webm",
        "vp90-2-05-resize.ivf",
        "vp90-2-08-tile-4x4.webm",
        "vp90-2-09-aq2.webm",
        "vp90-2-09-lf_deltas.webm",
        "vp90-2-10-show-existing-frame.webm",
        "vp90-2-13-largescaling.webm",
        "vp90-2-15-segkey.webm",
        "vp90-2-16-intra-only.webm",
        "vp90-2-22-svc_1280x720_3.ivf",
    ];
    let mut decoded = 0;
    for name in names {
        let Ok(data) = std::fs::read(dir.join(name)) else { continue };
        let clean = packets(&data);
        for round in 0..4u64 {
            let mut rng = Rng(0x9E3779B97F4A7C15 ^ (round + 1) * 0x1234567);
            let mut dec = vp9::Decoder::new();
            for (i, packet) in clean.iter().enumerate() {
                let mut p = packet.clone();
                // Damage some packets: flip a few bytes, or cut them short.
                if !p.is_empty() && rng.next() % 3 == 0 {
                    for _ in 0..1 + rng.next() % 4 {
                        let at = (rng.next() as usize) % p.len();
                        p[at] ^= 1 << (rng.next() % 8);
                    }
                }
                if !p.is_empty() && rng.next() % 10 == 0 {
                    p.truncate((rng.next() as usize) % p.len());
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dec.decode(&p)));
                assert!(result.is_ok(), "{name}, round {round}, packet {i}: the decoder panicked");
                decoded += 1;
            }
        }
    }
    eprintln!("{decoded} damaged packets decoded or refused without a crash");
}
