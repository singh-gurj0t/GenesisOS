//! Laying a page out as boxes, as browsers do for pages with style sheets
//! (CSS's visual formatting model, in good part): each element a box, with
//! its margins, padding, borders and background; blocks down the page,
//! their vertical margins collapsing; text and inline boxes in lines that
//! wrap and align; widths set, kept between a least and a most, and
//! centred by auto margins; flexbox rows and columns (growing, shrinking,
//! wrapping, gaps, `justify-content`, `align-items`); grids (fixed, `fr`
//! and auto-fill columns); and tables (columns as wide as their contents
//! need, shared out). Pictures and form fields take their CSS sizes.
//!
//! Not yet: floats (they're blocks here), positioned boxes (they stay
//! where they'd be in the flow), overflow, transforms, and text in more
//! sizes than Genesis's faces (each size picks the nearest face).
//!
//! The result is the same [`Page`] the reader view's layout gives (pieces
//! of text, pictures, fields and decorations), so drawing it, finding
//! words in it and clicking it work the same.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::css::{Align, Columns, Cross, Justify, Kind, Length, Style, Styles, Transform};
use crate::dom::{DOCUMENT, Data, NodeId, Tree};
use crate::html::{Control, Document};
use crate::layout::{self, Decoration, FIELD_HEIGHT, Font, Page, Piece, Placed, PlacedField, Role, Shown};

/// Rounding for `f32` (the core library, without the standard one, has
/// none).
#[cfg_attr(test, allow(dead_code))]
trait Whole {
    fn round(self) -> f32;
    fn floor(self) -> f32;
    fn ceil(self) -> f32;
}

impl Whole for f32 {
    fn round(self) -> f32 {
        if self >= 0.0 { (self + 0.5) as i64 as f32 } else { (self - 0.5) as i64 as f32 }
    }

    fn floor(self) -> f32 {
        let whole = self as i64 as f32;
        if whole > self { whole - 1.0 } else { whole }
    }

    fn ceil(self) -> f32 {
        let whole = self as i64 as f32;
        if whole < self { whole + 1.0 } else { whole }
    }
}

/// How deeply boxes are laid out inside each other (deeper ones are left
/// out: programs have small stacks).
const MAX_DEPTH: usize = 120;

/// Lays a page out as boxes, `width` pixels wide. `document` is the page
/// read whole ([`crate::html::document_whole`]), for its links, pictures
/// and fields; `shown` says how far each picture has got.
pub fn layout(tree: &Tree, styles: &Styles, document: &Document, width: i32, shown: &dyn Fn(usize) -> Shown) -> Page {
    let mut engine = Engine::new(tree, styles, document, shown);
    let root = tree.first_named("html").unwrap_or(DOCUMENT);
    let height = engine.block_box(root, 0.0, 0.0, width as f32, None);
    let mut page = engine.page;
    page.height = height.ceil() as i32 + 24;
    page
}

/// Where the page's lists were, to move what was added to them since.
#[derive(Clone, Copy)]
struct Marks {
    pieces: usize,
    decorations: usize,
    images: usize,
    fields: usize,
}

/// A box's edges: margins (and whether the left and right are auto),
/// padding and borders, in pixels.
struct Edges {
    margin: [f32; 4],
    auto_left: bool,
    auto_right: bool,
    padding: [f32; 4],
    border: [f32; 4],
}

impl Edges {
    fn horizontal(&self) -> f32 {
        self.padding[1] + self.padding[3] + self.border[1] + self.border[3]
    }

    fn vertical(&self) -> f32 {
        self.padding[0] + self.padding[2] + self.border[0] + self.border[2]
    }
}

/// Something in a line.
enum Item {
    Word { text: String, space: bool, font: Font, role: Role, node: Option<NodeId>, color: Option<u32>, underline: bool, strike: bool },
    /// The end of a line: a `<br>` (`hard`, which makes an empty line if
    /// there's nothing before it), or around a block in the line.
    Break { hard: bool },
    /// Room an inline element's margin, border and padding take.
    Gap(f32),
    /// A box laid out already (at the origin), to move into place.
    Atom { space: bool, width: f32, height: f32, marks: Marks, end: Marks },
}

struct Engine<'a> {
    tree: &'a Tree,
    styles: &'a Styles,
    document: &'a Document,
    shown: &'a dyn Fn(usize) -> Shown,
    page: Page,
    links: BTreeMap<NodeId, usize>,
    images: BTreeMap<NodeId, usize>,
    fields: BTreeMap<NodeId, usize>,
    /// Widths measured already: least and most, by element.
    measured: BTreeMap<NodeId, (f32, f32)>,
    /// The link being laid out inside, if any.
    link: Option<usize>,
    depth: usize,
}

impl<'a> Engine<'a> {
    fn new(tree: &'a Tree, styles: &'a Styles, document: &'a Document, shown: &'a dyn Fn(usize) -> Shown) -> Engine<'a> {
        let links = document.link_nodes.iter().enumerate().filter_map(|(i, n)| n.map(|n| (n, i))).collect();
        let images = document.images.iter().enumerate().filter_map(|(i, p)| p.node.map(|n| (n, i))).collect();
        let fields = document.fields.iter().enumerate().filter_map(|(i, f)| f.node.map(|n| (n, i))).collect();
        Engine { tree, styles, document, shown, page: Page::default(), links, images, fields, measured: BTreeMap::new(), link: None, depth: 0 }
    }

    fn style(&self, node: NodeId) -> Option<&'a Style> {
        self.styles.get(node)
    }

    fn marks(&self) -> Marks {
        Marks { pieces: self.page.pieces.len(), decorations: self.page.decorations.len(), images: self.page.images.len(), fields: self.page.fields.len() }
    }

    /// Moves what was added from `from` up to `to` by (dx, dy).
    fn shift(&mut self, from: Marks, to: Marks, dx: f32, dy: f32) {
        let (dx, dy) = (dx.round() as i32, dy.round() as i32);
        if dx == 0 && dy == 0 {
            return;
        }
        for piece in &mut self.page.pieces[from.pieces..to.pieces] {
            piece.x += dx;
            piece.y += dy;
        }
        for image in &mut self.page.images[from.images..to.images] {
            image.x += dx;
            image.y += dy;
        }
        for field in &mut self.page.fields[from.fields..to.fields] {
            field.x += dx;
            field.y += dy;
        }
        for decoration in &mut self.page.decorations[from.decorations..to.decorations] {
            match decoration {
                Decoration::Rule { x, y, .. } | Decoration::Bar { x, y, .. } | Decoration::Panel { x, y, .. } | Decoration::Fill { x, y, .. } => {
                    *x += dx;
                    *y += dy;
                }
            }
        }
    }

    fn edges(&self, style: &Style, container: f32) -> Edges {
        let b = &style.boxes;
        let px = |l: Length| l.of(container).unwrap_or(0.0);
        Edges {
            margin: [px(b.margin[0]), px(b.margin[1]), px(b.margin[2]), px(b.margin[3])],
            auto_left: b.margin[3] == Length::Auto,
            auto_right: b.margin[1] == Length::Auto,
            padding: [px(b.padding[0]), px(b.padding[1]), px(b.padding[2]), px(b.padding[3])],
            border: b.border,
        }
    }

    /// A length as a border-box width (CSS widths are of the content,
    /// unless `box-sizing: border-box`).
    fn border_width(style: &Style, edges: &Edges, length: Length, container: f32) -> Option<f32> {
        let value = length.of(container)?;
        Some(if style.boxes.border_box { value } else { value + edges.horizontal() })
    }

    fn hidden(&self, node: NodeId) -> bool {
        match &self.tree.nodes[node].data {
            Data::Element { .. } => self.style(node).is_none_or(|s| s.hidden || s.boxes.kind == Kind::None),
            Data::Text(_) => false,
            Data::Document => true,
        }
    }

    /// Whether an element starts a block of its own (rather than running
    /// on in the line).
    fn block_level(&self, node: NodeId) -> bool {
        match self.style(node) {
            Some(style) => !matches!(style.boxes.kind, Kind::Inline | Kind::InlineBlock | Kind::InlineFlex | Kind::None),
            None => false,
        }
    }

    /// Lays out the block-level box `node` with its border box's top at
    /// `y`, in a container from `x` that's `container` wide (its margin
    /// box goes there). `width` gives its border-box width, if the layout
    /// around it decides that (flex items, cells). Returns its border
    /// box's height.
    fn block_box(&mut self, node: NodeId, x: f32, y: f32, container: f32, width: Option<f32>) -> f32 {
        let Some(style) = self.style(node) else { return 0.0 };
        if self.depth >= MAX_DEPTH {
            return 0.0;
        }
        self.depth += 1;
        let saved_link = self.link;
        if let Some(&link) = self.links.get(&node) {
            self.link = Some(link);
        }
        let mut edges = self.edges(style, container);
        let b = &style.boxes;
        let mut box_width = match width {
            Some(w) => w,
            None => Self::border_width(style, &edges, b.width, container).unwrap_or(container - edges.margin[1] - edges.margin[3]),
        };
        if width.is_none() {
            // A table without a width is as wide as its contents need.
            if b.kind == Kind::Table && b.width == Length::Auto {
                let (_, most) = self.measure(node);
                box_width = box_width.min(most - edges.margin[1] - edges.margin[3]);
            }
            if let Some(most) = Self::border_width(style, &edges, b.max_width, container) {
                box_width = box_width.min(most);
            }
            if let Some(least) = Self::border_width(style, &edges, b.min_width, container) {
                box_width = box_width.max(least);
            }
            // Auto margins share what's left: centred, or pushed right. (A
            // table, or a box of a set width, in `<center>` or a centred
            // block, is centred too.)
            let free = container - box_width - edges.margin[1] - edges.margin[3];
            let centring = self.tree.parent(node).and_then(|p| self.style(p)).is_some_and(|p| p.align == Align::Center) && (b.kind == Kind::Table || b.width != Length::Auto);
            if free > 0.0 {
                match (edges.auto_left, edges.auto_right) {
                    (true, true) => edges.margin[3] += free / 2.0,
                    (true, false) => edges.margin[3] += free,
                    _ if centring => edges.margin[3] += free / 2.0,
                    _ => {}
                }
            }
        }
        let box_width = box_width.max(edges.horizontal());
        let left = x + if width.is_some() { 0.0 } else { edges.margin[3] };
        let content_x = left + edges.border[3] + edges.padding[3];
        let content_y = y + edges.border[0] + edges.padding[0];
        let content_width = (box_width - edges.horizontal()).max(0.0);
        let behind = self.page.decorations.len();
        let first_piece = self.page.pieces.len();
        let mut height = self.contents(node, style, content_x, content_y, content_width);
        // (A height in percent is of a height that's rarely set: taken as
        // auto.)
        let set = |l: Length| match l {
            Length::Px(v) => Some(if b.border_box { v - edges.vertical() } else { v }),
            _ => None,
        };
        if let Some(h) = set(b.height).filter(|h| *h >= 0.0) {
            height = h;
        }
        if let Some(least) = set(b.min_height) {
            height = height.max(least);
        }
        let box_height = height + edges.vertical();
        self.paint(behind, style, &edges, left, y, box_width, box_height);
        // A list item's bullet or number, beside its first line.
        if b.kind == Kind::ListItem && !style.no_marker {
            self.marker(node, content_x, first_piece, content_y);
        }
        self.link = saved_link;
        self.depth -= 1;
        box_height
    }

    /// A box's background and borders, under what's in it.
    fn paint(&mut self, behind: usize, style: &Style, edges: &Edges, x: f32, y: f32, width: f32, height: f32) {
        let (x, y, w, h) = (x.round() as i32, y.round() as i32, width.round() as i32, height.round() as i32);
        let radius = style.boxes.radius.round() as i32;
        let mut layers = Vec::new();
        if let Some(color) = style.background {
            layers.push(Decoration::Fill { x, y, width: w, height: h, color, radius });
        }
        let color = style.boxes.border_color.or(style.color).unwrap_or(0x000000);
        let [top, right, bottom, left] = edges.border.map(|b| b.round() as i32);
        for (bx, by, bw, bh) in [(x, y, w, top), (x + w - right, y, right, h), (x, y + h - bottom, w, bottom), (x, y, left, h)] {
            if bw > 0 && bh > 0 {
                layers.push(Decoration::Fill { x: bx, y: by, width: bw, height: bh, color, radius: 0 });
            }
        }
        for (i, layer) in layers.into_iter().enumerate() {
            self.page.decorations.insert(behind + i, layer);
        }
    }

    /// A list item's marker, before its first line.
    fn marker(&mut self, node: NodeId, content_x: f32, first_piece: usize, content_y: f32) {
        let parent = self.tree.parent(node);
        let numbered = parent.and_then(|p| self.tree.name(p)) == Some("ol");
        let text = if numbered {
            let start = parent.and_then(|p| self.tree.attribute(p, "start")).and_then(|s| s.parse::<i32>().ok()).unwrap_or(1);
            let before = parent.map_or(0, |p| self.tree.element_children(p).iter().take_while(|&&c| c != node).filter(|&&c| self.tree.name(c) == Some("li")).count());
            format!("{}.", start + before as i32)
        } else {
            String::from("•")
        };
        let font = Font::Body;
        let width = font.face().width(&text) as i32;
        let height = font.face().line_height as i32 + 3;
        let y = self.page.pieces.get(first_piece).map_or(content_y.round() as i32, |p| p.y + p.height - height);
        let color = self.style(node).and_then(|s| s.color);
        self.page.pieces.push(Piece { x: content_x.round() as i32 - width - 8, y, width, height, text, font, role: Role::Faint, node: Some(node), color, underline: false, strike: false });
    }

    /// Lays out what's inside a box. Returns its height.
    fn contents(&mut self, node: NodeId, style: &Style, x: f32, y: f32, width: f32) -> f32 {
        match style.boxes.kind {
            Kind::Flex | Kind::InlineFlex => self.flex(node, style, x, y, width),
            Kind::Grid => self.grid(node, style, x, y, width),
            Kind::Table => self.table(node, x, y, width),
            Kind::Row => {
                let widths = self.column_widths(&[node], width, true);
                let cells = self.cells(node);
                self.row(&cells, x, y, width, &widths, 0.0)
            }
            _ => self.flow(node, x, y, width),
        }
    }

    /// Blocks down the page, with the text between them in lines.
    fn flow(&mut self, node: NodeId, x: f32, y: f32, width: f32) -> f32 {
        let align = self.style(node).map_or(Align::Start, |s| s.align);
        let mut cursor = y;
        let mut pending_margin: Option<f32> = None;
        let mut inline: Vec<NodeId> = Vec::new();
        let children = self.tree.children(node).to_vec();
        for child in children {
            if self.hidden(child) {
                continue;
            }
            if !self.block_level(child) {
                inline.push(child);
                continue;
            }
            if !inline.is_empty() {
                // (Just spaces between blocks are nothing.)
                let before = pending_margin.unwrap_or(0.0);
                let height = self.inline_run(&core::mem::take(&mut inline), x, cursor + before, width, align);
                if height > 0.0 {
                    cursor += before + height;
                    pending_margin = Some(0.0);
                }
            }
            let Some(style) = self.style(child) else { continue };
            let edges = self.edges(style, width);
            // Margins between blocks collapse: the larger counts.
            cursor += match pending_margin {
                Some(previous) => previous.max(edges.margin[0]),
                None => edges.margin[0],
            };
            cursor += self.block_box(child, x, cursor, width, None);
            pending_margin = Some(edges.margin[2]);
        }
        if !inline.is_empty() {
            let before = pending_margin.unwrap_or(0.0);
            let height = self.inline_run(&inline, x, cursor + before, width, align);
            if height > 0.0 {
                cursor += before + height;
                pending_margin = Some(0.0);
            }
        }
        cursor += pending_margin.unwrap_or(0.0);
        (cursor - y).max(0.0)
    }

    /// Text and inline boxes in lines. Returns their height.
    fn inline_run(&mut self, nodes: &[NodeId], x: f32, y: f32, width: f32, align: Align) -> f32 {
        let mut items = Vec::new();
        let mut space = false;
        for &node in nodes {
            self.collect(node, width, &mut items, &mut space);
        }
        // Only spaces: nothing to lay out.
        if items.is_empty() {
            return 0.0;
        }
        self.place_lines(items, x, y, width, align)
    }

    /// The text style of an element (for the text in it).
    fn text_font(style: &Style) -> Font {
        match style.size {
            size if size >= 26.0 => Font::Title,
            size if size >= 19.0 => Font::Subtitle,
            size if size <= 13.5 => Font::Small,
            _ if style.bold => Font::Bold,
            _ => Font::Body,
        }
    }

    /// The things to put in lines from `node` and what's inside it.
    fn collect(&mut self, node: NodeId, width: f32, items: &mut Vec<Item>, space: &mut bool) {
        if self.hidden(node) {
            return;
        }
        let tree = self.tree;
        match &tree.nodes[node].data {
            Data::Text(text) => {
                let Some(style) = self.tree.parent(node).and_then(|p| self.style(p)) else { return };
                let font = Self::text_font(style);
                let role = match (self.link, style.mono) {
                    (Some(link), _) => Role::Link(link),
                    (None, true) => Role::Code,
                    (None, false) => Role::Text,
                };
                let transformed = match style.transform {
                    Transform::Upper => text.to_uppercase(),
                    Transform::Lower => text.to_lowercase(),
                    _ => text.clone(),
                };
                let node = self.tree.parent(node);
                let word = |text: &str, space: bool| Item::Word {
                    text: text.to_string(),
                    space,
                    font,
                    role,
                    node,
                    color: style.color,
                    underline: style.underline,
                    strike: style.strike,
                };
                if style.pre {
                    for (i, line) in transformed.split('\n').enumerate() {
                        if i > 0 {
                            items.push(Item::Break { hard: true });
                        }
                        if !line.is_empty() {
                            items.push(word(&line.replace('\t', "    "), *space));
                            *space = false;
                        }
                    }
                    return;
                }
                let mut first = true;
                for part in transformed.split(char::is_whitespace) {
                    if !first {
                        *space = true;
                    }
                    first = false;
                    if part.is_empty() {
                        continue;
                    }
                    let text = if style.transform == Transform::Capitalize { capitalize(part) } else { part.to_string() };
                    items.push(word(&text, *space));
                    *space = false;
                }
            }
            Data::Element { name, .. } => {
                let Some(style) = self.style(node) else { return };
                if name == "br" {
                    items.push(Item::Break { hard: true });
                    *space = false;
                    return;
                }
                if let Some(atom) = self.atom(node, name, style, width) {
                    let (w, h, marks, end) = atom;
                    items.push(Item::Atom { space: *space, width: w, height: h, marks, end });
                    *space = false;
                    return;
                }
                if self.block_level(node) || matches!(style.boxes.kind, Kind::InlineBlock | Kind::InlineFlex) {
                    // A box in the line: laid out at the origin, moved into
                    // place later.
                    let edges = self.edges(style, width);
                    let (least, most) = self.measure(node);
                    let set = Self::border_width(style, &edges, style.boxes.width, width);
                    let block = self.block_level(node);
                    let box_width = if block { width - edges.margin[1] - edges.margin[3] } else { set.unwrap_or_else(|| most.min(width).max(least.min(width))) };
                    let marks = self.marks();
                    let height = self.block_box(node, 0.0, 0.0, box_width, Some(box_width));
                    let end = self.marks();
                    if block {
                        items.push(Item::Break { hard: false });
                    }
                    items.push(Item::Atom { space: *space && !block, width: box_width + edges.margin[1] + edges.margin[3], height: height + edges.margin[0] + edges.margin[2], marks, end });
                    if margin_shift(&edges) {
                        self.shift(marks, end, edges.margin[3], edges.margin[0]);
                    }
                    if block {
                        items.push(Item::Break { hard: false });
                    }
                    *space = false;
                    return;
                }
                // An inline element: what's in it, in the line (as a link,
                // if it is one).
                let saved = self.link;
                if let Some(&link) = self.links.get(&node) {
                    self.link = Some(link);
                }
                // Its margin, border and padding, at its ends.
                let edges = self.edges(style, width);
                let (before, after) = (edges.margin[3] + edges.border[3] + edges.padding[3], edges.margin[1] + edges.border[1] + edges.padding[1]);
                if before > 0.0 {
                    items.push(Item::Gap(before));
                }
                let children = self.tree.children(node).to_vec();
                for child in children {
                    self.collect(child, width, items, space);
                }
                if after > 0.0 {
                    items.push(Item::Gap(after));
                }
                self.link = saved;
            }
            Data::Document => {}
        }
    }

    /// A picture or a field, laid out at the origin: its size, and what it
    /// added.
    fn atom(&mut self, node: NodeId, name: &str, style: &Style, container: f32) -> Option<(f32, f32, Marks, Marks)> {
        if let Some(&index) = self.images.get(&node) {
            let picture = &self.document.images[index];
            let state = (self.shown)(index);
            let intrinsic = match state {
                Shown::Loaded(w, h) => Some((w as f32, h as f32)),
                _ => picture.width.zip(picture.height).map(|(w, h)| (w as f32, h as f32)),
            };
            let css_w = style.boxes.width.of(container);
            let css_h = style.boxes.height.of(container);
            let (mut w, mut h) = match (css_w, css_h, intrinsic) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some((iw, ih))) => (w, w * ih / iw.max(1.0)),
                (None, Some(h), Some((iw, ih))) => (h * iw / ih.max(1.0), h),
                (Some(w), None, None) => (w, picture.height.map_or(0.0, |h| h as f32)),
                (None, Some(h), None) => (picture.width.map_or(0.0, |w| w as f32), h),
                (None, None, Some((iw, ih))) => (iw, ih),
                (None, None, None) => (0.0, 0.0),
            };
            if let Some(most) = style.boxes.max_width.of(container)
                && w > most
                && w > 0.0
            {
                h = h * most / w;
                w = most;
            }
            if w > container && w > 0.0 {
                h = h * container / w;
                w = container;
            }
            let marks = self.marks();
            if w >= 1.0 && h >= 1.0 {
                let waiting = !matches!(state, Shown::Loaded(..));
                self.page.images.push(Placed { index, x: 0, y: 0, width: w.round() as i32, height: h.round() as i32, link: self.link.or(picture.link), waiting, node: Some(node) });
            } else if matches!(state, Shown::Failed) && !picture.alt.is_empty() {
                let text = format!("[{}]", picture.alt);
                let font = Font::Small;
                w = font.face().width(&text) as f32;
                h = font.face().line_height as f32 + 3.0;
                let role = self.link.map_or(Role::Faint, Role::Link);
                self.page.pieces.push(Piece { x: 0, y: 0, width: w as i32, height: h as i32, text, font, role, node: Some(node), color: None, underline: false, strike: false });
            }
            return Some((w, h, marks, self.marks()));
        }
        if let Some(&index) = self.fields.get(&node) {
            let field = &self.document.fields[index];
            let edges = self.edges(style, container);
            let (w, h) = match field.control {
                Control::Submit | Control::Button => {
                    let label = Font::Bold.face().width(layout::button_label(field)) as f32 + 36.0;
                    (Self::border_width(style, &edges, style.boxes.width, container).unwrap_or(label).max(label.min(container)), FIELD_HEIGHT as f32)
                }
                Control::Text { .. } => {
                    let w = Self::border_width(style, &edges, style.boxes.width, container).unwrap_or(if name == "textarea" { 320.0 } else { 220.0 });
                    (w.max(60.0).min(container), FIELD_HEIGHT as f32)
                }
                _ => return Some((0.0, 0.0, self.marks(), self.marks())),
            };
            let marks = self.marks();
            self.page.fields.push(PlacedField { field: index, x: 0, y: 0, width: w.round() as i32, height: h.round() as i32 });
            return Some((w, h, marks, self.marks()));
        }
        if matches!(name, "svg" | "video" | "iframe" | "canvas") {
            // Room kept, if the page gives a size; nothing drawn yet.
            let w = style.boxes.width.of(container).unwrap_or(0.0).min(container);
            let h = style.boxes.height.of(container).unwrap_or(0.0);
            let marks = self.marks();
            return Some((w, h, marks, marks));
        }
        None
    }

    /// Puts items in lines `width` wide from (x, y). Returns the height.
    fn place_lines(&mut self, items: Vec<Item>, x: f32, y: f32, width: f32, align: Align) -> f32 {
        // Each line: its items and where they go across.
        let mut lines: Vec<Vec<(usize, f32)>> = vec![Vec::new()];
        let mut cursor = 0.0f32;
        let measure = |item: &Item| -> (f32, f32) {
            match item {
                Item::Word { text, font, space, .. } => {
                    let face = font.face();
                    (face.width(text) as f32, if *space { face.width(" ") as f32 } else { 0.0 })
                }
                Item::Atom { width, space, .. } => (*width, if *space { Font::Body.face().width(" ") as f32 } else { 0.0 }),
                Item::Gap(width) => (*width, 0.0),
                Item::Break { .. } => (0.0, 0.0),
            }
        };
        for (index, item) in items.iter().enumerate() {
            if let Item::Break { hard } = item {
                // A block in the line ends one, if there is one; a <br>
                // always does (two make an empty line).
                if *hard || lines.last().is_some_and(|line| !line.is_empty()) {
                    lines.push(Vec::new());
                }
                cursor = 0.0;
                continue;
            }
            let (w, space) = measure(item);
            let line = lines.last_mut().expect("a line");
            let gap = if line.is_empty() { 0.0 } else { space };
            if !line.is_empty() && cursor + gap + w > width {
                lines.push(vec![(index, 0.0)]);
                cursor = w;
                continue;
            }
            line.push((index, cursor + gap));
            cursor += gap + w;
        }
        // (A break at the end makes no line after it.)
        if lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
            lines.pop();
        }
        let mut top = y;
        let mut items: Vec<Option<Item>> = items.into_iter().map(Some).collect();
        for line in lines {
            if line.is_empty() {
                // A line break with nothing after: a line of its own height.
                top += Font::Body.face().line_height as f32 + 3.0;
                continue;
            }
            let height = line
                .iter()
                .map(|&(i, _)| match items[i].as_ref() {
                    Some(Item::Word { font, .. }) => font.face().line_height as f32 + 3.0,
                    Some(Item::Atom { height, .. }) => *height,
                    _ => 0.0,
                })
                .fold(0.0f32, f32::max);
            let used = line.last().map_or(0.0, |&(i, at)| at + items[i].as_ref().map_or(0.0, |item| measure(item).0));
            let offset = match align {
                Align::Start => 0.0,
                Align::Center => ((width - used) / 2.0).max(0.0),
                Align::End => (width - used).max(0.0),
            };
            for (i, at) in line {
                let Some(item) = items[i].take() else { continue };
                let left = x + offset + at;
                match item {
                    Item::Word { text, font, role, node, color, underline, strike, .. } => {
                        let face = font.face();
                        let h = face.line_height as i32 + 3;
                        let piece_y = (top + height).round() as i32 - h;
                        let w = face.width(&text) as i32;
                        let space = face.width(" ") as i32;
                        let px = left.round() as i32;
                        // Words of one style run on into one piece.
                        match self.page.pieces.last_mut() {
                            Some(last)
                                if last.y == piece_y
                                    && last.font == font
                                    && last.role == role
                                    && last.node == node
                                    && (last.color, last.underline, last.strike) == (color, underline, strike)
                                    && px >= last.x + last.width
                                    && px <= last.x + last.width + space + 1 =>
                            {
                                if px > last.x + last.width {
                                    last.text.push(' ');
                                }
                                last.text.push_str(&text);
                                last.width = px + w - last.x;
                            }
                            _ => self.page.pieces.push(Piece { x: px, y: piece_y, width: w, height: h, text, font, role, node, color, underline, strike }),
                        }
                    }
                    Item::Atom { height: h, marks, end, .. } => self.shift(marks, end, left, top + height - h),
                    Item::Break { .. } | Item::Gap(_) => {}
                }
            }
            top += height;
        }
        top - y
    }

    /// Flexbox: items in a row (wrapping into more rows), or a column.
    fn flex(&mut self, node: NodeId, style: &Style, x: f32, y: f32, width: f32) -> f32 {
        let b = &style.boxes;
        let items: Vec<NodeId> = self
            .tree
            .children(node)
            .iter()
            .copied()
            .filter(|&c| !self.hidden(c) && self.style(c).is_none_or(|s| !s.boxes.out_of_flow))
            .filter(|&c| match &self.tree.nodes[c].data {
                Data::Text(t) => !t.trim().is_empty(),
                _ => true,
            })
            .collect();
        if !b.row {
            // A column: each item a block, with the gap between.
            let mut cursor = y;
            for (i, &item) in items.iter().enumerate() {
                if i > 0 {
                    cursor += b.gap.0;
                }
                cursor += self.flex_item(item, x, cursor, width, None, b.cross);
            }
            return cursor - y;
        }
        // Each item's size before growing or shrinking, and its least.
        let sizes: Vec<(f32, f32, f32, f32, f32)> = items
            .iter()
            .map(|&item| {
                let (least, most) = self.measure(item);
                let Some(s) = self.style(item) else { return (most, least, 0.0, 1.0, 0.0) };
                let edges = self.edges(s, width);
                let margins = edges.margin[1] + edges.margin[3];
                let basis = Self::border_width(s, &edges, s.boxes.basis, width)
                    .or_else(|| Self::border_width(s, &edges, s.boxes.width, width))
                    .unwrap_or((most - margins).max(0.0));
                let basis = match Self::border_width(s, &edges, s.boxes.max_width, width) {
                    Some(m) => basis.min(m),
                    None => basis,
                };
                let floor = Self::border_width(s, &edges, s.boxes.min_width, width).unwrap_or((least - margins).max(0.0).min(basis));
                (basis, floor, s.boxes.grow, s.boxes.shrink, margins)
            })
            .collect();
        // Rows of items.
        let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
        let mut used = 0.0;
        for (i, &(basis, _, _, _, margins)) in sizes.iter().enumerate() {
            let row = rows.last_mut().expect("a row");
            let gap = if row.is_empty() { 0.0 } else { b.gap.1 };
            if b.wrap && !row.is_empty() && used + gap + basis + margins > width {
                rows.push(vec![i]);
                used = basis + margins;
                continue;
            }
            row.push(i);
            used += gap + basis + margins;
        }
        let mut cursor = y;
        for (r, row) in rows.iter().enumerate() {
            if r > 0 {
                cursor += b.gap.0;
            }
            let gaps = b.gap.1 * row.len().saturating_sub(1) as f32;
            let mut widths: Vec<f32> = row.iter().map(|&i| sizes[i].0).collect();
            let total: f32 = row.iter().map(|&i| sizes[i].0 + sizes[i].4).sum::<f32>() + gaps;
            let mut free = width - total;
            let grow: f32 = row.iter().map(|&i| sizes[i].2).sum();
            if free > 0.0 && grow > 0.0 {
                for (k, &i) in row.iter().enumerate() {
                    widths[k] += free * sizes[i].2 / grow;
                }
                free = 0.0;
            } else if free < 0.0 {
                let weight: f32 = row.iter().zip(&widths).map(|(&i, w)| sizes[i].3 * w).sum();
                if weight > 0.0 {
                    let over = -free;
                    for (k, &i) in row.iter().enumerate() {
                        let cut = over * sizes[i].3 * widths[k] / weight;
                        widths[k] = (widths[k] - cut).max(sizes[i].1);
                    }
                }
                free = (width - widths.iter().zip(row).map(|(w, &i)| w + sizes[i].4).sum::<f32>() - gaps).max(0.0);
            }
            let n = row.len() as f32;
            let (start, between) = match b.justify {
                Justify::Start => (0.0, 0.0),
                Justify::Center => (free / 2.0, 0.0),
                Justify::End => (free, 0.0),
                Justify::Between if n > 1.0 => (0.0, free / (n - 1.0)),
                Justify::Between => (0.0, 0.0),
                Justify::Around => (free / n / 2.0, free / n),
                Justify::Evenly => (free / (n + 1.0), free / (n + 1.0)),
            };
            let mut left = x + start;
            let mut placed = Vec::new();
            let mut line_height = 0.0f32;
            for (k, &i) in row.iter().enumerate() {
                let item = items[i];
                let marks = self.marks();
                let height = self.flex_item(item, left, cursor, widths[k] + sizes[i].4, Some(widths[k]), Cross::Start);
                placed.push((marks, self.marks(), height));
                line_height = line_height.max(height);
                left += widths[k] + sizes[i].4 + b.gap.1 + between;
            }
            // Across: to the middle or the end of the row.
            if matches!(b.cross, Cross::Center | Cross::End) {
                for (marks, end, height) in placed {
                    let dy = if b.cross == Cross::Center { (line_height - height) / 2.0 } else { line_height - height };
                    self.shift(marks, end, 0.0, dy);
                }
            }
            cursor += line_height;
        }
        cursor - y
    }

    /// A flex item at (x, y): a box `width` wide (with its margins), or
    /// shrunk to fit and placed as `cross` says in a column. Returns its
    /// height with margins.
    fn flex_item(&mut self, item: NodeId, x: f32, y: f32, width: f32, border_width: Option<f32>, cross: Cross) -> f32 {
        if let Data::Text(_) = self.tree.nodes[item].data {
            return self.inline_run(&[item], x, y, width, Align::Start);
        }
        let Some(style) = self.style(item) else { return 0.0 };
        let edges = self.edges(style, width);
        let inner = width - edges.margin[1] - edges.margin[3];
        let (box_width, left) = match border_width {
            Some(w) => (Some(w), x + edges.margin[3]),
            None if cross != Cross::Stretch && style.boxes.width == Length::Auto => {
                let (least, most) = self.measure(item);
                let w = (most - edges.margin[1] - edges.margin[3]).min(inner).max((least - edges.margin[1] - edges.margin[3]).min(inner));
                let left = match cross {
                    Cross::Center => x + edges.margin[3] + (inner - w) / 2.0,
                    Cross::End => x + edges.margin[3] + inner - w,
                    _ => x + edges.margin[3],
                };
                (Some(w), left)
            }
            None => (None, x),
        };
        let top = y + edges.margin[0];
        let height = match box_width {
            Some(w) => self.block_box(item, left, top, w, Some(w)),
            None => self.block_box(item, left, top, width, None),
        };
        height + edges.margin[0] + edges.margin[2]
    }

    /// A grid: items in rows of columns.
    fn grid(&mut self, node: NodeId, style: &Style, x: f32, y: f32, width: f32) -> f32 {
        let b = &style.boxes;
        let (gap_row, gap_column) = b.gap;
        let tracks: Vec<f32> = match &b.columns {
            Columns::Tracks(tracks) => tracks.clone(),
            Columns::Fill(least) => {
                let n = ((width + gap_column) / (least + gap_column)).floor().max(1.0) as usize;
                vec![-1.0; n.min(24)]
            }
            Columns::None => vec![-1.0],
        };
        let fixed: f32 = tracks.iter().filter(|t| **t >= 0.0).sum();
        let shares: f32 = tracks.iter().filter(|t| **t < 0.0).map(|t| -t).sum();
        let left_over = (width - fixed - gap_column * (tracks.len().saturating_sub(1)) as f32).max(0.0);
        let widths: Vec<f32> = tracks.iter().map(|&t| if t >= 0.0 { t } else { left_over * -t / shares.max(1.0) }).collect();
        let items: Vec<NodeId> = self
            .tree
            .children(node)
            .iter()
            .copied()
            .filter(|&c| !self.hidden(c) && self.style(c).is_none_or(|s| !s.boxes.out_of_flow))
            .filter(|&c| match &self.tree.nodes[c].data {
                Data::Text(t) => !t.trim().is_empty(),
                _ => true,
            })
            .collect();
        let mut cursor = y;
        for (r, row) in items.chunks(widths.len()).enumerate() {
            if r > 0 {
                cursor += gap_row;
            }
            let mut left = x;
            let mut height = 0.0f32;
            for (k, &item) in row.iter().enumerate() {
                height = height.max(self.flex_item(item, left, cursor, widths[k], None, Cross::Stretch));
                left += widths[k] + gap_column;
            }
            cursor += height;
        }
        cursor - y
    }

    /// A table's rows, inside it or its row groups (and its caption).
    fn table_rows(&self, table: NodeId) -> (Vec<NodeId>, Vec<NodeId>) {
        let mut rows = Vec::new();
        let mut captions = Vec::new();
        for child in self.tree.element_children(table) {
            if self.hidden(child) {
                continue;
            }
            match self.tree.name(child) {
                Some("caption") => captions.push(child),
                Some("thead" | "tbody" | "tfoot") => rows.extend(self.tree.element_children(child).into_iter().filter(|&r| !self.hidden(r))),
                _ => rows.push(child),
            }
        }
        (rows, captions)
    }

    fn cells(&self, row: NodeId) -> Vec<NodeId> {
        self.tree.element_children(row).into_iter().filter(|&c| !self.hidden(c)).collect()
    }

    fn span(&self, cell: NodeId) -> usize {
        self.tree.attribute(cell, "colspan").and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, 50)
    }

    /// Column widths for these rows, as their contents need in `width`:
    /// shrunk toward their least if they don't fit, and (if `fill`)
    /// stretched to fill it.
    fn column_widths(&mut self, rows: &[NodeId], width: f32, fill: bool) -> Vec<f32> {
        let mut most: Vec<f32> = Vec::new();
        let mut least: Vec<f32> = Vec::new();
        for &row in rows {
            let mut column = 0;
            for cell in self.cells(row) {
                let span = self.span(cell);
                let (l, m) = self.measure(cell);
                if most.len() < column + span {
                    most.resize(column + span, 0.0);
                    least.resize(column + span, 0.0);
                }
                for k in column..column + span {
                    most[k] = most[k].max(m / span as f32);
                    least[k] = least[k].max(l / span as f32);
                }
                column += span;
            }
        }
        if most.is_empty() {
            return most;
        }
        let spacing = 2.0 * (most.len() + 1) as f32;
        let room = (width - spacing).max(0.0);
        let total: f32 = most.iter().sum();
        if total <= room {
            if fill && total > 0.0 {
                return most.iter().map(|m| m * room / total).collect();
            }
            return most;
        }
        // Shrink toward each column's least, in proportion.
        let floor: f32 = least.iter().sum();
        if floor >= room {
            return least.iter().map(|l| l * room / floor.max(1.0)).collect();
        }
        most.iter().zip(&least).map(|(m, l)| l + (m - l) * (room - floor) / (total - floor).max(1.0)).collect()
    }

    fn table(&mut self, node: NodeId, x: f32, y: f32, width: f32) -> f32 {
        let (rows, captions) = self.table_rows(node);
        let mut cursor = y;
        for caption in captions {
            cursor += self.block_box(caption, x, cursor, width, None);
        }
        let widths = self.column_widths(&rows, width, true);
        for row in rows {
            let cells = self.cells(row);
            let row_style = self.style(row);
            let behind = self.page.decorations.len();
            let height = self.row(&cells, x, cursor + 2.0, width, &widths, 2.0);
            if let Some(style) = row_style
                && let Some(color) = style.background
            {
                let used: f32 = widths.iter().sum::<f32>() + 2.0 * (widths.len() + 1) as f32;
                self.page.decorations.insert(behind, Decoration::Fill { x: x.round() as i32, y: cursor.round() as i32, width: used.round() as i32, height: (height + 2.0).round() as i32, color, radius: 0 });
            }
            cursor += height + 2.0;
        }
        cursor + 2.0 - y
    }

    /// A table row's cells, side by side in the columns. Returns its
    /// height.
    fn row(&mut self, cells: &[NodeId], x: f32, y: f32, _width: f32, widths: &[f32], spacing: f32) -> f32 {
        let mut left = x + spacing;
        let mut column = 0;
        let mut height = 0.0f32;
        for &cell in cells {
            let span = self.span(cell).min(widths.len().saturating_sub(column)).max(1);
            let w: f32 = widths.get(column..column + span).map_or(0.0, |w| w.iter().sum::<f32>() + spacing * (span - 1) as f32);
            if w <= 0.0 {
                break;
            }
            height = height.max(self.block_box(cell, left, y, w, Some(w)));
            left += w + spacing;
            column += span;
        }
        height
    }

    /// The least and most width a box's margin box needs: its longest word
    /// (or widest picture), and everything on one line.
    fn measure(&mut self, node: NodeId) -> (f32, f32) {
        if let Some(&known) = self.measured.get(&node) {
            return known;
        }
        if self.depth >= MAX_DEPTH {
            return (0.0, 0.0);
        }
        self.depth += 1;
        let result = self.measure_inner(node);
        self.depth -= 1;
        self.measured.insert(node, result);
        result
    }

    fn measure_inner(&mut self, node: NodeId) -> (f32, f32) {
        if self.hidden(node) {
            return (0.0, 0.0);
        }
        if let Data::Text(text) = &self.tree.nodes[node].data {
            let Some(style) = self.tree.parent(node).and_then(|p| self.style(p)) else { return (0.0, 0.0) };
            let face = Self::text_font(style).face();
            let space = face.width(" ") as f32;
            let mut least = 0.0f32;
            let mut most = 0.0f32;
            for word in text.split_whitespace() {
                let w = face.width(word) as f32;
                least = least.max(w);
                most += w + space;
            }
            return (least, (most - space).max(0.0));
        }
        let Some(style) = self.style(node) else { return (0.0, 0.0) };
        let name = self.tree.name(node).unwrap_or("");
        let edges = self.edges(style, 0.0);
        let outside = edges.horizontal() + edges.margin[1] + edges.margin[3];
        if let Some(w) = Self::border_width(style, &edges, style.boxes.width, 0.0).filter(|_| matches!(style.boxes.width, Length::Px(_))) {
            return (w + edges.margin[1] + edges.margin[3], w + edges.margin[1] + edges.margin[3]);
        }
        if let Some(&index) = self.images.get(&node) {
            let w = match (self.shown)(index) {
                Shown::Loaded(w, _) => w as f32,
                _ => self.document.images[index].width.map_or(0.0, |w| w as f32),
            };
            return (w, w);
        }
        if let Some(&index) = self.fields.get(&node) {
            let field = &self.document.fields[index];
            let w = match field.control {
                Control::Submit | Control::Button => Font::Bold.face().width(layout::button_label(field)) as f32 + 36.0,
                Control::Text { .. } => 220.0,
                _ => 0.0,
            };
            return (w, w);
        }
        let _ = name;
        let children: Vec<NodeId> = self.tree.children(node).to_vec();
        let (mut least, mut most) = (0.0f32, 0.0f32);
        match style.boxes.kind {
            Kind::Flex | Kind::InlineFlex if style.boxes.row => {
                let mut count = 0usize;
                for &child in &children {
                    let (l, m) = self.measure(child);
                    if l > 0.0 || m > 0.0 {
                        count += 1;
                    }
                    least = if style.boxes.wrap { least.max(l) } else { least + l };
                    most += m;
                }
                most += style.boxes.gap.1 * count.saturating_sub(1) as f32;
            }
            Kind::Grid => {
                let columns = match &style.boxes.columns {
                    Columns::Tracks(t) => t.len().max(1),
                    _ => 1,
                };
                for &child in &children {
                    let (l, m) = self.measure(child);
                    least = least.max(l);
                    most = most.max(m);
                }
                most = most * columns as f32 + style.boxes.gap.1 * (columns - 1) as f32;
            }
            Kind::Table => {
                let (rows, _) = self.table_rows(node);
                let widths = self.column_widths(&rows, f32::MAX, false);
                most = widths.iter().sum::<f32>() + 2.0 * (widths.len() + 1) as f32;
                least = most.min(widths.iter().copied().fold(0.0, f32::max) * 2.0);
            }
            _ => {
                // Lines of inline things side by side; blocks one above
                // another.
                let mut line = 0.0f32;
                for &child in &children {
                    let (l, m) = self.measure(child);
                    least = least.max(l);
                    if self.block_level(child) {
                        most = most.max(line).max(m);
                        line = 0.0;
                    } else {
                        line += m;
                    }
                }
                most = most.max(line);
            }
        }
        if let Some(cap) = Self::border_width(style, &edges, style.boxes.max_width, 0.0).filter(|_| matches!(style.boxes.max_width, Length::Px(_))) {
            most = most.min(cap);
            least = least.min(cap);
        }
        (least + outside, most + outside)
    }
}

/// Whether a box laid out at the origin must move by its own margins.
fn margin_shift(edges: &Edges) -> bool {
    edges.margin[0] != 0.0 || edges.margin[3] != 0.0
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::{self, Env};
    use crate::dom;
    use crate::html;

    fn laid_out(html_text: &str, width: i32) -> (Tree, Page) {
        let tree = dom::parse(html_text);
        let styles = css::compute(&tree, &[], &Env { width: width as f32, height: 700.0, dark: false });
        let document = html::document_whole(&tree, &styles);
        let page = layout(&tree, &styles, &document, width, &|_| Shown::Waiting);
        (tree, page)
    }

    fn exact<'a>(page: &'a Page, text: &str) -> &'a Piece {
        page.pieces.iter().find(|p| p.text == text).unwrap_or_else(|| panic!("no piece {text:?}"))
    }

    fn piece<'a>(page: &'a Page, text: &str) -> &'a Piece {
        page.pieces.iter().find(|p| p.text.contains(text)).unwrap_or_else(|| panic!("no piece with {text:?}: {:?}", page.pieces.iter().map(|p| &p.text).collect::<Vec<_>>()))
    }

    #[test]
    fn blocks_and_margins() {
        let (_, page) = laid_out("<style>body{margin:0} .box{width:400px;margin:0 auto;padding:10px;background:#eee;border:2px solid red}</style><div class=box>Centred</div><p>After</p>", 1000);
        let centred = piece(&page, "Centred");
        // 400 wide plus padding and borders, in the middle of 1000.
        assert_eq!(centred.x, (1000 - 424) / 2 + 12);
        let fill = page.decorations.iter().find_map(|d| match d {
            Decoration::Fill { width, color: 0xEEEEEE, x, .. } => Some((*x, *width)),
            _ => None,
        });
        assert_eq!(fill, Some(((1000 - 424) / 2, 424)));
        assert!(piece(&page, "After").y > centred.y);
    }

    #[test]
    fn flex_rows_wrap_and_grow() {
        let (_, page) = laid_out(
            "<style>body{margin:0} .row{display:flex;gap:10px} .row div{width:100px} .grow{flex:1} .wrap{display:flex;flex-wrap:wrap;width:250px} .wrap div{width:100px}</style>\
             <div class=row><div>One</div><div>Two</div><div class=grow>Three</div></div>\
             <div class=wrap><div>Aa</div><div>Bb</div><div>Cc</div></div>",
            800,
        );
        let (one, two, three) = (piece(&page, "One"), piece(&page, "Two"), piece(&page, "Three"));
        assert_eq!((one.y, two.y), (three.y, three.y), "side by side");
        assert_eq!((one.x, two.x, three.x), (0, 110, 220));
        // The third of three 100-pixel boxes doesn't fit in 250: next row.
        let (a, b, c) = (piece(&page, "Aa"), piece(&page, "Bb"), piece(&page, "Cc"));
        assert_eq!(a.y, b.y);
        assert!(c.y > a.y && c.x == a.x);
    }

    #[test]
    fn flex_centring_and_spacing() {
        let (_, page) = laid_out(
            "<style>body{margin:0} nav{display:flex;justify-content:space-between;align-items:center;height:60px} \
             .tall{height:50px;width:50px}</style><nav><span>Logo</span><div class=tall></div><a href=/x>Menu</a></nav>",
            600,
        );
        let (logo, menu) = (piece(&page, "Logo"), piece(&page, "Menu"));
        assert_eq!(logo.x, 0);
        assert_eq!(menu.x + menu.width, 600, "pushed to the end");
        assert!(logo.y > 0, "centred across the row");
        assert!(matches!(menu.role, Role::Link(0)));
    }

    #[test]
    fn grids_and_tables() {
        let (_, page) = laid_out(
            "<style>body{margin:0} .g{display:grid;grid-template-columns:repeat(3,1fr);gap:10px}</style>\
             <div class=g><div>G1</div><div>G2</div><div>G3</div><div>G4</div></div>\
             <table><tr><td>Name</td><td>Value</td></tr><tr><td>A longer name</td><td>1</td></tr></table>",
            620,
        );
        let (g1, g2, g3, g4) = (piece(&page, "G1"), piece(&page, "G2"), piece(&page, "G3"), piece(&page, "G4"));
        assert_eq!((g1.y, g2.y), (g3.y, g3.y));
        assert_eq!((g1.x, g2.x, g3.x), (0, 210, 420));
        assert!(g4.y > g1.y && g4.x == 0);
        let (name, value, longer, one) = (piece(&page, "Name"), piece(&page, "Value"), piece(&page, "longer"), exact(&page, "1"));
        assert_eq!(name.y, value.y);
        assert_eq!(value.x, one.x, "a column lines up");
        assert!(value.x > longer.x + longer.width - 2, "after the longest in the first column");
    }

    #[test]
    fn inline_boxes_lists_and_hidden() {
        let (_, page) = laid_out(
            "<style>body{margin:0} .b{display:inline-block;padding:4px 8px;background:#ddd} .gone{display:none}</style>\
             <p><span class=b>Tag</span> <span class=b>Two</span> words <span class=gone>hidden</span></p><ul><li>Item</li></ul><ol><li>A</li><li>B</li></ol>",
            600,
        );
        let (tag, two, words) = (piece(&page, "Tag"), piece(&page, "Two"), piece(&page, "words"));
        assert_eq!(tag.y, two.y);
        assert!(two.x > tag.x + tag.width && words.x > two.x);
        assert!(!page.pieces.iter().any(|p| p.text.contains("hidden")));
        let bullet = piece(&page, "•");
        assert!(bullet.x < piece(&page, "Item").x);
        assert_eq!(exact(&page, "2.").x + 8 + exact(&page, "2.").width, exact(&page, "B").x);
    }
}
