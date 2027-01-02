//! Compares genesis-image's decoding of pictures with reference PNGs (what
//! Pillow decoded them to): `cargo run -p genesis-image --example
//! webpcheck -- a.webp a.webp.png [b.webp b.webp.png ...]`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut failed = 0;
    for pair in args.chunks(2) {
        let file = std::fs::read(&pair[0]).unwrap();
        let reference = genesis_image::decode(&std::fs::read(&pair[1]).unwrap()).unwrap();
        match genesis_image::decode(&file) {
            Err(e) => {
                println!("{}: error {e}", pair[0]);
                failed += 1;
            }
            Ok(image) => {
                if (image.width, image.height) != (reference.width, reference.height) {
                    println!("{}: size {}x{} but reference {}x{}", pair[0], image.width, image.height, reference.width, reference.height);
                    failed += 1;
                    continue;
                }
                let mut worst = 0;
                let mut first = None;
                let mut count = 0;
                for (i, (&a, &b)) in image.pixels.iter().zip(&reference.pixels).enumerate() {
                    if a != b {
                        count += 1;
                        if first.is_none() {
                            first = Some((i % image.width, i / image.width, a, b));
                        }
                        for s in [0, 8, 16, 24] {
                            worst = worst.max(((a >> s & 255) as i32 - (b >> s & 255) as i32).abs());
                        }
                    }
                }
                if count == 0 {
                    println!("{}: exact ({}x{})", pair[0], image.width, image.height);
                } else {
                    failed += 1;
                    let (x, y, a, b) = first.unwrap();
                    println!("{}: {count} pixels differ, largest {worst}; first at ({x}, {y}): {a:08x} vs {b:08x}", pair[0]);
                }
            }
        }
    }
    std::process::exit(failed);
}
