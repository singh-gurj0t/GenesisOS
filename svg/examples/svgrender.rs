//! Draws SVG files as raw RGBA, for comparing with other renderers
//! (`testdata/compare.py`): `cargo run -p genesis-svg --release --example
//! svgrender -- OUT_DIR [--size WxH | --scale N] a.svg b.svg ...` writes
//! `OUT_DIR/a.rgba` (straight, not premultiplied) and prints "a.svg WxH ms".

fn main() {
    let mut args = std::env::args().skip(1);
    let out = std::path::PathBuf::from(args.next().expect("an output folder"));
    let mut size: Option<(usize, usize)> = None;
    let mut scale = 1.0f32;
    while let Some(arg) = args.next() {
        if arg == "--size" {
            let text = args.next().unwrap();
            let (w, h) = text.split_once('x').unwrap();
            size = Some((w.parse().unwrap(), h.parse().unwrap()));
            continue;
        }
        if arg == "--scale" {
            scale = args.next().unwrap().parse().unwrap();
            continue;
        }
        let path = std::path::Path::new(&arg);
        let data = std::fs::read(path).unwrap();
        let start = std::time::Instant::now();
        let Some(svg) = genesis_image::parse_svg(&data) else {
            println!("{} error", path.display());
            continue;
        };
        let (w, h) = size.unwrap_or_else(|| {
            let (w, h) = svg.size();
            ((w * scale + 0.5) as usize, (h * scale + 0.5) as usize)
        });
        let picture = svg.draw(w, h);
        let elapsed = start.elapsed();
        let mut bytes = Vec::with_capacity(w * h * 4);
        for p in &picture.pixels {
            bytes.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8]);
        }
        let name = path.file_stem().unwrap().to_string_lossy();
        std::fs::write(out.join(format!("{name}.rgba")), bytes).unwrap();
        println!("{} {w}x{h} {:.3}", path.display(), elapsed.as_secs_f64() * 1000.0);
    }
}
