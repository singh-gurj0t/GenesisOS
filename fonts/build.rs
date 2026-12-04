//! Rasterizes Noto Sans into glyph bitmaps at each size the OS uses, and
//! writes them where `src/lib.rs` includes them.

use std::fmt::Write;
use std::path::PathBuf;

use fontdue::{Font, FontSettings};

/// (name, bold, size in pixels)
const FACES: [(&str, bool, f32); 7] = [
    ("CAPTION", false, 13.0),
    ("UI", false, 14.0),
    ("BODY", false, 15.0),
    ("BODY_STRONG", true, 15.0),
    ("SUBTITLE", true, 20.0),
    ("TITLE", true, 30.0),
    ("DISPLAY", true, 56.0),
];

/// Characters beyond printable ASCII, kept if the font has them: some
/// symbols the desktop uses, and Latin-1's letters and signs, which web
/// pages are full of.
const EXTRA: &str = "•…–—©×·°’‘“”€₹←→↑↓✓÷−±™¡¢£¥§¨ª«®¯²³´µ¶¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõöøùúûüýþÿŒœŠšŸŽžƒ‚„†‡‰‹›";

/// Text looks thin when coverage is blended linearly, so it's darkened a
/// little.
const COVERAGE_GAMMA: f32 = 0.75;

fn main() {
    let regular = Font::from_bytes(ttf_noto_sans::REGULAR, FontSettings::default()).expect("Noto Sans Regular");
    let bold = Font::from_bytes(ttf_noto_sans::BOLD, FontSettings::default()).expect("Noto Sans Bold");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let mut code = String::new();
    for (name, is_bold, size) in FACES {
        let font = if is_bold { &bold } else { &regular };
        let extra: String = EXTRA.chars().filter(|&c| font.lookup_glyph_index(c) != 0).collect();
        let chars: Vec<char> = (' '..='~').chain(extra.chars()).collect();

        let mut bitmaps = Vec::new();
        let mut glyphs = String::new();
        for &c in &chars {
            let (metrics, coverage) = font.rasterize(c, size);
            let offset = bitmaps.len();
            bitmaps.extend(coverage.iter().map(|&v| ((v as f32 / 255.0).powf(COVERAGE_GAMMA) * 255.0).round() as u8));
            let advance = (metrics.advance_width * 64.0).round() as u16;
            let top = metrics.ymin + metrics.height as i32;
            writeln!(
                glyphs,
                "        Glyph {{ width: {}, height: {}, left: {}, top: {}, advance: {advance}, offset: {offset} }},",
                metrics.width, metrics.height, metrics.xmin, top
            )
            .unwrap();
        }

        let mut kerning = String::new();
        for &a in &chars {
            for &b in &chars {
                if let Some(kern) = font.horizontal_kern(a, b, size) {
                    let kern = (kern * 64.0).round() as i16;
                    if kern != 0 {
                        writeln!(kerning, "        ({}, {kern}),", (a as u32) << 16 | b as u32).unwrap();
                    }
                }
            }
        }

        let lines = font.horizontal_line_metrics(size).expect("horizontal metrics");
        let cap_height = font.metrics('H', size).height;
        let file = format!("{}.bin", name.to_lowercase());
        std::fs::write(out.join(&file), &bitmaps).unwrap();
        writeln!(
            code,
            "/// Noto Sans {}, {size} pixels.
pub static {name}: Face = Face {{
    ascent: {},
    descent: {},
    line_height: {},
    cap_height: {cap_height},
    extra: {extra:?},
    glyphs: &[
{glyphs}    ],
    bitmaps: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file}\")),
    kerning: &[
{kerning}    ],
}};
",
            if is_bold { "Bold" } else { "Regular" },
            lines.ascent.ceil() as u8,
            (-lines.descent).ceil() as u8,
            lines.new_line_size.ceil() as u8,
        )
        .unwrap();
    }
    std::fs::write(out.join("faces.rs"), code).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
}
