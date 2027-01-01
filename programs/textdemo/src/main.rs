//! Shows Genesis's text: lines in Latin, Devanagari, Gurmukhi and Arabic
//! at several sizes and weights, drawn from the fonts in
//! /boot/genesis/fonts with the genesis-text crate (shaping, bidi, line
//! breaking, any size). `textdemo` from the terminal.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;

use genesis::ui::theme;
use genesis::{Color, Event, Window};
use genesis_text::{Direction, Fonts, Style};

genesis::entry!(main);

const FOLDER: &str = "/boot/genesis/fonts";

fn main() {
    let started = genesis::uptime_ms();
    let mut fonts = Fonts::new();
    let found = fonts.load_standard(|name| genesis::read_file(&format!("{FOLDER}/{name}")).ok());
    let loaded = genesis::uptime_ms() - started;
    genesis::println!("textdemo: {found} fonts from {FOLDER} in {loaded} ms");
    if found == 0 {
        genesis::println!("textdemo: no fonts in {FOLDER}");
        genesis::exit(1);
    }
    let mut window = match Window::new("Text", 1180, 860) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("textdemo: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(480, 320);
    let mut palette = theme::system();
    let mut drawn = draw(&mut window, &mut fonts, &palette, loaded);
    genesis::println!("textdemo: drew the page in {drawn} ms ({} glyphs cached)", fonts.cache().len());
    window.present();
    loop {
        match window.next_event() {
            Event::Close => return,
            Event::Resize { .. } => {
                drawn = draw(&mut window, &mut fonts, &palette, loaded);
                window.present();
            }
            Event::SettingsChanged => {
                palette = theme::system();
                drawn = draw(&mut window, &mut fonts, &palette, loaded);
                window.present();
            }
            _ => {}
        }
        let _ = drawn;
    }
}

/// Draws the page; returns how long it took (ms).
fn draw(window: &mut Window, fonts: &mut Fonts, palette: &theme::Palette, loaded: u64) -> u64 {
    let started = genesis::uptime_ms();
    window.clear(palette.layer);
    let (ink, quiet) = (palette.text, palette.text_secondary);
    let width = window.width() as i32;
    let mut y = 18 * 64;
    let line = |window: &mut Window, fonts: &mut Fonts, text: &str, style: Style, color: Color, y: &mut i32| {
        let m = fonts.metrics(&style);
        *y += m.ascent;
        fonts.draw(text, &style, 24 * 64, *y, |x, py, c| window.blend_pixel(x, py, color, c));
        *y += m.descent + m.line_gap + 6 * 64;
    };
    let rows: [(&str, Style); 12] = [
        ("Genesis text — any size, any weight, the world's scripts", Style::px(26).weight(600)),
        ("Latin: office affluent fjord AVATAR Typography “quotes” café naïve ﬁ", Style::px(16)),
        ("Bold and italic: The quick brown fox jumps over the lazy dog", Style::px(16).bold()),
        ("Bold and italic: The quick brown fox jumps over the lazy dog", Style::px(16).italic()),
        ("हिन्दी: हिन्दी भारत की राजभाषा है। क्षत्रिय श्री द्वार प्रेम कर्म ट्रक विद्या स्त्री", Style::px(20)),
        ("हिन्दी: हिन्दी भारत की राजभाषा है। क्षत्रिय श्री द्वार प्रेम कर्म ट्रक विद्या स्त्री", Style::px(20).bold()),
        ("ਪੰਜਾਬੀ: ਪੰਜਾਬੀ ਭਾਸ਼ਾ ਪੰਜਾਬ ਦੀ ਮੁੱਖ ਬੋਲੀ ਹੈ। ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ, ਗੁਰਮੁਖੀ, ਪ੍ਰੇਮ, ਅੰਮ੍ਰਿਤਸਰ", Style::px(20)),
        ("ਪੰਜਾਬੀ: ਪੰਜਾਬੀ ਭਾਸ਼ਾ ਪੰਜਾਬ ਦੀ ਮੁੱਖ ਬੋਲੀ ਹੈ। ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ, ਗੁਰਮੁਖੀ, ਪ੍ਰੇਮ, ਅੰਮ੍ਰਿਤਸਰ", Style::px(20).bold()),
        ("العربية: اللغة العربية هي لغة رسمية في أكثر من عشرين دولة.", Style::px(22)),
        ("بِسْمِ ٱللَّٰهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ — اردو ایک خوبصورت زبان ہے", Style::px(22).bold()),
        ("Mixed: Hello مرحبا world 123 नमस्ते ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ (bidi: «عام 2024»)", Style::px(18)),
        ("Mono: fn main() { println!(\"0Oo1lI\"); } // -> ==", Style::px(15).mono()),
    ];
    for (text, style) in rows {
        line(window, fonts, text, style, ink, &mut y);
    }
    for px in [9u32, 11, 13, 16, 24, 36, 52] {
        let style = Style::px(px).weight(if px >= 24 { 600 } else { 400 });
        line(window, fonts, &format!("{px}px Aa Gg हिन्दी ਪੰਜਾਬੀ عربي"), style, ink, &mut y);
    }
    // A paragraph wrapped to half the window, and an Arabic one beside it.
    let text = "Lines break by Unicode's rules (UAX #14): at spaces and after dashes—never inside “quoted” words, numbers like 1,234.56 or $(12.35), or before punctuation! हिन्दी भी ठीक से टूटती है, और ਪੰਜਾਬੀ ਵੀ।";
    let style = Style::px(15);
    let half = (width / 2 - 48).max(160) * 64;
    let para = fonts.layout(text, &[(0..text.len(), style)], Some(half), Direction::Auto);
    let mut py = y + 6 * 64;
    for l in &para.lines {
        py += l.ascent;
        fonts.draw_line(l, 24 * 64, py, |_, x, yy, c| window.blend_pixel(x, yy, ink, c));
        py += l.descent + l.line_gap;
    }
    let text = "هذه فقرة عربية طويلة تلتف على عدة أسطر من اليمين إلى اليسار، وفيها أرقام 2024 وكلمات English قليلة.";
    let para = fonts.layout(text, &[(0..text.len(), Style::px(17))], Some(half), Direction::Auto);
    let mut py2 = y + 6 * 64;
    for l in &para.lines {
        py2 += l.ascent;
        let x = (width - 24) * 64 - l.width;
        fonts.draw_line(l, x, py2, |_, xx, yy, c| window.blend_pixel(xx, yy, ink, c));
        py2 += l.descent + l.line_gap;
    }
    let took = genesis::uptime_ms() - started;
    let status = format!("Fonts read in {loaded} ms; page drawn in {took} ms; {} glyphs cached", fonts.cache().len());
    let bottom = (window.height() as i32 - 14) * 64;
    let mut note = String::new();
    note.push_str(&status);
    fonts.draw(&note, &Style::px(12), 24 * 64, bottom, |x, yy, c| window.blend_pixel(x, yy, quiet, c));
    took
}
