//! Draws a PDF page as Genesis does, to compare with another renderer
//! (Windows', through pdf/tools/render_windows.ps1):
//! `cargo run -p genesis-pdf --example pdfcheck -- file.pdf <page from 1>
//! out.ppm [width] [fonts folder]`. Without a page number it lists the
//! pages and their sizes.

use std::rc::Rc;

use genesis_pdf::{Document, Fallbacks, render};
use genesis_text::Font;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let started = std::time::Instant::now();
    let doc = Document::open(std::fs::read(&args[0]).unwrap()).unwrap();
    println!("{} pages; title {:?}; opened in {} ms", doc.pages.len(), doc.title(), started.elapsed().as_millis());
    let Some(page) = args.get(1).map(|p| p.parse::<usize>().unwrap()) else {
        for (i, p) in doc.pages.iter().enumerate() {
            println!("page {}: {:?} points, rotated {}", i + 1, p.size(), p.rotate * 90);
        }
        return;
    };
    if args.get(2).map(String::as_str) == Some("--fonts") {
        // Each font on the page, and whether its own program loads.
        let fonts = doc.get_in(&doc.pages[page - 1].resources, b"Font");
        for (name, entry) in &fonts.as_dict().unwrap().0 {
            let dict = doc.resolve(entry);
            let dict = dict.as_dict().unwrap();
            let subtype = String::from_utf8_lossy(dict.get(b"Subtype").and_then(|s| s.as_name()).unwrap_or(b"?")).into_owned();
            let base = String::from_utf8_lossy(doc.get_in(dict, b"BaseFont").as_name().unwrap_or(b"?")).into_owned();
            let descendant = doc.get_in(dict, b"DescendantFonts");
            let holder = match descendant.as_array().and_then(|a| a.first()) {
                Some(d) => doc.resolve(d),
                None => genesis_pdf::object::Object::Dict(dict.clone()),
            };
            let descriptor = holder.as_dict().map(|d| doc.get_in(d, b"FontDescriptor"));
            let mut program = String::from("not embedded");
            if let Some(d) = descriptor.as_ref().and_then(|d| d.as_dict()) {
                for key in [&b"FontFile"[..], b"FontFile2", b"FontFile3"] {
                    if let genesis_pdf::object::Object::Stream(s) = doc.get_in(d, key) {
                        let data = doc.decode(&s).unwrap_or_default();
                        let kind = s.dict.get(b"Subtype").and_then(|s| s.as_name()).map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
                        let loads = match Font::from_vec(data.clone(), 0) {
                            Ok(_) => String::from("loads"),
                            Err(e) => format!("doesn't load: {e}"),
                        };
                        program = format!("{} {kind} ({} bytes, starts {:02x?}): {loads}", String::from_utf8_lossy(key), data.len(), &data[..data.len().min(8)]);
                    }
                }
            }
            println!("/{}: {subtype} {base}: {program}", String::from_utf8_lossy(name));
        }
        return;
    }
    if args.get(2).map(String::as_str) == Some("--xobjects") {
        // Each image and form on the page: its dictionary.
        let objects = doc.get_in(&doc.pages[page - 1].resources, b"XObject");
        for (name, entry) in &objects.as_dict().map(|d| d.0.clone()).unwrap_or_default() {
            if let genesis_pdf::object::Object::Stream(s) = doc.resolve(entry) {
                let keys: Vec<String> = s.dict.0.iter().map(|(k, v)| format!("{}={}", String::from_utf8_lossy(k), format!("{v:?}").chars().take(60).collect::<String>())).collect();
                println!("/{}: {} bytes; {}", String::from_utf8_lossy(name), s.data.len(), keys.join(" "));
            }
        }
        return;
    }
    let width = args.get(3).map_or(900, |w| w.parse().unwrap());
    let fonts = args.get(4).cloned().unwrap_or_else(|| String::from("fonts/noto"));
    let load = |name: &str| std::fs::read(format!("{fonts}/{name}")).ok().and_then(|d| Font::from_vec(d, 0).ok()).map(Rc::new);
    let fallbacks = Fallbacks { sans: load("NotoSans.ttf"), italic: load("NotoSans-Italic.ttf"), mono: load("NotoSansMono.ttf") };
    let started = std::time::Instant::now();
    let (pixels, height) = render(&doc, page - 1, width, &fallbacks);
    println!("page {page}: {width} x {height}, drawn in {} ms", started.elapsed().as_millis());
    let mut out = format!("P6\n{width} {height}\n255\n").into_bytes();
    for p in pixels {
        out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    std::fs::write(&args[2], out).unwrap();
}
