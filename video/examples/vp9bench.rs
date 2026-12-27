//! Times VP9 decoding of a file (demuxing excluded), on one thread, or
//! with tile columns on threads when the third argument is "threads":
//!   cargo run -p genesis-video --example vp9bench --release -- FILE [REPEATS] [threads]

use genesis_video::{ivf::Ivf, vp9, webm::WebM};
use std::time::Instant;


fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = std::fs::read(&args[1]).expect("read");
    let repeats: usize = args.get(2).map_or(3, |a| a.parse().unwrap());
    let threads = args.get(3).is_some_and(|a| a == "threads");
    let packets: Vec<Vec<u8>> = if data.starts_with(b"DKIF") {
        Ivf::new(&data).unwrap().map(|f| f.data.to_vec()).collect()
    } else {
        let mut w = WebM::new(&data).unwrap();
        let track = w.video_track().unwrap().number;
        let mut v = Vec::new();
        while let Some(p) = w.next_packet() {
            if p.track == track {
                v.push(p.data.to_vec());
            }
        }
        v
    };
    let mut best = f64::MAX;
    let mut shown = 0;
    let mut size = (0, 0);
    for _ in 0..repeats {
        let mut dec = vp9::Decoder::new();
        if threads {
            dec.set_pool(std::sync::Arc::new(genesis_video::pool::StdPool::new(threads_wanted())));
        }
        shown = 0;
        let start = Instant::now();
        for p in &packets {
            if let Some(f) = dec.decode(p).expect("decode") {
                shown += 1;
                size = (f.width, f.height);
            }
        }
        best = best.min(start.elapsed().as_secs_f64());
    }
    let cycles = vp9::profile::cycles();
    let total: u64 = cycles.iter().sum();
    if total > 0 {
        let parts: Vec<String> = vp9::profile::STAGES
            .iter()
            .zip(cycles)
            .map(|(name, c)| format!("{name} {}%", c * 100 / total))
            .collect();
        println!("time in stages: {}", parts.join(", "));
    }
    println!(
        "{}x{}: {shown} frames in {:.3} s = {:.1} frames/s (best of {repeats})",
        size.0,
        size.1,
        best,
        shown as f64 / best
    );
}

/// As many threads as the machine has, but at most 8.
fn threads_wanted() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)
}
