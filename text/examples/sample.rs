//! Draws a page of sample text in every script and several sizes and
//! weights, to a PNG:
//!   cargo run -p genesis-text --example sample -- out.png
use genesis_text::{Canvas, Direction, Fonts, Style};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "sample.png".into());
    let mut fonts = Fonts::new();
    let dir = format!("{}/../fonts/noto", env!("CARGO_MANIFEST_DIR"));
    let n = fonts.load_standard(|name| std::fs::read(format!("{dir}/{name}")).ok());
    assert_eq!(n, 6);
    let (w, h) = (1200usize, 1500usize);
    let mut pixels = vec![0x00FF_FFFFu32; w * h];
    let mut canvas = Canvas { pixels: &mut pixels, width: w, height: h };
    let ink = 0x00_1A1A1A;
    let mut y = 20 * 64;
    let lines: &[(&str, Style)] = &[
        ("Genesis text: office affluent fjord AVATAR Typography — “quotes”", Style::px(14)),
        ("Genesis text: office affluent fjord AVATAR Typography — “quotes”", Style::px(14).bold()),
        ("Italic: The quick brown fox jumps over the lazy dog, café naïve", Style::px(16).italic()),
        ("Mono: fn main() { println!(\"0Oo1lI\"); } // -> ==", Style::px(15).mono()),
        ("हिन्दी भारत की राजभाषा है। क्षत्रिय श्री द्वार प्रेम कर्म ट्रक विद्या स्त्री", Style::px(20)),
        ("हिन्दी भारत की राजभाषा है। क्षत्रिय श्री द्वार प्रेम कर्म ट्रक विद्या स्त्री", Style::px(20).bold()),
        ("ਪੰਜਾਬੀ ਭਾਸ਼ਾ ਪੰਜਾਬ ਦੀ ਮੁੱਖ ਬੋਲੀ ਹੈ। ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ, ਗੁਰਮੁਖੀ, ਪ੍ਰੇਮ, ਅੰਮ੍ਰਿਤਸਰ", Style::px(20)),
        ("ਪੰਜਾਬੀ ਭਾਸ਼ਾ ਪੰਜਾਬ ਦੀ ਮੁੱਖ ਬੋਲੀ ਹੈ। ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ, ਗੁਰਮੁਖੀ, ਪ੍ਰੇਮ, ਅੰਮ੍ਰਿਤਸਰ", Style::px(20).bold()),
        ("اللغة العربية هي لغة رسمية في أكثر من عشرين دولة.", Style::px(22)),
        ("بِسْمِ ٱللَّٰهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ — اردو ایک خوبصورت زبان ہے", Style::px(22).bold()),
        ("Mixed: Hello مرحبا world 123 नमस्ते ਸਤਿ ਸ੍ਰੀ ਅਕਾਲ (bidi: «عام 2024»)", Style::px(18)),
        ("Ελληνικά, Кириллица, tiếng Việt, ŁŻŹĆ ąę, ẞtraße, ﬁ ﬂ", Style::px(18)),
    ];
    for (text, style) in lines {
        let m = fonts.metrics(style);
        y += m.ascent;
        let width = fonts.draw(text, style, 20 * 64, y, |x, py, c| canvas.blend(x, py, ink, c));
        y += m.descent + m.line_gap + 8 * 64;
        let _ = width;
    }
    // Sizes.
    for px in [9u32, 11, 13, 16, 24, 36, 56] {
        let style = Style::px(px).weight(if px >= 24 { 600 } else { 400 });
        let m = fonts.metrics(&style);
        y += m.ascent;
        fonts.draw(&format!("{px}px Aa Gg हिन्दी ਪੰਜਾਬੀ عربي"), &style, 20 * 64, y, |x, py, c| canvas.blend(x, py, ink, c));
        y += m.descent + m.line_gap + 4 * 64;
    }
    // A wrapped paragraph, and a right-to-left one.
    let text = "Line breaking follows Unicode's rules (UAX #14): words wrap at spaces, hyphens and after dashes—never inside “quoted” words, numbers like 1,234.56 or $(12.35), or before punctuation! हिन्दी भी ठीक से टूटती है, और ਪੰਜਾਬੀ ਵੀ।";
    let style = Style::px(16);
    let para = fonts.layout(text, &[(0..text.len(), style)], Some(520 * 64), Direction::Auto);
    let mut py = y + 10 * 64;
    for line in &para.lines {
        py += line.ascent;
        fonts.draw_line(line, 20 * 64, py, |_, x, yy, c| canvas.blend(x, yy, ink, c));
        py += line.descent + line.line_gap;
    }
    let text = "هذه فقرة عربية طويلة تلتف على عدة أسطر من اليمين إلى اليسار، وفيها أرقام 2024 وكلمات English قليلة.";
    let style = Style::px(18);
    let para = fonts.layout(text, &[(0..text.len(), style)], Some(420 * 64), Direction::Auto);
    let mut py2 = y + 10 * 64;
    for line in &para.lines {
        py2 += line.ascent;
        let x = 1180 * 64 - line.width;
        fonts.draw_line(line, x, py2, |_, xx, yy, c| canvas.blend(xx, yy, ink, c));
        py2 += line.descent + line.line_gap;
    }
    let png = genesis_image::png::encode(w, h, &pixels);
    std::fs::write(&out, png).unwrap();
    println!("wrote {out}; glyph cache: {} glyphs, {} bytes", fonts.cache().len(), fonts.cache().bytes());
}
