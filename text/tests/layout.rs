//! The text API: measuring, breaking into lines, fallback between fonts,
//! right-to-left lines, drawing.

use genesis_text::linebreak::{breaks, Break};
use genesis_text::{Direction, Fonts, Style};

fn fonts() -> Fonts {
    let mut f = Fonts::new();
    let dir = format!("{}/../fonts/noto", env!("CARGO_MANIFEST_DIR"));
    assert_eq!(f.load_standard(|n| std::fs::read(format!("{dir}/{n}")).ok()), 6);
    f
}

#[test]
fn lines_fit_and_break_where_allowed() {
    let mut f = fonts();
    let text = "Lines break by Unicode's rules: at spaces and after dashes—never inside “quoted” words or numbers like 1,234.56. हिन्दी भी ठीक से टूटती है, और ਪੰਜਾਬੀ ਵੀ। Supercalifragilisticexpialidocious!";
    let style = Style::px(16);
    let ops = breaks(text);
    let offsets: Vec<usize> = text.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
    for width in [120, 200, 333, 500] {
        let p = f.layout(text, &[(0..text.len(), style)], Some(width * 64), Direction::Auto);
        assert!(p.lines.len() > 1);
        let mut at = 0;
        for (k, line) in p.lines.iter().enumerate() {
            assert_eq!(line.start, at, "lines cover the text");
            at = line.end;
            // A line is never wider than asked, except a lone word too long to fit,
            // which is cut between clusters instead (and then fits).
            assert!(line.width <= width as i32 * 64, "line {k} at {width}: {} > {}", line.width, width * 64);
            if k + 1 < p.lines.len() {
                let i = offsets.iter().position(|&o| o == line.end).unwrap();
                let word_cut = !matches!(ops[i], Break::Allowed | Break::Mandatory);
                if word_cut {
                    let long = text.find("Supercal").unwrap();
                    assert!(line.end > long && line.end < text.len() - 1, "cut inside a word at {width}: {:?}", &text[line.start..line.end]);
                }
            }
        }
        assert_eq!(at, text.len());
    }
}

#[test]
fn fallback_picks_each_scripts_font() {
    let mut f = fonts();
    let text = "Hello नमस्ते ਸਤਿ مرحبا";
    let p = f.layout(text, &[(0..text.len(), Style::px(16))], None, Direction::Ltr);
    let line = &p.lines[0];
    let font_of = |needle: &str| {
        let at = text.find(needle).unwrap() as u32;
        line.glyphs.iter().find(|g| g.cluster == at).unwrap().font
    };
    let ids = [font_of("Hello"), font_of("नमस्ते"), font_of("ਸਤਿ"), font_of("مرحبا")];
    // Sans, then the Devanagari, Gurmukhi and Arabic fonts (load order).
    assert_eq!(ids, [0, 3, 4, 5]);
    // Each glyph sits right after the one before (no gaps or overlaps).
    let width: i32 = line.glyphs.iter().map(|g| g.advance).sum();
    assert_eq!(width, line.width);
}

#[test]
fn right_to_left_lines() {
    let mut f = fonts();
    let text = "مرحبا بالعالم 2024 English";
    let p = f.layout(text, &[(0..text.len(), Style::px(18))], None, Direction::Auto);
    let line = &p.lines[0];
    assert!(line.rtl);
    // The first word is at the right end, "English" (left to right inside)
    // further left, and the number reads left to right.
    let x_of = |s: &str| {
        let at = text.find(s).unwrap() as u32;
        line.glyphs.iter().filter(|g| g.cluster == at).map(|g| g.x).min().unwrap()
    };
    assert!(x_of("مرحبا") > x_of("بالعالم"));
    assert!(x_of("بالعالم") > x_of("2024"));
    assert!(x_of("2024") > x_of("English"));
    assert!(x_of("E") < x_of("nglish"));
}

#[test]
fn measure_draw_and_weights() {
    let mut f = fonts();
    let regular = f.measure("Hamburgefonts", &Style::px(16));
    let bold = f.measure("Hamburgefonts", &Style::px(16).bold());
    let big = f.measure("Hamburgefonts", &Style::px(32));
    assert!(bold > regular, "bold is wider");
    assert!((big - 2 * regular).abs() <= 2 * 64, "twice the size is about twice as wide");
    let m = f.metrics(&Style::px(16));
    assert_eq!((m.ascent, m.descent), ((1069 * 1024 + 500) / 1000, (293 * 1024 + 500) / 1000));
    let mut inked = 0;
    let w = f.draw("ਪੰਜਾਬੀ हिन्दी", &Style::px(20), 0, 30 * 64, |_, _, c| inked += c as u32);
    assert!(w > 0 && inked > 1000);
    assert!(f.cache().len() > 5);
}
