//! Laying a page out as boxes, as browsers do for pages with style sheets
//! (CSS's visual formatting model): each element a box, with its margins,
//! padding, borders and background.
//!
//! - Blocks go down the page, their vertical margins collapsing (between
//!   siblings, through a parent with no border or padding, and through
//!   empty boxes), as in Chrome.
//! - Text and inline boxes go in lines ([`inline`]), which wrap (or not,
//!   as `white-space` says), align, and are as tall as `line-height` and
//!   what's in them (lined up on their baseline, or as `vertical-align`
//!   says); lines are shortened beside floats.
//! - Floats go left or right, and what comes after flows around them;
//!   `clear` goes below them. Boxes that start a new block formatting
//!   context (`overflow`, `display: flow-root`, inline-blocks, flex items,
//!   cells) keep their floats in, and keep clear of those outside.
//! - Positioned boxes: `relative` (moved from where they'd be), `absolute`
//!   (placed in their containing block: the nearest positioned box),
//!   `fixed` (in the window, staying as the page scrolls) and `sticky`
//!   (staying in view while their box is); with `z-index`, stacking
//!   contexts and CSS's paint order.
//! - `overflow`: what doesn't fit is cut off, and boxes with `auto` or
//!   `scroll` scroll (the [`Page`]'s movers do that after layout).
//! - Flexbox, grids and tables ([`flex`]); inline-blocks; pictures and
//!   fields at their CSS sizes (`object-fit`, `aspect-ratio`);
//!   `::before` and `::after`; transforms that move and scale.
//!
//! Text is measured through [`Measure`], so a font engine can plug in.
//! The result is a [`Page`]: pieces of text, pictures, fields and
//! decorations, drawn in layers in paint order, and every element's box
//! for scripts ([`Frame`]).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::css::{Align, Fit, Kind, Length, Overflow, Position, Side, Style, Styles};
use crate::dom::{DOCUMENT, Data, NodeId, PseudoElement, Tree};
use crate::html::{Control, Document};
use crate::layout::{self, Area, ClipBox, Decoration, FIELD_HEIGHT, Font, Frame, Layer, Mover, Moving, Page, Piece, Placed, PlacedField, Role, Shown};
use crate::measure::{Bitmap, FontSpec, Measure};

mod flex;
mod inline;
#[cfg(test)]
mod tests;

/// Rounding for `f32` (the core library, without the standard one, has
/// none).
#[cfg_attr(test, allow(dead_code))]
pub(crate) trait Whole {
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
const MAX_DEPTH: usize = 110;

/// Lays a page out as boxes, `width` pixels wide (the window's height is
/// the one its styles were worked out for). `document` is the page read
/// whole ([`crate::html::document_whole`]), for its links, pictures and
/// fields; `shown` says how far each picture has got. Text is measured in
/// Genesis's own faces.
pub fn layout(tree: &Tree, styles: &Styles, document: &Document, width: i32, shown: &dyn Fn(usize) -> Shown) -> Page {
    layout_with(tree, styles, document, width as f32, &Bitmap, shown)
}

/// [`layout`], with text measured by `measure`.
/// A button the page styled itself (a background or border of its own,
/// drawn with its boxes): only its words are drawn on that, and it's as
/// big as they are, as in Chrome. Others look like Genesis's buttons.
pub fn page_styled_button(style: &Style) -> bool {
    style.background.is_some() || style.boxes.border.iter().any(|&b| b > 0.0)
}

pub fn layout_with(tree: &Tree, styles: &Styles, document: &Document, width: f32, measure: &dyn Measure, shown: &dyn Fn(usize) -> Shown) -> Page {
    // (Words are measured once each, however often layout asks.)
    let remembered = crate::measure::Remembered::new(measure);
    let mut engine = Engine::new(tree, styles, document, &remembered, shown, width);
    engine.run();
    engine.finish()
}

/// A node, or a part of an element (its `::before` or `::after`, or the
/// text in one), which have ids past the tree's.
type Id = usize;

/// What's inside a box ([`Engine::kids`]): the tree's own list of its
/// children, or one made for it.
enum Kids<'a> {
    Tree(&'a [Id]),
    Made(Vec<Id>),
}

impl core::ops::Deref for Kids<'_> {
    type Target = [Id];
    fn deref(&self) -> &[Id] {
        match self {
            Kids::Tree(list) => list,
            Kids::Made(list) => list,
        }
    }
}

impl<'a> IntoIterator for Kids<'a> {
    type Item = Id;
    type IntoIter = KidsIter<'a>;
    fn into_iter(self) -> KidsIter<'a> {
        match self {
            Kids::Tree(list) => KidsIter::Tree(list.iter()),
            Kids::Made(list) => KidsIter::Made(list.into_iter()),
        }
    }
}

enum KidsIter<'a> {
    Tree(core::slice::Iter<'a, Id>),
    Made(alloc::vec::IntoIter<Id>),
}

impl Iterator for KidsIter<'_> {
    type Item = Id;
    fn next(&mut self) -> Option<Id> {
        match self {
            KidsIter::Tree(list) => list.next().copied(),
            KidsIter::Made(list) => list.next(),
        }
    }
}

/// Which entry of one of the document's lists (its links, pictures or
/// fields) each node is: by node, `u32::MAX` for none (no list at all if
/// the document has none).
struct NodeIndex(Vec<u32>);

impl NodeIndex {
    fn new(nodes: usize, entries: impl Iterator<Item = (NodeId, usize)>) -> NodeIndex {
        let mut of = Vec::new();
        for (node, index) in entries {
            if node < nodes {
                if of.is_empty() {
                    of = vec![u32::MAX; nodes];
                }
                of[node] = index as u32;
            }
        }
        NodeIndex(of)
    }

    fn get(&self, id: &Id) -> Option<usize> {
        self.0.get(*id).filter(|&&i| i != u32::MAX).map(|&i| i as usize)
    }

    fn contains_key(&self, id: &Id) -> bool {
        self.get(id).is_some()
    }
}

/// What's worked out once for a node or part, by id: in a list for the
/// tree's nodes (made when first needed), in a map for parts.
struct Memo<T: Copy> {
    nodes: usize,
    dense: Vec<Option<T>>,
    parts: BTreeMap<Id, T>,
}

impl<T: Copy> Memo<T> {
    fn new(nodes: usize) -> Memo<T> {
        Memo { nodes, dense: Vec::new(), parts: BTreeMap::new() }
    }

    fn get(&self, id: &Id) -> Option<&T> {
        if *id < self.nodes { self.dense.get(*id).and_then(Option::as_ref) } else { self.parts.get(id) }
    }

    fn insert(&mut self, id: Id, value: T) {
        if id < self.nodes {
            if self.dense.is_empty() {
                self.dense = vec![None; self.nodes];
            }
            self.dense[id] = Some(value);
        } else {
            self.parts.insert(id, value);
        }
    }
}

/// Where the page's lists were, to move or measure what was added to them
/// since.
#[derive(Clone, Copy, Debug, Default)]
struct Marks {
    pieces: usize,
    decorations: usize,
    images: usize,
    fields: usize,
    frames: usize,
    clips: usize,
    movers: usize,
    floats: usize,
    anchors: usize,
}

/// A box's edges, in pixels: margins (and which are auto), padding and
/// borders; each top, right, bottom, left.
#[derive(Clone, Copy, Debug, Default)]
struct Edges {
    margin: [f32; 4],
    auto: [bool; 4],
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

    fn margins(&self) -> f32 {
        self.margin[1] + self.margin[3]
    }
}

/// Collapsing margins: the largest positive and the most negative.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Strut {
    positive: f32,
    negative: f32,
}

impl Strut {
    fn of(margin: f32) -> Strut {
        Strut::default().with(margin)
    }

    fn with(self, margin: f32) -> Strut {
        Strut { positive: self.positive.max(margin), negative: self.negative.min(margin) }
    }

    fn join(self, other: Strut) -> Strut {
        Strut { positive: self.positive.max(other.positive), negative: self.negative.min(other.negative) }
    }

    fn value(self) -> f32 {
        self.positive + self.negative
    }
}

/// A float, placed: its margin box.
#[derive(Clone, Copy, Debug)]
struct Float {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    side: Side,
}

/// What a paint group is (see [`Engine::paint_order`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroupKind {
    /// The root stacking context.
    Root,
    /// A stacking context's own background and borders.
    Background,
    /// What's inside a box that cuts it off.
    Clip,
    /// A float (and what's in it).
    Float,
    /// A positioned box with `z-index: auto`.
    Positioned,
    /// A stacking context.
    Context,
}

#[derive(Clone, Copy, Debug)]
struct Group {
    parent: Option<usize>,
    kind: GroupKind,
    z: i32,
    clip: Option<usize>,
    mover: Option<usize>,
    /// Not drawn (`opacity: 0`), and how opaque (with what it's in).
    hidden: bool,
    opacity: f32,
}

/// Items that aren't drawn (`visibility: hidden`) are in this group.
const HIDDEN: u32 = u32::MAX;

/// An absolutely positioned box waiting for its containing block to be
/// laid out, and where it would have been (its static position, kept as an
/// anchor so it moves with what's around it).
#[derive(Clone, Copy, Debug)]
struct Pending {
    id: Id,
    anchor: usize,
    /// The paint group and clip it belongs in.
    group: usize,
}

/// What laying out a block-level box gives.
#[derive(Clone, Copy, Debug, Default)]
struct Laid {
    /// Its border box's height.
    height: f32,
    /// The margin below it, to collapse with what comes next (its own and
    /// its last child's, if they collapse together).
    strut: Strut,
    /// Its box is empty, and its margins collapse through it.
    through: bool,
    /// Its first and last lines' baselines (from its border box's top).
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
    /// Its own decorations (background and borders) and frame, to stretch
    /// it later (flex items, grid items, cells).
    record: Record,
}

#[derive(Clone, Copy, Debug, Default)]
struct Record {
    decorations: (usize, usize),
    frame: Option<usize>,
    clip: Option<usize>,
    /// What's inside it (to move it, as a cell's `vertical-align` does).
    inside: (Marks, Marks),
}

/// How a box is to be laid out, by what's around it.
#[derive(Clone, Copy, Debug, Default)]
struct Given {
    /// Its border box's width, if what's around it decides that.
    width: Option<f32>,
    /// Its border box's height, likewise (a stretched flex item).
    height: Option<f32>,
    /// Its top margin (and what collapses with it) was taken already.
    absorbed: bool,
    /// The height of its containing block, if known (for percentages).
    cb_height: Option<f32>,
    /// It starts a block formatting context whatever its style says.
    bfc: bool,
    /// Its paint group was started already (floats, positioned boxes).
    grouped: bool,
}

struct Engine<'a> {
    tree: &'a Tree,
    styles: &'a Styles,
    document: &'a Document,
    measure: &'a dyn Measure,
    shown: &'a dyn Fn(usize) -> Shown,
    viewport: (f32, f32),
    page: Page,
    /// Each item's paint group (and for decorations, the order of the box
    /// it's from), in step with the page's lists.
    piece_groups: Vec<u32>,
    decoration_groups: Vec<(u32, u32)>,
    image_groups: Vec<u32>,
    field_groups: Vec<u32>,
    frame_groups: Vec<u32>,
    groups: Vec<Group>,
    group: usize,
    clip: Option<usize>,
    mover: Option<usize>,
    /// Boxes in the order they were started (to paint parents' backgrounds
    /// under their children's).
    sequence: u32,
    floats: Vec<Float>,
    /// Where the current block formatting context's floats start.
    bfc: usize,
    /// Static positions of absolutely positioned boxes.
    anchors: Vec<(f32, f32)>,
    /// Absolutely positioned boxes waiting for their containing block,
    /// innermost last; and fixed ones, waiting for the end.
    pending: Vec<Vec<Pending>>,
    fixed: Vec<Pending>,
    /// Sticky boxes: their mover, element and parent.
    sticky: Vec<(usize, Id, Option<Id>)>,
    links: NodeIndex,
    images: NodeIndex,
    fields: NodeIndex,
    /// Widths measured already: least and most, by node.
    measured: Memo<(f32, f32)>,
    empty: Memo<bool>,
    /// The link being laid out inside, if any.
    link: Option<usize>,
    /// Lists of a line's items done with, to use again.
    spare_items: Vec<Vec<inline::Item<'a>>>,
    depth: usize,
    /// Where parts' ids start (past the tree's).
    parts: usize,
    root_height: f32,
}

impl<'a> Engine<'a> {
    fn new(tree: &'a Tree, styles: &'a Styles, document: &'a Document, measure: &'a dyn Measure, shown: &'a dyn Fn(usize) -> Shown, width: f32) -> Engine<'a> {
        let nodes = tree.nodes.len();
        let links = NodeIndex::new(nodes, document.link_nodes.iter().enumerate().filter_map(|(i, n)| n.map(|n| (n, i))));
        let images = NodeIndex::new(nodes, document.images.iter().enumerate().filter_map(|(i, p)| p.node.map(|n| (n, i))));
        let fields = NodeIndex::new(nodes, document.fields.iter().enumerate().filter_map(|(i, f)| f.node.map(|n| (n, i))));
        let root = Group { parent: None, kind: GroupKind::Root, z: 0, clip: None, mover: None, hidden: false, opacity: 1.0 };
        Engine {
            tree,
            styles,
            document,
            measure,
            shown,
            viewport: (width, styles.env.height),
            page: Page::default(),
            piece_groups: Vec::new(),
            decoration_groups: Vec::new(),
            image_groups: Vec::new(),
            field_groups: Vec::new(),
            frame_groups: Vec::new(),
            groups: vec![root],
            group: 0,
            clip: None,
            mover: None,
            sequence: 0,
            floats: Vec::new(),
            bfc: 0,
            anchors: Vec::new(),
            pending: Vec::new(),
            fixed: Vec::new(),
            sticky: Vec::new(),
            links,
            images,
            fields,
            measured: Memo::new(nodes),
            empty: Memo::new(nodes),
            link: None,
            spare_items: Vec::new(),
            depth: 0,
            parts: tree.nodes.len(),
            root_height: 0.0,
        }
    }

    // The tree, with ::before and ::after.

    /// The id of an element's `::before` or `::after`, or the text in it.
    fn part_id(&self, owner: NodeId, part: PseudoElement, text: bool) -> Id {
        self.parts + owner * 4 + if part == PseudoElement::After { 2 } else { 0 } + text as usize
    }

    /// For a part's id: its element, which part, and whether it's the text.
    fn part_of(&self, id: Id) -> Option<(NodeId, PseudoElement, bool)> {
        let k = id.checked_sub(self.parts)?;
        let part = if k % 4 >= 2 { PseudoElement::After } else { PseudoElement::Before };
        Some((k / 4, part, k % 2 == 1))
    }

    /// The element a node or part belongs to (what clicks on it reach).
    fn element(&self, id: Id) -> NodeId {
        match self.part_of(id) {
            Some((owner, _, _)) => owner,
            None => id,
        }
    }

    fn style(&self, id: Id) -> Option<&'a Style> {
        match self.part_of(id) {
            None => self.styles.get(id),
            Some((owner, part, false)) => self.styles.pseudo(owner, part),
            Some(_) => None,
        }
    }

    /// The text of a text node, or of a part's content.
    fn text(&self, id: Id) -> Option<&'a str> {
        match self.part_of(id) {
            None => match &self.tree.nodes.get(id)?.data {
                Data::Text(text) => Some(text),
                _ => None,
            },
            Some((owner, part, true)) => self.styles.pseudo(owner, part)?.content.as_deref(),
            Some(_) => None,
        }
    }

    fn parent(&self, id: Id) -> Option<Id> {
        match self.part_of(id) {
            None => self.tree.parent(id),
            Some((owner, _, false)) => Some(owner),
            Some((owner, part, true)) => Some(self.part_id(owner, part, false)),
        }
    }

    /// The element's name ("" for parts and text).
    fn name(&self, id: Id) -> &'a str {
        if id >= self.parts {
            return "";
        }
        self.tree.name(id).unwrap_or("")
    }

    /// What's inside a node: its `::before`, its children (those of
    /// `display: contents` ones in their place), its `::after`. (Mostly
    /// just its children, as the tree has them.)
    fn kids(&self, id: Id) -> Kids<'a> {
        let mut out = Vec::new();
        match self.part_of(id) {
            Some((owner, part, false)) => {
                if self.styles.pseudo(owner, part).and_then(|s| s.content.as_deref()).is_some_and(|c| !c.is_empty()) {
                    out.push(self.part_id(owner, part, true));
                }
                return Kids::Made(out);
            }
            Some(_) => return Kids::Made(out),
            None => {}
        }
        if !self.tree.is_element(id) {
            return Kids::Made(out);
        }
        let before = self.styles.pseudo(id, PseudoElement::Before).is_some();
        let after = self.styles.pseudo(id, PseudoElement::After).is_some();
        let children: &'a [Id] = self.tree.children(id);
        if !before && !after && !children.iter().any(|&c| self.styles.get(c).is_some_and(|s| s.boxes.kind == Kind::Contents)) {
            return Kids::Tree(children);
        }
        if before {
            out.push(self.part_id(id, PseudoElement::Before, false));
        }
        self.real_kids(id, &mut out, 0);
        if after {
            out.push(self.part_id(id, PseudoElement::After, false));
        }
        Kids::Made(out)
    }

    fn real_kids(&self, id: NodeId, out: &mut Vec<Id>, depth: usize) {
        for &child in self.tree.children(id) {
            match self.styles.get(child) {
                Some(style) if style.boxes.kind == Kind::Contents && !style.gone && depth < 16 => {
                    if self.styles.pseudo(child, PseudoElement::Before).is_some() {
                        out.push(self.part_id(child, PseudoElement::Before, false));
                    }
                    self.real_kids(child, out, depth + 1);
                    if self.styles.pseudo(child, PseudoElement::After).is_some() {
                        out.push(self.part_id(child, PseudoElement::After, false));
                    }
                }
                _ => out.push(child),
            }
        }
    }

    /// Whether a node has no box (`display: none`, or not an element or
    /// text).
    fn gone(&self, id: Id) -> bool {
        if self.text(id).is_some() {
            return false;
        }
        if id < self.parts && !self.tree.is_element(id) {
            return true;
        }
        self.style(id).is_none_or(|s| s.gone || s.boxes.kind == Kind::None)
    }

    /// Whether a box is block-level (rather than in a line).
    fn block_level(&self, id: Id) -> bool {
        match self.style(id) {
            Some(style) => !style.boxes.kind.inline_level() || self.floated(id),
            None => false,
        }
    }

    fn floated(&self, id: Id) -> bool {
        self.style(id).is_some_and(|s| s.boxes.float != Side::None && !matches!(s.boxes.position, Position::Absolute | Position::Fixed))
    }

    fn out_of_flow(&self, id: Id) -> bool {
        self.style(id).is_some_and(|s| matches!(s.boxes.position, Position::Absolute | Position::Fixed))
    }

    // Edges and sizes.

    fn edges(&self, style: &Style, container: f32) -> Edges {
        let b = &style.boxes;
        let px = |l: Length| l.of(container).unwrap_or(0.0);
        let auto = |l: Length| l == Length::Auto;
        Edges {
            margin: b.margin.map(px),
            auto: b.margin.map(auto),
            padding: b.padding.map(|p| px(p).max(0.0)),
            border: b.border.map(|w| w.max(0.0)),
        }
    }

    /// A length as a border-box width (CSS widths are of the content,
    /// unless `box-sizing: border-box`).
    fn border_width(style: &Style, edges: &Edges, length: Length, container: f32) -> Option<f32> {
        let value = length.of(container)?;
        Some(if style.boxes.border_box { value.max(edges.horizontal()) } else { value.max(0.0) + edges.horizontal() })
    }

    /// Likewise for heights; percentages only of a height that's known.
    fn border_height(style: &Style, edges: &Edges, length: Length, cb_height: Option<f32>) -> Option<f32> {
        let value = match length {
            Length::Auto => return None,
            Length::Px(px) => px,
            other => other.of(cb_height?)?,
        };
        Some(if style.boxes.border_box { value.max(edges.vertical()) } else { value.max(0.0) + edges.vertical() })
    }

    /// Keeps a border-box width between the box's least and most.
    fn clamp_width(style: &Style, edges: &Edges, width: f32, container: f32) -> f32 {
        let mut width = width;
        if let Some(most) = Self::border_width(style, edges, style.boxes.max_width, container) {
            width = width.min(most);
        }
        if let Some(least) = Self::border_width(style, edges, style.boxes.min_width, container) {
            width = width.max(least);
        }
        width.max(edges.horizontal())
    }

    fn clamp_height(style: &Style, edges: &Edges, height: f32, cb_height: Option<f32>) -> f32 {
        let mut height = height;
        if let Some(most) = Self::border_height(style, edges, style.boxes.max_height, cb_height) {
            height = height.min(most);
        }
        if let Some(least) = Self::border_height(style, edges, style.boxes.min_height, cb_height) {
            height = height.max(least);
        }
        height.max(edges.vertical())
    }

    // Recording what's laid out.

    fn marks(&self) -> Marks {
        Marks {
            pieces: self.page.pieces.len(),
            decorations: self.page.decorations.len(),
            images: self.page.images.len(),
            fields: self.page.fields.len(),
            frames: self.page.frames.len(),
            clips: self.page.clips.len(),
            movers: self.page.movers.len(),
            floats: self.floats.len(),
            anchors: self.anchors.len(),
        }
    }

    /// Moves what was added from `from` up to `to` by (dx, dy).
    fn shift(&mut self, from: Marks, to: Marks, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        let (ix, iy) = (dx.round() as i32, dy.round() as i32);
        for piece in &mut self.page.pieces[from.pieces..to.pieces] {
            piece.x += ix;
            piece.y += iy;
        }
        for image in &mut self.page.images[from.images..to.images] {
            image.x += ix;
            image.y += iy;
        }
        for field in &mut self.page.fields[from.fields..to.fields] {
            field.x += ix;
            field.y += iy;
        }
        for decoration in &mut self.page.decorations[from.decorations..to.decorations] {
            decoration.shift(ix, iy);
        }
        for frame in &mut self.page.frames[from.frames..to.frames] {
            frame.x += dx;
            frame.y += dy;
        }
        for clip in &mut self.page.clips[from.clips..to.clips] {
            clip.area.x += ix;
            clip.area.y += iy;
        }
        for mover in &mut self.page.movers[from.movers..to.movers] {
            if let Moving::Sticky { area, within, .. } = &mut mover.kind {
                area.x += ix;
                area.y += iy;
                within.x += ix;
                within.y += iy;
            }
        }
        // (Floats of a formatting context that has ended since the mark are
        // gone from the list: only those left move.)
        let floats = self.floats.len();
        for float in &mut self.floats[from.floats.min(floats)..to.floats.min(floats)] {
            float.left += dx;
            float.right += dx;
            float.top += dy;
            float.bottom += dy;
        }
        let anchors = self.anchors.len();
        for anchor in &mut self.anchors[from.anchors.min(anchors)..to.anchors.min(anchors)] {
            anchor.0 += dx;
            anchor.1 += dy;
        }
    }

    /// The group items of a node with this style go in: none if it isn't
    /// seen.
    fn tag(&self, visible: bool) -> u32 {
        if visible { self.group as u32 } else { HIDDEN }
    }

    fn push_piece(&mut self, piece: Piece, visible: bool) {
        self.page.pieces.push(piece);
        self.piece_groups.push(self.tag(visible));
    }

    fn push_decoration(&mut self, decoration: Decoration, group: u32, sequence: u32) {
        self.page.decorations.push(decoration);
        self.decoration_groups.push((group, sequence));
    }

    fn push_image(&mut self, image: Placed, visible: bool) {
        self.page.images.push(image);
        self.image_groups.push(self.tag(visible));
    }

    fn push_field(&mut self, field: PlacedField, visible: bool) {
        self.page.fields.push(field);
        self.field_groups.push(self.tag(visible));
    }

    /// Keeps room for a box's frame (filled in when it's laid out), so
    /// frames come in the order their elements start.
    fn reserve_frame(&mut self, id: Id) -> Option<usize> {
        if id >= self.parts {
            return None;
        }
        self.page.frames.push(Frame { node: id, mover: self.mover.map(|m| m as u32), link: self.link.map(|l| l as u32), ..Frame::default() });
        self.frame_groups.push(self.group as u32);
        Some(self.page.frames.len() - 1)
    }

    fn new_group(&mut self, kind: GroupKind, z: i32) -> usize {
        let (hidden, opacity) = (self.groups[self.group].hidden, self.groups[self.group].opacity);
        self.groups.push(Group { parent: Some(self.group), kind, z, clip: self.clip, mover: self.mover, hidden, opacity });
        self.groups.len() - 1
    }

    fn next_sequence(&mut self) -> u32 {
        self.sequence += 1;
        self.sequence
    }

    /// How long every list is, to go back to.
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            marks: self.marks(),
            groups: self.groups.len(),
            pending: self.pending.iter().map(Vec::len).collect(),
            fixed: self.fixed.len(),
            sticky: self.sticky.len(),
            sequence: self.sequence,
        }
    }

    /// Takes back everything laid out since `snapshot` (to lay it out
    /// again).
    fn rewind(&mut self, snapshot: &Snapshot) {
        let m = snapshot.marks;
        self.page.pieces.truncate(m.pieces);
        self.piece_groups.truncate(m.pieces);
        self.page.decorations.truncate(m.decorations);
        self.decoration_groups.truncate(m.decorations);
        self.page.images.truncate(m.images);
        self.image_groups.truncate(m.images);
        self.page.fields.truncate(m.fields);
        self.field_groups.truncate(m.fields);
        self.page.frames.truncate(m.frames);
        self.frame_groups.truncate(m.frames);
        self.page.clips.truncate(m.clips);
        self.page.movers.truncate(m.movers);
        self.floats.truncate(m.floats);
        self.anchors.truncate(m.anchors);
        self.groups.truncate(snapshot.groups);
        for (frame, &len) in self.pending.iter_mut().zip(&snapshot.pending) {
            frame.truncate(len);
        }
        self.fixed.truncate(snapshot.fixed);
        self.sticky.truncate(snapshot.sticky);
        self.sequence = snapshot.sequence;
    }

    // Floats.

    /// The room across between `left` and `right` at `y` for something
    /// `height` tall, beside the floats of this formatting context.
    fn space(&self, y: f32, height: f32, left: f32, right: f32) -> (f32, f32) {
        let (mut l, mut r) = (left, right);
        let bottom = y + height.max(0.01);
        for float in &self.floats[self.bfc..] {
            if float.top < bottom && float.bottom > y && float.bottom > float.top {
                match float.side {
                    Side::Left if float.right > l => l = float.right.min(right),
                    Side::Right if float.left < r => r = float.left.max(left),
                    _ => {}
                }
            }
        }
        (l, r)
    }

    /// The next float bottom below `y` (for moving down past floats).
    fn next_float_bottom(&self, y: f32) -> Option<f32> {
        self.floats[self.bfc..].iter().map(|f| f.bottom).filter(|&b| b > y + 0.01).min_by(f32::total_cmp)
    }

    /// Below the floats on `side` (for `clear`).
    fn clearance(&self, side: Side) -> f32 {
        self.floats[self.bfc..]
            .iter()
            .filter(|f| match side {
                Side::Both => true,
                Side::None => false,
                s => f.side == s,
            })
            .map(|f| f.bottom)
            .fold(f32::MIN, f32::max)
    }

    /// The bottom of this formatting context's floats.
    fn floats_bottom(&self) -> Option<f32> {
        self.floats[self.bfc..].iter().map(|f| f.bottom).max_by(f32::total_cmp)
    }

    /// Lays out a float and puts it in place, no higher than `y`, between
    /// `left` and `right`.
    fn place_float(&mut self, id: Id, left: f32, right: f32, y: f32, cb_height: Option<f32>) {
        let Some(style) = self.style(id) else { return };
        let side = style.boxes.float;
        let edges = self.edges(style, right - left);
        let container = (right - left).max(0.0);
        let width = self.shrink_width(id, style, &edges, container);
        let group = self.enter_group(style, GroupKind::Float);
        let marks = self.marks();
        let laid = self.block_box(id, 0.0, 0.0, container, Given { width: Some(width), bfc: true, cb_height, grouped: true, ..Given::default() });
        let end = self.marks();
        self.leave_group(group);
        let (w, h) = (width + edges.margins(), laid.height + edges.margin[0] + edges.margin[2]);
        // A float is no higher than one before it, and goes down until
        // there's room.
        let mut top = y.max(self.floats[self.bfc..].iter().map(|f| f.top).fold(f32::MIN, f32::max));
        if style.boxes.clear != Side::None {
            top = top.max(self.clearance(style.boxes.clear));
        }
        let mut x;
        let mut tries = 0;
        loop {
            let (l, r) = self.space(top, h, left, right);
            x = if side == Side::Right { r - w } else { l };
            let crowded = (l, r) != (left, right);
            if r - l >= w - 0.01 || !crowded || tries > 200 {
                break;
            }
            match self.next_float_bottom(top) {
                Some(next) => top = next,
                None => break,
            }
            tries += 1;
        }
        self.shift(marks, end, x + edges.margin[3], top + edges.margin[0]);
        self.floats.push(Float { left: x, top, right: x + w, bottom: top + h, side });
    }

    /// The width of a box that's as wide as its contents (a float, an
    /// inline-block, an absolutely positioned box): its border box.
    fn shrink_width(&mut self, id: Id, style: &Style, edges: &Edges, available: f32) -> f32 {
        if let Some(w) = Self::border_width(style, edges, style.boxes.width, available) {
            return Self::clamp_width(style, edges, w, available);
        }
        let (least, most) = self.measure(id);
        let room = (available - edges.margins()).max(0.0);
        let w = (most - edges.margins()).min(room).max(least - edges.margins());
        Self::clamp_width(style, edges, w, available)
    }

    // Paint groups.

    /// Starts the paint group a box with this style makes, if it makes
    /// one (`kind` for a float). Returns the group to go back to.
    fn enter_group(&mut self, style: &Style, kind: GroupKind) -> Option<usize> {
        let b = &style.boxes;
        let context = b.z_index.is_some() && b.positioned()
            || matches!(b.position, Position::Fixed | Position::Sticky)
            || b.opacity < 1.0
            || b.moved.is_some();
        let kind = if context {
            GroupKind::Context
        } else if b.positioned() {
            GroupKind::Positioned
        } else {
            kind
        };
        if kind == GroupKind::Clip {
            return None;
        }
        let saved = self.group;
        self.group = self.new_group(kind, b.z_index.unwrap_or(0));
        self.groups[self.group].hidden |= b.opacity < 0.02;
        self.groups[self.group].opacity *= b.opacity;
        Some(saved)
    }

    fn leave_group(&mut self, saved: Option<usize>) {
        if let Some(saved) = saved {
            self.group = saved;
        }
    }

    // Laying out.

    fn run(&mut self) {
        let root = self.tree.first_named("html").unwrap_or(DOCUMENT);
        if self.style(root).is_none() {
            return;
        }
        // The initial containing block: the window, at the page's top.
        self.pending.push(Vec::new());
        let width = self.viewport.0;
        let laid = self.block_box(root, 0.0, 0.0, width, Given { bfc: true, cb_height: Some(self.viewport.1), ..Given::default() });
        let mut height = laid.height + laid.strut.value().max(0.0);
        if let Some(bottom) = self.floats_bottom() {
            height = height.max(bottom);
        }
        self.root_height = height;
        let waiting = self.pending.pop().unwrap_or_default();
        let window = (0.0, 0.0, self.viewport.0, self.viewport.1);
        for pending in waiting {
            self.absolute(pending, window, None);
        }
        // Fixed boxes, in the window (moved with the page's scroll later).
        let fixed = core::mem::take(&mut self.fixed);
        for pending in fixed {
            let saved = (self.mover, self.clip);
            self.page.movers.push(Mover { parent: None, kind: Moving::Fixed, moved: (0, 0) });
            self.mover = Some(self.page.movers.len() - 1);
            self.clip = None;
            self.absolute(pending, window, None);
            (self.mover, self.clip) = saved;
        }
    }

    /// Lays out the block-level box `id` with its border box's top-left at
    /// (`x`, `y`), in a containing block `container` wide (its margin box
    /// goes there, unless `given.width` is set: then its border box does).
    fn block_box(&mut self, id: Id, x: f32, y: f32, container: f32, given: Given) -> Laid {
        let Some(style) = self.style(id) else { return Laid::default() };
        if self.depth >= MAX_DEPTH {
            return Laid::default();
        }
        self.depth += 1;
        let saved_link = self.link;
        if let Some(link) = self.links.get(&id) {
            self.link = Some(link);
        }
        let b = &style.boxes;
        let mut edges = self.edges(style, container);
        // Its width.
        let mut width = match given.width {
            Some(w) => w,
            None => {
                let auto = (container - edges.margins()).max(0.0);
                let w = match Self::border_width(style, &edges, b.width, container) {
                    Some(w) => w,
                    // A table, or a replaced element, is as wide as it needs.
                    None if matches!(b.kind, Kind::Table) => {
                        let (_, most) = self.measure(id);
                        (most - edges.margins()).min(auto)
                    }
                    None => auto,
                };
                Self::clamp_width(style, &edges, w, container)
            }
        };
        if given.width.is_none() {
            // Auto margins share what's left: centred, or pushed right.
            // (A table, or a box of a set width, in `<center>` or a centred
            // cell, is centred too.)
            let free = container - width - edges.margins();
            let centring = self.parent(id).and_then(|p| self.style(p)).is_some_and(|p| p.align == Align::Center) && (b.kind == Kind::Table || b.width != Length::Auto);
            if free > 0.0 {
                match (edges.auto[3], edges.auto[1]) {
                    (true, true) => edges.margin[3] += free / 2.0,
                    (true, false) => edges.margin[3] += free,
                    (false, true) => {}
                    _ if centring => edges.margin[3] += free / 2.0,
                    _ => {}
                }
            }
        }
        width = width.max(edges.horizontal());
        let left = x + if given.width.is_some() { 0.0 } else { edges.margin[3] };
        let start = self.marks();
        let outer = (self.group, self.clip, self.mover);
        // Sticky boxes move with the page's scroll (once it's laid out).
        if b.position == Position::Sticky {
            self.page.movers.push(Mover { parent: self.mover, kind: Moving::Sticky { area: Area::default(), within: Area::default(), top: None, bottom: None }, moved: (0, 0) });
            let mover = self.page.movers.len() - 1;
            self.sticky.push((mover, id, self.parent(id)));
            self.mover = Some(mover);
        }
        let entered = if given.grouped { None } else { self.enter_group(style, GroupKind::Clip) };
        let sequence = self.next_sequence();
        let frame = self.reserve_frame(id);
        let decorations_group = self.group;
        // A box that starts its own block formatting context keeps its
        // floats in.
        let bfc = given.bfc || self.starts_bfc(style, id);
        let saved_bfc = self.bfc;
        if bfc {
            self.bfc = self.floats.len();
        }
        // A positioned (or transformed) box is the containing block of
        // absolutely positioned boxes in it.
        let containing = b.positioned() || b.moved.is_some();
        if containing {
            self.pending.push(Vec::new());
        }
        let content_x = left + edges.border[3] + edges.padding[3];
        let content_y = y + edges.border[0] + edges.padding[0];
        let content_width = (width - edges.horizontal()).max(0.0);
        let set_height = given.height.or_else(|| Self::border_height(style, &edges, b.height, given.cb_height));
        let set_height = set_height.or_else(|| b.aspect_ratio.filter(|_| b.height == Length::Auto).map(|ratio| {
            let w = if b.border_box { width } else { content_width };
            w / ratio + if b.border_box { 0.0 } else { edges.vertical() }
        }));
        let inner_cb_height = set_height.map(|h| (Self::clamp_height(style, &edges, h, given.cb_height) - edges.vertical()).max(0.0));
        // What doesn't fit is cut off (and scrolls, unless `hidden`).
        let clips = b.clips() && !matches!(self.name(id), "html" | "body") && b.kind != Kind::Table;
        let inner_outer = (self.group, self.clip, self.mover);
        let mut scroller = None;
        let mut own_clip = None;
        if clips {
            self.page.clips.push(ClipBox { area: Area::default(), parent: self.clip, mover: self.mover });
            let clip = self.page.clips.len() - 1;
            own_clip = Some(clip);
            self.clip = Some(clip);
            let scrolls = matches!(b.overflow.0, Overflow::Auto | Overflow::Scroll | Overflow::Hidden) || matches!(b.overflow.1, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
            if scrolls {
                let wheel = matches!(b.overflow.1, Overflow::Auto | Overflow::Scroll) || matches!(b.overflow.0, Overflow::Auto | Overflow::Scroll);
                self.page.movers.push(Mover { parent: self.mover, kind: Moving::Scroll { node: self.element(id), clip, content: (0, 0), wheel }, moved: (0, 0) });
                scroller = Some(self.page.movers.len() - 1);
                self.mover = scroller;
            }
            self.group = self.new_group(GroupKind::Clip, 0);
        }
        let inside_from = self.marks();
        let absorbed = !bfc && self.collapses_top(style, &edges) && given.absorbed;
        let flowed = self.contents(id, style, content_x, content_y, content_width, inner_cb_height, absorbed, bfc);
        let mut content_height = flowed.height;
        // The margin below its last child: in it, or collapsing through.
        let through_bottom = !bfc && b.kind != Kind::Table && set_height.is_none() && edges.padding[2] == 0.0 && edges.border[2] == 0.0 && b.min_height.of(0.0).is_none_or(|h| h <= 0.0);
        let mut strut = Strut::of(edges.margin[2]);
        if through_bottom && flowed.collapsible {
            strut = strut.join(flowed.strut);
        } else {
            content_height += flowed.strut.value().max(if bfc { 0.0 } else { f32::MIN });
        }
        if bfc && let Some(bottom) = self.floats_bottom() {
            content_height = content_height.max(bottom - content_y);
        }
        let mut height = match set_height {
            Some(h) => h,
            None => content_height + edges.vertical(),
        };
        height = Self::clamp_height(style, &edges, height, given.cb_height);
        if given.height.is_some() {
            height = given.height.unwrap_or(height).max(edges.vertical());
        }
        let inside_to = self.marks();
        // Absolutely positioned boxes it holds, in its padding box.
        if containing {
            let waiting = self.pending.pop().unwrap_or_default();
            let padding_box = (left + edges.border[3], y + edges.border[0], width - edges.border[1] - edges.border[3], height - edges.border[0] - edges.border[2]);
            for pending in waiting {
                self.absolute(pending, padding_box, Some(id));
            }
        }
        // How big what's in it is, and where it's cut off.
        let padding_box = Area {
            x: (left + edges.border[3]).round() as i32,
            y: (y + edges.border[0]).round() as i32,
            width: (width - edges.border[1] - edges.border[3]).round() as i32,
            height: (height - edges.border[0] - edges.border[2]).round() as i32,
        };
        // (Only a box that cuts what's in it off needs to know how far that
        // reaches: it's what it scrolls through.)
        let content = if clips {
            let extent = self.extent(inside_from, self.marks());
            ((extent.0 - padding_box.x as f32 + edges.padding[1]).max(padding_box.width as f32), (extent.1 - padding_box.y as f32 + edges.padding[2]).max(padding_box.height as f32))
        } else {
            (padding_box.width as f32, padding_box.height as f32)
        };
        if clips {
            if let Some(clip) = self.clip {
                self.page.clips[clip].area = padding_box;
            }
            if let Some(m) = scroller
                && let Moving::Scroll { content: size, .. } = &mut self.page.movers[m].kind
            {
                *size = (content.0.round() as i32, content.1.round() as i32);
            }
            (self.group, self.clip, self.mover) = inner_outer;
        }
        // Its background and borders, under what's in it.
        let decorations_from = self.page.decorations.len();
        // (Only the box that made a stacking context paints under the
        // rest of it: the boxes in it paint with what's in it.)
        let made_group = entered.is_some() || given.grouped;
        let background_group = match self.groups[decorations_group].kind {
            GroupKind::Context if decorations_group != 0 && made_group => {
                let saved = self.group;
                self.group = decorations_group;
                let bg = self.new_group(GroupKind::Background, 0);
                self.group = saved;
                bg
            }
            _ => decorations_group,
        };
        self.paint(id, style, &edges, left, y, width, height, background_group as u32, sequence);
        let decorations_to = self.page.decorations.len();
        if b.kind == Kind::ListItem && !style.no_marker {
            self.marker(id, style, (content_x, content_x + content_width), content_y, flowed.first_baseline);
        }
        if let Some(f) = frame {
            let record = &mut self.page.frames[f];
            (record.x, record.y, record.width, record.height) = (left, y, width, height);
            record.border = edges.border;
            record.padding = edges.padding;
            record.scroller = scroller.map(|m| m as u32);
            record.content = content;
            record.mover = (if b.position == Position::Sticky { self.mover } else { outer.2 }).map(|m| m as u32);
        }
        let end = self.marks();
        // A relatively positioned box moves from where it would be (and
        // what's in it with it).
        if b.position == Position::Relative {
            let (dx, dy) = self.relative_offset(style, container, given.cb_height);
            self.shift(start, end, dx, dy);
        }
        if let Some(moved) = b.moved {
            self.transform(start, end, moved, (left, y, width, height));
        }
        if bfc {
            self.floats.truncate(self.bfc.max(saved_bfc));
            self.bfc = saved_bfc;
        }
        self.leave_group(entered);
        self.mover = outer.2;
        self.link = saved_link;
        self.depth -= 1;
        let through = !bfc && set_height.is_none() && flowed.through && edges.vertical() == 0.0 && height <= 0.01;
        let baseline = |b: Option<f32>| b.map(|b| b - y);
        Laid {
            height,
            strut,
            through,
            first_baseline: baseline(flowed.first_baseline),
            last_baseline: baseline(flowed.last_baseline),
            record: Record { decorations: (decorations_from, decorations_to), frame, clip: own_clip, inside: (inside_from, inside_to) },
        }
    }

    /// Where `top`, `left`, `bottom` and `right` move a relatively
    /// positioned box.
    fn relative_offset(&self, style: &Style, container: f32, cb_height: Option<f32>) -> (f32, f32) {
        let inset = &style.boxes.inset;
        let dx = match (inset[3].of(container), inset[1].of(container)) {
            (Some(left), _) => left,
            (None, Some(right)) => -right,
            _ => 0.0,
        };
        let vertical = |l: Length| match l {
            Length::Percent(_) | Length::Calc(_) => cb_height.and_then(|h| l.of(h)),
            other => other.of(0.0),
        };
        let dy = match (vertical(inset[0]), vertical(inset[2])) {
            (Some(top), _) => top,
            (None, Some(bottom)) => -bottom,
            _ => 0.0,
        };
        (dx, dy)
    }

    /// Whether a box with this style starts a new block formatting
    /// context.
    fn starts_bfc(&self, style: &Style, id: Id) -> bool {
        let b = &style.boxes;
        b.clips()
            || b.float != Side::None
            || matches!(b.position, Position::Absolute | Position::Fixed)
            || matches!(b.kind, Kind::InlineBlock | Kind::FlowRoot | Kind::Flex | Kind::InlineFlex | Kind::Grid | Kind::InlineGrid | Kind::Table | Kind::InlineTable | Kind::Cell)
            || self.parent(id).and_then(|p| self.style(p)).is_some_and(|p| matches!(p.boxes.kind, Kind::Flex | Kind::InlineFlex | Kind::Grid | Kind::InlineGrid))
            || self.name(id) == "html"
    }

    /// Whether a box's top margin collapses with its first child's.
    fn collapses_top(&self, style: &Style, edges: &Edges) -> bool {
        edges.padding[0] == 0.0 && edges.border[0] == 0.0 && matches!(style.boxes.kind, Kind::Block | Kind::ListItem)
    }

    /// How far right and down what was added since `from` reaches.
    fn extent(&self, from: Marks, to: Marks) -> (f32, f32) {
        let (mut right, mut bottom) = (f32::MIN, f32::MIN);
        for p in &self.page.pieces[from.pieces..to.pieces] {
            right = right.max((p.x + p.width) as f32);
            bottom = bottom.max((p.y + p.height) as f32);
        }
        for i in &self.page.images[from.images..to.images] {
            right = right.max((i.x + i.width) as f32);
            bottom = bottom.max((i.y + i.height) as f32);
        }
        for f in &self.page.fields[from.fields..to.fields] {
            right = right.max((f.x + f.width) as f32);
            bottom = bottom.max((f.y + f.height) as f32);
        }
        for f in &self.page.frames[from.frames..to.frames] {
            right = right.max(f.x + f.width);
            bottom = bottom.max(f.y + f.height);
        }
        (right, bottom)
    }

    /// Lays out what's inside a box.
    #[allow(clippy::too_many_arguments)]
    fn contents(&mut self, id: Id, style: &Style, x: f32, y: f32, width: f32, cb_height: Option<f32>, absorbed: bool, bfc: bool) -> Flowed {
        // Pictures, fields and the like show themselves.
        if let Some((w, h, marks, end, _)) = self.replaced(id, style, width, cb_height, Some(width)) {
            self.shift(marks, end, x, y);
            let _ = w;
            return Flowed { height: h, first_baseline: Some(y + h), last_baseline: Some(y + h), ..Flowed::default() };
        }
        match style.boxes.kind {
            Kind::Flex | Kind::InlineFlex => self.flex(id, style, x, y, width, cb_height),
            Kind::Grid | Kind::InlineGrid => self.grid(id, style, x, y, width, cb_height),
            Kind::Table | Kind::InlineTable => self.table(id, style, x, y, width),
            Kind::Row => {
                let widths = self.column_widths(&[id], width, true, style);
                let cells = self.cells(id);
                let height = self.row(&cells, x, y, &widths, 0.0);
                Flowed { height, ..Flowed::default() }
            }
            _ => self.flow(id, x, y, width, cb_height, absorbed, bfc),
        }
    }

    /// Blocks down the page, with the text between them in lines, and
    /// floats beside them.
    #[allow(clippy::too_many_arguments)]
    fn flow(&mut self, id: Id, x: f32, y: f32, width: f32, cb_height: Option<f32>, absorbed: bool, _bfc: bool) -> Flowed {
        let mut cursor = y;
        let mut strut = Strut::default();
        // Margins at the top were taken by the parent until something is
        // placed (they collapsed through it).
        let mut absorbing = absorbed;
        let mut placed = false;
        let mut inline: Vec<Id> = Vec::new();
        let mut first_baseline = None;
        let mut last_baseline = None;
        // Floats met before the next thing in the flow is placed, put once
        // its place is known.
        let mut waiting_floats: Vec<Id> = Vec::new();
        let kids = self.kids(id);
        let count = kids.len();
        for (index, child) in kids.into_iter().enumerate() {
            if self.gone(child) {
                continue;
            }
            let last = index + 1 == count;
            if self.out_of_flow(child) && !self.inline_out_of_flow(child, &inline) {
                // Where it would have been, for when it's placed.
                let at = cursor + if absorbing { 0.0 } else { strut.value() };
                self.wait_absolute(child, x, at);
                continue;
            }
            if self.floated(child) && inline.is_empty() {
                waiting_floats.push(child);
                if last {
                    break;
                }
                continue;
            }
            if !self.block_level(child) || (self.floated(child) || self.out_of_flow(child)) && !inline.is_empty() {
                inline.push(child);
                continue;
            }
            if !inline.is_empty() {
                let run = core::mem::take(&mut inline);
                let top = cursor + if absorbing { 0.0 } else { strut.value() };
                let lines = self.lines(id, &run, x, top, width, cb_height, &mut waiting_floats);
                if lines.height > 0.0 || lines.first_baseline.is_some() {
                    cursor = top + lines.height;
                    strut = Strut::default();
                    absorbing = false;
                    placed = true;
                    first_baseline = first_baseline.or(lines.first_baseline);
                    last_baseline = lines.last_baseline.or(last_baseline);
                }
            }
            // A block.
            let Some(child_style) = self.style(child) else { continue };
            let edges = self.edges(child_style, width);
            let child_strut = self.top_strut(child, width);
            let mut top = if absorbing { cursor } else { cursor + strut.join(child_strut).value() };
            // Floats before it go where its margin box starts.
            let float_top = if absorbing { cursor } else { cursor + strut.value().min(strut.join(child_strut).value()) };
            for float in waiting_floats.drain(..) {
                self.place_float(float, x, x + width, float_top, cb_height);
            }
            let mut cleared = false;
            if child_style.boxes.clear != Side::None {
                let below = self.clearance(child_style.boxes.clear);
                if below > top {
                    top = below;
                    cleared = true;
                }
            }
            let child_bfc = self.starts_bfc(child_style, child) || child_style.boxes.kind == Kind::Table;
            let mut child_x = x;
            let mut child_width = width;
            let mut given = Given { absorbed: !cleared, cb_height, ..Given::default() };
            if child_bfc && self.floats.len() > self.bfc {
                // A box with floats of its own keeps clear of the floats
                // beside it: narrower (as narrow as its set width, or
                // min-width, allows), or below them.
                let least = Self::border_width(child_style, &edges, child_style.boxes.width, width)
                    .or_else(|| Self::border_width(child_style, &edges, child_style.boxes.min_width, width))
                    .map_or(0.0, |w| w + edges.margins());
                let mut tries = 0;
                loop {
                    let (l, r) = self.space(top, 1.0, x, x + width);
                    if r - l >= least - 0.01 || (l, r) == (x, x + width) || tries > 200 {
                        if (l, r) != (x, x + width) {
                            child_x = l;
                            child_width = r - l;
                            let set = Self::border_width(child_style, &edges, child_style.boxes.width, width);
                            given.width = Some(set.unwrap_or(child_width - edges.margins()).min((child_width - edges.margins()).max(0.0)));
                            child_x += edges.margin[3];
                        }
                        break;
                    }
                    match self.next_float_bottom(top) {
                        Some(next) => top = next,
                        None => break,
                    }
                    tries += 1;
                }
            }
            let snapshot = self.snapshot();
            let mut laid = if self.replaced_block(child) {
                self.replaced_box(child, child_x, top, child_width, cb_height)
            } else {
                self.block_box(child, child_x, top, child_width, given)
            };
            if child_bfc && self.floats.len() > self.bfc && given.width.is_some() && !self.replaced_block(child) {
                // Beside floats all the way down: if those lower down leave
                // less room, laid out again in that.
                let (l, r) = self.space(top, laid.height.max(1.0), x, x + width);
                let w = given.width.unwrap_or(0.0);
                if r - l < w + edges.margins() - 0.5 && r - l >= 0.0 {
                    self.rewind(&snapshot);
                    let narrower = (r - l - edges.margins()).max(0.0);
                    let set = Self::border_width(child_style, &edges, child_style.boxes.width, width);
                    let fits = set.is_none_or(|s| s <= narrower + 0.5);
                    let given = Given { width: Some(if fits { set.unwrap_or(narrower) } else { w }), ..given };
                    laid = self.block_box(child, l + edges.margin[3], top, r - l, given);
                }
            }
            if laid.through && !cleared {
                // An empty box: its margins collapse together, and with
                // what's around them.
                strut = strut.join(child_strut).join(laid.strut);
                continue;
            }
            first_baseline = first_baseline.or(laid.first_baseline.map(|b| b + top));
            last_baseline = laid.last_baseline.map(|b| b + top).or(last_baseline);
            cursor = top + laid.height;
            strut = laid.strut;
            absorbing = false;
            placed = true;
        }
        if !inline.is_empty() {
            let top = cursor + if absorbing { 0.0 } else { strut.value() };
            let lines = self.lines(id, &inline, x, top, width, cb_height, &mut waiting_floats);
            if lines.height > 0.0 || lines.first_baseline.is_some() {
                cursor = top + lines.height;
                strut = Strut::default();
                placed = true;
                first_baseline = first_baseline.or(lines.first_baseline);
                last_baseline = lines.last_baseline.or(last_baseline);
            }
        }
        if !waiting_floats.is_empty() {
            let at = cursor + if absorbing { 0.0 } else { strut.value() };
            for float in waiting_floats.drain(..) {
                self.place_float(float, x, x + width, at, cb_height);
            }
        }
        Flowed { height: (cursor - y).max(0.0), strut, collapsible: true, through: !placed, first_baseline, last_baseline }
    }

    /// Whether an absolutely positioned box among inline content goes in
    /// the line (its static position is where it'd be in the text).
    fn inline_out_of_flow(&self, id: Id, inline: &[Id]) -> bool {
        !inline.is_empty() && self.style(id).is_some_and(|s| s.display == crate::css::Display::Inline)
    }

    /// Puts an absolutely positioned (or fixed) box aside until its
    /// containing block is laid out, remembering where it would have been.
    fn wait_absolute(&mut self, id: Id, x: f32, y: f32) {
        self.anchors.push((x, y));
        let pending = Pending { id, anchor: self.anchors.len() - 1, group: self.group };
        let fixed = self.style(id).is_some_and(|s| s.boxes.position == Position::Fixed);
        if fixed {
            self.fixed.push(pending);
        } else if let Some(top) = self.pending.last_mut() {
            top.push(pending);
        }
    }

    /// The top margin of a block, with those collapsing with it: its
    /// first children's (if no border or padding is between), and empty
    /// boxes'.
    fn top_strut(&mut self, id: Id, container: f32) -> Strut {
        self.top_strut_inner(id, container, 0)
    }

    fn top_strut_inner(&mut self, id: Id, container: f32, depth: usize) -> Strut {
        let Some(style) = self.style(id) else { return Strut::default() };
        let edges = self.edges(style, container);
        let mut strut = Strut::of(edges.margin[0]);
        if depth > 40 || self.starts_bfc(style, id) || !self.collapses_top(style, &edges) || self.replaced_block(id) {
            return strut;
        }
        let inner = (container - edges.margins() - edges.horizontal()).max(0.0);
        for child in self.kids(id) {
            if self.gone(child) || self.out_of_flow(child) || self.floated(child) {
                continue;
            }
            if !self.block_level(child) {
                if self.inline_empty(child) {
                    continue;
                }
                break;
            }
            strut = strut.join(self.top_strut_inner(child, inner, depth + 1));
            if !self.is_empty(child) {
                break;
            }
            // An empty box's bottom margin collapses in too.
            if let Some(s) = self.style(child) {
                strut = strut.with(self.edges(s, inner).margin[2]);
            }
        }
        strut
    }

    /// Whether inline content makes no line at all (just collapsible
    /// spaces, or empty inline elements).
    fn inline_empty(&self, id: Id) -> bool {
        if let Some(text) = self.text(id) {
            let keeps = self.parent(id).and_then(|p| self.style(p)).is_some_and(|s| s.space.keeps_spaces());
            return if keeps { text.is_empty() } else { text.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')) };
        }
        if self.gone(id) || self.out_of_flow(id) {
            return true;
        }
        let Some(style) = self.style(id) else { return true };
        if style.boxes.kind != Kind::Inline || self.name(id) == "br" || self.images.contains_key(&id) || self.fields.contains_key(&id) {
            return false;
        }
        let edges = self.edges(style, 0.0);
        if edges.horizontal() + edges.margins() > 0.0 {
            return false;
        }
        self.kids(id).into_iter().all(|k| self.inline_empty(k))
    }

    /// Whether a block-level box is empty: no height, padding, borders,
    /// lines or non-empty children (its margins collapse through it).
    fn is_empty(&mut self, id: Id) -> bool {
        if let Some(&known) = self.empty.get(&id) {
            return known;
        }
        let result = self.is_empty_inner(id, 0);
        self.empty.insert(id, result);
        result
    }

    fn is_empty_inner(&mut self, id: Id, depth: usize) -> bool {
        let Some(style) = self.style(id) else { return true };
        let b = &style.boxes;
        if depth > 40 || self.replaced_block(id) || self.starts_bfc(style, id) || !matches!(b.kind, Kind::Block | Kind::ListItem) {
            return false;
        }
        let edges = self.edges(style, 0.0);
        if edges.vertical() > 0.0 || b.height.of(0.0).is_some_and(|h| h > 0.0) || b.min_height.of(0.0).is_some_and(|h| h > 0.0) {
            return false;
        }
        for child in self.kids(id) {
            if self.gone(child) || self.out_of_flow(child) {
                continue;
            }
            if self.floated(child) {
                return false;
            }
            if self.block_level(child) {
                if !self.is_empty_inner(child, depth + 1) {
                    return false;
                }
            } else if !self.inline_empty(child) {
                return false;
            }
        }
        true
    }

    // Absolutely positioned boxes.

    /// Lays out an absolutely positioned box in its containing block's
    /// padding box (x, y, width, height).
    fn absolute(&mut self, pending: Pending, cb: (f32, f32, f32, f32), _cb_id: Option<Id>) {
        let id = pending.id;
        let Some(style) = self.style(id) else { return };
        let b = &style.boxes;
        let (cx, cy, cw, ch) = cb;
        let mut edges = self.edges(style, cw);
        let inset = |l: Length, whole: f32| l.of(whole);
        let (top, right, bottom, left) = (inset(b.inset[0], ch), inset(b.inset[1], cw), inset(b.inset[2], ch), inset(b.inset[3], cw));
        let anchor = self.anchors.get(pending.anchor).copied().unwrap_or((cx, cy));
        // Its width: set, stretched between left and right, or as wide as
        // what's in it.
        let set_width = Self::border_width(style, &edges, b.width, cw);
        let width = match (set_width, left, right) {
            (Some(w), _, _) => Self::clamp_width(style, &edges, w, cw),
            (None, Some(l), Some(r)) => Self::clamp_width(style, &edges, (cw - l - r - edges.margins()).max(0.0), cw),
            (None, _, _) => {
                let room = cw - left.unwrap_or(0.0) - right.unwrap_or(0.0);
                self.shrink_width(id, style, &edges, room.max(0.0))
            }
        };
        // Auto margins centre it between set left and right.
        if let (Some(l), Some(r)) = (left, right) {
            let free = cw - l - r - width - edges.margins();
            match (edges.auto[3], edges.auto[1]) {
                (true, true) if free > 0.0 => edges.margin[3] += free / 2.0,
                (true, false) => edges.margin[3] += free,
                _ => {}
            }
        }
        let x = match (left, right) {
            (Some(l), _) => cx + l + edges.margin[3],
            (None, Some(r)) => cx + cw - r - edges.margin[1] - width,
            (None, None) => anchor.0 + edges.margin[3],
        };
        let set_height = Self::border_height(style, &edges, b.height, Some(ch));
        let stretched = match (set_height, top, bottom) {
            (None, Some(t), Some(bm)) => Some((ch - t - bm - edges.margin[0] - edges.margin[2]).max(0.0)),
            _ => None,
        };
        let saved = (self.group, self.clip, self.mover, self.bfc);
        // It's painted in the group of where it is in the tree, cut off by
        // its containing block's clips (those it's inside of now).
        self.group = pending.group.min(self.groups.len() - 1);
        if self.mover.is_none() || self.groups[self.group].mover.is_some() {
            // (Fixed ones keep the mover they were given.)
        }
        let group = self.enter_group(style, GroupKind::Positioned);
        self.bfc = self.floats.len();
        let marks = self.marks();
        let given = Given { width: Some(width), height: stretched, bfc: true, cb_height: Some(ch), grouped: true, ..Given::default() };
        let laid = self.block_box(id, 0.0, 0.0, cw, given);
        let end = self.marks();
        self.floats.truncate(self.bfc);
        self.leave_group(group);
        let height = laid.height;
        if top.is_none() && bottom.is_some() && set_height.is_none() && stretched.is_none() {
            // (Its height came from what's in it.)
        }
        if let (Some(t), Some(bm)) = (top, bottom)
            && set_height.is_some()
        {
            let free = ch - t - bm - height - edges.margin[0] - edges.margin[2];
            match (edges.auto[0], edges.auto[2]) {
                (true, true) if free > 0.0 => edges.margin[0] += free / 2.0,
                (true, false) => edges.margin[0] += free,
                _ => {}
            }
        }
        let y = match (top, bottom) {
            (Some(t), _) => cy + t + edges.margin[0],
            (None, Some(bm)) => cy + ch - bm - edges.margin[2] - height,
            (None, None) => anchor.1 + edges.margin[0],
        };
        self.shift(marks, end, x, y);
        (self.group, self.clip, self.mover, self.bfc) = saved;
    }

    // Pictures, fields and other replaced elements.

    /// Whether a box shows something of its own (a picture, a field), not
    /// what's inside it.
    fn replaced_block(&self, id: Id) -> bool {
        id < self.parts && (self.images.contains_key(&id) || self.fields.contains_key(&id) || matches!(self.name(id), "svg" | "video" | "audio" | "iframe" | "canvas" | "embed" | "object"))
    }

    /// A replaced element laid out as a block, at (x, y).
    fn replaced_box(&mut self, id: Id, x: f32, y: f32, container: f32, cb_height: Option<f32>) -> Laid {
        let Some(style) = self.style(id) else { return Laid::default() };
        let mut edges = self.edges(style, container);
        let sequence = self.next_sequence();
        let frame = self.reserve_frame(id);
        let Some((w, h, marks, end, _)) = self.replaced(id, style, container - edges.margins() - edges.horizontal(), cb_height, None) else { return Laid::default() };
        let width = w + edges.horizontal();
        let free = container - width - edges.margins();
        if free > 0.0 {
            match (edges.auto[3], edges.auto[1]) {
                (true, true) => edges.margin[3] += free / 2.0,
                (true, false) => edges.margin[3] += free,
                _ => {}
            }
        }
        let left = x + edges.margin[3];
        self.shift(marks, end, left + edges.border[3] + edges.padding[3], y + edges.border[0] + edges.padding[0]);
        let height = h + edges.vertical();
        let group = self.group as u32;
        let from = self.page.decorations.len();
        self.paint(id, style, &edges, left, y, width, height, group, sequence);
        if let Some(f) = frame {
            let record = &mut self.page.frames[f];
            (record.x, record.y, record.width, record.height) = (left, y, width, height);
            record.border = edges.border;
            record.padding = edges.padding;
            record.content = (width - edges.border[1] - edges.border[3], height - edges.border[0] - edges.border[2]);
        }
        Laid {
            height,
            strut: Strut::of(edges.margin[2]),
            first_baseline: Some(height),
            last_baseline: Some(height),
            record: Record { decorations: (from, self.page.decorations.len()), frame, clip: None, inside: (marks, end) },
            ..Laid::default()
        }
    }

    /// A picture, field or other replaced element, laid out at the origin
    /// (its content box): its content box's size, what it added, and its
    /// baseline. `None` if `id` isn't one. `container` is the width its
    /// percentages are of; `stretch` a width it's given.
    fn replaced(&mut self, id: Id, style: &Style, container: f32, cb_height: Option<f32>, stretch: Option<f32>) -> Option<(f32, f32, Marks, Marks, f32)> {
        if id >= self.parts {
            return None;
        }
        let b = &style.boxes;
        let edges = self.edges(style, container);
        let content_size = |l: Length, whole: Option<f32>, extra: f32| -> Option<f32> {
            let v = match l {
                Length::Auto => return None,
                Length::Px(px) => px,
                other => other.of(whole?)?,
            };
            Some(if b.border_box { (v - extra).max(0.0) } else { v.max(0.0) })
        };
        let css_w = content_size(b.width, Some(container), edges.horizontal()).or(stretch);
        let css_h = content_size(b.height, cb_height, edges.vertical());
        let fit_within = |w: f32, h: f32| -> (f32, f32) {
            // Kept between least and most, keeping its shape.
            let (mut w, mut h) = (w, h);
            if let Some(most) = content_size(b.max_width, Some(container), edges.horizontal())
                && w > most
                && w > 0.0
            {
                if css_h.is_none() {
                    h = h * most / w;
                }
                w = most;
            }
            if let Some(most) = content_size(b.max_height, cb_height, edges.vertical())
                && h > most
                && h > 0.0
            {
                if css_w.is_none() {
                    w = w * most / h;
                }
                h = most;
            }
            if let Some(least) = content_size(b.min_width, Some(container), edges.horizontal()) {
                w = w.max(least);
            }
            if let Some(least) = content_size(b.min_height, cb_height, edges.vertical()) {
                h = h.max(least);
            }
            (w, h)
        };
        if let Some(index) = self.images.get(&id) {
            let picture = &self.document.images[index];
            let state = (self.shown)(index);
            let intrinsic = match state {
                Shown::Loaded(w, h) => Some((w as f32, h as f32)),
                _ => picture.width.zip(picture.height).map(|(w, h)| (w as f32, h as f32)),
            };
            let ratio = b.aspect_ratio.or_else(|| intrinsic.map(|(w, h)| w / h.max(1.0)));
            let (w, h) = match (css_w, css_h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, ratio.map_or(picture.height.map_or(0.0, |h| h as f32), |r| w / r.max(0.001))),
                (None, Some(h)) => (ratio.map_or(picture.width.map_or(0.0, |w| w as f32), |r| h * r), h),
                (None, None) => intrinsic.unwrap_or((picture.width.map_or(0.0, |w| w as f32), picture.height.map_or(0.0, |h| h as f32))),
            };
            let (w, h) = fit_within(w, h);
            let marks = self.marks();
            let visible = style.visible;
            if w >= 1.0 && h >= 1.0 {
                let waiting = !matches!(state, Shown::Loaded(..));
                // How the picture fills its box (`object-fit`): drawn
                // bigger and cut off for `cover`.
                let (iw, ih) = intrinsic.unwrap_or((w, h));
                let (dw, dh) = match b.fit {
                    Fit::Fill => (w, h),
                    Fit::Contain | Fit::ScaleDown | Fit::Cover | Fit::None if iw > 0.0 && ih > 0.0 => {
                        let scale = match b.fit {
                            Fit::Contain => (w / iw).min(h / ih),
                            Fit::ScaleDown => (w / iw).min(h / ih).min(1.0),
                            Fit::Cover => (w / iw).max(h / ih),
                            _ => 1.0,
                        };
                        (iw * scale, ih * scale)
                    }
                    _ => (w, h),
                };
                // Where it sits in its box (`object-position`): a
                // percentage is of the room left over.
                let place = |l: Length, room: f32| match l {
                    Length::Percent(p) => room * p / 100.0,
                    other => other.of(room).unwrap_or(room / 2.0),
                };
                let (ox, oy) = (place(b.fit_position.0, w - dw), place(b.fit_position.1, h - dh));
                let cut = dw > w + 0.5 || dh > h + 0.5;
                let saved = (self.clip, self.group);
                if cut {
                    self.page.clips.push(ClipBox { area: Area { x: 0, y: 0, width: w.round() as i32, height: h.round() as i32 }, parent: self.clip, mover: self.mover });
                    self.clip = Some(self.page.clips.len() - 1);
                    self.group = self.new_group(GroupKind::Clip, 0);
                }
                let link = self.link.or(picture.link);
                self.push_image(Placed { index, x: ox.round() as i32, y: oy.round() as i32, width: dw.round().max(1.0) as i32, height: dh.round().max(1.0) as i32, link, waiting, node: Some(id) }, visible);
                (self.clip, self.group) = saved;
            } else if matches!(state, Shown::Failed) && !picture.alt.is_empty() {
                let text = format!("[{}]", picture.alt);
                let font = Font::Small;
                let w = font.face().width(&text) as f32;
                let h = font.face().line_height as f32 + 3.0;
                let role = self.link.map_or(Role::Faint, Role::Link);
                self.push_piece(Piece { x: 0, y: 0, width: w as i32, height: h as i32, text, font, role, node: Some(id), color: None, underline: false, strike: false, spec: font.spec() }, visible);
                let end = self.marks();
                return Some((w, h, marks, end, h));
            }
            let end = self.marks();
            return Some((w, h, marks, end, h));
        }
        if let Some(index) = self.fields.get(&id) {
            let field = &self.document.fields[index];
            let (w, h) = match field.control {
                Control::Submit | Control::Button => {
                    // (A button with no words shown, an icon's, is as big
                    // as its style says: its icon isn't drawn.)
                    // (One the page styled is as big as its words in its
                    // font, as in Chrome; others are Genesis's buttons,
                    // with room around a bold label.)
                    let words = layout::button_label(field);
                    let own = page_styled_button(style);
                    let label = match () {
                        _ if words.is_empty() => 0.0,
                        _ if own => self.measure.width(words, &self.spec(style)) + edges.horizontal(),
                        _ => Font::Bold.face().width(words) as f32 + 36.0,
                    };
                    let least = content_size(b.min_width, Some(container), edges.horizontal()).map_or(0.0, |w| w + edges.horizontal());
                    let set = css_w.map(|w| w + edges.horizontal());
                    let least_high = content_size(b.min_height, cb_height, edges.vertical());
                    let high = match () {
                        _ if words.is_empty() => css_h.or(least_high).map_or(0.0, |h| h + edges.vertical()),
                        _ if own => {
                            let (above, below, _, _) = self.line_box(style);
                            css_h.unwrap_or(above + below).max(least_high.unwrap_or(0.0)) + edges.vertical()
                        }
                        _ => css_h.map_or(FIELD_HEIGHT as f32, |h| (h + edges.vertical()).max(24.0)),
                    };
                    (set.unwrap_or(label).max(label.min(container.max(0.0))).max(least), high)
                }
                Control::Text { .. } => {
                    let w = css_w.map(|w| w + edges.horizontal()).unwrap_or(if self.name(id) == "textarea" { 320.0 } else { 220.0 });
                    let h = if self.name(id) == "textarea" { css_h.map_or(FIELD_HEIGHT as f32 * 2.0, |h| h + edges.vertical()) } else { FIELD_HEIGHT as f32 };
                    (w.max(60.0).min(container.max(60.0)), h.max(24.0))
                }
                _ => {
                    let m = self.marks();
                    return Some((css_w.unwrap_or(0.0), css_h.unwrap_or(0.0), m, m, 0.0));
                }
            };
            let marks = self.marks();
            self.push_field(PlacedField { field: index, x: 0, y: 0, width: w.round() as i32, height: h.round() as i32, node: Some(id) }, style.visible);
            let end = self.marks();
            // (A field's own box takes its padding and borders: its content
            // box is what's left.)
            let (cw, chh) = ((w - edges.horizontal()).max(0.0), (h - edges.vertical()).max(0.0));
            self.shift(marks, end, -edges.border[3] - edges.padding[3], -edges.border[0] - edges.padding[0]);
            return Some((cw, chh, marks, end, chh));
        }
        if matches!(self.name(id), "svg" | "video" | "audio" | "iframe" | "canvas" | "embed" | "object") {
            // Room kept, at the size the page gives (or the default
            // 300 by 150; a video's own size once known, and an audio's
            // controls' 300 by 54); the browser draws videos in it.
            let attr = |key: &str| self.tree.attribute(id, key).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());
            let own = self.tree.media_sizes.get(&id).map(|&(w, h)| (w as f32, h as f32));
            let default = match self.name(id) {
                "svg" => (attr("width").unwrap_or(0.0), attr("height").unwrap_or(0.0)),
                "audio" => (300.0, 54.0),
                "video" => match (attr("width"), attr("height"), own) {
                    (Some(w), Some(h), _) => (w, h),
                    (Some(w), None, Some((vw, vh))) => (w, w * vh / vw.max(1.0)),
                    (None, Some(h), Some((vw, vh))) => (h * vw / vh.max(1.0), h),
                    (None, None, Some(size)) => size,
                    (w, h, _) => (w.unwrap_or(300.0), h.unwrap_or(150.0)),
                },
                _ => (attr("width").unwrap_or(300.0), attr("height").unwrap_or(150.0)),
            };
            let ratio = b.aspect_ratio.or_else(|| (default.1 > 0.0).then(|| default.0 / default.1));
            let (w, h) = match (css_w, css_h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, ratio.map_or(default.1, |r| w / r)),
                (None, Some(h)) => (ratio.map_or(default.0, |r| h * r), h),
                (None, None) => default,
            };
            let (w, h) = fit_within(w, h);
            let marks = self.marks();
            return Some((w.min(container.max(0.0)).max(0.0), h.max(0.0), marks, marks, h));
        }
        None
    }

    /// Where a button the page styled has its baseline, from its border
    /// box's top: its words', in the middle of it, as in Chrome.
    fn button_baseline(&self, id: Id, style: &Style, edges: &Edges, height: f32) -> Option<f32> {
        let index = self.fields.get(&id)?;
        let field = &self.document.fields[index];
        if !matches!(field.control, Control::Submit | Control::Button) || !page_styled_button(style) || layout::button_label(field).is_empty() {
            return None;
        }
        let (above, below, _, _) = self.line_box(style);
        let inside = height - edges.vertical();
        Some(edges.border[0] + edges.padding[0] + (inside - above - below) / 2.0 + above)
    }

    // Painting.

    /// A box's background and borders (drawn under what's in it, as they
    /// come in an earlier box's order).
    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, id: Id, style: &Style, edges: &Edges, x: f32, y: f32, width: f32, height: f32, group: u32, sequence: u32) {
        let opacity = self.groups.get(group as usize).map_or(1.0, |g| g.opacity);
        let alpha = |a: u8| (a as f32 * opacity).round().clamp(0.0, 255.0) as u8;
        let group = if style.visible { group } else { HIDDEN };
        let (x, y, w, h) = (x.round() as i32, y.round() as i32, width.round() as i32, height.round() as i32);
        if w <= 0 || h <= 0 {
            return;
        }
        let radius = style.boxes.radius.of(width.min(height)).unwrap_or(0.0).min(width.min(height) / 2.0).max(0.0).round() as i32;
        let [top, right, bottom, left] = edges.border.map(|b| b.round() as i32);
        let colors: [u32; 4] = core::array::from_fn(|i| style.boxes.border_color[i].or(style.color).unwrap_or(0x000000));
        let clear = style.boxes.border_clear;
        let uniform = top > 0 && top == right && top == bottom && top == left && colors.iter().all(|c| *c == colors[0]) && !clear.iter().any(|&c| c);
        if radius > 0 && uniform {
            // A rounded border: its colour, with the inside over it (the
            // background, or what's behind the box).
            let inside = style.background.unwrap_or_else(|| self.backdrop(id));
            self.push_decoration(Decoration::Fill { x, y, width: w, height: h, color: colors[0], radius, alpha: alpha(255) }, group, sequence);
            self.push_decoration(Decoration::Fill { x: x + left, y: y + top, width: w - left - right, height: h - top - bottom, color: inside, radius: (radius - top).max(0), alpha: alpha(255) }, group, sequence);
            return;
        }
        if let Some((color, a)) = style.boxes.fill.filter(|_| !style.boxes.masked) {
            self.push_decoration(Decoration::Fill { x, y, width: w, height: h, color, radius, alpha: alpha(a) }, group, sequence);
        }
        for (i, (bx, by, bw, bh)) in [(x, y, w, top), (x + w - right, y, right, h), (x, y + h - bottom, w, bottom), (x, y, left, h)].into_iter().enumerate() {
            if bw > 0 && bh > 0 && !clear[i] {
                self.push_decoration(Decoration::Fill { x: bx, y: by, width: bw, height: bh, color: colors[i], radius: 0, alpha: alpha(255) }, group, sequence);
            }
        }
    }

    /// The background colour behind a box: its nearest ancestor's (white if
    /// none has one).
    fn backdrop(&self, id: Id) -> u32 {
        let mut current = self.parent(id);
        let mut steps = 0;
        while let Some(p) = current {
            if let Some(color) = self.style(p).and_then(|s| s.background) {
                return color;
            }
            current = self.parent(p);
            steps += 1;
            if steps > 200 {
                break;
            }
        }
        0xFFFFFF
    }

    /// A list item's marker, before its first line.
    fn marker(&mut self, id: Id, style: &Style, (content_x, content_right): (f32, f32), content_y: f32, baseline: Option<f32>) {
        let parent = self.parent(id).filter(|&p| p < self.parts);
        let numbered = parent.and_then(|p| self.tree.name(p)) == Some("ol");
        let text = if numbered {
            let start = parent.and_then(|p| self.tree.attribute(p, "start")).and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(1);
            let before = parent.map_or(0, |p| self.tree.element_children(p).iter().take_while(|&&c| c != id).filter(|&&c| self.tree.name(c) == Some("li")).count());
            format!("{}.", start + before as i32)
        } else {
            String::from("•")
        };
        let spec = self.spec(style);
        let font = self.measure.face(&spec);
        let width = self.measure.width(&text, &spec);
        let metrics = self.measure.metrics(&spec);
        let baseline = baseline.unwrap_or(content_y + metrics.ascent);
        let color = style.color;
        // (Before the item's start: on its right if its text runs right to
        // left.)
        let x = if style.rtl { content_right + 8.0 } else { content_x - width - 8.0 };
        let piece = Piece {
            x: x.round() as i32,
            y: (baseline - metrics.ascent).round() as i32,
            width: width.round() as i32,
            height: (metrics.ascent + metrics.descent).round() as i32 + 2,
            text,
            font,
            role: Role::Faint,
            node: Some(self.element(id)),
            color,
            underline: false,
            strike: false,
            spec,
        };
        self.push_piece(piece, style.visible);
    }

    /// The font text in this style is in.
    fn spec(&self, style: &Style) -> FontSpec {
        FontSpec { size: style.size, weight: style.weight, italic: style.italic, mono: style.mono }
    }

    /// Moves and scales a box (and what's in it) as its `transform` says,
    /// about its centre.
    fn transform(&mut self, start: Marks, to: Marks, moved: crate::css::Moved, rect: (f32, f32, f32, f32)) {
        let (x, y, w, h) = rect;
        let dx = moved.x.of(w).unwrap_or(0.0);
        let dy = moved.y.of(h).unwrap_or(0.0);
        let (sx, sy) = moved.scale;
        if (sx - 1.0).abs() > 0.001 || (sy - 1.0).abs() > 0.001 {
            let (cx, cy) = (x + w / 2.0, y + h / 2.0);
            let scale_x = |v: i32| (cx + (v as f32 - cx) * sx).round() as i32;
            let scale_y = |v: i32| (cy + (v as f32 - cy) * sy).round() as i32;
            for d in &mut self.page.decorations[start.decorations..to.decorations] {
                if let Decoration::Fill { x, y, width, height, .. } = d {
                    let (nx, ny) = (scale_x(*x), scale_y(*y));
                    *width = (scale_x(*x + *width) - nx).max(0);
                    *height = (scale_y(*y + *height) - ny).max(0);
                    (*x, *y) = (nx, ny);
                }
            }
            for i in &mut self.page.images[start.images..to.images] {
                let (nx, ny) = (scale_x(i.x), scale_y(i.y));
                i.width = (scale_x(i.x + i.width) - nx).max(1);
                i.height = (scale_y(i.y + i.height) - ny).max(1);
                (i.x, i.y) = (nx, ny);
            }
            for p in &mut self.page.pieces[start.pieces..to.pieces] {
                let (nx, ny) = (scale_x(p.x), scale_y(p.y));
                p.spec.size *= sy;
                p.font = self.measure.face(&p.spec);
                p.width = self.measure.width(&p.text, &p.spec).round() as i32;
                (p.x, p.y) = (nx, ny);
            }
            for f in &mut self.page.frames[start.frames..to.frames] {
                let (nx, ny) = (cx + (f.x - cx) * sx, cy + (f.y - cy) * sy);
                f.width *= sx;
                f.height *= sy;
                (f.x, f.y) = (nx, ny);
            }
        }
        self.shift(start, to, dx, dy);
    }

    // Finishing.

    /// The order paint groups are drawn in (CSS's paint order, Appendix E
    /// of CSS 2): in each stacking context, its background, contexts with
    /// a negative z-index, what's in the flow, floats, positioned boxes
    /// (and contexts of z-index 0) in the tree's order, then contexts with
    /// a positive z-index.
    fn paint_order(&self) -> Vec<usize> {
        let n = self.groups.len();
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (g, group) in self.groups.iter().enumerate() {
            if let Some(p) = group.parent
                && p < n
                && p != g
            {
                children[p].push(g);
            }
        }
        // Each group's stacking context: the nearest context above it.
        let context_of = |g: usize| -> usize {
            let mut current = self.groups[g].parent;
            let mut steps = 0;
            while let Some(p) = current {
                if matches!(self.groups[p].kind, GroupKind::Context | GroupKind::Root) {
                    return p;
                }
                current = self.groups[p].parent;
                steps += 1;
                if steps > 10_000 {
                    break;
                }
            }
            0
        };
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); n];
        for g in 1..n {
            if matches!(self.groups[g].kind, GroupKind::Positioned | GroupKind::Context) {
                members[context_of(g)].push(g);
            }
        }
        let mut order = Vec::with_capacity(n);
        let mut stack: Vec<Step> = vec![Step::Context(0)];
        let mut guard = 0;
        while let Some(step) = stack.pop() {
            guard += 1;
            if guard > 4 * n + 16 {
                break;
            }
            match step {
                Step::Unit(g) => {
                    // A group and the clip groups and floats painted with
                    // it.
                    order.push(g);
                    let mut later = Vec::new();
                    for &c in children[g].iter() {
                        if self.groups[c].kind == GroupKind::Clip {
                            later.push(Step::Unit(c));
                        }
                    }
                    for &c in children[g].iter() {
                        if self.groups[c].kind == GroupKind::Float {
                            later.push(Step::Unit(c));
                        }
                    }
                    stack.extend(later.into_iter().rev());
                }
                Step::Context(c) => {
                    let mut steps = Vec::new();
                    for &b in children[c].iter() {
                        if self.groups[b].kind == GroupKind::Background {
                            steps.push(Step::Leaf(b));
                        }
                    }
                    let mut negative: Vec<usize> = members[c].iter().copied().filter(|&m| self.groups[m].kind == GroupKind::Context && self.groups[m].z < 0).collect();
                    negative.sort_by_key(|&m| self.groups[m].z);
                    steps.extend(negative.into_iter().map(Step::Context));
                    steps.push(Step::Unit(c));
                    for &m in members[c].iter() {
                        let group = &self.groups[m];
                        if group.kind == GroupKind::Positioned {
                            steps.push(Step::Unit(m));
                        } else if group.z == 0 {
                            steps.push(Step::Context(m));
                        }
                    }
                    let mut positive: Vec<usize> = members[c].iter().copied().filter(|&m| self.groups[m].kind == GroupKind::Context && self.groups[m].z > 0).collect();
                    positive.sort_by_key(|&m| self.groups[m].z);
                    steps.extend(positive.into_iter().map(Step::Context));
                    stack.extend(steps.into_iter().rev());
                }
                Step::Leaf(g) => order.push(g),
            }
        }
        // Anything left out (it shouldn't be) goes last.
        let mut seen = vec![false; n];
        for &g in &order {
            seen[g] = true;
        }
        for (g, seen) in seen.iter().enumerate() {
            if !seen {
                order.push(g);
            }
        }
        order
    }

    fn finish(mut self) -> Page {
        // Sticky boxes: their place, and the box they stay in.
        for (mover, id, parent) in core::mem::take(&mut self.sticky) {
            let Some(style) = self.style(id) else { continue };
            let element = self.element(id);
            let frame = self.page.frames.iter().find(|f| f.node == element).copied();
            let within = parent.map(|p| self.element(p)).and_then(|p| self.page.frames.iter().find(|f| f.node == p).copied());
            let (Some(frame), Some(within)) = (frame, within) else { continue };
            let area = |x: f32, y: f32, w: f32, h: f32| Area { x: x.round() as i32, y: y.round() as i32, width: w.round() as i32, height: h.round() as i32 };
            let inner = area(
                within.x + within.border[3] + within.padding[3],
                within.y + within.border[0] + within.padding[0],
                within.width - within.border[1] - within.border[3] - within.padding[1] - within.padding[3],
                within.height - within.border[0] - within.border[2] - within.padding[0] - within.padding[2],
            );
            let inset = |l: Length| l.of(self.viewport.1).map(|v| v.round() as i32);
            self.page.movers[mover].kind = Moving::Sticky { area: area(frame.x, frame.y, frame.width, frame.height), within: inner, top: inset(style.boxes.inset[0]), bottom: inset(style.boxes.inset[2]) };
        }
        let order = self.paint_order();
        let mut rank = vec![0u32; self.groups.len()];
        for (r, &g) in order.iter().enumerate() {
            rank[g] = r as u32;
        }
        let hidden: Vec<bool> = self.groups.iter().map(|g| g.hidden).collect();
        // Each list in paint order: by group, and decorations by box.
        let keep = |tag: u32| tag != HIDDEN && !hidden.get(tag as usize).copied().unwrap_or(true);
        let key = |tag: u32| rank.get(tag as usize).copied().unwrap_or(u32::MAX);
        fn sorted<T>(items: Vec<T>, tags: &[u32], keep: &dyn Fn(u32) -> bool, key: &dyn Fn(u32) -> u32) -> (Vec<T>, Vec<u32>) {
            let mut paired: Vec<(u32, T)> = items.into_iter().zip(tags.iter().copied()).filter(|(_, t)| keep(*t)).map(|(item, t)| (t, item)).collect();
            paired.sort_by_key(|(t, _)| key(*t));
            let tags = paired.iter().map(|(t, _)| *t).collect();
            (paired.into_iter().map(|(_, item)| item).collect(), tags)
        }
        let pieces = core::mem::take(&mut self.page.pieces);
        let (pieces, piece_tags) = sorted(pieces, &self.piece_groups, &keep, &key);
        let images = core::mem::take(&mut self.page.images);
        let (images, image_tags) = sorted(images, &self.image_groups, &keep, &key);
        let fields = core::mem::take(&mut self.page.fields);
        let (fields, field_tags) = sorted(fields, &self.field_groups, &keep, &key);
        let decorations = core::mem::take(&mut self.page.decorations);
        let mut paired: Vec<((u32, u32), Decoration)> = decorations.into_iter().zip(self.decoration_groups.iter().copied()).filter(|(_, (g, _))| keep(*g)).map(|(d, t)| (t, d)).collect();
        paired.sort_by_key(|((g, s), _)| (key(*g), *s));
        let decoration_tags: Vec<u32> = paired.iter().map(|((g, _), _)| *g).collect();
        self.page.decorations = paired.into_iter().map(|(_, d)| d).collect();
        self.page.pieces = pieces;
        self.page.images = images;
        self.page.fields = fields;
        // A layer for each group, in paint order.
        let range = |tags: &[u32], group: u32| {
            let r = key(group);
            let start = tags.partition_point(|t| key(*t) < r);
            let end = tags.partition_point(|t| key(*t) <= r);
            start..end
        };
        let mut layer_of = vec![0usize; self.groups.len()];
        self.page.layers = order
            .iter()
            .enumerate()
            .map(|(i, &g)| {
                layer_of[g] = i;
                let group = &self.groups[g];
                Layer {
                    pieces: range(&piece_tags, g as u32),
                    decorations: range(&decoration_tags, g as u32),
                    images: range(&image_tags, g as u32),
                    fields: range(&field_tags, g as u32),
                    clip: None,
                    clip_box: group.clip,
                    mover: group.mover,
                }
            })
            .collect();
        for (f, frame) in self.page.frames.iter_mut().enumerate() {
            let g = self.frame_groups.get(f).copied().unwrap_or(0) as usize;
            frame.layer = layer_of.get(g).copied().unwrap_or(0) as u32;
        }
        // (The page is kept as long as it's shown: without the room its
        // lists grew into.)
        self.page.frames.shrink_to_fit();
        self.page.layers.shrink_to_fit();
        self.page.index_frames();
        // How tall the page is: the root's box, and what sticks out of it
        // (but not what's fixed, or cut off).
        let mut height = self.root_height;
        for layer in &self.page.layers {
            if layer.clip_box.is_some() || layer.mover.is_some_and(|m| matches!(self.page.movers[m].kind, Moving::Fixed)) {
                continue;
            }
            for p in &self.page.pieces[layer.pieces.clone()] {
                height = height.max((p.y + p.height) as f32);
            }
            for i in &self.page.images[layer.images.clone()] {
                height = height.max((i.y + i.height) as f32);
            }
            for d in &self.page.decorations[layer.decorations.clone()] {
                if let Decoration::Fill { y, height: h, .. } = d {
                    height = height.max((*y + *h) as f32);
                }
            }
        }
        self.page.height = height.ceil() as i32 + 24;
        self.page.viewport = (self.viewport.0.round() as i32, self.viewport.1.round() as i32);
        self.page.update_clips();
        self.page.set_scroll(0);
        self.page
    }
}

/// How long the engine's lists were (see [`Engine::rewind`]).
struct Snapshot {
    marks: Marks,
    groups: usize,
    pending: Vec<usize>,
    fixed: usize,
    sticky: usize,
    sequence: u32,
}

/// A step in working out the paint order.
#[derive(Clone, Copy, Debug)]
enum Step {
    Unit(usize),
    Context(usize),
    Leaf(usize),
}

/// What laying out what's inside a box gives.
#[derive(Clone, Copy, Debug, Default)]
struct Flowed {
    height: f32,
    /// The margin left after the last thing in it, and whether it may
    /// collapse through the box's bottom.
    strut: Strut,
    collapsible: bool,
    /// Nothing was placed in it.
    through: bool,
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
