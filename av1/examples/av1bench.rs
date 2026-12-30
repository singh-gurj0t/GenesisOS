//! Decoding speed: decodes a file `rounds` times and prints frames a
//! second.
//!
//!   cargo run -p genesis-av1 --release --example av1bench -- FILE [rounds] [threads]

use genesis_av1::Decoder;
use genesis_video::{ivf::Ivf, webm::WebM};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = std::fs::read(&args[1]).unwrap();
    let rounds: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
    let threads: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
    let mut private = Vec::new();
    let packets: Vec<Vec<u8>> = if data.starts_with(b"DKIF") {
        Ivf::new(&data).unwrap().map(|f| f.data.to_vec()).collect()
    } else {
        let mut w = WebM::new(&data).unwrap();
        let t = w.video_track().unwrap();
        let track = t.number;
        private = t.codec_private.to_vec();
        let mut out = Vec::new();
        while let Some(p) = w.next_packet() {
            if p.track == track {
                out.push(p.data.to_vec());
            }
        }
        out
    };
    let mut best = f64::MAX;
    let mut frames = 0;
    let mut size = (0, 0);
    for _ in 0..rounds {
        let mut dec = Decoder::new();
        if threads > 1 {
            dec.set_pool(std::sync::Arc::new(genesis_av1::pool::StdPool::new(threads)));
        }
        if !private.is_empty() {
            dec.set_codec_private(&private).unwrap();
        }
        let t = Instant::now();
        frames = 0;
        for p in &packets {
            if let Some(f) = dec.decode(p).unwrap() {
                size = (f.width, f.height);
                frames += 1;
            }
        }
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!("{}x{}: {frames} frames in {:.3} s: {:.1} frames/s", size.0, size.1, best, frames as f64 / best);
    let c = genesis_av1::profile::cycles();
    let total: u64 = c[0] + c[5..].iter().sum::<u64>();
    if total > 0 {
        let inner: u64 = c[1..5].iter().sum();
        let pct = |v: u64| 100.0 * v as f64 / total as f64;
        println!("  modes and other tile work: {:.1}%", pct(c[0] - inner));
        for (i, name) in genesis_av1::profile::STAGES.iter().enumerate().skip(1) {
            println!("  {name}: {:.1}%", pct(c[i]));
        }
    }
}
