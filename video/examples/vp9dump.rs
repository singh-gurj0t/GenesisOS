//! Prints a VP9 file's packets: size, superframe index, first bytes, and
//! whether each decodes. A debugging aid:
//!   cargo run -p genesis-video --example vp9dump --release -- FILE [FIRST LAST]

use genesis_video::{ivf::Ivf, md5, vp9, webm::WebM};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = std::fs::read(&args[1]).expect("read");
    let first: usize = args.get(2).map_or(0, |a| a.parse().unwrap());
    let last: usize = args.get(3).map_or(usize::MAX, |a| a.parse().unwrap());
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
    let mut dec = vp9::Decoder::new();
    for (i, p) in packets.iter().enumerate() {
        let r = dec.decode(p);
        if i < first || i > last {
            continue;
        }
        let head: Vec<String> = p.iter().take(8).map(|b| format!("{b:02x}")).collect();
        let tail: Vec<String> = p.iter().rev().take(4).rev().map(|b| format!("{b:02x}")).collect();
        let result = match r {
            Ok(Some(f)) => format!("shows {}x{} {}", f.width, f.height, md5::hex(&f.md5())),
            Ok(None) => "shows nothing".into(),
            Err(e) => format!("error: {e}"),
        };
        println!("{i:4} {:6} bytes [{}..{}] {result}", p.len(), head.join(" "), tail.join(" "));
    }
}
