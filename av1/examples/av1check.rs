//! Decodes an AV1 .ivf/.mkv/.webm file and compares each frame's MD5 with
//! the file's .md5 list (libaom's test vectors), printing where they part.
//!
//!   cargo run -p genesis-av1 --release --example av1check -- FILE [frames]

use genesis_av1::Decoder;
use genesis_video::{ivf::Ivf, webm::WebM};

fn packets(data: &[u8]) -> Vec<Vec<u8>> {
    if data.starts_with(b"DKIF") {
        return Ivf::new(data).unwrap().map(|f| f.data.to_vec()).collect();
    }
    let mut w = WebM::new(data).unwrap();
    let track = w.video_track().unwrap().number;
    let mut out = Vec::new();
    while let Some(p) = w.next_packet() {
        if p.track == track {
            out.push(p.data.to_vec());
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let limit: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let data = std::fs::read(path).unwrap();
    let expected: Vec<String> = std::fs::read_to_string(format!("{path}.md5"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    let mut dec = Decoder::new();
    let mut n = 0;
    let mut bad = 0;
    for (i, p) in packets(&data).iter().enumerate() {
        if n >= limit {
            break;
        }
        match dec.decode(p) {
            Ok(Some(f)) => {
                let got = genesis_av1::md5::hex(&f.md5());
                let want = expected.get(n).cloned().unwrap_or_default();
                let ok = got == want;
                if !ok {
                    bad += 1;
                }
                println!("frame {n} (packet {i}, {}x{} {}-bit): {}", f.width, f.height, f.bit_depth, if ok { "ok" } else { "MISMATCH" });
                n += 1;
            }
            Ok(None) => println!("packet {i}: no frame"),
            Err(e) => {
                println!("packet {i}: error: {e}");
                break;
            }
        }
    }
    println!("{} of {} frames match", n - bad, n);
}
