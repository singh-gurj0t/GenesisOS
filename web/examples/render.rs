//! Draws a saved page as Browser lays it out, to a PNG picture, on the
//! build machine: its boxes, text in Genesis's faces, layers in paint
//! order and clips (pictures show as grey boxes: nothing is fetched).
//!
//!   cargo run -p genesis-web --example render -- page.html out.png [width] [height] [scroll]
//!
//! For looking at what layout does without starting Genesis.

use genesis_web::css::{self, Env};
use genesis_web::layout::{Decoration, Page, Role, Shown};
use genesis_web::{boxes, dom, html};

struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<[u8; 3]>,
    clip: (i32, i32, i32, i32),
}

impl Canvas {
    fn blend(&mut self, x: i32, y: i32, color: u32, amount: u8) {
        let (cx, cy, cw, ch) = self.clip;
        if x < cx || y < cy || x >= cx + cw || y >= cy + ch || x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let p = &mut self.pixels[y as usize * self.width + x as usize];
        let c = [(color >> 16) as u8, (color >> 8) as u8, color as u8];
        for k in 0..3 {
            p[k] = ((p[k] as u32 * (255 - amount as u32) + c[k] as u32 * amount as u32) / 255) as u8;
        }
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32, radius: i32, alpha: u8) {
        for yy in y..y + h {
            for xx in x..x + w {
                // Rounded corners: outside the corner's circle isn't drawn.
                if radius > 0 {
                    let dx = if xx < x + radius { x + radius - xx } else if xx >= x + w - radius { xx - (x + w - radius - 1) } else { 0 };
                    let dy = if yy < y + radius { y + radius - yy } else if yy >= y + h - radius { yy - (y + h - radius - 1) } else { 0 };
                    if dx > 0 && dy > 0 && dx * dx + dy * dy > radius * radius {
                        continue;
                    }
                }
                self.blend(xx, yy, color, alpha);
            }
        }
    }

    fn text(&mut self, x: i32, y: i32, text: &str, face: &genesis_fonts::Face, color: u32) {
        let baseline = y + face.ascent as i32;
        let mut glyphs = Vec::new();
        face.layout(text, |offset, glyph, _| glyphs.push((offset, *glyph)));
        for (offset, glyph) in glyphs {
            let (left, top) = (x + offset + glyph.left as i32, baseline - glyph.top as i32);
            let width = (glyph.width as usize).max(1);
            for (row, coverage) in face.bitmap(&glyph).chunks(width).enumerate() {
                for (column, &amount) in coverage.iter().enumerate() {
                    if amount > 0 {
                        self.blend(left + column as i32, top + row as i32, color, amount);
                    }
                }
            }
        }
    }
}

fn draw(page: &Page, width: usize, height: usize, scroll: i32, background: u32, text_color: u32) -> Canvas {
    let mut canvas = Canvas { width, height, pixels: vec![[(background >> 16) as u8, (background >> 8) as u8, background as u8]; width * height], clip: (0, 0, width as i32, height as i32) };
    let top = -scroll;
    for layer in &page.layers {
        canvas.clip = match layer.clip {
            Some(c) => (c.x, top + c.y, c.width, c.height),
            None => (0, 0, width as i32, height as i32),
        };
        for d in &page.decorations[layer.decorations.clone()] {
            match *d {
                Decoration::Fill { x, y, width, height, color, radius, alpha } => canvas.fill(x, top + y, width, height, color, radius, alpha),
                Decoration::Rule { x, y, width } => canvas.fill(x, top + y, width, 1, 0xC0C0C0, 0, 255),
                Decoration::Bar { x, y, height } => canvas.fill(x, top + y, 3, height, 0xC0C0C0, 0, 255),
                Decoration::Panel { x, y, width, height } => canvas.fill(x, top + y, width, height, 0xF0F0F0, 6, 255),
            }
        }
        for image in &page.images[layer.images.clone()] {
            canvas.fill(image.x, top + image.y, image.width, image.height, 0xB8C4CC, 0, 255);
        }
        for piece in &page.pieces[layer.pieces.clone()] {
            let color = piece.color.unwrap_or(match piece.role {
                Role::Link(_) => 0x0000EE,
                Role::Faint => 0x666666,
                _ => text_color,
            });
            canvas.text(piece.x, top + piece.y, &piece.text, piece.font.face(), color);
            if piece.underline {
                canvas.fill(piece.x, top + piece.y + piece.font.face().ascent as i32 + 3, piece.width, 1, color, 0, 255);
            }
        }
        for field in &page.fields[layer.fields.clone()] {
            canvas.fill(field.x, top + field.y, field.width, field.height, 0xE8E8E8, 8, 255);
        }
    }
    canvas
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// A PNG of the canvas (zlib's stored blocks: big, but simple).
fn png(canvas: &Canvas) -> Vec<u8> {
    let mut raw = Vec::with_capacity((canvas.width * 3 + 1) * canvas.height);
    for row in canvas.pixels.chunks(canvas.width) {
        raw.push(0);
        for p in row {
            raw.extend_from_slice(p);
        }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        let len = block.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut header = Vec::new();
    header.extend_from_slice(&(canvas.width as u32).to_be_bytes());
    header.extend_from_slice(&(canvas.height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page = std::fs::read(&args[1]).expect("the page");
    let out = args.get(2).cloned().unwrap_or_else(|| String::from("page.png"));
    let width: i32 = args.get(3).and_then(|a| a.parse().ok()).unwrap_or(800);
    let height: i32 = args.get(4).and_then(|a| a.parse().ok()).unwrap_or(600);
    let scroll: i32 = args.get(5).and_then(|a| a.parse().ok()).unwrap_or(0);
    let tree = dom::parse(&String::from_utf8_lossy(&page));
    let env = Env { width: width as f32, height: height as f32, dark: false };
    let styles = css::compute(&tree, &[], &env);
    let document = html::document_whole(&tree, &styles);
    let mut laid = boxes::layout(&tree, &styles, &document, width, &|_| Shown::Waiting);
    laid.set_scroll(scroll);
    let canvas = draw(&laid, width as usize, height as usize, scroll, document.background.unwrap_or(0xFFFFFF), document.color.unwrap_or(0));
    std::fs::write(&out, png(&canvas)).expect("the picture written");
    eprintln!("{out}: {} layers, {} pieces, {} high", laid.layers.len(), laid.pieces.len(), laid.height);
}
