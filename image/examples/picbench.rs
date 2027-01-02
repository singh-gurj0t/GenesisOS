//! How fast pictures decode: `cargo run -p genesis-image --release
//! --example picbench -- a.webp b.png ...` decodes each again and again for
//! a while and prints the time per decode (the best of five batches).

fn main() {
    for path in std::env::args().skip(1) {
        let data = std::fs::read(&path).unwrap();
        let image = genesis_image::decode(&data).unwrap_or_else(|e| panic!("{path}: {e}"));
        // The best of several batches, as other work on the machine slows
        // some of them.
        let mut each = f64::MAX;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let mut runs = 0u32;
            while runs < 3 || start.elapsed().as_secs_f64() < 0.2 {
                std::hint::black_box(genesis_image::decode(std::hint::black_box(&data)).unwrap());
                runs += 1;
            }
            each = each.min(start.elapsed().as_secs_f64() / runs as f64);
        }
        let megapixels = (image.width * image.height) as f64 / 1e6;
        println!(
            "{path}: {} KB, {}x{}: {:.2} ms per decode, {:.1} megapixels/s",
            data.len() / 1024,
            image.width,
            image.height,
            each * 1000.0,
            megapixels / each
        );
    }
}
