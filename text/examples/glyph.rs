//! Prints one glyph's coverage: font file, glyph id, size (px), weight.
//!   cargo run -p genesis-text --example glyph -- fonts/noto/NotoSans.ttf 373 16 400
use genesis_text::{Font, Path, Rasterizer, Scale};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let font = Font::from_vec(std::fs::read(&args[1]).unwrap(), 0).unwrap();
    let gid: u16 = args[2].parse().unwrap();
    let size: f64 = args[3].parse().unwrap();
    let weight: u16 = args.get(4).map_or(400, |w| w.parse().unwrap());
    let coords = font.coords_for_weight(weight);
    let mut path = Path::default();
    font.outline(gid, &coords, &mut path);
    if std::env::var("PATH_DUMP").is_ok() {
        for c in &path.cmds {
            println!("{c:?}");
        }
    }
    let b = Rasterizer::new().render(&path, &Scale { size: (size * 64.0) as u32, units_per_em: font.units_per_em, x_offset: 0, shear: 0 });
    println!("{} {} {} {}", b.left, b.top, b.width, b.height);
    for row in b.data.chunks(b.width as usize) {
        println!("{}", row.iter().map(|v| format!("{v:3}")).collect::<Vec<_>>().join(" "));
    }
}
