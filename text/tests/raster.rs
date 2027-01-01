//! Glyphs drawn by Genesis's rasterizer against FreeType's drawing of the
//! same glyphs (unhinted, anti-aliased), from testdata/raster-ref.bin
//! (made by testdata/make_raster.py), and against the exact coverage of
//! each outline. Covers every font, three weights (the variable fonts'
//! deltas), four sizes (one fractional) and four sub-pixel offsets.

use genesis_text::{Font, Path, Rasterizer, Scale};

const FONTS: [&str; 7] = [
    "NotoSans.ttf",
    "NotoSans-Italic.ttf",
    "NotoSansDevanagari.ttf",
    "NotoSansGurmukhi.ttf",
    "NotoSansArabic.ttf",
    "NotoSansMono.ttf",
    "../../text/testdata/cff-test.otf",
];

pub fn font(name: &str) -> Font {
    let path = format!("{}/../fonts/noto/{name}", env!("CARGO_MANIFEST_DIR"));
    Font::from_vec(std::fs::read(&path).unwrap(), 0).unwrap()
}

struct Reader<'a>(&'a [u8], usize);
impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let v: [u8; N] = self.0[self.1..self.1 + N].try_into().unwrap();
        self.1 += N;
        v
    }
}

#[test]
fn glyphs_match_freetype() {
    let packed = std::fs::read(format!("{}/testdata/raster-ref.bin", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let data = genesis_image::inflate::zlib(&packed, 64 << 20).unwrap();
    assert_eq!(&data[..4], b"GTXR");
    let mut r = Reader(&data, 4);
    let count = u32::from_le_bytes(r.take());
    let fonts: Vec<Font> = FONTS.iter().map(|n| font(n)).collect();
    let mut raster = Rasterizer::new();
    let mut exact = Rasterizer::new();
    exact.precise = true;
    // Each renderer against the exact coverage: (worst, total).
    let (mut ours_err, mut ft_err) = ((0i32, 0u64), (0i32, 0u64));
    let (mut worst, mut total_diff, mut pixels, mut box_mismatch) = (0i32, 0u64, 0u64, 0);
    // FreeType against ours for CFF (cubic) outlines, kept apart: FreeType
    // cuts cubics much more coarsely.
    let mut worst_cff = 0i32;
    let mut per_font = [(0i32, 0u64, 0u64); 7];
    let mut per_weight = std::collections::BTreeMap::<(u16, u32), (i32, u64, u64)>::new();
    let mut worst_case = String::new();
    for _ in 0..count {
        let index = u8::from_le_bytes(r.take()) as usize;
        let weight = u16::from_le_bytes(r.take());
        let size = u32::from_le_bytes(r.take());
        let xoff = i8::from_le_bytes(r.take()) as i32;
        let gid = u16::from_le_bytes(r.take());
        let left = i16::from_le_bytes(r.take()) as i32;
        let top = i16::from_le_bytes(r.take()) as i32;
        let w = u16::from_le_bytes(r.take()) as i32;
        let h = u16::from_le_bytes(r.take()) as i32;
        let reference = &data[r.1..r.1 + (w * h) as usize];
        r.1 += (w * h) as usize;

        let f = &fonts[index];
        let coords = f.coords_for_weight(weight);
        let mut path = Path::default();
        f.outline(gid, &coords, &mut path);
        let scale = Scale { size, units_per_em: f.units_per_em, x_offset: xoff * 4, shear: 0 };
        let ours = raster.render(&path, &scale);
        let truth = exact.render(&path, &scale);
        if (ours.left, ours.top, ours.width as i32, ours.height as i32) != (left, top, w, h) {
            box_mismatch += 1;
        }
        // Compare over the union of both boxes, in absolute pixel positions.
        let (x0, x1) = (left.min(ours.left), (left + w).max(ours.left + ours.width as i32));
        let (y0, y1) = ((top - h).min(ours.top - ours.height as i32), top.max(ours.top));
        let at = |l: i32, t: i32, bw: i32, bh: i32, d: &[u8], x: i32, y: i32| -> i32 {
            let (cx, cy) = (x - l, t - 1 - y);
            if cx < 0 || cy < 0 || cx >= bw || cy >= bh { 0 } else { d[(cy * bw + cx) as usize] as i32 }
        };
        let mut glyph_worst = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let a = at(left, top, w, h, reference, x, y);
                let b = at(ours.left, ours.top, ours.width as i32, ours.height as i32, &ours.data, x, y);
                let t = at(truth.left, truth.top, truth.width as i32, truth.height as i32, &truth.data, x, y);
                ours_err.0 = ours_err.0.max((b - t).abs());
                ours_err.1 += (b - t).unsigned_abs() as u64;
                ft_err.0 = ft_err.0.max((a - t).abs());
                ft_err.1 += (a - t).unsigned_abs() as u64;
                let d = (a - b).abs();
                glyph_worst = glyph_worst.max(d);
                total_diff += d as u64;
                pixels += 1;
                per_font[index].1 += d as u64;
                per_font[index].2 += 1;
            }
        }
        per_font[index].0 = per_font[index].0.max(glyph_worst);
        if !f.has_glyf() {
            worst_cff = worst_cff.max(glyph_worst);
            continue;
        }
        let e = per_weight.entry((weight, size)).or_default();
        e.0 = e.0.max(glyph_worst);
        e.2 += 1;
        if glyph_worst > worst {
            worst = glyph_worst;
            worst_case = format!("{} glyph {gid} weight {weight} size {} offset {xoff}/64", FONTS[index], size as f64 / 64.0);
        }
    }
    for (i, (w, sum, n)) in per_font.iter().enumerate() {
        println!("{:24} worst {w:3}/255, mean {:.3}/255 over {n} pixels", FONTS[i], *sum as f64 / *n as f64);
    }
    for ((wt, sz), (w, _, n)) in &per_weight {
        println!("weight {wt} size {:5.1}: worst {w:3} over {n} glyphs", *sz as f64 / 64.0);
    }
    let mean = total_diff as f64 / pixels as f64;
    println!("{count} glyphs: worst pixel {worst}/255 ({worst_case}), mean {mean:.3}/255, {box_mismatch} boxes differ");
    println!(
        "against the exact coverage: ours worst {}/255 mean {:.3}/255; FreeType worst {}/255 mean {:.3}/255",
        ours_err.0,
        ours_err.1 as f64 / pixels as f64,
        ft_err.0,
        ft_err.1 as f64 / pixels as f64
    );
    // The tolerances this rasterizer is held to. Against the exact coverage
    // (the same outlines cut into lines within 1/1024 pixel, which a
    // supersampled drawing in Python confirmed on sample glyphs): within
    // 8/255 in any pixel. Against FreeType: FreeType cuts curves more
    // coarsely (it is itself up to 30/255 off the exact coverage for
    // TrueType's quadratic curves, 49/255 for CFF's cubic ones), so within
    // 32/255 in a pixel (56/255 for CFF) and 1.25/255 on average.
    assert!(ours_err.0 <= 8, "worst pixel is {} off the exact coverage", ours_err.0);
    assert!(ours_err.1 as f64 / (pixels as f64) <= 0.3, "mean error against the exact coverage");
    assert!(worst <= 32, "worst pixel differs from FreeType's by {worst}");
    assert!(worst_cff <= 56, "worst CFF pixel differs from FreeType's by {worst_cff}");
    assert!(mean <= 1.25, "mean difference from FreeType {mean}");
}
