//! Draws Noto Sans (`noto/NotoSans.ttf`, a variable font: regular is
//! weight 400, bold 700) into glyph bitmaps at each size the OS uses, with
//! Genesis's own font reader, rasterizer and shaper (the genesis-text
//! crate), and writes them where `src/lib.rs` includes them. Symbols Noto
//! Sans lacks (the arrows) come from Noto Sans Mono.

use std::fmt::Write;
use std::path::PathBuf;

use genesis_text::shape::{shape, Plan, Request};
use genesis_text::unicode::Script;
use genesis_text::{Font, Path, Rasterizer, Scale};

/// (name, bold, size in pixels)
const FACES: [(&str, bool, u32); 7] = [
    ("CAPTION", false, 13),
    ("UI", false, 14),
    ("BODY", false, 15),
    ("BODY_STRONG", true, 15),
    ("SUBTITLE", true, 20),
    ("TITLE", true, 30),
    ("DISPLAY", true, 56),
];

/// Characters beyond printable ASCII, kept if the font has them: some
/// symbols the desktop uses, and Latin-1's letters and signs, which web
/// pages are full of.
const EXTRA: &str = "•…–—©×·°’‘“”€₹←→↑↓✓÷−±™¡¢£¥§¨ª«®¯²³´µ¶¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõöøùúûüýþÿŒœŠšŸŽžƒ‚„†‡‰‹›";

/// Text looks thin when coverage is blended linearly, so it's darkened a
/// little.
const COVERAGE_GAMMA: f32 = 0.75;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("noto");
    let font = Font::from_vec(std::fs::read(dir.join("NotoSans.ttf")).expect("fonts/noto/NotoSans.ttf"), 0).expect("Noto Sans");
    let mono = Font::from_vec(std::fs::read(dir.join("NotoSansMono.ttf")).expect("fonts/noto/NotoSansMono.ttf"), 0).expect("Noto Sans Mono");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let upem = font.units_per_em as i64;
    let plan = Plan::new(&font, Script::Latn, false, 0, &[]);
    let mut raster = Rasterizer::new();

    let mut code = String::new();
    for (name, is_bold, size) in FACES {
        let weight = if is_bold { 700 } else { 400 };
        let coords = font.coords_for_weight(weight);
        let mono_coords = mono.coords_for_weight(weight);
        // 1/64 px from font units, rounded.
        let px64 = |v: i64| -> i64 { (v * size as i64 * 64 * 2 + upem * v.signum()) / (2 * upem) };
        let extra: String = EXTRA.chars().filter(|&c| font.glyph_id(c) != 0 || mono.glyph_id(c) != 0).collect();
        let chars: Vec<char> = (' '..='~').chain(extra.chars()).collect();

        let mut bitmaps = Vec::new();
        let mut glyphs = String::new();
        let mut advances = Vec::new();
        for &c in &chars {
            let (f, coords) = if font.glyph_id(c) != 0 { (&font, &coords) } else { (&mono, &mono_coords) };
            let id = f.glyph_id(c);
            let mut outline = Path::default();
            f.outline(id, coords, &mut outline);
            let b = raster.render(&outline, &Scale { size: size * 64, units_per_em: f.units_per_em, x_offset: 0, shear: 0 });
            let offset = bitmaps.len();
            bitmaps.extend(b.data.iter().map(|&v| ((v as f32 / 255.0).powf(COVERAGE_GAMMA) * 255.0).round() as u8));
            let units = f.advance(id, coords) * font.units_per_em as i32 / f.units_per_em as i32;
            advances.push(if std::ptr::eq(f, &font) { units } else { i32::MIN });
            let advance = px64(units as i64) as u16;
            writeln!(
                glyphs,
                "        Glyph {{ width: {}, height: {}, left: {}, top: {}, advance: {advance}, offset: {offset} }},",
                b.width, b.height, b.left, b.top
            )
            .unwrap();
        }

        // Kerning: how shaping a pair moves the second glyph, from GPOS.
        let mut pairs: Vec<(u32, i16)> = Vec::new();
        let mut pair = String::new();
        for (i, &a) in chars.iter().enumerate() {
            if advances[i] == i32::MIN {
                continue;
            }
            for (j, &b) in chars.iter().enumerate() {
                if advances[j] == i32::MIN {
                    continue;
                }
                pair.clear();
                pair.push(a);
                pair.push(b);
                let req = Request { text: &pair, start: 0, end: pair.len(), script: Script::Latn, rtl: false, language: 0, features: &[] };
                let shaped = shape(&font, &coords, &plan, &req);
                if shaped.len() != 2 {
                    continue; // Ligated; the old faces don't ligate.
                }
                let kern = shaped[0].x_advance - advances[i];
                let kern = px64(kern as i64) as i16;
                if kern != 0 {
                    pairs.push(((a as u32) << 16 | b as u32, kern));
                }
            }
        }
        // Sorted, for the binary search in `Face::kerning`.
        pairs.sort();
        let mut kerning = String::new();
        for (key, kern) in pairs {
            writeln!(kerning, "        ({key}, {kern}),").unwrap();
        }

        let scale_up = |v: i64| (v * size as i64 + upem - 1).div_euclid(upem);
        let ascent = scale_up(font.ascender as i64);
        let descent = scale_up(-(font.descender as i64));
        let line_height = scale_up((font.ascender - font.descender + font.line_gap) as i64);
        let cap_height = {
            let mut outline = Path::default();
            font.outline(font.glyph_id('H'), &coords, &mut outline);
            raster.render(&outline, &Scale { size: size * 64, units_per_em: font.units_per_em, x_offset: 0, shear: 0 }).height
        };
        let file = format!("{}.bin", name.to_lowercase());
        std::fs::write(out.join(&file), &bitmaps).unwrap();
        writeln!(
            code,
            "/// Noto Sans {}, {size} pixels.
pub static {name}: Face = Face {{
    ascent: {ascent},
    descent: {descent},
    line_height: {line_height},
    cap_height: {cap_height},
    size: {size},
    bold: {is_bold},
    extra: {extra:?},
    glyphs: &[
{glyphs}    ],
    bitmaps: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file}\")),
    kerning: &[
{kerning}    ],
}};
",
            if is_bold { "Bold" } else { "Regular" },
        )
        .unwrap();
    }
    std::fs::write(out.join("faces.rs"), code).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=noto/NotoSans.ttf");
}
