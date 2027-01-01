//! Shaping checked against HarfBuzz: testdata/shaping-ref.txt holds
//! HarfBuzz's output for a named list of words in each script (made by
//! testdata/make_shaping.py); each must come out the same here, glyph for
//! glyph: glyph ids, clusters, advances and offsets.

use std::collections::HashMap;

use genesis_text::shape::{shape, Plan, Request};
use genesis_text::unicode::{Props, Script};
use genesis_text::Font;

fn font(name: &str) -> Font {
    let path = format!("{}/../fonts/noto/{name}", env!("CARGO_MANIFEST_DIR"));
    Font::from_vec(std::fs::read(&path).unwrap(), 0).unwrap()
}

/// The script HarfBuzz guesses for a buffer: the first character's that
/// isn't Common or Inherited.
fn guess_script(text: &str) -> Script {
    text.chars().map(|c| Props::of(c).script()).find(|s| !s.is_neutral()).unwrap_or(Script::Zyyy)
}

#[test]
fn words_match_harfbuzz() {
    let reference = std::fs::read_to_string(format!("{}/testdata/shaping-ref.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut fonts: HashMap<String, Font> = HashMap::new();
    let (mut total, mut failed) = (0, 0);
    let mut per_font: Vec<(String, usize, usize)> = Vec::new();
    for line in reference.lines().filter(|l| !l.starts_with('#')) {
        let parts: Vec<&str> = line.splitn(4, '|').collect();
        let (name, weight, text, expected) = (parts[0], parts[1].parse::<u16>().unwrap(), parts[2], parts[3]);
        let f = fonts.entry(name.to_string()).or_insert_with(|| font(name));
        let coords = f.coords_for_weight(weight);
        let script = guess_script(text);
        let rtl = script.is_rtl();
        let plan = Plan::new(f, script, rtl, 0, &[]);
        let req = Request { text, start: 0, end: text.len(), script, rtl, language: 0, features: &[] };
        let glyphs = shape(f, &coords, &plan, &req);
        let got = glyphs
            .iter()
            .map(|g| format!("{}@{}:{},{},{}", g.glyph, g.cluster, g.x_advance, g.x_offset, g.y_offset))
            .collect::<Vec<_>>()
            .join(" ");
        total += 1;
        if per_font.last().map(|p| &p.0) != Some(&name.to_string()) {
            per_font.push((name.to_string(), 0, 0));
        }
        let entry = per_font.last_mut().unwrap();
        entry.1 += 1;
        if got != expected {
            failed += 1;
            entry.2 += 1;
            println!("MISMATCH {name} {weight} {text:?}\n  harfbuzz {expected}\n  genesis  {got}");
        }
    }
    for (name, n, bad) in &per_font {
        println!("{name:24} {}/{n} words match HarfBuzz", n - bad);
    }
    println!("{}/{total} match", total - failed);
    assert_eq!(failed, 0, "{failed} of {total} words differ from HarfBuzz");
}
