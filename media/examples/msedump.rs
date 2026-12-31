//! Appends a WebM or MP4 file to a MediaSource and prints what was
//! buffered: tracks, GOPs, frames and ranges. For debugging.
//!
//!   cargo run -p genesis-media --example msedump -- FILE [frames to list]
use genesis_media::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = std::fs::read(&args[1]).expect("a file");
    let list: usize = args.get(2).and_then(|n| n.parse().ok()).unwrap_or(10);
    let mut m = Media::new();
    let el = m.create_element(ElementKind::Video);
    let s = m.create_source();
    m.set_src(el, Src::MediaSource(s));
    m.process();
    let mp4 = data.get(4..8) == Some(b"ftyp");
    let b = m.add_source_buffer(s, if mp4 { "video/mp4" } else { "video/webm" }).unwrap();
    m.append_buffer(b, &data).unwrap();
    m.process();
    if let Some(e) = m.error(el) {
        println!("error: {:?} {}", e.code, e.message);
    }
    println!("duration {} s, buffered {:?}", m.duration(el), m.buffered(el).to_secs());
    for t in m.track_buffers(b) {
        let i = t.info();
        println!(
            "track {} {:?} {} {}x{} {} Hz: {} frames in {} GOPs, {} bytes, ranges {:?}",
            t.id, t.kind, i.codec_name, i.width, i.height, i.sample_rate, t.frame_count(), t.gops().len(), t.bytes(), t.ranges().to_secs()
        );
        for f in t.gops().iter().flat_map(|g| g.frames.iter()).take(list) {
            println!("  pts {:>12} dts {:>12} dur {:>10} key {} len {}", f.pts.0, f.dts.0, f.duration.0, f.key, f.data.len());
        }
    }
}
