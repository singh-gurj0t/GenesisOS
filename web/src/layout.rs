//! Laying a [`Document`] out in lines: each block's words placed one after
//! another, a new line when the next won't fit, in the faces the desktop
//! draws with. The result says where every piece of text goes, so drawing
//! it is easy, and so is finding which link is under the pointer.

use alloc::string::String;
use alloc::vec::Vec;

use genesis_fonts::{self as fonts, Face};

use crate::css::Align;
use crate::html::{Control, Document, Kind};

/// Which face a piece is drawn in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Font {
    Body,
    Bold,
    Small,
    Subtitle,
    Title,
}

impl Font {
    pub fn face(self) -> &'static Face {
        match self {
            Font::Body => &fonts::BODY,
            Font::Bold => &fonts::BODY_STRONG,
            Font::Small => &fonts::CAPTION,
            Font::Subtitle => &fonts::SUBTITLE,
            Font::Title => &fonts::TITLE,
        }
    }
}

/// What a piece of text is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Text,
    Faint,
    Code,
    Link(usize),
}

/// Some text in one place, in one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub x: i32,
    /// The top of its line.
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub text: String,
    pub font: Font,
    pub role: Role,
    /// The element it's from, in the page's tree.
    pub node: Option<usize>,
    /// Its colour (0xRRGGBB), if the page's style sheets give one, and
    /// lines through it.
    pub color: Option<u32>,
    pub underline: bool,
    pub strike: bool,
}

/// Lines and boxes drawn besides the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoration {
    /// A horizontal rule.
    Rule { x: i32, y: i32, width: i32 },
    /// The bar beside a quotation.
    Bar { x: i32, y: i32, height: i32 },
    /// The background of a preformatted block.
    Panel { x: i32, y: i32, width: i32, height: i32 },
    /// A block's background colour (0xRRGGBB), from the page's style
    /// sheets, with its corners rounded by `radius`.
    Fill { x: i32, y: i32, width: i32, height: i32, color: u32, radius: i32 },
}

/// How far a picture has got: fetched (and its size), still coming, or not
/// to be had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shown {
    Loaded(usize, usize),
    Waiting,
    Failed,
}

/// Where a picture goes, and at what size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placed {
    pub index: usize,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub link: Option<usize>,
    /// It isn't here yet: room is kept for it.
    pub waiting: bool,
    /// Its element, in the page's tree.
    pub node: Option<usize>,
}

/// Where a form's box or button goes: which of the document's fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlacedField {
    pub field: usize,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Default)]
pub struct Page {
    pub pieces: Vec<Piece>,
    pub decorations: Vec<Decoration>,
    pub images: Vec<Placed>,
    pub fields: Vec<PlacedField>,
    /// How tall it all is.
    pub height: i32,
}

/// The widest a box to type in is, and how tall boxes and buttons are.
const FIELD_WIDTH: i32 = 560;
pub const FIELD_HEIGHT: i32 = 36;

/// The words on a form's button.
pub fn button_label(field: &crate::html::Field) -> &str {
    if field.hint.is_empty() { &field.value } else { &field.hint }
}

/// Space at the page's sides, and a list level's or quotation's indent.
pub const MARGIN: i32 = 28;
const INDENT: i32 = 26;
/// Pictures are shrunk to be no taller than this.
const MAX_PICTURE_HEIGHT: i32 = 560;

/// Lays `document` out to fit `width` pixels; `shown` says how far each
/// picture has got.
pub fn layout(document: &Document, width: i32, shown: &dyn Fn(usize) -> Shown) -> Page {
    let mut page = Page::default();
    let mut y = 18;
    let right = (width - MARGIN).max(MARGIN + 120);
    let mut previous_field = false;
    for block in &document.blocks {
        let after_field = core::mem::replace(&mut previous_field, matches!(block.kind, Kind::Field(_)));
        let left = MARGIN + block.depth as i32 * INDENT + block.quote as i32 * INDENT;
        let (kind_font, before, after) = match block.kind {
            Kind::Heading(1) => (Font::Title, 18, 10),
            Kind::Heading(2) => (Font::Subtitle, 16, 8),
            Kind::Heading(_) => (Font::Bold, 12, 6),
            Kind::Item(_) => (Font::Body, 2, 4),
            Kind::Preformatted => (Font::Body, 6, 12),
            Kind::Paragraph | Kind::Rule => (Font::Body, 4, 10),
            Kind::Image(_) => (Font::Small, 8, 12),
            Kind::Field(_) => (Font::Body, 6, 8),
        };
        // A size the page set picks the face.
        let font = match block.size {
            Some(px) if px >= 26.0 => Font::Title,
            Some(px) if px >= 19.0 => Font::Subtitle,
            Some(px) if px >= 17.5 => Font::Bold,
            Some(px) if px <= 13.5 => Font::Small,
            Some(_) => Font::Body,
            None => kind_font,
        };
        let fill_from = y;
        let fill_index = page.decorations.len();
        y += before;
        let line_height = font.face().line_height as i32 + 3;
        let top = y;
        match &block.kind {
            Kind::Rule => {
                page.decorations.push(Decoration::Rule { x: left, y: y + 4, width: right - left });
                y += 9 + after;
                continue;
            }
            Kind::Item(marker) => {
                let marker_width = Font::Body.face().width(marker) as i32;
                let node = block.runs.first().and_then(|r| r.node);
                page.pieces.push(Piece { x: left - 8 - marker_width, y, width: marker_width, height: line_height, text: marker.clone(), font: Font::Body, role: Role::Faint, node, color: None, underline: false, strike: false });
            }
            Kind::Image(index) => {
                let picture = &document.images[*index];
                let state = shown(*index);
                let size = match state {
                    Shown::Loaded(w, h) => Some((w as i32, h as i32)),
                    Shown::Waiting => picture.width.zip(picture.height).map(|(w, h)| (w as i32, h as i32)),
                    Shown::Failed => None,
                };
                match size {
                    Some((mut w, mut h)) if w > 0 && h > 0 => {
                        // As big as it is, shrunk to fit across and not be
                        // too tall.
                        let across = (right - left).max(40);
                        if w > across {
                            h = (h as i64 * across as i64 / w as i64) as i32;
                            w = across;
                        }
                        if h > MAX_PICTURE_HEIGHT {
                            w = (w as i64 * MAX_PICTURE_HEIGHT as i64 / h as i64) as i32;
                            h = MAX_PICTURE_HEIGHT;
                        }
                        let (w, h) = (w.max(1), h.max(1));
                        let waiting = !matches!(state, Shown::Loaded(..));
                        page.images.push(Placed { index: *index, x: left, y, width: w, height: h, link: picture.link, waiting, node: picture.node });
                        y += h + after;
                    }
                    _ => {
                        // Not here (yet): its description, if it has one.
                        let text = match (state, picture.alt.is_empty()) {
                            (_, false) => alloc::format!("[{}]", picture.alt),
                            (Shown::Waiting, true) => String::from("[picture]"),
                            _ => String::new(),
                        };
                        if !text.is_empty() {
                            let width = Font::Small.face().width(&text) as i32;
                            let role = picture.link.map_or(Role::Faint, Role::Link);
                            page.pieces.push(Piece { x: left, y, width, height: line_height, text, font: Font::Small, role, node: picture.node, color: None, underline: false, strike: false });
                            y += line_height + after;
                        }
                    }
                }
                continue;
            }
            Kind::Field(index) => {
                let field = &document.fields[*index];
                let width = match field.control {
                    Control::Submit | Control::Button => Font::Bold.face().width(button_label(field)) as i32 + 36,
                    _ => FIELD_WIDTH,
                }
                .min(right - left);
                // A button straight after its form's box goes beside it, if
                // there's room.
                if let Some(last) = page.fields.last().copied()
                    && after_field
                    && field.control == Control::Submit
                    && document.fields[last.field].form == field.form
                    && last.x + last.width + 8 + width <= right
                {
                    page.fields.push(PlacedField { field: *index, x: last.x + last.width + 8, y: last.y, width, height: FIELD_HEIGHT });
                    y -= before;
                    continue;
                }
                page.fields.push(PlacedField { field: *index, x: left, y, width, height: FIELD_HEIGHT });
                y += FIELD_HEIGHT + after;
                continue;
            }
            _ => {}
        }

        if block.kind == Kind::Preformatted {
            // Shown as it is, a line per line, on a panel; long lines are
            // cut off at the edge.
            let inner = left + 12;
            let text = block.text();
            let lines: Vec<&str> = text.trim_matches('\n').split('\n').collect();
            y += 8;
            for line in &lines {
                if !line.is_empty() {
                    let tabbed = line.replace('\t', "    ");
                    let width = Font::Body.face().width(&tabbed) as i32;
                    let node = block.runs.first().and_then(|r| r.node);
                    page.pieces.push(Piece { x: inner, y, width, height: line_height, text: tabbed, font: Font::Body, role: Role::Code, node, color: None, underline: false, strike: false });
                }
                y += line_height;
            }
            y += 8;
            page.decorations.push(Decoration::Panel { x: left, y: top, width: right - left, height: y - top });
            y += after;
            continue;
        }

        let mut x = left;
        let mut line_used = false;
        // Where this line's pieces start (to centre it, or put it right).
        let mut line_start = page.pieces.len();
        for run in &block.runs {
            let run_font = match (font, run.bold) {
                (Font::Body, true) => Font::Bold,
                (font, _) if run.image => if font == Font::Body { Font::Small } else { font },
                (font, _) => font,
            };
            let role = match (run.link, run.code, run.image) {
                (Some(link), _, _) => Role::Link(link),
                (None, true, _) => Role::Code,
                (None, _, true) => Role::Faint,
                _ => Role::Text,
            };
            let face = run_font.face();
            let space = face.width(" ") as i32;
            // Words, each with whether a space followed it.
            for (i, part) in run.text.split('\n').enumerate() {
                if i > 0 {
                    align(&mut page.pieces[line_start..], right, block.align);
                    line_start = page.pieces.len();
                    y += line_height;
                    x = left;
                    line_used = false;
                }
                let mut words = part.split(' ').peekable();
                let starts_with_space = part.starts_with(' ');
                if starts_with_space && line_used {
                    x += space;
                }
                while let Some(word) = words.next() {
                    if word.is_empty() {
                        continue;
                    }
                    let word_width = face.width(word) as i32;
                    if x + word_width > right && line_used {
                        align(&mut page.pieces[line_start..], right, block.align);
                        line_start = page.pieces.len();
                        y += line_height;
                        x = left;
                    }
                    // Run on from the last piece if it's the same style on the
                    // same line.
                    match page.pieces.last_mut() {
                        Some(last)
                            if last.y == y
                                && last.font == run_font
                                && last.role == role
                                && last.node == run.node
                                && (last.color, last.underline, last.strike) == (run.color, run.underline, run.strike)
                                && last.x + last.width + space >= x
                                && x > last.x
                                && line_used =>
                        {
                            let gap = x - (last.x + last.width);
                            if gap > 0 {
                                last.text.push(' ');
                            }
                            last.text.push_str(word);
                            last.width = x + word_width - last.x;
                        }
                        _ => page.pieces.push(Piece {
                            x,
                            y,
                            width: word_width,
                            height: line_height,
                            text: String::from(word),
                            font: run_font,
                            role,
                            node: run.node,
                            color: run.color,
                            underline: run.underline,
                            strike: run.strike,
                        }),
                    }
                    x += word_width;
                    line_used = true;
                    if words.peek().is_some() {
                        x += space;
                    }
                }

            }
        }
        align(&mut page.pieces[line_start..], right, block.align);
        y += line_height;
        if block.quote > 0 {
            page.decorations.push(Decoration::Bar { x: left - 14, y: top, height: y - top });
        }
        y += after;
        if let Some(color) = block.background {
            page.decorations.insert(fill_index, Decoration::Fill { x: left - 12, y: fill_from, width: right - left + 24, height: y - fill_from, color, radius: 0 });
        }
    }
    page.height = y + 24;
    page
}

/// Moves a line's pieces to the middle, or the right.
fn align(line: &mut [Piece], right: i32, align: Align) {
    let Some(end) = line.iter().map(|p| p.x + p.width).max() else { return };
    let shift = match align {
        Align::Start => return,
        Align::Center => (right - end) / 2,
        Align::End => right - end,
    };
    for piece in line {
        piece.x += shift.max(0);
    }
}

/// The form field (box or button) at (x, y) on the page, if any.
pub fn field_at(page: &Page, x: i32, y: i32) -> Option<usize> {
    page.fields.iter().find(|f| (f.x..f.x + f.width).contains(&x) && (f.y..f.y + f.height).contains(&y)).map(|f| f.field)
}

/// The element at (x, y) on the page, if any: some text's, or a
/// picture's.
pub fn node_at(page: &Page, x: i32, y: i32) -> Option<usize> {
    let text = page.pieces.iter().find(|p| (p.x..p.x + p.width.max(4)).contains(&x) && (p.y..p.y + p.height).contains(&y)).and_then(|p| p.node);
    text.or_else(|| page.images.iter().find(|i| (i.x..i.x + i.width).contains(&x) && (i.y..i.y + i.height).contains(&y)).and_then(|i| i.node))
}

/// The link at (x, y) on the page, if any: on some text, or a picture.
pub fn link_at(page: &Page, x: i32, y: i32) -> Option<usize> {
    let text = page.pieces.iter().find(|p| (p.x..p.x + p.width.max(4)).contains(&x) && (p.y..p.y + p.height).contains(&y)).and_then(|p| match p.role {
        Role::Link(link) => Some(link),
        _ => None,
    });
    text.or_else(|| page.images.iter().find(|i| (i.x..i.x + i.width).contains(&x) && (i.y..i.y + i.height).contains(&y)).and_then(|i| i.link))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    #[test]
    fn wraps_text_to_the_width() {
        let words = "word ".repeat(200);
        let page = layout(&parse(&alloc::format!("<p>{words}</p>")), 600, &|_| Shown::Waiting);
        let lines: Vec<i32> = {
            let mut ys: Vec<i32> = page.pieces.iter().map(|p| p.y).collect();
            ys.dedup();
            ys
        };
        assert!(lines.len() > 5, "{} lines", lines.len());
        for piece in &page.pieces {
            assert!(piece.x >= MARGIN && piece.x + piece.width <= 600 - MARGIN, "{piece:?}");
        }
        // Narrower means more lines.
        let narrow = layout(&parse(&alloc::format!("<p>{words}</p>")), 300, &|_| Shown::Waiting);
        assert!(narrow.height > page.height);
    }

    #[test]
    fn finds_links() {
        let page = layout(&parse("<h1>Title</h1><p>Read <a href='/a'>this page</a> now.</p>"), 800, &|_| Shown::Waiting);
        let link = page.pieces.iter().find(|p| p.role == Role::Link(0)).expect("the link");
        assert_eq!(link.text, "this page");
        assert_eq!(link_at(&page, link.x + 2, link.y + 2), Some(0));
        assert_eq!(link_at(&page, 1, 1), None);
        // The heading is big and comes first.
        assert_eq!(page.pieces[0].font, Font::Title);
        assert!(page.pieces[0].y < link.y);
    }

    #[test]
    fn places_pictures() {
        let document = parse("<a href='/x'><img src='a.png' width=2000 height=1000></a><img src='b.png' alt='A chart'><img src='c.png'>");
        // Before they're here: room for the one with a size, words for the rest.
        let waiting = layout(&document, 1000, &|_| Shown::Waiting);
        assert_eq!(waiting.images.len(), 1);
        let first = waiting.images[0];
        assert_eq!((first.width, first.height, first.waiting), (1000 - 2 * MARGIN, (1000 - 2 * MARGIN) / 2, true));
        assert!(waiting.pieces.iter().any(|p| p.text == "[A chart]"));
        assert!(waiting.pieces.iter().any(|p| p.text == "[picture]"));
        assert_eq!(link_at(&waiting, first.x + 5, first.y + 5), Some(0));
        // Once here, at their own sizes (a tall one shrunk); one that failed
        // with no words shows nothing.
        let loaded = layout(&document, 1000, &|i| match i {
            0 => Shown::Loaded(2000, 1000),
            1 => Shown::Loaded(300, 1200),
            _ => Shown::Failed,
        });
        assert_eq!(loaded.images.len(), 2);
        assert_eq!((loaded.images[1].width, loaded.images[1].height), (140, 560));
        assert!(loaded.pieces.is_empty());
    }

    #[test]
    fn places_form_fields() {
        let document = parse("<form action=/s><p>Find things</p><input name=q><input type=submit value=Search></form><form><textarea name=t></textarea><button>Send</button></form>");
        let page = layout(&document, 1000, &|_| Shown::Waiting);
        assert_eq!(page.fields.len(), 4);
        let (search, button) = (page.fields[0], page.fields[1]);
        // The button sits beside its box.
        assert_eq!((search.width, button.y), (FIELD_WIDTH, search.y));
        assert_eq!(button.x, search.x + search.width + 8);
        // The next form's go below.
        assert!(page.fields[2].y > search.y + FIELD_HEIGHT);
        assert_eq!(field_at(&page, button.x + 3, button.y + 3), Some(1));
        assert_eq!(field_at(&page, search.x + 3, search.y + 3), Some(0));
        assert_eq!(field_at(&page, 1, 1), None);
        // Too narrow for both: the button goes under.
        let narrow = layout(&document, 600, &|_| Shown::Waiting);
        assert!(narrow.fields[1].y > narrow.fields[0].y);
    }

    #[test]
    fn indents_lists_and_keeps_preformatted_lines() {
        let page = layout(&parse("<ul><li>One</li><ul><li>Deeper</li></ul></ul><pre>a  b\n  c</pre>"), 800, &|_| Shown::Waiting);
        let one = page.pieces.iter().find(|p| p.text == "One").unwrap();
        let deeper = page.pieces.iter().find(|p| p.text == "Deeper").unwrap();
        assert!(deeper.x > one.x);
        assert!(page.pieces.iter().any(|p| p.text == "•"));
        assert!(page.pieces.iter().any(|p| p.text == "a  b" && p.role == Role::Code));
        assert!(page.pieces.iter().any(|p| p.text == "  c"));
        assert!(page.decorations.iter().any(|d| matches!(d, Decoration::Panel { .. })));
    }
}
