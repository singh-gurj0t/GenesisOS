//! How fast SVG pictures are read and drawn: `cargo run -p genesis-svg
//! --release --example svgbench -- [--size N] [--parse-only] a.svg ...`
//! prints the time per picture (read and drawn at its own size, or N by N;
//! the best of five batches), and the total for the set.

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut size = None;
    if args.first().is_some_and(|a| a == "--size") {
        size = Some(args[1].parse::<usize>().unwrap());
        args.drain(..2);
    }
    // Only reading, not drawing.
    let parse_only = args.first().is_some_and(|a| a == "--parse-only");
    if parse_only {
        args.remove(0);
    }
    let mut total = 0.0;
    for path in &args {
        let data = std::fs::read(path).unwrap();
        let draw = || {
            let svg = genesis_image::parse_svg(&data).unwrap();
            if parse_only {
                return (genesis_svg::Picture { width: 0, height: 0, pixels: Vec::new() }, 0, 0);
            }
            let (w, h) = size.map_or_else(|| (svg.size().0.round() as usize, svg.size().1.round() as usize), |n| (n, n));
            (svg.draw(w, h), w, h)
        };
        let (_, w, h) = draw();
        // The best of several batches, as other work on the machine slows
        // some of them.
        let mut each = f64::MAX;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let mut runs = 0u32;
            while runs < 3 || start.elapsed().as_secs_f64() < 0.06 {
                std::hint::black_box(draw());
                runs += 1;
            }
            each = each.min(start.elapsed().as_secs_f64() / runs as f64);
        }
        total += each;
        let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
        println!("{name:28} {:6} bytes {w:4}x{h:<4} {:8.3} ms", data.len(), each * 1000.0);
    }
    println!("{} pictures: {:.2} ms in all, {:.3} ms each on average", args.len(), total * 1000.0, total * 1000.0 / args.len() as f64);
}
