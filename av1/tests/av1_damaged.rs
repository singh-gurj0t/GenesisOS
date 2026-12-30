//! Damaged AV1 data must be refused with an error, never crash the program
//! playing it. Corrupts bytes of libaom's test vectors (see av1_vectors.rs
//! for where they come from) in a repeatable pseudo-random way and decodes
//! them, on one thread and on several; skipped without the vectors.

use genesis_av1::Decoder;
use genesis_video::{ivf::Ivf, webm::WebM};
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

/// Rounds of damage per vector (AV1_DAMAGE_ROUNDS overrides).
fn rounds() -> u64 {
    std::env::var("AV1_DAMAGE_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(6)
}

#[test]
fn damaged_streams_dont_crash() {
    let rounds = rounds();
    let dir = match std::env::var_os("AV1_VECTORS") {
        Some(d) => PathBuf::from(d),
        None => match std::env::var_os("LOCALAPPDATA") {
            Some(d) => PathBuf::from(d).join("genesis-os/av1/vectors"),
            None => return,
        },
    };
    if !dir.is_dir() {
        eprintln!("AV1 test vectors not found; skipping");
        return;
    }
    let names = [
        "av1-1-b8-00-quantizer-20.ivf",
        "av1-1-b8-01-size-66x66.ivf",
        "av1-1-b8-01-size-226x196.ivf",
        "av1-1-b8-02-allintra.ivf",
        "av1-1-b8-03-sizeup.mkv",
        "av1-1-b8-03-sizedown.mkv",
        "av1-1-b8-04-cdfupdate.ivf",
        "av1-1-b8-05-mv.ivf",
        "av1-1-b8-06-mfmv.ivf",
        "av1-1-b8-16-intra_only-intrabc-extreme-dv.ivf",
        "av1-1-b8-22-svc-L2T2-2.ivf",
        "av1-1-b8-23-film_grain-50.ivf",
        "av1-1-b10-00-quantizer-40.ivf",
        "av1-1-b10-24-monochrome.ivf",
    ];
    let mut decoded = 0;
    let mut refused = 0;
    for name in names {
        let Ok(data) = std::fs::read(dir.join(name)) else { continue };
        let clean = packets(&data);
        for round in 0..rounds {
            let mut rng = Rng(0x9E3779B97F4A7C15 ^ (round + 1) * 0x1234567);
            let mut dec = Decoder::new();
            if round % 2 == 1 {
                dec.set_pool(std::sync::Arc::new(genesis_av1::pool::StdPool::new(4)));
            }
            for (i, packet) in clean.iter().enumerate() {
                let mut p = packet.clone();
                // Damage some packets: flip a few bytes, or cut them short.
                if !p.is_empty() && rng.next() % 2 == 0 {
                    for _ in 0..1 + rng.next() % 4 {
                        let at = (rng.next() as usize) % p.len();
                        p[at] ^= 1 << (rng.next() % 8);
                    }
                }
                if !p.is_empty() && rng.next() % 8 == 0 {
                    p.truncate((rng.next() as usize) % p.len());
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dec.decode(&p)));
                match result {
                    Ok(Ok(_)) => decoded += 1,
                    Ok(Err(_)) => refused += 1,
                    Err(_) => panic!("{name}, round {round}, packet {i}: the decoder panicked"),
                }
            }
        }
    }
    eprintln!("{decoded} damaged packets decoded and {refused} refused, without a crash");
}
