//! Whole pictures: small checks, and every case in `testdata/cases`
//! against Edge's drawing of it (`testdata/reference`, saved by
//! `testdata/compare.py`, which explains the tolerance).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::*;

fn pixel(picture: &Picture, x: usize, y: usize) -> u32 {
    picture.pixels[y * picture.width + x]
}

#[test]
fn draws_shapes() {
    let svg = Svg::parse(br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="red"/><circle cx="15" cy="5" r="4" fill="#00f" opacity=".5"/></svg>"##).unwrap();
    assert_eq!(svg.size(), (20.0, 10.0));
    let picture = svg.draw(20, 10);
    assert_eq!(pixel(&picture, 5, 5), 0xFFFF_0000);
    assert_eq!(pixel(&picture, 15, 5), 0x8000_00FF);
    assert_eq!(pixel(&picture, 19, 0), 0);
    // Scaled up, by its own size standing in for a viewBox.
    let big = svg.draw(40, 20);
    assert_eq!(pixel(&big, 19, 19), 0xFFFF_0000);
    assert_eq!(pixel(&big, 30, 10), 0x8000_00FF);
}

#[test]
fn sizes() {
    let size = |text: &str| Svg::parse(text.as_bytes()).unwrap().size();
    assert_eq!(size("<svg viewBox='0 0 24 24'/>"), (150.0, 150.0));
    assert_eq!(size("<svg viewBox='0 0 100 25'/>"), (300.0, 75.0));
    assert_eq!(size("<svg width='2in' viewBox='0 0 2 1'/>"), (192.0, 96.0));
    assert_eq!(size("<svg/>"), (300.0, 150.0));
    assert!(Svg::parse(b"<html/>").is_none());
    assert!(is_svg(b"\xEF\xBB\xBF  <?xml version='1.0'?><svg/>"));
    assert!(is_svg(b"<!-- made by hand --><!DOCTYPE svg [ <!ENTITY a 'b'> ]>
<svg xmlns='http://www.w3.org/2000/svg'>"));
    assert!(is_svg(b"<svg:svg xmlns:svg='http://www.w3.org/2000/svg'/>"));
    assert!(!is_svg(b"<!DOCTYPE html><html><body><svg></svg></body></html>"));
    assert!(!is_svg(b"<svgfoo/>"));
    assert!(!is_svg(b"GIF89a"));
}

#[test]
fn styles_and_uses() {
    let svg = Svg::parse(
        br##"<svg viewBox="0 0 10 10" color="lime"><style>.x { fill: currentColor } #b { fill: blue !important }</style>
        <defs><symbol id="s" viewBox="0 0 1 1"><rect width="1" height="1"/></symbol></defs>
        <use href="#s" class="x" width="5" height="5"/><use href="#s" x="5" width="5" height="5" fill="yellow" style="fill: red"/>
        <rect id="b" y="5" width="5" height="5" style="fill: green"/></svg>"##,
    )
    .unwrap();
    let picture = svg.draw(10, 10);
    assert_eq!(pixel(&picture, 2, 2), 0xFF00_FF00);
    assert_eq!(pixel(&picture, 7, 2), 0xFFFF_0000);
    assert_eq!(pixel(&picture, 2, 7), 0xFF00_00FF);
}

#[test]
fn survives_strange_documents() {
    for text in [
        "<svg><use href='#a' id='a'/></svg>",
        "<svg><g id='a'><use href='#b'/></g><g id='b'><use href='#a'/></g></svg>",
        "<svg viewBox='0 0 0 0'><rect width='5' height='5'/></svg>",
        "<svg><path d='M 1e38 1e38 L -1e38 5 L 3 nan'/><rect width='-5' height='5'/></svg>",
        "<svg><circle r='1e30' stroke='red' stroke-width='1e30' stroke-dasharray='0.00001'/></svg>",
        "<svg><rect width='10' height='10' clip-path='url(#c)' mask='url(#m)'/><clipPath id='c' clip-path='url(#c)'><rect width='5' height='5'/></clipPath><mask id='m'><rect width='3' height='3' mask='url(#m)' fill='white'/></mask></svg>",
        "<svg><linearGradient id='g' href='#g'/><rect width='5' height='5' fill='url(#g)'/></svg>",
        &("<svg>".to_string() + &"<g>".repeat(50_000) + "<rect width='5' height='5'/>"),
    ] {
        let svg = Svg::parse(text.as_bytes()).unwrap();
        let _ = svg.draw(30, 20);
    }
}

#[test]
fn matches_edge() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/");
    let mut names: Vec<String> = std::fs::read_dir(format!("{folder}cases"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".svg"))
        .collect();
    names.sort();
    assert!(names.len() >= 30);
    let mut failures = Vec::new();
    for name in &names {
        let stem = name.trim_end_matches(".svg");
        let mut svg = Svg::parse(&std::fs::read(format!("{folder}cases/{name}")).unwrap()).unwrap();
        svg.set_image_decoder(|data| genesis_image::decode(data).ok().map(|i| Picture { width: i.width, height: i.height, pixels: i.pixels }));
        let reference = genesis_image::decode(&std::fs::read(format!("{folder}reference/{stem}.png")).unwrap()).unwrap();
        let picture = svg.draw(reference.width, reference.height);
        let premultiplied = |p: u32| -> [i32; 4] {
            let a = p >> 24;
            [(p >> 16 & 255) * a / 255, (p >> 8 & 255) * a / 255, (p & 255) * a / 255, a].map(|c| c as i32)
        };
        let (mut total, mut bad) = (0u64, 0usize);
        for (&ours, &theirs) in picture.pixels.iter().zip(&reference.pixels) {
            let (a, b) = (premultiplied(ours), premultiplied(theirs));
            let worst = (0..4).map(|i| (a[i] - b[i]).abs()).max().unwrap();
            total += (0..4).map(|i| (a[i] - b[i]).unsigned_abs() as u64).sum::<u64>();
            bad += (worst > 48) as usize;
        }
        let count = picture.pixels.len();
        let average = total as f64 / (4 * count) as f64;
        let share = bad as f64 / count as f64;
        if average > 2.0 || share > 0.01 {
            failures.push(format!("{stem}: average difference {average:.2}, {:.2}% of pixels off by more than 48", share * 100.0));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("
"));
}

/// Damaged files (cut short, or with characters changed) must draw
/// something or nothing, never crash.
#[test]
fn damaged_files_dont_crash() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/cases");
    let mut seed = 99u32;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let replacements = b"<>/\"'=-.e0123456789 ,#();:%&MmLlHhVvCcSsQqTtAaZz";
    for entry in std::fs::read_dir(folder).unwrap() {
        let file = std::fs::read(entry.unwrap().path()).unwrap();
        for cut in (0..file.len()).step_by(file.len() / 12 + 1) {
            if let Some(svg) = Svg::parse(&file[..cut]) {
                svg.draw(40, 30);
            }
        }
        for _ in 0..30 {
            let mut damaged = file.clone();
            for _ in 0..1 + random() % 5 {
                let at = random() as usize % damaged.len();
                damaged[at] = replacements[random() as usize % replacements.len()];
            }
            if let Some(svg) = Svg::parse(&damaged) {
                svg.draw(40, 30);
            }
        }
    }
}
