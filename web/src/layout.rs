//! Laying a [`Document`] out in lines: each block's words placed one after
//! another, a new line when the next won't fit, in the faces the desktop
//! draws with. The result says where every piece of text goes, so drawing
//! it is easy, and so is finding which link is under the pointer.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use genesis_fonts::{self as fonts, Face};

use crate::css::Align;
use crate::html::{Control, Document, Kind};
use crate::measure::FontSpec;

/// Which face a piece is drawn in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Font {
    Body,
    Bold,
    Small,
    Subtitle,
    Title,
    /// 14 pixels.
    Ui,
}

impl Font {
    pub fn face(self) -> &'static Face {
        match self {
            Font::Body => &fonts::BODY,
            Font::Bold => &fonts::BODY_STRONG,
            Font::Small => &fonts::CAPTION,
            Font::Subtitle => &fonts::SUBTITLE,
            Font::Title => &fonts::TITLE,
            Font::Ui => &fonts::UI,
        }
    }

    /// The face nearest a font CSS asks for: 13, 14 and 15 pixels, 15
    /// bold, 20 bold and 30 bold.
    pub fn nearest(spec: &FontSpec) -> Font {
        match spec.size {
            size if size >= 25.0 => Font::Title,
            size if size >= 18.5 => Font::Subtitle,
            size if size < 13.5 => Font::Small,
            size if size < 14.5 && !spec.bold() => Font::Ui,
            _ if spec.bold() => Font::Bold,
            _ => Font::Body,
        }
    }

    /// The font CSS would ask for to get this face.
    pub fn spec(self) -> FontSpec {
        let (size, weight) = match self {
            Font::Body => (15.0, 400),
            Font::Bold => (15.0, 700),
            Font::Small => (13.0, 400),
            Font::Subtitle => (20.0, 700),
            Font::Title => (30.0, 700),
            Font::Ui => (14.0, 400),
        };
        FontSpec { size, weight, ..FontSpec::default() }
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
    /// The font the page asked for (size, weight, italic), which `font`
    /// is the nearest face to.
    pub spec: FontSpec,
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
    /// sheets, with its corners rounded by `radius`, and how opaque it is
    /// (255: wholly; less is blended over what's behind).
    Fill { x: i32, y: i32, width: i32, height: i32, color: u32, radius: i32, alpha: u8 },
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
    /// Its element, in the page's tree.
    pub node: Option<usize>,
}

#[derive(Default)]
pub struct Page {
    pub pieces: Vec<Piece>,
    pub decorations: Vec<Decoration>,
    pub images: Vec<Placed>,
    pub fields: Vec<PlacedField>,
    /// How tall it all is.
    pub height: i32,
    /// What's drawn together, in the order it's drawn (later ones over
    /// earlier ones): each layer's decorations, then its pictures, then
    /// its text, inside its clip. Every piece, decoration, picture and
    /// field is in one.
    pub layers: Vec<Layer>,
    /// Each element's box (for scripts, and for clicks), in the order the
    /// elements were laid out.
    pub frames: Vec<Frame>,
    /// Boxes that cut off what's in them (`overflow`); and what moves
    /// things after layout: the page's scrolling (fixed and sticky boxes)
    /// and boxes that scroll.
    pub clips: Vec<ClipBox>,
    pub movers: Vec<Mover>,
    /// The page's scroll that fixed and sticky boxes are placed for.
    pub scrolled: i32,
    /// The size of the window the page was laid out for (its viewport).
    pub viewport: (i32, i32),
    /// Each element's frame (by element), and the frames in layer order
    /// (for finding them quickly). See [`Page::index_frames`].
    frame_of: alloc::collections::BTreeMap<usize, usize>,
    by_layer: Vec<usize>,
}

/// A rectangle on the page.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    pub fn intersect(&self, other: &Area) -> Area {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        Area { x, y, width: (right - x).max(0), height: (bottom - y).max(0) }
    }
}

/// Part of the page drawn together: the pieces, decorations, pictures and
/// fields in these ranges of the page's lists.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Layer {
    pub pieces: Range<usize>,
    pub decorations: Range<usize>,
    pub images: Range<usize>,
    pub fields: Range<usize>,
    /// Only what's inside this is drawn, and takes clicks.
    pub clip: Option<Area>,
    /// The innermost box cutting it off, and what moves it.
    pub clip_box: Option<usize>,
    pub mover: Option<usize>,
}

/// An element's box, where it is now (its border box, in CSS pixels).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Frame {
    pub node: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Its borders' widths: top, right, bottom, left; and its padding.
    pub border: [f32; 4],
    pub padding: [f32; 4],
    /// How big what's inside its padding box is, laid out (at least the
    /// padding box: `scrollWidth` and `scrollHeight`).
    pub content: (f32, f32),
    /// The layer it's drawn in (for clicks), and what moves it. (Indexes
    /// are 32 bits: a page has a frame for each element.)
    pub layer: u32,
    pub mover: Option<u32>,
    /// If it scrolls what's in it: that mover.
    pub scroller: Option<u32>,
    /// The link it's in (or is), if any.
    pub link: Option<u32>,
    /// It's an inline element's (its lines' boxes, put together).
    pub inline: bool,
}

/// A box that cuts off what's in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipBox {
    /// Its padding box, where it is now.
    pub area: Area,
    pub parent: Option<usize>,
    pub mover: Option<usize>,
}

/// What moves part of the page after it's laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mover {
    pub parent: Option<usize>,
    pub kind: Moving,
    /// How far it's moved what's in it so far.
    pub moved: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Moving {
    /// `position: fixed`: stays in the window as the page scrolls.
    Fixed,
    /// A box that scrolls (`overflow`): its element, the clip box it
    /// scrolls in, how big what's in it is, and whether the wheel scrolls
    /// it (not for `overflow: hidden`, which only scripts scroll).
    Scroll { node: usize, clip: usize, content: (i32, i32), wheel: bool },
    /// `position: sticky`: its box as laid out (moved by what it's in, not
    /// by itself), the box it must stay in, and how far from the top and
    /// bottom of what scrolls it it keeps (if set).
    Sticky { area: Area, within: Area, top: Option<i32>, bottom: Option<i32> },
}

impl Page {
    /// A layer of everything, for pages laid out without any.
    pub fn one_layer(&mut self) {
        self.layers = vec![Layer {
            pieces: 0..self.pieces.len(),
            decorations: 0..self.decorations.len(),
            images: 0..self.images.len(),
            fields: 0..self.fields.len(),
            clip: None,
            clip_box: None,
            mover: None,
        }];
    }

    /// Whether mover chain `inner` reaches `outer`.
    fn within(&self, mut inner: Option<usize>, outer: usize) -> bool {
        let mut steps = 0;
        while let Some(m) = inner {
            if m == outer {
                return true;
            }
            inner = self.movers.get(m).and_then(|m| m.parent);
            steps += 1;
            if steps > 64 {
                break;
            }
        }
        false
    }

    /// Moves everything mover `index` moves by (dx, dy).
    fn apply(&mut self, index: usize, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        self.movers[index].moved.0 += dx;
        self.movers[index].moved.1 += dy;
        for l in 0..self.layers.len() {
            if !self.within(self.layers[l].mover, index) {
                continue;
            }
            let layer = self.layers[l].clone();
            for piece in &mut self.pieces[layer.pieces] {
                piece.x += dx;
                piece.y += dy;
            }
            for image in &mut self.images[layer.images] {
                image.x += dx;
                image.y += dy;
            }
            for field in &mut self.fields[layer.fields] {
                field.x += dx;
                field.y += dy;
            }
            for decoration in &mut self.decorations[layer.decorations] {
                decoration.shift(dx, dy);
            }
        }
        for f in 0..self.frames.len() {
            if self.within(self.frames[f].mover.map(|m| m as usize), index) {
                self.frames[f].x += dx as f32;
                self.frames[f].y += dy as f32;
            }
        }
        for c in 0..self.clips.len() {
            if self.within(self.clips[c].mover, index) {
                self.clips[c].area.x += dx;
                self.clips[c].area.y += dy;
            }
        }
        for m in 0..self.movers.len() {
            if m != index
                && self.within(self.movers[m].parent, index)
                && let Moving::Sticky { area, within, .. } = &mut self.movers[m].kind
            {
                area.x += dx;
                area.y += dy;
                within.x += dx;
                within.y += dy;
            }
        }
        self.update_clips();
    }

    /// Works out each layer's clip again, from the boxes cutting it off.
    pub fn update_clips(&mut self) {
        for l in 0..self.layers.len() {
            let mut clip: Option<Area> = None;
            let mut next = self.layers[l].clip_box;
            let mut steps = 0;
            while let Some(c) = next {
                let area = self.clips[c].area;
                clip = Some(match clip {
                    Some(inner) => inner.intersect(&area),
                    None => area,
                });
                next = self.clips[c].parent;
                steps += 1;
                if steps > 64 {
                    break;
                }
            }
            self.layers[l].clip = clip;
        }
    }

    /// Places fixed and sticky boxes for the page scrolled `scroll` pixels
    /// down. (Call it before drawing, and before finding what's clicked.)
    pub fn set_scroll(&mut self, scroll: i32) {
        self.scrolled = scroll;
        for m in 0..self.movers.len() {
            let wanted = match self.movers[m].kind {
                Moving::Fixed => (0, scroll),
                Moving::Sticky { area, within, top, bottom } => {
                    // Kept in the window (or the box scrolling it), but
                    // never out of the box it's in.
                    let view = match self.scrolling_box(self.movers[m].parent) {
                        Some(clip) => self.clips[clip].area,
                        None => Area { x: 0, y: scroll, width: self.viewport.0, height: self.viewport.1 },
                    };
                    let mut dy = 0;
                    if let Some(top) = top {
                        let room = (within.y + within.height - (area.y + area.height)).max(0);
                        dy = (view.y + top - area.y).clamp(0, room);
                    }
                    if let Some(bottom) = bottom
                        && dy == 0
                    {
                        let room = (within.y - area.y).min(0);
                        dy = (view.y + view.height - bottom - (area.y + area.height)).clamp(room, 0);
                    }
                    (0, dy)
                }
                Moving::Scroll { .. } => continue,
            };
            let moved = self.movers[m].moved;
            self.apply(m, wanted.0 - moved.0, wanted.1 - moved.1);
        }
    }

    /// The clip box of the innermost scrolling box a mover chain is in.
    fn scrolling_box(&self, mut mover: Option<usize>) -> Option<usize> {
        while let Some(m) = mover {
            if let Moving::Scroll { clip, .. } = self.movers[m].kind {
                return Some(clip);
            }
            mover = self.movers[m].parent;
        }
        None
    }

    /// Scrolls the box mover `index` scrolls to (x, y) from its start (kept
    /// within what's in it). Returns whether it moved.
    pub fn scroll_box_to(&mut self, index: usize, x: i32, y: i32) -> bool {
        let Some(Mover { kind: Moving::Scroll { clip, content, .. }, moved, .. }) = self.movers.get(index).copied() else { return false };
        let area = self.clips[clip].area;
        let x = x.clamp(0, (content.0 - area.width).max(0));
        let y = y.clamp(0, (content.1 - area.height).max(0));
        if (-moved.0, -moved.1) == (x, y) {
            return false;
        }
        self.apply(index, -x - moved.0, -y - moved.1);
        // Sticky boxes inside it stay where they should.
        let scroll = self.scrolled;
        self.set_scroll(scroll);
        true
    }

    /// How far the box mover `index` scrolls is scrolled.
    pub fn box_scroll(&self, index: usize) -> (i32, i32) {
        self.movers.get(index).map_or((0, 0), |m| (-m.moved.0, -m.moved.1))
    }

    /// The mover scrolling element `node`'s box, if it's a box that
    /// scrolls.
    pub fn scroller_of(&self, node: usize) -> Option<usize> {
        self.movers.iter().position(|m| matches!(m.kind, Moving::Scroll { node: n, .. } if n == node))
    }

    /// Scrolls the innermost box under (x, y) that the wheel scrolls and
    /// that can go further that way, by (dx, dy). Returns whether one did
    /// (if not, the page should scroll).
    pub fn scroll_at(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> bool {
        for l in (0..self.layers.len()).rev() {
            if self.layers[l].clip.is_some_and(|clip| !clip.contains(x, y)) {
                continue;
            }
            let mut mover = self.layers[l].mover;
            while let Some(m) = mover {
                if let Moving::Scroll { clip, wheel: true, .. } = self.movers[m].kind
                    && self.clips[clip].area.contains(x, y)
                {
                    let (sx, sy) = self.box_scroll(m);
                    if self.scroll_box_to(m, sx + dx, sy + dy) {
                        return true;
                    }
                }
                mover = self.movers[m].parent;
            }
        }
        false
    }

    /// Takes each box's scroll from the page this one replaces (laid out
    /// again, after a change), by element.
    pub fn keep_scrolls(&mut self, old: &Page) {
        for m in 0..old.movers.len() {
            if let Moving::Scroll { node, .. } = old.movers[m].kind
                && let Some(new) = self.scroller_of(node)
            {
                let (x, y) = old.box_scroll(m);
                self.scroll_box_to(new, x, y);
            }
        }
    }

    /// The layers under (x, y), topmost first.
    fn layers_at(&self, x: i32, y: i32) -> impl Iterator<Item = (usize, &Layer)> {
        self.layers.iter().enumerate().rev().filter(move |(_, layer)| layer.clip.is_none_or(|clip| clip.contains(x, y)))
    }

    /// The frame of an element, if it has a box.
    pub fn frame(&self, node: usize) -> Option<&Frame> {
        if self.frame_of.is_empty() {
            return self.frames.iter().find(|f| f.node == node);
        }
        self.frame_of.get(&node).map(|&i| &self.frames[i])
    }

    /// Indexes the frames, once they're all laid out (they may move after,
    /// but not change order).
    pub fn index_frames(&mut self) {
        self.frame_of = self.frames.iter().enumerate().rev().map(|(i, f)| (f.node, i)).collect();
        let mut order: Vec<usize> = (0..self.frames.len()).filter(|&i| self.frames[i].width > 0.0 && self.frames[i].height > 0.0).collect();
        order.sort_by_key(|&i| (self.frames[i].layer, i));
        self.by_layer = order;
    }

    /// The frames in layer `layer` (with a size), in the order their
    /// elements come.
    fn frames_in(&self, layer: usize) -> &[usize] {
        let start = self.by_layer.partition_point(|&i| (self.frames[i].layer as usize) < layer);
        let end = self.by_layer.partition_point(|&i| (self.frames[i].layer as usize) <= layer);
        &self.by_layer[start..end]
    }

    /// Where field `index` (of the page's list) is cut off, if it is.
    pub fn field_clip(&self, index: usize) -> Option<Area> {
        self.layers.iter().find(|l| l.fields.contains(&index)).and_then(|l| l.clip)
    }
}

impl Decoration {
    pub fn shift(&mut self, dx: i32, dy: i32) {
        match self {
            Decoration::Rule { x, y, .. } | Decoration::Bar { x, y, .. } | Decoration::Panel { x, y, .. } | Decoration::Fill { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
        }
    }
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
                page.pieces.push(Piece { x: left - 8 - marker_width, y, width: marker_width, height: line_height, text: marker.clone(), font: Font::Body, role: Role::Faint, node, color: None, underline: false, strike: false, spec: Font::Body.spec() });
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
                            page.pieces.push(Piece { x: left, y, width, height: line_height, text, font: Font::Small, role, node: picture.node, color: None, underline: false, strike: false, spec: Font::Small.spec() });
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
                    page.fields.push(PlacedField { field: *index, x: last.x + last.width + 8, y: last.y, width, height: FIELD_HEIGHT, node: field.node });
                    y -= before;
                    continue;
                }
                page.fields.push(PlacedField { field: *index, x: left, y, width, height: FIELD_HEIGHT, node: field.node });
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
                    page.pieces.push(Piece { x: inner, y, width, height: line_height, text: tabbed, font: Font::Body, role: Role::Code, node, color: None, underline: false, strike: false, spec: Font::Body.spec() });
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
                            spec: run_font.spec(),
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
            page.decorations.insert(fill_index, Decoration::Fill { x: left - 12, y: fill_from, width: right - left + 24, height: y - fill_from, color, radius: 0, alpha: 255 });
        }
    }
    page.height = y + 24;
    page.viewport = (width, 0);
    page.one_layer();
    page
}

/// Moves a line's pieces to the middle, or the right.
fn align(line: &mut [Piece], right: i32, align: Align) {
    let Some(end) = line.iter().map(|p| p.x + p.width).max() else { return };
    let shift = match align {
        Align::Start | Align::Justify => return,
        Align::Center => (right - end) / 2,
        Align::End => right - end,
    };
    for piece in line {
        piece.x += shift.max(0);
    }
}

/// What's at (x, y) on the page, topmost first: the field, piece of text
/// or picture there, or else the box (the innermost) in the topmost layer
/// that has one there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Field(usize),
    Piece(usize),
    Image(usize),
    Frame(usize),
}

fn inside(x: i32, y: i32, left: i32, top: i32, width: i32, height: i32) -> bool {
    (left..left + width).contains(&x) && (top..top + height).contains(&y)
}

/// What's at (x, y), topmost first (see [`Hit`]).
pub fn hit(page: &Page, x: i32, y: i32) -> Option<Hit> {
    if page.layers.is_empty() {
        // Laid out without layers: everything in one.
        if let Some(i) = page.fields.iter().position(|f| inside(x, y, f.x, f.y, f.width, f.height)) {
            return Some(Hit::Field(i));
        }
        if let Some(i) = page.pieces.iter().position(|p| inside(x, y, p.x, p.y, p.width.max(4), p.height)) {
            return Some(Hit::Piece(i));
        }
        return page.images.iter().position(|i| inside(x, y, i.x, i.y, i.width, i.height)).map(Hit::Image);
    }
    for (index, layer) in page.layers_at(x, y) {
        if let Some(i) = layer.fields.clone().rev().find(|&i| {
            let f = &page.fields[i];
            inside(x, y, f.x, f.y, f.width, f.height)
        }) {
            return Some(Hit::Field(i));
        }
        if let Some(i) = layer.pieces.clone().rev().find(|&i| {
            let p = &page.pieces[i];
            inside(x, y, p.x, p.y, p.width.max(4), p.height)
        }) {
            return Some(Hit::Piece(i));
        }
        if let Some(i) = layer.images.clone().rev().find(|&i| {
            let p = &page.images[i];
            inside(x, y, p.x, p.y, p.width, p.height)
        }) {
            return Some(Hit::Image(i));
        }
        let (fx, fy) = (x as f32, y as f32);
        let inside_frame = |f: &Frame| fx >= f.x && fx < f.x + f.width && fy >= f.y && fy < f.y + f.height;
        let found = if page.by_layer.is_empty() {
            page.frames.iter().rposition(|f| f.layer as usize == index && inside_frame(f))
        } else {
            page.frames_in(index).iter().rev().copied().find(|&i| inside_frame(&page.frames[i]))
        };
        if let Some(i) = found {
            return Some(Hit::Frame(i));
        }
    }
    None
}

/// The form field (box or button) at (x, y) on the page, if any (and
/// nothing's drawn over it).
pub fn field_at(page: &Page, x: i32, y: i32) -> Option<usize> {
    match hit(page, x, y) {
        Some(Hit::Field(i)) => Some(page.fields[i].field),
        _ => None,
    }
}

/// The element at (x, y) on the page, if any: some text's, a picture's,
/// a field's, or the box's there.
pub fn node_at(page: &Page, x: i32, y: i32) -> Option<usize> {
    match hit(page, x, y)? {
        Hit::Piece(i) => page.pieces[i].node,
        Hit::Image(i) => page.images[i].node,
        Hit::Frame(i) => Some(page.frames[i].node),
        Hit::Field(i) => page.fields[i].node,
    }
}

/// The link at (x, y) on the page, if any: on some text, a picture, or a
/// link's box.
pub fn link_at(page: &Page, x: i32, y: i32) -> Option<usize> {
    match hit(page, x, y)? {
        Hit::Piece(i) => match page.pieces[i].role {
            Role::Link(link) => Some(link),
            _ => page.frames.iter().rev().find(|f| f.link.is_some() && f.contains(x, y)).and_then(|f| f.link.map(|l| l as usize)),
        },
        Hit::Image(i) => page.images[i].link,
        Hit::Frame(i) => {
            let layer = page.frames[i].layer;
            page.frames.iter().rev().find(|f| f.layer == layer && f.link.is_some() && f.contains(x, y)).and_then(|f| f.link.map(|l| l as usize))
        }
        Hit::Field(_) => None,
    }
}

impl Frame {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let (x, y) = (x as f32, y as f32);
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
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
