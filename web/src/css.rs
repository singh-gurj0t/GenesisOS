//! Style sheets (CSS): reading them, and working out each element's style
//! (the cascade): which rules pick it (by selector, with `@media` for the
//! window's width and dark or light), which win (`!important`, then the
//! `style` attribute, then specificity, then order), and what's inherited.
//! Custom properties (`--name`) and `var()` work, as sites' colours
//! nowadays come from them.
//!
//! Only what Browser draws is worked out: whether an element shows at all
//! (`display: none`, `visibility`, and the ways sites hide text meant
//! only for screen readers), whether it's a block or runs on in a line,
//! bold, italic, monospace, size, colour, background, alignment,
//! underlines, spacing kept (`white-space: pre`), capitals, and list
//! markers; and its box ([`Boxes`]): margins, padding, borders, sizes,
//! and how it lays out what's in it (flexbox, grid, tables), which
//! `boxes` uses.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::dom::{DOCUMENT, Data, Key, Need, NodeId, PseudoElement, Selector, Tree};

/// A colour as 0xRRGGBB.
pub type Rgb = u32;

/// The most rules kept from all of a page's style sheets, and the deepest
/// `@media` or `var()` nesting followed.
const MAX_RULES: usize = 60_000;
const MAX_NESTING: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Clone)]
struct Rule {
    /// The part of the element it's for (`::before`), if not the element.
    part: Option<PseudoElement>,
    /// Its selector asks about `:hover` and the like.
    stateful: bool,
    selector: Selector,
    /// What the element's ancestors must have, for it to match: where each
    /// counts in `compute`'s filter of them (see `feature_slot`).
    needs: Vec<u16>,
    specificity: (u32, u32, u32),
    declarations: Rc<Vec<Declaration>>,
    /// The `@media` conditions it's inside (all must hold).
    media: Rc<Vec<String>>,
}

/// A style sheet, read. (Its rules are shared by its copies: the page's
/// scripts measure with the same sheets the browser draws with.)
#[derive(Default, Clone)]
pub struct Sheet {
    rules: Rc<Vec<Rule>>,
    /// Sheets it brings in (`@import`), and their media conditions.
    pub imports: Vec<(String, String)>,
}

/// A style sheet being read.
#[derive(Default)]
struct Reading {
    rules: Vec<Rule>,
    imports: Vec<(String, String)>,
}

impl Sheet {
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// What media queries ask about: the page's width (CSS pixels) and whether
/// the desktop is dark.
#[derive(Clone, Copy, Debug)]
pub struct Env {
    pub width: f32,
    pub height: f32,
    pub dark: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Display {
    None,
    Inline,
    Block,
    ListItem,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    /// Lines (but the last) stretched to the whole width.
    Justify,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Transform {
    #[default]
    None,
    Upper,
    Lower,
    Capitalize,
}

/// An element's computed style (what Browser draws of it).
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub display: Display,
    /// It isn't drawn, nor anything in it (`display: none`, hidden, or
    /// text only for screen readers).
    pub hidden: bool,
    /// It has no box at all (`display: none`, or text only for screen
    /// readers); an element that's only `visibility: hidden` keeps its
    /// place on the page.
    pub gone: bool,
    pub bold: bool,
    /// 100 to 900.
    pub weight: u16,
    pub italic: bool,
    pub mono: bool,
    /// The size is monospace's smaller default (13 pixels to 16): the
    /// family is just `monospace` and the page didn't say a size.
    mono_small: bool,
    /// The text's size, in CSS pixels.
    pub size: f32,
    /// The page set the text's size (here or above), rather than the
    /// browser's defaults.
    pub sized: bool,
    /// The text's colour, if the page set one.
    pub color: Option<Rgb>,
    /// This element's own background colour, if it has one.
    pub background: Option<Rgb>,
    /// Lines' alignment, and whether it's the text's start or end
    /// (`start`, `end`, and the default) rather than left or right.
    pub align: Align,
    pub align_logical: bool,
    /// Text runs right to left (`direction: rtl`, `dir="rtl"`).
    pub rtl: bool,
    pub underline: bool,
    pub strike: bool,
    /// Spaces and line breaks kept as they are.
    pub pre: bool,
    /// How spaces and line breaks are kept, and whether lines wrap.
    pub space: Space,
    pub transform: Transform,
    /// No bullets or numbers (`list-style: none`).
    pub no_marker: bool,
    /// How tall each line is, and spacing added between letters and
    /// between words (CSS pixels).
    pub line_height: LineHeight,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    /// How far a block's first line is indented.
    pub indent: Length,
    /// Its box (not inherited).
    pub boxes: Boxes,
    /// `visibility` (inherited, so a child may be visible again).
    pub visible: bool,
    /// What `::before` and `::after` put in (their `content`), if this is
    /// the style of one.
    pub content: Option<String>,
    vars: VarsRef,
}

/// The custom properties a style has: shared down the page, and the same
/// for two styles only when they share them.
#[derive(Clone, Debug)]
struct VarsRef(Rc<Vars>);

impl PartialEq for VarsRef {
    /// The same scope, or scopes setting the same properties over the same
    /// inherited ones (as cousins on a page that sets them per element
    /// do: they can then share a style, and what's in them too).
    fn eq(&self, other: &VarsRef) -> bool {
        let (a, b) = (&*self.0, &*other.0);
        Rc::ptr_eq(&self.0, &other.0)
            || a.depth == b.depth
                && a.own == b.own
                && match (&a.parent, &b.parent) {
                    (Some(p), Some(q)) => Rc::ptr_eq(p, q),
                    (None, None) => true,
                    _ => false,
                }
    }
}

impl VarsRef {
    /// A hash agreeing with `==` (kept with the scope: working it out
    /// for each element would read all of `:root`'s properties, hundreds
    /// on some sites, for each).
    fn hash(&self) -> u64 {
        self.0.hash
    }
}

/// `white-space`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Space {
    #[default]
    Normal,
    /// Spaces run together, lines don't wrap.
    NoWrap,
    /// Spaces and line breaks kept, lines don't wrap.
    Pre,
    /// Spaces and line breaks kept, lines wrap.
    PreWrap,
    /// Line breaks kept, spaces run together, lines wrap.
    PreLine,
}

impl Space {
    pub fn wraps(self) -> bool {
        matches!(self, Space::Normal | Space::PreWrap | Space::PreLine)
    }

    pub fn keeps_spaces(self) -> bool {
        matches!(self, Space::Pre | Space::PreWrap)
    }

    pub fn keeps_breaks(self) -> bool {
        matches!(self, Space::Pre | Space::PreWrap | Space::PreLine)
    }
}

/// `line-height`.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum LineHeight {
    /// As the font says.
    #[default]
    Normal,
    /// Times the text's size (inherited as a factor).
    Factor(f32),
    Px(f32),
}

/// A length that may depend on what holds it.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    /// Of the width of what holds it.
    Percent(f32),
    /// Pixels and a percentage together (`calc()`), kept between a least
    /// and a most if `min()`, `max()` or `clamp()` set them.
    Calc(Calc),
}

/// `calc(px + percent%)`, kept between `low` and `high` pixels (which
/// `min()`, `max()` and `clamp()` set; a percentage in those is left out).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Calc {
    pub px: f32,
    pub percent: f32,
    pub low: f32,
    pub high: f32,
}

impl Default for Calc {
    fn default() -> Calc {
        Calc { px: 0.0, percent: 0.0, low: f32::MIN, high: f32::MAX }
    }
}

impl Calc {
    fn bounded(&self) -> bool {
        self.low > f32::MIN || self.high < f32::MAX
    }
}

impl Length {
    /// In pixels, out of `whole`; `None` for auto.
    pub fn of(self, whole: f32) -> Option<f32> {
        match self {
            Length::Auto => None,
            Length::Px(px) => Some(px),
            Length::Percent(p) => Some(whole * p / 100.0),
            Length::Calc(c) => Some((c.px + whole * c.percent / 100.0).min(c.high).max(c.low)),
        }
    }

    /// Whether it's a size of its own, not depending on what holds it.
    pub fn fixed(self) -> bool {
        match self {
            Length::Px(_) => true,
            Length::Calc(c) => c.percent == 0.0,
            _ => false,
        }
    }

    pub fn is_auto(self) -> bool {
        self == Length::Auto
    }
}

/// How a box lays out what's in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    Inline,
    Block,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    InlineTable,
    Row,
    Cell,
    ListItem,
    /// `display: contents`: no box of its own, what's in it as if it were
    /// in its parent.
    Contents,
    /// `display: flow-root`: a block that keeps its floats in.
    FlowRoot,
    None,
}

impl Kind {
    /// Whether it runs on in a line (rather than being a block).
    pub fn inline_level(self) -> bool {
        matches!(self, Kind::Inline | Kind::InlineBlock | Kind::InlineFlex | Kind::InlineGrid | Kind::InlineTable)
    }
}

/// `position`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// `float` (and the sides `clear` clears).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Side {
    #[default]
    None,
    Left,
    Right,
    Both,
}

/// `overflow` (for each direction).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

/// `object-fit`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Fit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// `vertical-align`.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum VAlign {
    #[default]
    Baseline,
    Middle,
    Top,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
    /// Raised by this many pixels.
    Raise(f32),
}

/// A grid's named areas: how many rows and columns they make, and where
/// each is (first row, first column, rows and columns it spans).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Areas {
    pub rows: usize,
    pub columns: usize,
    pub named: Vec<(String, (usize, usize, usize, usize))>,
}

impl Areas {
    /// `"a a b" "c d d"`: each name's rectangle.
    fn parse(value: &str) -> Option<Areas> {
        let mut grid: Vec<Vec<String>> = Vec::new();
        let mut rest = value;
        while let Some(open) = rest.find(['"', '\'']) {
            let quote = rest.as_bytes()[open] as char;
            let close = rest[open + 1..].find(quote)? + open + 1;
            grid.push(rest[open + 1..close].split_whitespace().map(String::from).collect());
            rest = &rest[close + 1..];
        }
        let columns = grid.iter().map(Vec::len).max()?;
        if grid.is_empty() || columns == 0 {
            return None;
        }
        let mut named: Vec<(String, (usize, usize, usize, usize))> = Vec::new();
        for (r, row) in grid.iter().enumerate() {
            for (c, name) in row.iter().enumerate() {
                if name.chars().all(|ch| ch == '.') {
                    continue;
                }
                match named.iter_mut().find(|(n, _)| n == name) {
                    Some((_, (r0, c0, rows, cols))) => {
                        *rows = (*rows).max(r + 1 - *r0);
                        if c < *c0 {
                            *cols += *c0 - c;
                            *c0 = c;
                        }
                        *cols = (*cols).max(c + 1 - *c0);
                    }
                    None => named.push((name.clone(), (r, c, 1, 1))),
                }
            }
        }
        Some(Areas { rows: grid.len(), columns, named })
    }

    pub fn find(&self, name: &str) -> Option<(usize, usize, usize, usize)> {
        self.named.iter().find(|(n, _)| n == name).map(|(_, a)| *a)
    }
}

/// A 2D `transform`: moved (by lengths, percentages of its own size),
/// scaled, and turned (degrees), about the box's centre.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Moved {
    pub x: Length,
    pub y: Length,
    pub scale: (f32, f32),
    pub rotate: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    Between,
    Around,
    Evenly,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Cross {
    #[default]
    Stretch,
    Start,
    Center,
    End,
}

/// A grid's columns.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Columns {
    #[default]
    None,
    /// Each a length, or a share of what's left (`fr`, negative here).
    Tracks(Vec<f32>),
    /// As many as fit, each at least this wide (`repeat(auto-fill,
    /// minmax(200px, 1fr))`).
    Fill(f32),
}

/// An element's box: what `boxes` lays out.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Boxes {
    pub kind: Kind,
    /// Top, right, bottom, left.
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    pub border: [f32; 4],
    /// Each border's colour (top, right, bottom, left), if set.
    pub border_color: [Option<Rgb>; 4],
    /// Borders too faint to see (`transparent`): they take their room but
    /// aren't drawn.
    pub border_clear: [bool; 4],
    /// How round its corners are (a percentage is of its size).
    pub radius: Length,
    pub width: Length,
    pub min_width: Length,
    pub max_width: Length,
    pub height: Length,
    pub min_height: Length,
    pub max_height: Length,
    /// Widths and heights include padding and border (`box-sizing:
    /// border-box`).
    pub border_box: bool,
    /// Flexbox: a row (or a column), backwards, wrapping, along and
    /// across.
    pub row: bool,
    pub reverse: bool,
    pub wrap: bool,
    pub justify: Justify,
    pub cross: Cross,
    /// A flex or grid item's own `align-self`, and its place in the
    /// order (`order`).
    pub align_self: Option<Cross>,
    pub order: i32,
    /// Between rows, and between columns.
    pub gap: (f32, f32),
    pub grow: f32,
    pub shrink: f32,
    pub basis: Length,
    pub columns: Columns,
    /// A grid's rows (`grid-template-rows`), the least height of rows it
    /// adds (`grid-auto-rows`), and its named areas
    /// (`grid-template-areas`).
    pub rows: Columns,
    pub auto_rows: f32,
    pub areas: Option<Rc<Areas>>,
    /// A grid item's rows, as its columns: the line it starts at, ends at,
    /// or how many it spans; or the named area it goes in.
    pub row_start: i16,
    pub row_end: i16,
    pub row_span: u16,
    pub area: Option<Rc<str>>,
    /// A grid item's columns: the line it starts at (from 1; 0 for
    /// wherever it falls), the line it ends at (negative from the end),
    /// or how many it spans.
    pub column_start: i16,
    pub column_end: i16,
    pub column_span: u16,
    /// `position: absolute` or `fixed`.
    pub out_of_flow: bool,
    pub position: Position,
    /// `top`, `right`, `bottom`, `left`.
    pub inset: [Length; 4],
    pub z_index: Option<i32>,
    pub float: Side,
    pub clear: Side,
    /// Across and down.
    pub overflow: (Overflow, Overflow),
    /// Text that doesn't fit ends in "…" (`text-overflow: ellipsis`).
    pub ellipsis: bool,
    /// Width over height (`aspect-ratio`).
    pub aspect_ratio: Option<f32>,
    pub fit: Fit,
    /// Where in its box a picture sits when it doesn't fill it
    /// (`object-position`): across and down, a percentage of the room left
    /// over or pixels.
    pub fit_position: (Length, Length),
    pub valign: VAlign,
    pub moved: Option<Moved>,
    /// 0 (not seen) to 1.
    pub opacity: f32,
    /// Its background colour and how opaque that is (0 to 255), however
    /// see-through (`Style::background` has only mostly opaque ones).
    pub fill: Option<(Rgb, u8)>,
    /// Its background is cut to a shape (`mask-image`, for icons), which
    /// Browser can't do: not drawn.
    pub masked: bool,
    /// A table's space between cells (`border-spacing`; none when borders
    /// collapse), if set.
    pub spacing: Option<f32>,
}

impl Boxes {
    /// CSS's initial values: no margins or padding, sizes auto, a flex
    /// row whose items may shrink, wholly opaque.
    pub fn initial() -> Boxes {
        Boxes { margin: [Length::Px(0.0); 4], padding: [Length::Px(0.0); 4], row: true, shrink: 1.0, opacity: 1.0, fit_position: (Length::Percent(50.0), Length::Percent(50.0)), ..Boxes::default() }
    }

    /// Whether it's positioned (anything but `position: static`).
    pub fn positioned(&self) -> bool {
        self.position != Position::Static
    }

    /// Whether it cuts off what's in it.
    pub fn clips(&self) -> bool {
        self.overflow != (Overflow::Visible, Overflow::Visible)
    }
}

impl Style {
    fn root() -> Style {
        Style {
            display: Display::Block,
            hidden: false,
            gone: false,
            bold: false,
            weight: 400,
            italic: false,
            mono: false,
            mono_small: false,
            size: 16.0,
            sized: false,
            color: None,
            background: None,
            align: Align::Start,
            align_logical: true,
            rtl: false,
            underline: false,
            strike: false,
            pre: false,
            space: Space::Normal,
            transform: Transform::None,
            no_marker: false,
            line_height: LineHeight::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            indent: Length::Px(0.0),
            boxes: Boxes { kind: Kind::Block, ..Boxes::initial() },
            visible: true,
            content: None,
            vars: VarsRef(Rc::new(Vars::default())),
        }
    }

    /// What an element starts with from its parent: inherited properties
    /// kept, the rest back to their initial values.
    fn inherit(parent: &Style) -> Style {
        Style { display: Display::Inline, hidden: false, gone: false, background: None, boxes: Boxes::initial(), content: None, ..parent.clone() }
    }

    /// Its line height, in pixels (`normal` is `normal`: the font's own,
    /// which only layout knows).
    pub fn line_px(&self) -> Option<f32> {
        match self.line_height {
            LineHeight::Normal => None,
            LineHeight::Factor(f) => Some(f * self.size),
            LineHeight::Px(px) => Some(px),
        }
    }
}

/// Every element's style, by node.
#[derive(Default)]
pub struct Styles {
    /// (Text nodes have none; elements whose styles came out the same
    /// share one, as siblings and cousins mostly do.)
    by_node: Vec<Option<Rc<Style>>>,
    /// The styles of elements' `::before` and `::after` (those with
    /// content).
    pseudo: BTreeMap<(NodeId, PseudoElement), Style>,
    /// The page has style sheets of its own (so it's drawn in its own
    /// colours, not Genesis's).
    pub styled: bool,
    /// Some rule asks about `:hover`, `:focus` or `:active`; and what an
    /// element must match for a change in its state to matter.
    pub stateful: bool,
    states: Vec<Selector>,
    /// What they were worked out for.
    pub env: Env,
}

impl Styles {
    pub fn get(&self, id: NodeId) -> Option<&Style> {
        self.by_node.get(id).and_then(Option::as_deref)
    }

    /// The style of an element's `::before` or `::after`, if it has one
    /// (with content).
    pub fn pseudo(&self, id: NodeId, part: PseudoElement) -> Option<&Style> {
        self.pseudo.get(&(id, part))
    }

    /// Whether the page may look different with the pointer over (or the
    /// focus on, or pressing) other elements: whether an element whose
    /// state changes could be picked by a rule about that state.
    pub fn state_matters(&self, tree: &Tree, before: [Option<NodeId>; 3], after: [Option<NodeId>; 3]) -> bool {
        if !self.stateful {
            return false;
        }
        let chain = |node: Option<NodeId>| {
            let mut out = Vec::new();
            let mut current = node;
            while let Some(n) = current {
                if n == DOCUMENT || out.len() > 200 {
                    break;
                }
                out.push(n);
                current = tree.parent(n);
            }
            out
        };
        let mut changed = Vec::new();
        for k in 0..3 {
            if before[k] == after[k] {
                continue;
            }
            let (old, new) = (chain(before[k]), chain(after[k]));
            changed.extend(old.iter().filter(|n| !new.contains(n)));
            changed.extend(new.iter().filter(|n| !old.contains(n)));
        }
        changed.iter().any(|&n| self.states.iter().any(|s| tree.matches(n, s)))
    }
}

impl Default for Env {
    fn default() -> Env {
        Env { width: 1024.0, height: 768.0, dark: false }
    }
}

// Reading style sheets.

/// The text without its comments.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        match rest[at + 2..].find("*/") {
            Some(end) => rest = &rest[at + 2 + end + 2..],
            None => return out,
        }
        out.push(' ');
    }
    out.push_str(rest);
    out
}

/// Where the bracket or brace opening at `open` closes (skipping strings
/// and what's nested).
fn closing(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut at = open;
    while at < bytes.len() {
        let c = bytes[at];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) if c == b'\\' => at += 1,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            },
        }
        at += 1;
    }
    None
}

/// Where the first of `stops` is, outside strings and brackets.
fn find_top(bytes: &[u8], from: usize, stops: &[u8]) -> Option<usize> {
    let mut at = from;
    let mut quote = None;
    let mut depth = 0usize;
    while at < bytes.len() {
        let c = bytes[at];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) if c == b'\\' => at += 1,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                c if depth == 0 && stops.contains(&c) => return Some(at),
                _ => {}
            },
        }
        at += 1;
    }
    None
}

/// Reads a style sheet.
pub fn parse(text: &str) -> Sheet {
    let text = strip_comments(text);
    let mut sheet = Reading::default();
    read_rules(&text, &mut sheet, &Rc::new(Vec::new()), 0);
    Sheet { rules: Rc::new(sheet.rules), imports: sheet.imports }
}

fn read_rules(text: &str, sheet: &mut Reading, media: &Rc<Vec<String>>, depth: usize) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() && sheet.rules.len() < MAX_RULES {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b';') {
            at += 1;
        }
        if at >= bytes.len() {
            break;
        }
        let Some(stop) = find_top(bytes, at, b"{;}") else { break };
        if bytes[stop] == b'}' {
            // A stray brace: skip it.
            at = stop + 1;
            continue;
        }
        let prelude = text[at..stop].trim();
        if bytes[stop] == b';' {
            // An at-rule without a block (@import, @charset).
            if let Some(rest) = prelude.strip_prefix("@import") {
                let rest = rest.trim();
                let (address, conditions) = import_address(rest);
                if !address.is_empty() {
                    sheet.imports.push((address, conditions));
                }
            }
            at = stop + 1;
            continue;
        }
        let Some(end) = closing(bytes, stop) else { break };
        let body = &text[stop + 1..end];
        at = end + 1;
        if let Some(at_rule) = prelude.strip_prefix('@') {
            let name: String = at_rule.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>().to_ascii_lowercase();
            let condition = at_rule[name.len()..].trim();
            if depth >= MAX_NESTING {
                continue;
            }
            match name.as_str() {
                "media" => {
                    let mut inner = (**media).clone();
                    inner.push(condition.to_ascii_lowercase());
                    read_rules(body, sheet, &Rc::new(inner), depth + 1);
                }
                // Taken as holding: Genesis says it supports what it reads.
                "supports" | "layer" | "container" | "document" | "-moz-document" | "scope" | "starting-style" => read_rules(body, sheet, media, depth + 1),
                // Fonts, animations, pages: nothing Browser draws.
                _ => {}
            }
            continue;
        }
        let declarations = Rc::new(parse_declarations(body));
        if declarations.is_empty() {
            continue;
        }
        if let Some(selector) = Selector::parse_css(prelude) {
            for one in selector.split() {
                let specificity = one.specificity();
                // (Where each need counts in `compute`'s filter, worked out
                // once here: not again for each element it's tried on.)
                let needs = (one.ancestor_needs().iter())
                    .map(|need| match need {
                        Need::Id(id) => feature_slot(0, id),
                        Need::Class(class) => feature_slot(1, class),
                        Need::Name(name) => feature_slot(2, name),
                    } as u16)
                    .collect();
                let (part, stateful) = (one.pseudo_element(), one.stateful());
                sheet.rules.push(Rule { part, stateful, selector: one, needs, specificity, declarations: declarations.clone(), media: media.clone() });
            }
        }
    }
}

/// `url("a.css") screen` or `"a.css"`: the address, and media conditions.
fn import_address(text: &str) -> (String, String) {
    let text = text.trim();
    let (inside, rest) = if let Some(rest) = text.strip_prefix("url(") {
        match rest.find(')') {
            Some(end) => (&rest[..end], &rest[end + 1..]),
            None => return (String::new(), String::new()),
        }
    } else if text.starts_with(['"', '\'']) {
        let quote = text.as_bytes()[0] as char;
        match text[1..].find(quote) {
            Some(end) => (&text[..end + 2], &text[end + 2..]),
            None => return (String::new(), String::new()),
        }
    } else {
        return (String::new(), String::new());
    };
    (inside.trim().trim_matches(['"', '\'']).to_string(), rest.trim().trim_end_matches(';').to_string())
}

/// `color: red; margin: 0 !important`, as declarations. (Rules nested
/// inside, as CSS nesting allows, are skipped.)
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let end = find_top(bytes, at, b";{").unwrap_or(bytes.len());
        if end < bytes.len() && bytes[end] == b'{' {
            // A nested rule: skip it, and what came before it in this part.
            let close = closing(bytes, end).unwrap_or(bytes.len() - 1);
            at = close + 1;
            continue;
        }
        let part = text[at..end].trim();
        at = end + 1;
        let Some((name, value)) = part.split_once(':') else { continue };
        let name = name.trim();
        let name = if name.starts_with("--") { name.to_string() } else { name.to_ascii_lowercase() };
        let mut value = value.trim();
        let mut important = false;
        if let Some(bang) = value.rfind('!')
            && value[bang + 1..].trim().eq_ignore_ascii_case("important")
        {
            important = true;
            value = value[..bang].trim();
        }
        if !name.is_empty() {
            out.push(Declaration { name, value: value.to_string(), important });
        }
    }
    out
}

// Values.

const NAMED: &[(&str, Rgb)] = &[
    ("black", 0x000000), ("white", 0xFFFFFF), ("red", 0xFF0000), ("green", 0x008000), ("blue", 0x0000FF), ("yellow", 0xFFFF00),
    ("orange", 0xFFA500), ("purple", 0x800080), ("gray", 0x808080), ("grey", 0x808080), ("silver", 0xC0C0C0), ("maroon", 0x800000),
    ("navy", 0x000080), ("teal", 0x008080), ("olive", 0x808000), ("lime", 0x00FF00), ("aqua", 0x00FFFF), ("cyan", 0x00FFFF),
    ("fuchsia", 0xFF00FF), ("magenta", 0xFF00FF), ("pink", 0xFFC0CB), ("brown", 0xA52A2A), ("gold", 0xFFD700), ("indigo", 0x4B0082),
    ("violet", 0xEE82EE), ("crimson", 0xDC143C), ("coral", 0xFF7F50), ("salmon", 0xFA8072), ("tomato", 0xFF6347), ("orangered", 0xFF4500),
    ("darkred", 0x8B0000), ("darkgreen", 0x006400), ("darkblue", 0x00008B), ("darkgray", 0xA9A9A9), ("darkgrey", 0xA9A9A9),
    ("lightgray", 0xD3D3D3), ("lightgrey", 0xD3D3D3), ("dimgray", 0x696969), ("dimgrey", 0x696969), ("whitesmoke", 0xF5F5F5),
    ("gainsboro", 0xDCDCDC), ("beige", 0xF5F5DC), ("ivory", 0xFFFFF0), ("khaki", 0xF0E68C), ("lavender", 0xE6E6FA), ("linen", 0xFAF0E6),
    ("skyblue", 0x87CEEB), ("steelblue", 0x4682B4), ("royalblue", 0x4169E1), ("dodgerblue", 0x1E90FF), ("slategray", 0x708090),
    ("slategrey", 0x708090), ("seagreen", 0x2E8B57), ("forestgreen", 0x228B22), ("limegreen", 0x32CD32), ("tan", 0xD2B48C),
    ("chocolate", 0xD2691E), ("sienna", 0xA0522D), ("wheat", 0xF5DEB3), ("snow", 0xFFFAFA), ("aliceblue", 0xF0F8FF),
    ("ghostwhite", 0xF8F8FF), ("honeydew", 0xF0FFF0), ("mintcream", 0xF5FFFA), ("azure", 0xF0FFFF), ("lightblue", 0xADD8E6),
    ("lightgreen", 0x90EE90), ("lightyellow", 0xFFFFE0), ("darkorange", 0xFF8C00), ("deeppink", 0xFF1493), ("hotpink", 0xFF69B4),
    ("turquoise", 0x40E0D0), ("darkslategray", 0x2F4F4F), ("darkslategrey", 0x2F4F4F), ("midnightblue", 0x191970),
    ("cornflowerblue", 0x6495ED), ("firebrick", 0xB22222), ("goldenrod", 0xDAA520), ("rebeccapurple", 0x663399), ("orchid", 0xDA70D6),
    ("plum", 0xDDA0DD), ("lightpink", 0xFFB6C1), ("mistyrose", 0xFFE4E1), ("seashell", 0xFFF5EE), ("oldlace", 0xFDF5E6),
    ("floralwhite", 0xFFFAF0), ("cornsilk", 0xFFF8DC), ("lemonchiffon", 0xFFFACD), ("papayawhip", 0xFFEFD5), ("lightcyan", 0xE0FFFF),
    ("darkcyan", 0x008B8B), ("cadetblue", 0x5F9EA0), ("powderblue", 0xB0E0E6), ("lightsteelblue", 0xB0C4DE), ("darkviolet", 0x9400D3),
    ("darkmagenta", 0x8B008B), ("darkolivegreen", 0x556B2F), ("olivedrab", 0x6B8E23), ("yellowgreen", 0x9ACD32), ("springgreen", 0x00FF7F),
    ("mediumseagreen", 0x3CB371), ("lightslategray", 0x778899), ("lightslategrey", 0x778899), ("darkgoldenrod", 0xB8860B),
    ("peru", 0xCD853F), ("rosybrown", 0xBC8F8F), ("indianred", 0xCD5C5C), ("lightcoral", 0xF08080), ("darksalmon", 0xE9967A),
    ("lightsalmon", 0xFFA07A), ("sandybrown", 0xF4A460), ("burlywood", 0xDEB887), ("navajowhite", 0xFFDEAD), ("bisque", 0xFFE4C4),
    ("moccasin", 0xFFE4B5), ("peachpuff", 0xFFDAB9), ("thistle", 0xD8BFD8), ("mediumpurple", 0x9370DB), ("slateblue", 0x6A5ACD),
    ("darkslateblue", 0x483D8B), ("mediumblue", 0x0000CD), ("deepskyblue", 0x00BFFF), ("lightskyblue", 0x87CEFA), ("teal", 0x008080),
];

/// A colour and how opaque it is (0 to 1).
fn color(text: &str, current: Option<Rgb>) -> Option<(Rgb, f32)> {
    let text = text.trim().to_ascii_lowercase();
    if let Some(hex) = text.strip_prefix('#') {
        let digit = |i: usize| u32::from_str_radix(&hex[i..i + 1], 16).ok();
        let pair = |i: usize| u32::from_str_radix(&hex[i..i + 2], 16).ok();
        return match hex.len() {
            3 | 4 => {
                let (r, g, b) = (digit(0)? * 17, digit(1)? * 17, digit(2)? * 17);
                let alpha = if hex.len() == 4 { digit(3)? as f32 * 17.0 / 255.0 } else { 1.0 };
                Some((r << 16 | g << 8 | b, alpha))
            }
            6 | 8 => {
                let alpha = if hex.len() == 8 { pair(6)? as f32 / 255.0 } else { 1.0 };
                Some((pair(0)? << 16 | pair(2)? << 8 | pair(4)?, alpha))
            }
            _ => None,
        };
    }
    if let Some(open) = text.find('(') {
        let function = text[..open].trim();
        let inside = text[open + 1..].trim_end_matches(')');
        let parts: Vec<&str> = inside.split([',', ' ', '/']).map(str::trim).filter(|p| !p.is_empty()).collect();
        let number = |p: &str| -> Option<f32> {
            match p.strip_suffix('%') {
                Some(n) => n.parse::<f32>().ok().map(|v| v / 100.0),
                None => p.trim_end_matches("deg").parse::<f32>().ok(),
            }
        };
        let alpha = parts.get(3).and_then(|p| number(p)).unwrap_or(1.0).clamp(0.0, 1.0);
        return match function {
            "rgb" | "rgba" if parts.len() >= 3 => {
                let channel = |p: &str| -> Option<u32> {
                    let v = match p.strip_suffix('%') {
                        Some(n) => n.parse::<f32>().ok()? * 2.55,
                        None => p.parse::<f32>().ok()?,
                    };
                    Some(v.clamp(0.0, 255.0) as u32)
                };
                Some((channel(parts[0])? << 16 | channel(parts[1])? << 8 | channel(parts[2])?, alpha))
            }
            "hsl" | "hsla" if parts.len() >= 3 => {
                let h = parts[0].trim_end_matches("deg").parse::<f32>().ok()?;
                let s = number(parts[1])?.clamp(0.0, 1.0);
                let l = number(parts[2])?.clamp(0.0, 1.0);
                Some((hsl(h, s, l), alpha))
            }
            _ => None,
        };
    }
    match text.as_str() {
        "transparent" => Some((0, 0.0)),
        "currentcolor" => current.map(|c| (c, 1.0)),
        name => NAMED.iter().find(|(n, _)| *n == name).map(|&(_, c)| (c, 1.0)),
    }
}

fn hsl(h: f32, s: f32, l: f32) -> Rgb {
    let h = ((h % 360.0) + 360.0) % 360.0 / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((((v + m) * 255.0) + 0.5).max(0.0) as i32).clamp(0, 255) as u32;
    to(r) << 16 | to(g) << 8 | to(b)
}

/// What relative lengths are relative to: the text's size (`em`), the
/// page's (`rem`), and the window's width and height (`vw`, `vh`).
#[derive(Clone, Copy, Debug)]
pub struct Units {
    pub em: f32,
    pub rem: f32,
    pub vw: f32,
    pub vh: f32,
}

impl Units {
    fn plain(env: &Env) -> Units {
        Units { em: 16.0, rem: 16.0, vw: env.width, vh: env.height }
    }
}

/// A number with a unit, in CSS pixels; a percentage is of `em` (for
/// font sizes). `None` if it isn't one.
fn unit_length(number: f32, unit: &str, u: &Units) -> Option<f32> {
    Some(match unit {
        "px" | "" => number,
        "em" => number * u.em,
        "rem" => number * u.rem,
        "%" => number * u.em / 100.0,
        "pt" => number * 4.0 / 3.0,
        "pc" => number * 16.0,
        "in" => number * 96.0,
        "cm" => number * 96.0 / 2.54,
        "mm" => number * 96.0 / 25.4,
        "q" => number * 96.0 / 101.6,
        "ex" | "ch" | "cap" | "ic" => number * u.em / 2.0,
        "lh" | "rlh" => number * u.em * 1.2,
        "vw" | "svw" | "lvw" | "dvw" | "cqw" | "cqi" => number * u.vw / 100.0,
        "vh" | "svh" | "lvh" | "dvh" | "cqh" | "cqb" => number * u.vh / 100.0,
        "vmin" | "svmin" | "dvmin" | "lvmin" => number * u.vw.min(u.vh) / 100.0,
        "vmax" | "svmax" | "dvmax" | "lvmax" => number * u.vw.max(u.vh) / 100.0,
        _ => return None,
    })
}

/// A length in CSS pixels (a percentage is of the text's size).
pub fn length(text: &str, u: &Units) -> Option<f32> {
    let text = text.trim().to_ascii_lowercase();
    if text == "0" {
        return Some(0.0);
    }
    if math_function(&text) {
        let calc = math(&text, u)?;
        return Length::Calc(calc).of(u.em);
    }
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f32 = number.parse().ok()?;
    unit_length(number, unit, u)
}

/// Whether a value is `calc()`, `min()`, `max()` or `clamp()`.
fn math_function(text: &str) -> bool {
    ["calc(", "min(", "max(", "clamp(", "-webkit-calc(", "-moz-calc("].iter().any(|f| text.starts_with(f))
}

/// A value inside `calc()`: a plain number, or a length (pixels and a
/// percentage, perhaps kept between a least and a most).
#[derive(Clone, Copy, Debug)]
enum MathValue {
    Number(f32),
    Length(Calc),
}

/// Reads `calc()`, `min()`, `max()` and `clamp()` (nested, with + - * /
/// and brackets).
fn math(text: &str, u: &Units) -> Option<Calc> {
    let mut reader = MathReader { bytes: text.as_bytes(), at: 0, units: u, depth: 0 };
    let value = reader.sum()?;
    reader.spaces();
    if reader.at != reader.bytes.len() {
        return None;
    }
    match value {
        MathValue::Length(calc) => Some(calc),
        MathValue::Number(0.0) => Some(Calc::default()),
        MathValue::Number(_) => None,
    }
}

struct MathReader<'a> {
    bytes: &'a [u8],
    at: usize,
    units: &'a Units,
    depth: usize,
}

impl MathReader<'_> {
    fn spaces(&mut self) {
        while self.at < self.bytes.len() && self.bytes[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn sum(&mut self) -> Option<MathValue> {
        let mut value = self.product()?;
        loop {
            self.spaces();
            match self.peek() {
                Some(op @ (b'+' | b'-')) => {
                    self.at += 1;
                    let next = self.product()?;
                    let sign = if op == b'+' { 1.0 } else { -1.0 };
                    value = match (value, next) {
                        (MathValue::Number(a), MathValue::Number(b)) => MathValue::Number(a + sign * b),
                        (MathValue::Length(a), MathValue::Length(b)) => MathValue::Length(Calc { px: a.px + sign * b.px, percent: a.percent + sign * b.percent, ..Calc::default() }),
                        // A plain 0 with a length: as if it were 0px.
                        (MathValue::Length(a), MathValue::Number(n)) | (MathValue::Number(n), MathValue::Length(a)) if n == 0.0 => MathValue::Length(a),
                        _ => return None,
                    };
                }
                _ => return Some(value),
            }
        }
    }

    fn product(&mut self) -> Option<MathValue> {
        let mut value = self.factor()?;
        loop {
            self.spaces();
            match self.peek() {
                Some(op @ (b'*' | b'/')) => {
                    self.at += 1;
                    let next = self.factor()?;
                    let times = op == b'*';
                    value = match (value, next) {
                        (MathValue::Number(a), MathValue::Number(b)) if times => MathValue::Number(a * b),
                        (MathValue::Number(a), MathValue::Number(b)) if b != 0.0 => MathValue::Number(a / b),
                        (MathValue::Length(l), MathValue::Number(n)) | (MathValue::Number(n), MathValue::Length(l)) if times => {
                            MathValue::Length(Calc { px: l.px * n, percent: l.percent * n, ..Calc::default() })
                        }
                        (MathValue::Length(l), MathValue::Number(n)) if n != 0.0 => MathValue::Length(Calc { px: l.px / n, percent: l.percent / n, ..Calc::default() }),
                        _ => return None,
                    };
                }
                _ => return Some(value),
            }
        }
    }

    fn factor(&mut self) -> Option<MathValue> {
        self.spaces();
        self.depth += 1;
        if self.depth > 32 {
            return None;
        }
        let result = self.factor_inner();
        self.depth -= 1;
        result
    }

    fn factor_inner(&mut self) -> Option<MathValue> {
        let c = self.peek()?;
        if c == b'(' {
            self.at += 1;
            let value = self.sum()?;
            self.spaces();
            if self.peek() != Some(b')') {
                return None;
            }
            self.at += 1;
            return Some(value);
        }
        let signed = (c == b'-' || c == b'+') && self.bytes.get(self.at + 1).is_some_and(|d| d.is_ascii_digit() || *d == b'.');
        if c.is_ascii_digit() || c == b'.' || signed {
            let start = self.at;
            self.at += 1;
            while self.peek().is_some_and(|d| d.is_ascii_digit() || d == b'.') {
                self.at += 1;
            }
            let number: f32 = core::str::from_utf8(&self.bytes[start..self.at]).ok()?.parse().ok()?;
            let unit_start = self.at;
            while self.peek().is_some_and(|d| d.is_ascii_alphabetic() || d == b'%') {
                self.at += 1;
            }
            let unit = core::str::from_utf8(&self.bytes[unit_start..self.at]).ok()?;
            return Some(match unit {
                "" => MathValue::Number(number),
                "%" => MathValue::Length(Calc { percent: number, ..Calc::default() }),
                unit => MathValue::Length(Calc { px: unit_length(number, unit, self.units)?, ..Calc::default() }),
            });
        }
        if c == b'-' {
            // A minus sign before a bracket or a function.
            self.at += 1;
            return match self.factor()? {
                MathValue::Number(n) => Some(MathValue::Number(-n)),
                MathValue::Length(l) => Some(MathValue::Length(Calc { px: -l.px, percent: -l.percent, ..Calc::default() })),
            };
        }
        // A function.
        let start = self.at;
        while self.peek().is_some_and(|d| d.is_ascii_alphanumeric() || d == b'-') {
            self.at += 1;
        }
        let name = core::str::from_utf8(&self.bytes[start..self.at]).ok()?;
        if self.peek() != Some(b'(') {
            return None;
        }
        self.at += 1;
        let mut arguments = Vec::new();
        loop {
            arguments.push(self.sum()?);
            self.spaces();
            match self.peek()? {
                b',' => self.at += 1,
                b')' => {
                    self.at += 1;
                    break;
                }
                _ => return None,
            }
            if arguments.len() > 16 {
                return None;
            }
        }
        let linear = |v: MathValue| match v {
            MathValue::Number(n) => (n, 0.0),
            MathValue::Length(l) => (l.px, l.percent),
        };
        let all_numbers = arguments.iter().all(|a| matches!(a, MathValue::Number(_)));
        let all_fixed = arguments.iter().all(|a| match a {
            MathValue::Number(_) => true,
            MathValue::Length(l) => l.percent == 0.0 && !l.bounded(),
        });
        let fixed: Vec<f32> = arguments.iter().map(|&a| linear(a).0).collect();
        let wrap = |px: f32| if all_numbers { MathValue::Number(px) } else { MathValue::Length(Calc { px, ..Calc::default() }) };
        match (name, arguments.len()) {
            ("calc" | "-webkit-calc" | "-moz-calc", 1) => Some(arguments[0]),
            ("min", _) if all_fixed => Some(wrap(fixed.iter().copied().fold(f32::MAX, f32::min))),
            ("max", _) if all_fixed => Some(wrap(fixed.iter().copied().fold(f32::MIN, f32::max))),
            ("clamp", 3) if all_fixed => Some(wrap(fixed[1].min(fixed[2]).max(fixed[0]))),
            // With percentages: the first, kept below (min) or above (max)
            // the second.
            ("min", 2) => {
                let (px, percent) = linear(arguments[0]);
                Some(MathValue::Length(Calc { px, percent, high: linear(arguments[1]).0, ..Calc::default() }))
            }
            ("max", 2) => {
                let (px, percent) = linear(arguments[0]);
                Some(MathValue::Length(Calc { px, percent, low: linear(arguments[1]).0, ..Calc::default() }))
            }
            ("clamp", 3) => {
                let (px, percent) = linear(arguments[1]);
                Some(MathValue::Length(Calc { px, percent, low: linear(arguments[0]).0, high: linear(arguments[2]).0 }))
            }
            ("min" | "max", _) => Some(arguments[0]),
            _ => None,
        }
    }
}

fn font_size(text: &str, parent: f32, u: &Units) -> Option<f32> {
    Some(match text.trim().to_ascii_lowercase().as_str() {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent / 1.2,
        "larger" => parent * 1.2,
        other => length(other, &Units { em: parent, ..*u })?,
    })
}

/// The custom properties (`--name`) an element has: those it sets, then
/// those it inherits (a chain, so an element setting one doesn't copy all
/// the page's: sites set hundreds, on many elements).
#[derive(Debug, Default)]
pub struct Vars {
    parent: Option<Rc<Vars>>,
    own: Vec<(String, String)>,
    depth: u16,
    /// A hash of the parent (which one) and what this sets, kept up as
    /// it's set (styles are told apart by it: see `VarsRef`).
    hash: u64,
}

/// `hash` with a custom property set after it.
fn vars_hash(hash: u64, name: &str, value: &str) -> u64 {
    let mut hash = hash;
    for &b in name.as_bytes().iter().chain([0xFF].iter()).chain(value.as_bytes()) {
        hash = (hash ^ b as u64).wrapping_mul(0x0100_0000_01B3);
    }
    (hash ^ 0xFE).wrapping_mul(0x0100_0000_01B3)
}

impl Vars {
    fn get(&self, name: &str) -> Option<&str> {
        let mut scope = Some(self);
        while let Some(s) = scope {
            if let Some((_, value)) = s.own.iter().rev().find(|(n, _)| n == name) {
                return Some(value);
            }
            scope = s.parent.as_deref();
        }
        None
    }

    /// Sets one on an element's style: in its own scope (made on the
    /// first it sets, over what it inherits).
    fn set(vars: &mut Rc<Vars>, name: &str, value: &str) {
        if let Some(own) = Rc::get_mut(vars) {
            own.own.push((name.to_string(), value.to_string()));
            own.hash = vars_hash(own.hash, name, value);
            return;
        }
        let inherited = vars.clone();
        let depth = inherited.depth + 1;
        let start = Rc::as_ptr(&inherited) as u64 ^ (depth as u64) << 48;
        let mut scope = Vars { parent: Some(inherited.clone()), own: vec![(name.to_string(), value.to_string())], depth, hash: vars_hash(start, name, value) };
        // A long chain is put together into one (so looking up stays
        // quick).
        if scope.depth > 24 {
            let mut all: Vec<(String, String)> = Vec::new();
            let mut at = Some(&*inherited);
            while let Some(s) = at {
                for (n, v) in s.own.iter().rev() {
                    if !all.iter().any(|(m, _)| m == n) {
                        all.push((n.clone(), v.clone()));
                    }
                }
                at = s.parent.as_deref();
            }
            all.reverse();
            all.push((name.to_string(), value.to_string()));
            let hash = all.iter().fold(0, |hash, (n, v)| vars_hash(hash, n, v));
            scope = Vars { parent: None, own: all, depth: 0, hash };
        }
        *vars = Rc::new(scope);
    }
}

/// `var(--name, fallback)` replaced by the custom property's value.
fn substitute(value: &str, vars: &Vars, depth: usize) -> Option<String> {
    let Some(at) = value.find("var(") else { return Some(value.to_string()) };
    if depth > MAX_NESTING {
        return None;
    }
    let bytes = value.as_bytes();
    let open = at + 3;
    let close = closing(bytes, open)?;
    let inside = &value[open + 1..close];
    let (name, fallback) = match find_top(inside.as_bytes(), 0, b",") {
        Some(comma) => (inside[..comma].trim(), Some(inside[comma + 1..].trim())),
        None => (inside.trim(), None),
    };
    let replacement = match vars.get(name) {
        Some(found) => substitute(found, vars, depth + 1)?,
        None => substitute(fallback?, vars, depth + 1)?,
    };
    let rest = substitute(&value[close + 1..], vars, depth + 1)?;
    Some(format!("{}{replacement}{rest}", &value[..at]))
}

// Media queries.

/// Whether a media query list holds for `env`.
pub fn media_matches(text: &str, env: &Env) -> bool {
    let text = text.trim().to_ascii_lowercase();
    if text.is_empty() {
        return true;
    }
    text.split(',').any(|query| query_matches(query.trim(), env))
}

fn query_matches(query: &str, env: &Env) -> bool {
    let (negate, query) = match query.strip_prefix("not ") {
        Some(rest) => (true, rest.trim()),
        None => (false, query.strip_prefix("only ").unwrap_or(query).trim()),
    };
    let holds = query.split(" and ").all(|part| {
        let part = part.trim();
        match part {
            "all" | "screen" => true,
            "print" | "speech" | "tv" | "handheld" | "projection" => false,
            _ if part.starts_with('(') => feature(part.trim_start_matches('(').trim_end_matches(')').trim(), env),
            _ => false,
        }
    });
    holds != negate
}

fn feature(text: &str, env: &Env) -> bool {
    let feature = text;
    let units = Units::plain(env);
    let px = |v: &str| length(v, &units);
    if let Some((name, value)) = feature.split_once(':') {
        let (name, value) = (name.trim(), value.trim());
        return match name {
            "min-width" => px(value).is_some_and(|v| env.width >= v),
            "max-width" => px(value).is_some_and(|v| env.width <= v),
            "width" => px(value).is_some_and(|v| env.width == v),
            "min-height" => px(value).is_some_and(|v| env.height >= v),
            "max-height" => px(value).is_some_and(|v| env.height <= v),
            "prefers-color-scheme" => (value == "dark") == env.dark,
            "orientation" => (value == "landscape") == (env.width >= env.height),
            "hover" | "any-hover" => value == "hover",
            "pointer" | "any-pointer" => value == "fine",
            "prefers-reduced-motion" | "prefers-reduced-transparency" | "prefers-contrast" => value == "no-preference",
            "scripting" => value == "enabled",
            "display-mode" => value == "browser",
            "-webkit-min-device-pixel-ratio" | "min-resolution" | "min-device-pixel-ratio" => value.trim_end_matches("dppx").trim_end_matches('x').parse::<f32>().is_ok_and(|v| v <= 1.0),
            _ => false,
        };
    }
    // Range syntax: (width >= 600px), (400px <= width < 1200px).
    if let Some(result) = range(feature, env) {
        return result;
    }
    matches!(feature, "color" | "hover" | "pointer" | "grid")
}

/// A range test, `(width >= 600px)` or `(400px <= width < 1200px)`, if
/// that's what `feature` is.
fn range(feature: &str, env: &Env) -> Option<bool> {
    let mut parts = Vec::new();
    let mut operators = Vec::new();
    let mut rest = feature;
    loop {
        let next = ["<=", ">=", "<", ">", "="].iter().filter_map(|op| rest.find(op).map(|at| (at, *op))).min_by_key(|(at, op)| (*at, core::cmp::Reverse(op.len())));
        match next {
            Some((at, op)) => {
                parts.push(rest[..at].trim());
                operators.push(op);
                rest = &rest[at + op.len()..];
            }
            None => {
                parts.push(rest.trim());
                break;
            }
        }
    }
    if operators.is_empty() {
        return None;
    }
    let units = Units::plain(env);
    let value = |part: &str| match part {
        "width" => Some(env.width),
        "height" => Some(env.height),
        other => length(other, &units),
    };
    let mut holds = true;
    for (i, op) in operators.iter().enumerate() {
        let (a, b) = (value(parts[i])?, value(parts[i + 1])?);
        holds &= match *op {
            "<=" => a <= b,
            ">=" => a >= b,
            "<" => a < b,
            ">" => a > b,
            _ => a == b,
        };
    }
    Some(holds)
}

// The cascade.

/// The browser's own defaults for an element (its style sheet, in
/// effect).
fn defaults(style: &mut Style, tree: &Tree, node: NodeId, name: &str) {
    const BLOCK: &[&str] = &[
        "address", "article", "aside", "blockquote", "body", "center", "dd", "details", "dialog", "div", "dl", "dt", "fieldset", "figcaption",
        "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "html", "main", "nav", "ol", "p", "pre", "section",
        "summary", "table", "tbody", "thead", "tfoot", "tr", "ul", "caption", "legend", "menu", "hgroup", "search", "listing", "xmp", "plaintext",
    ];
    const NONE: &[&str] = &["head", "script", "style", "title", "meta", "link", "template", "noscript", "base", "datalist", "param"];
    // A dialog that isn't open, and what's in a closed `<details>` but its
    // summary, aren't shown.
    let in_closed_details = name != "summary" && tree.parent(node).is_some_and(|p| tree.name(p) == Some("details") && tree.attribute(p, "open").is_none());
    // An `<audio>` without controls shows nothing.
    let closed = name == "dialog" && tree.attribute(node, "open").is_none() || in_closed_details || name == "audio" && tree.attribute(node, "controls").is_none();
    // Which way its text runs (`dir`), as browsers' own style sheet says.
    match tree.attribute(node, "dir").map(|d| d.trim().to_ascii_lowercase()) {
        Some(d) if d == "rtl" => style.rtl = true,
        Some(d) if d == "ltr" => style.rtl = false,
        _ => {}
    }
    style.display = if NONE.contains(&name) || closed || tree.attribute(node, "hidden").is_some() {
        Display::None
    } else if name == "li" {
        Display::ListItem
    } else if BLOCK.contains(&name) {
        Display::Block
    } else {
        Display::Inline
    };
    match name {
        "th" => {
            style.bold = true;
            style.align = Align::Center;
            if tree.attribute(node, "nowrap").is_some() {
                style.space = Space::NoWrap;
            }
        }
        "b" | "strong" | "dt" | "summary" => style.bold = true,
        "i" | "em" | "cite" | "var" | "dfn" | "address" => style.italic = true,
        "code" | "kbd" | "samp" | "tt" => {
            // Monospaced text comes smaller by default (13 pixels to 16),
            // as browsers have it.
            if !style.mono_small && !style.sized {
                style.size *= 13.0 / 16.0;
                style.mono_small = true;
            }
            style.mono = true;
        }
        "pre" | "listing" | "xmp" | "plaintext" => {
            if !style.mono_small && !style.sized {
                style.size *= 13.0 / 16.0;
                style.mono_small = true;
            }
            style.mono = true;
            style.pre = true;
            style.space = Space::Pre;
        }
        "textarea" => style.space = Space::PreWrap,
        "nobr" => style.space = Space::NoWrap,
        "td" if tree.attribute(node, "nowrap").is_some() => style.space = Space::NoWrap,
        "u" | "ins" => style.underline = true,
        "s" | "strike" | "del" => style.strike = true,
        "center" => style.align = Align::Center,
        "small" => style.size /= 1.2,
        "sub" | "sup" => {
            style.size /= 1.2;
            style.boxes.valign = if name == "sub" { VAlign::Sub } else { VAlign::Super };
        }
        "big" => style.size *= 1.2,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            style.bold = true;
            style.size *= [2.0, 1.5, 1.17, 1.0, 0.83, 0.67][(name.as_bytes()[1] - b'1') as usize];
        }
        _ => {}
    }
    if style.bold && style.weight < 600 {
        style.weight = 700;
    }
    // Boxes, as browsers' own style sheets have them.
    let em = |n: f32| Length::Px(n * style.size);
    style.boxes.kind = match style.display {
        Display::None => Kind::None,
        Display::ListItem => Kind::ListItem,
        Display::Block => match name {
            "table" => Kind::Table,
            "tr" => Kind::Row,
            _ => Kind::Block,
        },
        Display::Inline => match name {
            "td" | "th" => Kind::Cell,
            "img" | "input" | "button" | "select" | "textarea" | "video" | "audio" | "iframe" | "canvas" | "svg" => Kind::InlineBlock,
            _ => Kind::Inline,
        },
    };
    let boxes = &mut style.boxes;
    let vertical = |boxes: &mut Boxes, value: Length| {
        boxes.margin[0] = value;
        boxes.margin[2] = value;
    };
    match name {
        "body" => boxes.margin = [Length::Px(8.0); 4],
        "p" | "dl" | "pre" | "listing" | "xmp" => vertical(boxes, em(1.0)),
        "ul" | "ol" | "menu" | "dir" => {
            // (A list in a list has no margins above and below.)
            let mut nested = false;
            let mut up = tree.parent(node);
            while let Some(p) = up {
                if matches!(tree.name(p), Some("ul" | "ol" | "menu" | "dir")) {
                    nested = true;
                    break;
                }
                up = tree.parent(p);
            }
            vertical(boxes, if nested { Length::Px(0.0) } else { em(1.0) });
            boxes.padding[3] = Length::Px(40.0);
        }
        "blockquote" | "figure" => {
            vertical(boxes, em(1.0));
            boxes.margin[1] = Length::Px(40.0);
            boxes.margin[3] = Length::Px(40.0);
        }
        "dd" => boxes.margin[3] = Length::Px(40.0),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => vertical(boxes, em([0.67, 0.83, 1.0, 1.33, 1.67, 2.33][(name.as_bytes()[1] - b'1') as usize])),
        "hr" => {
            boxes.margin = [em(0.5), Length::Auto, em(0.5), Length::Auto];
            boxes.border = [1.0; 4];
            boxes.border_color = [Some(0xC0C0C0); 4];
        }
        "td" | "th" => boxes.padding = [Length::Px(1.0); 4],
        // (Buttons' sizes include their padding and borders, as browsers
        // have it.)
        "button" => boxes.border_box = true,
        "input" if tree.attribute(node, "type").is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "button" | "submit" | "reset")) => boxes.border_box = true,
        "table" => boxes.spacing = Some(2.0),
        "fieldset" => {
            boxes.margin = [Length::Px(0.0), Length::Px(2.0), Length::Px(0.0), Length::Px(2.0)];
            boxes.padding = [em(0.35), em(0.75), em(0.625), em(0.75)];
            boxes.border = [2.0; 4];
            boxes.border_color = [Some(0xC0C0C0); 4];
        }
        _ => {}
    }
    presentational(style, tree, node, name);
}

/// What old HTML says with attributes, which browsers still honour (as
/// the least of style rules): `bgcolor`, `width`, `height`, `align`,
/// `cellpadding`, a table's `border`, `<font color size>`, `<body text>`.
/// (Tables don't take the text alignment around them, as in browsers'
/// quirks mode.)
fn presentational(style: &mut Style, tree: &Tree, node: NodeId, name: &str) {
    let attribute = |key: &str| tree.attribute(node, key);
    if name == "table" {
        (style.align, style.align_logical) = (Align::Start, true);
    }
    if let Some((rgb, _)) = attribute("bgcolor").and_then(|v| color(v, None)) {
        style.background = Some(rgb);
        style.boxes.fill = Some((rgb, 255));
    }
    if name == "body"
        && let Some((rgb, _)) = attribute("text").and_then(|v| color(v, None))
    {
        style.color = Some(rgb);
    }
    if name == "font" {
        if let Some((rgb, _)) = attribute("color").and_then(|v| color(v, None)) {
            style.color = Some(rgb);
        }
        if let Some(size) = attribute("size") {
            let size = size.trim();
            let base: i32 = 3;
            let n = match size.as_bytes().first() {
                Some(b'+') => base + size[1..].parse::<i32>().unwrap_or(0),
                Some(b'-') => base - size[1..].parse::<i32>().unwrap_or(0),
                _ => size.parse().unwrap_or(base),
            };
            style.size = [10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0][(n.clamp(1, 7) - 1) as usize];
            style.sized = true;
        }
    }
    if let Some(align) = attribute("align").map(|a| a.trim().to_ascii_lowercase()) {
        match name {
            "table" if align == "center" => {
                style.boxes.margin[1] = Length::Auto;
                style.boxes.margin[3] = Length::Auto;
            }
            "td" | "th" | "tr" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "caption" | "thead" | "tbody" | "tfoot" => {
                (style.align, style.align_logical) = match align.as_str() {
                    "center" | "middle" => (Align::Center, false),
                    "right" => (Align::End, false),
                    "left" => (Align::Start, false),
                    _ => (Align::Start, true),
                };
            }
            _ => {}
        }
    }
    let size = |value: &str| -> Option<Length> {
        let value = value.trim();
        match value.strip_suffix('%') {
            Some(p) => p.trim().parse().ok().map(Length::Percent),
            None => value.trim_end_matches("px").parse::<f32>().ok().map(Length::Px),
        }
    };
    if matches!(name, "table" | "td" | "th" | "col" | "hr" | "iframe" | "img" | "video" | "canvas" | "embed" | "object")
        && let Some(width) = attribute("width").and_then(size)
    {
        style.boxes.width = width;
    }
    if matches!(name, "table" | "td" | "th" | "tr")
        && let Some(Length::Px(height)) = attribute("height").and_then(size)
    {
        style.boxes.height = Length::Px(height);
    }
    // A picture's (or other replaced element's) size in its attributes is
    // its CSS size, unless the page's style says otherwise (as `height:
    // auto` beside `max-width: 100%` does).
    if matches!(name, "iframe" | "img" | "video" | "canvas" | "embed" | "object")
        && let Some(height) = attribute("height").and_then(size)
    {
        style.boxes.height = height;
    }
    // Cells take their table's cellpadding and border.
    if matches!(name, "td" | "th") {
        let mut table = tree.parent(node);
        while let Some(t) = table {
            if tree.name(t) == Some("table") {
                break;
            }
            table = tree.parent(t);
        }
        if let Some(table) = table {
            if let Some(padding) = tree.attribute(table, "cellpadding").and_then(|p| p.trim().parse::<f32>().ok()) {
                style.boxes.padding = [Length::Px(padding); 4];
            }
            if tree.attribute(table, "border").and_then(|b| b.trim().parse::<f32>().ok()).is_some_and(|b| b > 0.0) {
                style.boxes.border = [1.0; 4];
                style.boxes.border_color = [Some(0x808080); 4];
            }
        }
    }
    if name == "table"
        && let Some(spacing) = attribute("cellspacing").and_then(|s| s.trim().trim_end_matches("px").parse::<f32>().ok())
    {
        style.boxes.spacing = Some(spacing.max(0.0));
    }
    if name == "table"
        && let Some(border) = attribute("border").and_then(|b| b.trim().parse::<f32>().ok())
        && border > 0.0
    {
        style.boxes.border = [border; 4];
        style.boxes.border_color = [Some(0x808080); 4];
    }
}

/// A box length: `auto`, a percentage, a length, or `calc()` and its
/// kin.
fn box_length(text: &str, u: &Units) -> Option<Length> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "auto" | "none" | "initial" | "fit-content" | "max-content" | "min-content" | "stretch" | "-webkit-fill-available" | "-moz-available" => Some(Length::Auto),
        _ if math_function(&lower) => {
            let calc = math(&lower, u)?;
            Some(if calc.percent == 0.0 { Length::Px(calc.px.min(calc.high).max(calc.low)) } else { Length::Calc(calc) })
        }
        _ if lower.starts_with("fit-content(") => box_length(&lower[12..lower.len().saturating_sub(1)], u),
        _ => match lower.strip_suffix('%') {
            Some(percent) => percent.trim().parse().ok().map(Length::Percent),
            None => length(&lower, u).map(Length::Px),
        },
    }
}

/// One to four lengths, as the shorthands give them: top, right, bottom,
/// left.
fn four(value: &str, u: &Units) -> Option<[Length; 4]> {
    let parts: Vec<Length> = split_values(value).into_iter().map(|p| box_length(p, u)).collect::<Option<Vec<_>>>()?;
    Some(match parts.as_slice() {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d, ..] => [*a, *b, *c, *d],
        [] => return None,
    })
}

/// A border shorthand (`1px solid #ccc`): its width (0 for none) and
/// colour.
fn border(value: &str, u: &Units, current: Option<Rgb>) -> (Option<f32>, Option<Rgb>, bool) {
    let mut width = None;
    let mut colour = None;
    let mut clear = false;
    let mut style_none = false;
    for part in split_values(value) {
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "none" | "hidden" => style_none = true,
            "thin" => width = Some(1.0),
            "medium" => width = Some(3.0),
            "thick" => width = Some(5.0),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {}
            _ => {
                if let Some(px) = length(&lower, u) {
                    width = Some(px);
                } else if let Some((rgb, alpha)) = color(part, current)
                    && alpha > 0.15
                {
                    colour = Some(rgb);
                } else if color(part, current).is_some() {
                    // A colour too faint to see: the border takes its
                    // room, but isn't drawn.
                    clear = true;
                }
            }
        }
    }
    if style_none {
        return (Some(0.0), colour, false);
    }
    // A style without a width is a medium border.
    let any_style = split_values(value).iter().any(|p| matches!(p.to_ascii_lowercase().as_str(), "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset"));
    if width.is_none() && any_style {
        width = Some(3.0);
    }
    // A width without a style (`border: 1px #ccc`) draws nothing.
    if !any_style && width.is_some() {
        width = Some(0.0);
    }
    (width, colour, clear)
}

/// A grid's columns, from `grid-template-columns`.
fn columns(value: &str, u: &Units) -> Columns {
    let lower = value.trim().to_ascii_lowercase();
    if let Some(inside) = lower.strip_prefix("repeat(").and_then(|r| r.strip_suffix(')')) {
        let Some((count, track)) = inside.split_once(',') else { return Columns::None };
        let count = count.trim();
        if count == "auto-fill" || count == "auto-fit" {
            // minmax(200px, 1fr): at least 200 pixels each.
            let least = track.trim().strip_prefix("minmax(").and_then(|r| r.split(',').next()).and_then(|t| length(t.trim(), u)).or_else(|| length(track.trim(), u));
            return least.map_or(Columns::None, Columns::Fill);
        }
        let Ok(count) = count.parse::<usize>() else { return Columns::None };
        let tracks: Vec<f32> = split_values(track.trim()).into_iter().filter(|p| !p.starts_with('[')).map(|t| track_size(t, u)).collect();
        if tracks.is_empty() {
            return Columns::None;
        }
        let mut all = Vec::new();
        for _ in 0..count.min(24) {
            all.extend_from_slice(&tracks);
        }
        return Columns::Tracks(all);
    }
    let mut tracks: Vec<f32> = Vec::new();
    for part in split_values(&lower).into_iter().filter(|p| !p.starts_with('[')) {
        // repeat() among other tracks.
        if let Some(inside) = part.strip_prefix("repeat(").and_then(|r| r.strip_suffix(')'))
            && let Some((count, track)) = inside.split_once(',')
            && let Ok(count) = count.trim().parse::<usize>()
        {
            let one: Vec<f32> = split_values(track.trim()).into_iter().map(|t| track_size(t, u)).collect();
            for _ in 0..count.min(24) {
                tracks.extend_from_slice(&one);
            }
            continue;
        }
        tracks.push(track_size(part, u));
    }
    if tracks.is_empty() { Columns::None } else { Columns::Tracks(tracks) }
}

/// A grid track: a length, or a share of what's left (negative: `2fr` is
/// -2, `auto` -1).
fn track_size(track: &str, u: &Units) -> f32 {
    if let Some(fr) = track.strip_suffix("fr") {
        return -fr.trim().parse::<f32>().unwrap_or(1.0);
    }
    if let Some(inside) = track.strip_prefix("minmax(").and_then(|r| r.strip_suffix(')')) {
        // As big as it may be: a share (`fr`, auto), or its most.
        let (low, high) = inside.split_once(',').unwrap_or((inside, inside));
        let high = high.trim();
        return match high {
            _ if high.ends_with("fr") => track_size(high, u),
            "auto" | "max-content" | "min-content" => -1.0,
            _ => length(high, u).unwrap_or_else(|| track_size(low.trim(), u)),
        };
    }
    if let Some(inside) = track.strip_prefix("fit-content(").and_then(|r| r.strip_suffix(')')) {
        return length(inside, u).unwrap_or(-1.0);
    }
    length(track, u).unwrap_or(-1.0)
}

/// `align-items` and `align-self` values.
fn cross(lower: &str) -> Cross {
    match lower.trim_start_matches("safe ").trim_start_matches("unsafe ") {
        "center" => Cross::Center,
        "flex-start" | "start" | "self-start" | "baseline" | "first baseline" | "last baseline" => Cross::Start,
        "flex-end" | "end" | "self-end" => Cross::End,
        _ => Cross::Stretch,
    }
}

/// A grid line (`3`, `-1`, `span 2`): the line, or how many to span.
fn grid_line(text: &str) -> (i16, u16) {
    let text = text.trim();
    if let Some(n) = text.strip_prefix("span") {
        return (0, n.trim().parse::<u16>().unwrap_or(1).clamp(1, 24));
    }
    (text.parse::<i16>().unwrap_or(0).clamp(-25, 25), 0)
}

/// An angle in degrees.
fn angle(text: &str) -> Option<f32> {
    let text = text.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f32 = number.parse().ok()?;
    Some(match unit {
        "deg" | "" => number,
        "turn" => number * 360.0,
        "rad" => number * 57.29578,
        "grad" => number * 0.9,
        _ => return None,
    })
}

/// A `transform`: moves, scales and turns (others, and 3D ones, left
/// out).
fn transformation(lower: &str, u: &Units) -> Option<Moved> {
    if lower == "none" {
        return None;
    }
    let mut moved = Moved { x: Length::Px(0.0), y: Length::Px(0.0), scale: (1.0, 1.0), rotate: 0.0 };
    let add = |into: &mut Length, by: Length| {
        *into = match (*into, by) {
            (Length::Px(a), Length::Px(b)) => Length::Px(a + b),
            (Length::Px(a), Length::Percent(p)) | (Length::Percent(p), Length::Px(a)) => Length::Calc(Calc { px: a, percent: p, ..Calc::default() }),
            (_, other) => other,
        };
    };
    let mut rest = lower;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim();
        let close = rest[open..].find(')')? + open;
        let arguments: Vec<&str> = rest[open + 1..close].split(',').flat_map(|a| a.split_whitespace()).collect();
        let len = |i: usize| arguments.get(i).and_then(|a| box_length(a, u)).unwrap_or(Length::Px(0.0));
        let number = |i: usize, default: f32| arguments.get(i).and_then(|a| a.trim().parse::<f32>().ok()).unwrap_or(default);
        match name {
            "translate" | "translate3d" => {
                add(&mut moved.x, len(0));
                add(&mut moved.y, len(1));
            }
            "translatex" => add(&mut moved.x, len(0)),
            "translatey" => add(&mut moved.y, len(0)),
            "scale" | "scale3d" => {
                let x = number(0, 1.0);
                moved.scale = (moved.scale.0 * x, moved.scale.1 * number(1, x));
            }
            "scalex" => moved.scale.0 *= number(0, 1.0),
            "scaley" => moved.scale.1 *= number(0, 1.0),
            "rotate" | "rotatez" => moved.rotate += arguments.first().and_then(|a| angle(a)).unwrap_or(0.0),
            "matrix" if arguments.len() == 6 => {
                moved.scale = (moved.scale.0 * number(0, 1.0), moved.scale.1 * number(3, 1.0));
                add(&mut moved.x, Length::Px(number(4, 0.0)));
                add(&mut moved.y, Length::Px(number(5, 0.0)));
            }
            _ => {}
        }
        rest = &rest[close + 1..];
    }
    Some(moved)
}

/// The colour a background shows as: its colour, or for a gradient, its
/// first and last colours mixed.
fn background_color(value: &str, current: Option<Rgb>) -> Option<(Rgb, f32)> {
    let lower = value.to_ascii_lowercase();
    if let Some(at) = lower.find("gradient(") {
        let inside = &lower[at + 9..];
        let stops: Vec<(Rgb, f32)> = split_top(inside.trim_end_matches(')'), b',').iter().filter_map(|part| split_values(part).into_iter().find_map(|p| color(p, current))).collect();
        let (first, last) = (stops.first()?, stops.last()?);
        let mix = |shift: u32| ((((first.0 >> shift) & 0xFF) + ((last.0 >> shift) & 0xFF)) / 2) << shift;
        return Some((mix(16) | mix(8) | mix(0), (first.1 + last.1) / 2.0));
    }
    split_values(value).into_iter().rev().find_map(|part| color(part, current))
}

/// A value's parts, split at commas (or `stop`) outside brackets.
fn split_top(value: &str, stop: u8) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut at = 0;
    loop {
        let end = find_top(bytes, at, &[stop]).unwrap_or(bytes.len());
        parts.push(value[at..end].trim());
        if end >= bytes.len() {
            break;
        }
        at = end + 1;
    }
    parts
}

/// Box properties: margins, padding, borders, sizes, positions, flexbox
/// and grid.
fn apply_box(style: &mut Style, name: &str, value: &str, lower: &str, context: &Context) {
    let u = Units { em: style.size, rem: context.root_size, vw: context.env.width, vh: context.env.height };
    let one = |v: &str| box_length(v, &u);
    let current = style.color;
    let boxes = &mut style.boxes;
    let side = |n: &str| match n {
        "top" | "block-start" => Some(0),
        "right" | "inline-end" => Some(1),
        "bottom" | "block-end" => Some(2),
        "left" | "inline-start" => Some(3),
        _ => None,
    };
    match name {
        "display" => {
            let mut words = lower.split_whitespace();
            boxes.kind = match (words.next().unwrap_or(""), words.next()) {
                ("none", _) => Kind::None,
                ("inline", Some("flex")) | ("inline-flex" | "-webkit-inline-box" | "-ms-inline-flexbox", _) => Kind::InlineFlex,
                ("inline", Some("grid")) | ("inline-grid", _) => Kind::InlineGrid,
                ("inline", Some("table")) | ("inline-table", _) => Kind::InlineTable,
                ("inline", Some("block" | "flow-root")) | ("inline-block", _) => Kind::InlineBlock,
                ("flex" | "-webkit-box" | "-ms-flexbox" | "-webkit-flex", _) | ("block", Some("flex")) => Kind::Flex,
                ("grid", _) | ("block", Some("grid")) => Kind::Grid,
                ("table", _) => Kind::Table,
                ("table-row", _) => Kind::Row,
                ("table-cell", _) => Kind::Cell,
                ("table-row-group" | "table-header-group" | "table-footer-group", _) => Kind::Block,
                ("list-item", _) => Kind::ListItem,
                ("contents", _) => Kind::Contents,
                ("flow-root", _) | ("block", Some("flow-root")) => Kind::FlowRoot,
                ("inline" | "ruby", _) => Kind::Inline,
                _ => Kind::Block,
            };
        }
        "margin" => {
            if let Some(all) = four(value, &u) {
                boxes.margin = all;
            }
        }
        "padding" => {
            if let Some(all) = four(value, &u) {
                boxes.padding = all;
            }
        }
        "inset" => {
            if let Some(all) = four(value, &u) {
                boxes.inset = all;
            }
        }
        "margin-inline" | "padding-inline" | "margin-block" | "padding-block" | "inset-inline" | "inset-block" => {
            let parts: Vec<Length> = split_values(value).into_iter().filter_map(one).collect();
            let (first, second) = match parts.as_slice() {
                [a] => (*a, *a),
                [a, b, ..] => (*a, *b),
                [] => return,
            };
            let list = if name.starts_with("margin") {
                &mut boxes.margin
            } else if name.starts_with("padding") {
                &mut boxes.padding
            } else {
                &mut boxes.inset
            };
            if name.ends_with("inline") {
                list[3] = first;
                list[1] = second;
            } else {
                list[0] = first;
                list[2] = second;
            }
        }
        "top" | "right" | "bottom" | "left" | "inset-block-start" | "inset-inline-end" | "inset-block-end" | "inset-inline-start" => {
            let index = side(name.trim_start_matches("inset-")).unwrap_or(0);
            if let Some(l) = one(value) {
                boxes.inset[index] = l;
            }
        }
        "border" => {
            let (width, colour, clear) = border(value, &u, current);
            boxes.border = [width.unwrap_or(0.0); 4];
            boxes.border_color = [colour.or(current); 4];
            boxes.border_clear = [clear; 4];
        }
        "border-width" => {
            let parts: Vec<f32> = split_values(lower)
                .into_iter()
                .filter_map(|p| match p {
                    "thin" => Some(1.0),
                    "medium" => Some(3.0),
                    "thick" => Some(5.0),
                    _ => length(p, &u),
                })
                .collect();
            let all = match parts.as_slice() {
                [a] => [*a; 4],
                [a, b] => [*a, *b, *a, *b],
                [a, b, c] => [*a, *b, *c, *b],
                [a, b, c, d, ..] => [*a, *b, *c, *d],
                [] => return,
            };
            boxes.border = all;
        }
        "border-color" => {
            let parts: Vec<Option<(Rgb, f32)>> = split_values(value).into_iter().map(|p| color(p, current)).collect();
            let all: [Option<(Rgb, f32)>; 4] = match parts.as_slice() {
                [a] => [*a; 4],
                [a, b] => [*a, *b, *a, *b],
                [a, b, c] => [*a, *b, *c, *b],
                [a, b, c, d, ..] => [*a, *b, *c, *d],
                [] => return,
            };
            for (i, part) in all.into_iter().enumerate() {
                if let Some((rgb, alpha)) = part {
                    boxes.border_color[i] = Some(rgb);
                    boxes.border_clear[i] = alpha <= 0.15;
                }
            }
        }
        "border-style" => {
            let parts: Vec<&str> = split_values(lower);
            let none = |p: &&str| matches!(*p, "none" | "hidden");
            let flags: [bool; 4] = match parts.as_slice() {
                [a] => [none(a); 4],
                [a, b] => [none(a), none(b), none(a), none(b)],
                [a, b, c] => [none(a), none(b), none(c), none(b)],
                [a, b, c, d, ..] => [none(a), none(b), none(c), none(d)],
                [] => return,
            };
            for (i, gone) in flags.iter().enumerate() {
                if *gone {
                    boxes.border[i] = 0.0;
                }
            }
        }
        "border-radius" => {
            if let Some(first) = split_values(value).first().map(|f| f.split('/').next().unwrap_or(""))
                && let Some(l) = one(first)
            {
                boxes.radius = l;
            }
        }
        "border-top-left-radius" | "border-top-right-radius" | "border-bottom-left-radius" | "border-bottom-right-radius" | "border-start-start-radius" | "border-start-end-radius" => {
            // One rounded corner rounds the box (Browser rounds all four).
            if let Some(l) = split_values(value).first().and_then(|f| one(f))
                && boxes.radius.of(0.0).is_none_or(|r| r == 0.0)
            {
                boxes.radius = l;
            }
        }
        "width" | "inline-size" => boxes.width = one(value).unwrap_or(boxes.width),
        "min-width" | "min-inline-size" => boxes.min_width = one(value).unwrap_or(boxes.min_width),
        "max-width" | "max-inline-size" => boxes.max_width = one(value).unwrap_or(boxes.max_width),
        "height" | "block-size" => boxes.height = one(value).unwrap_or(boxes.height),
        "min-height" | "min-block-size" => boxes.min_height = one(value).unwrap_or(boxes.min_height),
        "max-height" | "max-block-size" => boxes.max_height = one(value).unwrap_or(boxes.max_height),
        "box-sizing" | "-webkit-box-sizing" | "-moz-box-sizing" => boxes.border_box = lower == "border-box",
        "flex-direction" | "-webkit-flex-direction" => {
            boxes.row = lower.starts_with("row");
            boxes.reverse = lower.ends_with("reverse");
        }
        "flex-wrap" | "-webkit-flex-wrap" => boxes.wrap = lower.starts_with("wrap"),
        "flex-flow" => {
            for part in lower.split_whitespace() {
                match part {
                    "row" | "row-reverse" => (boxes.row, boxes.reverse) = (true, part.ends_with("reverse")),
                    "column" | "column-reverse" => (boxes.row, boxes.reverse) = (false, part.ends_with("reverse")),
                    "wrap" | "wrap-reverse" => boxes.wrap = true,
                    "nowrap" => boxes.wrap = false,
                    _ => {}
                }
            }
        }
        "justify-content" | "-webkit-justify-content" => {
            boxes.justify = match lower.trim_start_matches("safe ").trim_start_matches("unsafe ") {
                "center" => Justify::Center,
                "flex-end" | "end" | "right" => Justify::End,
                "space-between" => Justify::Between,
                "space-around" => Justify::Around,
                "space-evenly" => Justify::Evenly,
                _ => Justify::Start,
            }
        }
        "align-items" | "-webkit-align-items" => boxes.cross = cross(lower),
        "align-self" | "-webkit-align-self" => boxes.align_self = (lower != "auto").then(|| cross(lower)),
        "place-items" => boxes.cross = cross(lower.split_whitespace().next().unwrap_or("")),
        "order" => boxes.order = lower.parse().unwrap_or(0),
        "gap" | "grid-gap" => {
            let parts: Vec<f32> = split_values(value).into_iter().filter_map(|p| length(p, &u)).collect();
            boxes.gap = match parts.as_slice() {
                [a] => (*a, *a),
                [a, b, ..] => (*a, *b),
                [] => boxes.gap,
            };
        }
        "row-gap" | "grid-row-gap" => boxes.gap.0 = length(lower, &u).unwrap_or(boxes.gap.0),
        "column-gap" | "grid-column-gap" => boxes.gap.1 = length(lower, &u).unwrap_or(boxes.gap.1),
        "flex" | "-webkit-flex" => match lower {
            "none" => (boxes.grow, boxes.shrink, boxes.basis) = (0.0, 0.0, Length::Auto),
            "auto" => (boxes.grow, boxes.shrink, boxes.basis) = (1.0, 1.0, Length::Auto),
            _ => {
                let parts = split_values(lower);
                let mut numbers = parts.iter().filter_map(|p| p.parse::<f32>().ok());
                boxes.grow = numbers.next().unwrap_or(1.0);
                boxes.shrink = numbers.next().unwrap_or(1.0);
                boxes.basis = parts.iter().filter(|p| p.parse::<f32>().is_err()).find_map(|p| one(p)).unwrap_or(Length::Px(0.0));
            }
        },
        "flex-grow" | "-webkit-flex-grow" => boxes.grow = lower.parse().unwrap_or(boxes.grow),
        "flex-shrink" | "-webkit-flex-shrink" => boxes.shrink = lower.parse().unwrap_or(boxes.shrink),
        "flex-basis" | "-webkit-flex-basis" => boxes.basis = if lower == "content" { Length::Auto } else { one(value).unwrap_or(boxes.basis) },
        "grid-template-columns" => boxes.columns = columns(value, &u),
        "grid-column" => {
            let mut parts = lower.split('/');
            let (start, span) = grid_line(parts.next().unwrap_or(""));
            boxes.column_start = start;
            boxes.column_span = span;
            boxes.column_end = 0;
            if let Some(end) = parts.next() {
                let (end, end_span) = grid_line(end);
                boxes.column_end = end;
                if end_span > 0 {
                    boxes.column_span = end_span;
                }
            }
        }
        "grid-column-start" => (boxes.column_start, boxes.column_span) = grid_line(lower),
        "grid-column-end" => {
            let (end, span) = grid_line(lower);
            boxes.column_end = end;
            if span > 0 {
                boxes.column_span = span;
            }
        }
        "grid-area" => {
            // A named area, or row-start / column-start / row-end /
            // column-end.
            let parts: Vec<&str> = lower.split('/').map(str::trim).collect();
            let named = |p: &str| !p.is_empty() && !p.starts_with(|c: char| c.is_ascii_digit() || c == '-') && !p.starts_with("span") && p != "auto";
            if parts.len() == 1 && named(parts[0]) {
                boxes.area = Some(Rc::from(value.trim()));
                return;
            }
            (boxes.row_start, boxes.row_span) = grid_line(parts[0]);
            if parts.len() >= 2 {
                (boxes.column_start, boxes.column_span) = grid_line(parts[1]);
            }
            if parts.len() >= 3 {
                boxes.row_end = grid_line(parts[2]).0;
            }
            if parts.len() >= 4 {
                boxes.column_end = grid_line(parts[3]).0;
            }
        }
        "grid-row" => {
            let mut parts = lower.split('/');
            let (start, span) = grid_line(parts.next().unwrap_or(""));
            (boxes.row_start, boxes.row_span, boxes.row_end) = (start, span, 0);
            if let Some(end) = parts.next() {
                let (end, end_span) = grid_line(end);
                boxes.row_end = end;
                if end_span > 0 {
                    boxes.row_span = end_span;
                }
            }
        }
        "grid-row-start" => (boxes.row_start, boxes.row_span) = grid_line(lower),
        "grid-row-end" => {
            let (end, span) = grid_line(lower);
            boxes.row_end = end;
            if span > 0 {
                boxes.row_span = span;
            }
        }
        "grid-template-rows" => boxes.rows = columns(value, &u),
        "grid-auto-rows" => boxes.auto_rows = split_values(lower).first().and_then(|t| {
            let t = t.strip_prefix("minmax(").map_or(*t, |r| r.split(',').next().unwrap_or(""));
            length(t.trim(), &u)
        }).unwrap_or(0.0),
        "grid-template-areas" => boxes.areas = Areas::parse(value).map(Rc::new),
        "grid-template" | "grid" => {
            // Areas with their rows' sizes, then / and the columns; or rows
            // / columns.
            let (rows_part, columns_part) = match find_top(value.as_bytes(), 0, b"/") {
                Some(at) => (&value[..at], Some(&value[at + 1..])),
                None => (value, None),
            };
            if rows_part.contains(['"', '\'']) {
                boxes.areas = Areas::parse(rows_part).map(Rc::new);
                let mut sizes = Vec::new();
                let mut rest = rows_part;
                while let Some(open) = rest.find(['"', '\'']) {
                    let quote = rest.as_bytes()[open] as char;
                    let Some(close) = rest[open + 1..].find(quote).map(|c| c + open + 1) else { break };
                    let after = &rest[close + 1..];
                    let next = after.find(['"', '\'']).unwrap_or(after.len());
                    let size = after[..next].trim();
                    sizes.push(if size.is_empty() { -1.0 } else { track_size(size, &u) });
                    rest = after;
                }
                boxes.rows = Columns::Tracks(sizes);
            } else if !rows_part.trim().starts_with("auto-flow") && !rows_part.trim().is_empty() {
                boxes.rows = columns(rows_part, &u);
            }
            if let Some(columns_part) = columns_part
                && !columns_part.trim().starts_with("auto-flow")
            {
                boxes.columns = columns(columns_part, &u);
            }
        }
        "position" => {
            boxes.position = match lower {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" | "-webkit-sticky" => Position::Sticky,
                _ => Position::Static,
            };
            boxes.out_of_flow = matches!(boxes.position, Position::Absolute | Position::Fixed);
        }
        "z-index" => boxes.z_index = lower.parse::<i32>().ok(),
        "float" => {
            boxes.float = match lower {
                "left" | "inline-start" => Side::Left,
                "right" | "inline-end" => Side::Right,
                _ => Side::None,
            }
        }
        "clear" => {
            boxes.clear = match lower {
                "left" | "inline-start" => Side::Left,
                "right" | "inline-end" => Side::Right,
                "both" => Side::Both,
                _ => Side::None,
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let parse = |w: &str| match w {
                "hidden" => Overflow::Hidden,
                "clip" => Overflow::Clip,
                "scroll" => Overflow::Scroll,
                "auto" | "overlay" => Overflow::Auto,
                _ => Overflow::Visible,
            };
            let words: Vec<Overflow> = lower.split_whitespace().map(parse).collect();
            match (name, words.as_slice()) {
                ("overflow", [one]) => boxes.overflow = (*one, *one),
                ("overflow", [x, y, ..]) => boxes.overflow = (*x, *y),
                ("overflow-x", [x, ..]) => boxes.overflow.0 = *x,
                ("overflow-y", [y, ..]) => boxes.overflow.1 = *y,
                _ => {}
            }
        }
        "text-overflow" => boxes.ellipsis = lower.contains("ellipsis"),
        "mask" | "mask-image" | "-webkit-mask" | "-webkit-mask-image" | "-webkit-mask-box-image" => boxes.masked = lower != "none",
        "border-collapse" => {
            if lower == "collapse" {
                boxes.spacing = Some(0.0);
            }
        }
        "border-spacing" => {
            if let Some(px) = split_values(lower).first().and_then(|v| length(v, &u)) {
                boxes.spacing = Some(px);
            }
        }
        "aspect-ratio" => {
            let ratio = lower.trim_start_matches("auto").trim();
            boxes.aspect_ratio = match ratio.split_once('/') {
                Some((w, h)) => w.trim().parse::<f32>().ok().zip(h.trim().parse::<f32>().ok()).filter(|(_, h)| *h > 0.0).map(|(w, h)| w / h),
                None => ratio.parse::<f32>().ok().filter(|r| *r > 0.0),
            };
        }
        "object-fit" => {
            boxes.fit = match lower {
                "contain" => Fit::Contain,
                "cover" => Fit::Cover,
                "none" => Fit::None,
                "scale-down" => Fit::ScaleDown,
                _ => Fit::Fill,
            }
        }
        "object-position" => {
            let mut across = Length::Percent(50.0);
            let mut down = Length::Percent(50.0);
            let mut lengths = Vec::new();
            for part in split_values(lower) {
                match part {
                    "left" => across = Length::Percent(0.0),
                    "right" => across = Length::Percent(100.0),
                    "top" => down = Length::Percent(0.0),
                    "bottom" => down = Length::Percent(100.0),
                    "center" => {}
                    other => lengths.extend(box_length(other, &u)),
                }
            }
            match lengths.as_slice() {
                [x] => across = *x,
                [x, y, ..] => (across, down) = (*x, *y),
                [] => {}
            }
            boxes.fit_position = (across, down);
        }
        "vertical-align" => {
            boxes.valign = match lower {
                "middle" => VAlign::Middle,
                "top" => VAlign::Top,
                "bottom" => VAlign::Bottom,
                "text-top" => VAlign::TextTop,
                "text-bottom" => VAlign::TextBottom,
                "sub" => VAlign::Sub,
                "super" => VAlign::Super,
                _ => match length(lower, &u) {
                    Some(px) if !lower.ends_with('%') => VAlign::Raise(px),
                    _ => VAlign::Baseline,
                },
            }
        }
        "transform" | "-webkit-transform" | "-ms-transform" => boxes.moved = transformation(lower, &u),
        "translate" => {
            let parts: Vec<Length> = split_values(lower).into_iter().filter_map(one).collect();
            if lower != "none"
                && let Some(&x) = parts.first()
            {
                let base = boxes.moved.unwrap_or(Moved { x: Length::Px(0.0), y: Length::Px(0.0), scale: (1.0, 1.0), rotate: 0.0 });
                boxes.moved = Some(Moved { x, y: parts.get(1).copied().unwrap_or(Length::Px(0.0)), ..base });
            }
        }
        "scale" => {
            let parts: Vec<f32> = lower.split_whitespace().filter_map(|p| p.parse().ok()).collect();
            if let Some(&x) = parts.first() {
                let base = boxes.moved.unwrap_or(Moved { x: Length::Px(0.0), y: Length::Px(0.0), scale: (1.0, 1.0), rotate: 0.0 });
                boxes.moved = Some(Moved { scale: (x, parts.get(1).copied().unwrap_or(x)), ..base });
            }
        }
        "opacity" => {
            let v = match lower.strip_suffix('%') {
                Some(p) => p.parse::<f32>().ok().map(|p| p / 100.0),
                None => lower.parse::<f32>().ok(),
            };
            if let Some(v) = v {
                boxes.opacity = v.clamp(0.0, 1.0);
            }
        }
        _ => {
            // margin-top, padding-left, border-bottom, border-top-width...
            let (prefix, rest) = name.split_once('-').unwrap_or((name, ""));
            let rest = rest.trim_start_matches("inline-").trim_start_matches("block-");
            let rest_side = rest.split('-').next().unwrap_or("");
            let Some(index) = side(rest).or_else(|| side(rest_side)).or_else(|| side(name.split('-').nth(1).unwrap_or(""))) else { return };
            match prefix {
                "margin" => {
                    if let Some(l) = one(value) {
                        boxes.margin[index] = l;
                    }
                }
                "padding" => {
                    if let Some(l) = one(value) {
                        boxes.padding[index] = l;
                    }
                }
                "border" if rest.ends_with("-width") => {
                    boxes.border[index] = match lower {
                        "thin" => 1.0,
                        "medium" => 3.0,
                        "thick" => 5.0,
                        _ => length(lower, &u).unwrap_or(boxes.border[index]),
                    }
                }
                "border" if rest.ends_with("-color") => {
                    if let Some((rgb, alpha)) = color(value, current) {
                        boxes.border_color[index] = Some(rgb);
                        boxes.border_clear[index] = alpha <= 0.15;
                    }
                }
                "border" if rest.ends_with("-style") => {
                    if matches!(lower, "none" | "hidden") {
                        boxes.border[index] = 0.0;
                    }
                }
                "border" if !rest.contains("radius") => {
                    let (width, colour, clear) = border(value, &u, current);
                    boxes.border[index] = width.unwrap_or(0.0);
                    boxes.border_color[index] = colour.or(current);
                    boxes.border_clear[index] = clear;
                }
                _ => {}
            }
        }
    }
}

/// What a declaration's value needs from around it.
struct Context<'a> {
    parent: &'a Style,
    root_size: f32,
    env: &'a Env,
    tree: &'a Tree,
    node: NodeId,
}

/// Values worked out from several declarations, to see if an element is
/// text meant only for screen readers.
#[derive(Default)]
struct Hiding {
    positioned: bool,
    tiny: bool,
    clipped: bool,
    far: bool,
    transparent: bool,
}

fn apply(style: &mut Style, hiding: &mut Hiding, declaration: &Declaration, context: &Context) {
    let name = declaration.name.as_str();
    if name.starts_with("--") {
        Vars::set(&mut style.vars.0, &declaration.name, &declaration.value);
        return;
    }
    let value = if declaration.value.contains("var(") {
        match substitute(&declaration.value, &style.vars.0, 0) {
            Some(value) => value,
            None => return,
        }
    } else {
        declaration.value.clone()
    };
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    let parent = context.parent;
    if !matches!(lower.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer") {
        apply_box(style, name, value, &lower, context);
    }
    if lower == "inherit" {
        match name {
            "display" => style.display = parent.display,
            "background" | "background-color" => {
                style.background = parent.background;
                style.boxes.fill = parent.boxes.fill;
            }
            "position" => {
                style.boxes.position = parent.boxes.position;
                style.boxes.out_of_flow = parent.boxes.out_of_flow;
            }
            "width" => style.boxes.width = parent.boxes.width,
            "height" => style.boxes.height = parent.boxes.height,
            "overflow" => style.boxes.overflow = parent.boxes.overflow,
            _ => {}
        }
        return;
    }
    if matches!(lower.as_str(), "initial" | "unset" | "revert" | "revert-layer") {
        let initial = Boxes::initial();
        let boxes = &mut style.boxes;
        match name {
            "position" => (boxes.position, boxes.out_of_flow) = (Position::Static, false),
            "float" => boxes.float = Side::None,
            "width" => boxes.width = Length::Auto,
            "height" => boxes.height = Length::Auto,
            "max-width" => boxes.max_width = Length::Auto,
            "max-height" => boxes.max_height = Length::Auto,
            "min-width" => boxes.min_width = Length::Auto,
            "min-height" => boxes.min_height = Length::Auto,
            "transform" => boxes.moved = None,
            "overflow" => boxes.overflow = initial.overflow,
            "margin" => boxes.margin = initial.margin,
            "padding" => boxes.padding = initial.padding,
            "border" => boxes.border = initial.border,
            "z-index" => boxes.z_index = None,
            _ => {}
        }
        return;
    }
    let units = Units { em: style.size, rem: context.root_size, vw: context.env.width, vh: context.env.height };
    match name {
        "display" => {
            style.display = match lower.split_whitespace().next().unwrap_or("") {
                "none" => Display::None,
                "list-item" => Display::ListItem,
                "inline" | "inline-block" | "inline-flex" | "inline-grid" | "inline-table" | "contents" | "ruby" | "-webkit-inline-box" => Display::Inline,
                _ => Display::Block,
            }
        }
        "visibility" => style.visible = lower == "visible",
        "color" => {
            if let Some((rgb, alpha)) = color(value, parent.color)
                && alpha > 0.3
            {
                style.color = Some(rgb);
            }
        }
        "background-color" | "background" => {
            if lower == "none" || lower == "transparent" {
                style.background = None;
                style.boxes.fill = None;
                return;
            }
            // In the shorthand, whichever part is a colour (or a
            // gradient's colours, mixed).
            let colour = if name == "background" { background_color(value, style.color) } else { color(value, style.color) };
            if let Some((rgb, alpha)) = colour {
                style.background = (alpha >= 0.5).then_some(rgb);
                style.boxes.fill = (alpha > 0.02).then_some((rgb, (alpha * 255.0 + 0.5).clamp(0.0, 255.0) as u8));
            }
        }
        "background-image" => {
            if style.background.is_none()
                && lower.contains("gradient(")
                && let Some((rgb, alpha)) = background_color(value, style.color)
                && alpha >= 0.5
            {
                style.background = Some(rgb);
                style.boxes.fill = Some((rgb, 255));
            }
        }
        "font-weight" => {
            style.weight = match lower.as_str() {
                "bold" => 700,
                "bolder" => if parent.weight >= 600 { 900 } else { 700 },
                "normal" => 400,
                "lighter" => if parent.weight >= 600 { 400 } else { 100 },
                n => n.parse::<u16>().map_or(style.weight, |w| w.clamp(1, 1000)),
            };
            style.bold = style.weight >= 600;
        }
        "font-style" => style.italic = lower.starts_with("italic") || lower.starts_with("oblique"),
        "font-family" => {
            style.mono = lower.contains("mono") || lower.contains("courier") || lower.contains("consolas");
            // Just `monospace` (not a list naming it twice, which pages use
            // to get out of this) gives the smaller size browsers keep for
            // it, where the page didn't say one; any other family, the
            // usual size again.
            if !style.sized {
                let small = lower.trim() == "monospace";
                if small && !style.mono_small {
                    style.size *= 13.0 / 16.0;
                } else if !small && style.mono_small {
                    style.size *= 16.0 / 13.0;
                }
                style.mono_small = small;
            }
        }
        "font-size" => {
            if let Some(size) = font_size(&lower, parent.size, &Units { em: parent.size, ..units }) {
                style.size = size;
                style.sized = true;
                if size < 1.0 {
                    hiding.transparent = true;
                }
            }
        }
        "font" => {
            // The shorthand: style, weight, size(/line height), family.
            style.bold = false;
            style.weight = 400;
            style.italic = false;
            style.line_height = LineHeight::Normal;
            for part in lower.split_whitespace() {
                match part {
                    "italic" | "oblique" => style.italic = true,
                    "bold" | "bolder" => {
                        style.bold = true;
                        style.weight = 700;
                    }
                    _ if part.parse::<u16>().is_ok_and(|w| (100..=900).contains(&w)) => {
                        style.weight = part.parse::<u16>().unwrap_or(400);
                        style.bold = style.weight >= 600;
                    }
                    _ => {
                        let mut halves = part.split('/');
                        let size = halves.next().unwrap_or("");
                        if let Some(px) = font_size(size, parent.size, &Units { em: parent.size, ..units }).filter(|_| size.starts_with(|c: char| c.is_ascii_digit() || c == '.')) {
                            style.size = px;
                            style.sized = true;
                        }
                        if let Some(height) = halves.next().and_then(|h| line_height(h, &Units { em: style.size, ..units })) {
                            style.line_height = height;
                        }
                    }
                }
            }
            style.mono = lower.contains("mono") || lower.contains("courier");
        }
        "line-height" => {
            if let Some(height) = line_height(&lower, &units) {
                style.line_height = height;
            }
        }
        "letter-spacing" => style.letter_spacing = if lower == "normal" { 0.0 } else { length(&lower, &units).unwrap_or(style.letter_spacing) },
        "word-spacing" => style.word_spacing = if lower == "normal" { 0.0 } else { length(&lower, &units).unwrap_or(style.word_spacing) },
        "text-indent" => {
            if let Some(indent) = split_values(value).first().and_then(|v| box_length(v, &units)) {
                style.indent = indent;
            }
            if length(&lower, &units).is_some_and(|v| v <= -999.0) {
                hiding.far = true;
            }
        }
        "text-align" => {
            (style.align, style.align_logical) = match lower.as_str() {
                "center" | "-webkit-center" | "-moz-center" => (Align::Center, false),
                "right" | "-webkit-right" | "-moz-right" => (Align::End, false),
                "left" | "-webkit-left" | "-moz-left" => (Align::Start, false),
                "end" => (Align::End, true),
                "justify" => (Align::Justify, false),
                _ => (Align::Start, true),
            }
        }
        "direction" => match lower.as_str() {
            "rtl" => style.rtl = true,
            "ltr" => style.rtl = false,
            _ => {}
        },
        "text-decoration" | "text-decoration-line" => {
            style.underline = lower.contains("underline");
            style.strike = lower.contains("line-through");
        }
        "white-space" => {
            style.space = match lower.as_str() {
                "nowrap" => Space::NoWrap,
                "pre" => Space::Pre,
                "pre-wrap" | "break-spaces" => Space::PreWrap,
                "pre-line" => Space::PreLine,
                _ => Space::Normal,
            };
            style.pre = style.space.keeps_spaces();
        }
        "white-space-collapse" => {
            let keep = matches!(lower.as_str(), "preserve" | "break-spaces");
            style.space = match (keep, style.space.wraps()) {
                (true, true) => Space::PreWrap,
                (true, false) => Space::Pre,
                (false, true) => if lower == "preserve-breaks" { Space::PreLine } else { Space::Normal },
                (false, false) => Space::NoWrap,
            };
            style.pre = style.space.keeps_spaces();
        }
        "text-wrap" | "text-wrap-mode" => {
            let wrap = lower != "nowrap";
            style.space = match (style.space.keeps_spaces(), wrap) {
                (true, true) => Space::PreWrap,
                (true, false) => Space::Pre,
                (false, true) => if style.space == Space::PreLine { Space::PreLine } else { Space::Normal },
                (false, false) => Space::NoWrap,
            };
        }
        "text-transform" => {
            style.transform = match lower.as_str() {
                "uppercase" => Transform::Upper,
                "lowercase" => Transform::Lower,
                "capitalize" => Transform::Capitalize,
                _ => Transform::None,
            }
        }
        "list-style" | "list-style-type" => style.no_marker = lower.split_whitespace().any(|w| w == "none"),
        "content" => style.content = content(value, context),
        "position" => hiding.positioned = lower == "absolute" || lower == "fixed",
        "width" | "height" | "max-width" | "max-height" => {
            if length(&lower, &units).is_some_and(|v| v <= 1.0) {
                hiding.tiny = true;
            }
        }
        "clip" => hiding.clipped = lower.starts_with("rect(0") || lower.starts_with("rect(1px"),
        "clip-path" => hiding.clipped = lower.starts_with("inset(50%") || lower.starts_with("inset(100%") || lower == "circle(0)",
        "left" | "top" | "margin-left" => {
            if length(&lower, &units).is_some_and(|v| v <= -999.0) {
                hiding.far = true;
            }
        }
        _ => {}
    }
}

/// A `line-height`.
fn line_height(lower: &str, u: &Units) -> Option<LineHeight> {
    let lower = lower.trim();
    if lower == "normal" {
        return Some(LineHeight::Normal);
    }
    if let Ok(factor) = lower.parse::<f32>() {
        return Some(LineHeight::Factor(factor.max(0.0)));
    }
    length(lower, u).map(|px| LineHeight::Px(px.max(0.0)))
}

/// What `content` puts in a `::before` or `::after`: its strings and
/// attributes, together; `None` for none.
fn content(value: &str, context: &Context) -> Option<String> {
    let lower = value.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "none" | "normal") {
        return None;
    }
    let mut out = String::new();
    // (Alternative text after a slash is for screen readers.)
    let main = split_top(value, b'/').into_iter().next().unwrap_or("");
    for part in split_values(main) {
        if let Some(quote) = part.chars().next().filter(|c| *c == '"' || *c == '\'') {
            let inner = part.trim_start_matches(quote).trim_end_matches(quote);
            // (Icon fonts' characters, which Genesis's faces don't have,
            // are left out: their box keeps its size.)
            out.extend(unescape(inner).chars().filter(|c| !matches!(*c as u32, 0xE000..=0xF8FF | 0xF0000..=0x10FFFF)));
        } else if let Some(name) = part.strip_prefix("attr(").and_then(|r| r.strip_suffix(')')) {
            let name = name.split_whitespace().next().unwrap_or("");
            out.push_str(context.tree.attribute(context.node, name).unwrap_or(""));
        } else if part.starts_with("counter") {
            // Counters aren't kept: as if at 1.
            out.push('1');
        } else if part.eq_ignore_ascii_case("open-quote") {
            out.push('\u{201C}');
        } else if part.eq_ignore_ascii_case("close-quote") {
            out.push('\u{201D}');
        }
    }
    Some(out)
}

/// A CSS string's escapes (`\201C`, `\"`) undone.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut hex = String::new();
        while hex.len() < 6 && chars.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
            hex.push(chars.next().unwrap_or('0'));
        }
        if hex.is_empty() {
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if chars.peek() == Some(&' ') {
            chars.next();
        }
        if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
            out.push(c);
        }
    }
    out
}

/// A value's parts, split at spaces outside brackets.
fn split_values(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let end = find_top(bytes, at, b" \t\n").unwrap_or(bytes.len());
        if end > at {
            parts.push(&value[at..end]);
        }
        at = end + 1;
    }
    parts
}

/// The style sheets a page uses, in order: those in `<style>`s (read
/// here), and the ones its `<link rel=stylesheet>`s give the address of
/// (fetched by the browser and given in `linked`, by their element).
fn sheets<'a>(tree: &Tree, linked: &'a [(NodeId, Sheet)], env: &Env) -> Vec<SheetRef<'a>> {
    let mut found = Vec::new();
    for node in tree.descendants(DOCUMENT) {
        match tree.name(node) {
            Some("style") => {
                let media = tree.attribute(node, "media").unwrap_or("");
                let kind = tree.attribute(node, "type").unwrap_or("text/css");
                if media_matches(media, env) && kind.eq_ignore_ascii_case("text/css") {
                    found.push(SheetRef::Own(parse(&tree.text_content(node))));
                }
            }
            Some("link") => {
                for (_, sheet) in linked.iter().filter(|(n, _)| *n == node) {
                    found.push(SheetRef::Linked(sheet));
                }
            }
            _ => {}
        }
    }
    found
}

enum SheetRef<'a> {
    Own(Sheet),
    Linked(&'a Sheet),
}

impl SheetRef<'_> {
    fn sheet(&self) -> &Sheet {
        match self {
            SheetRef::Own(sheet) => sheet,
            SheetRef::Linked(sheet) => sheet,
        }
    }
}

/// The `<link rel=stylesheet>`s whose sheets the browser should fetch:
/// their elements and addresses (as written), if their media holds.
pub fn links(tree: &Tree, env: &Env) -> Vec<(NodeId, String)> {
    tree.by_name(DOCUMENT, "link")
        .into_iter()
        .filter(|&node| {
            let rel = tree.attribute(node, "rel").unwrap_or("").to_ascii_lowercase();
            rel.split_whitespace().any(|r| r == "stylesheet") && !rel.contains("alternate") && media_matches(tree.attribute(node, "media").unwrap_or(""), env)
        })
        .filter_map(|node| tree.attribute(node, "href").map(|href| (node, href.to_string())))
        .collect()
}

/// How many counters the filter of what's open around an element has (a
/// power of two).
const FILTER: usize = 8192;

/// Where an id (0), class (1) or element name (2) counts in that filter.
/// (Two may share a counter: the filter only rules rules out, and a rule
/// it lets through is still matched in full.)
fn feature_slot(kind: u8, text: &str) -> usize {
    let mut hash: u32 = 0x811C_9DC5 ^ kind as u32;
    for &b in text.as_bytes() {
        hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
    }
    hash as usize & (FILTER - 1)
}

/// How many styles `compute` keeps at hand to share (a power of two).
const SHARED: usize = 1024;

/// A hash of what most often tells styles apart: equal styles have the
/// same one (and are kept at hand to share by it); different ones mostly
/// don't, so they're seldom compared in full (two that do are told apart
/// by comparing them).
fn share_hash(style: &Style) -> u64 {
    let length = |l: Length| -> u64 {
        match l {
            Length::Auto => 1,
            Length::Px(px) => 2 ^ (px.to_bits() as u64) << 2,
            Length::Percent(p) => 3 ^ (p.to_bits() as u64) << 2,
            Length::Calc(c) => 4 ^ (c.px.to_bits() as u64) << 2 ^ (c.percent.to_bits() as u64) << 34,
        }
    };
    let b = &style.boxes;
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let mut add = |v: u64| hash = (hash ^ v).wrapping_mul(0x0100_0000_01B3);
    add(style.display as u64);
    add(b.kind as u64);
    add(style.size.to_bits() as u64);
    add(style.weight as u64);
    add(style.color.map_or(u64::MAX, u64::from));
    add(style.background.map_or(u64::MAX, u64::from));
    add(b.fill.map_or(u64::MAX, |(rgb, a)| (rgb as u64) << 8 | a as u64));
    for l in b.margin.iter().chain(&b.padding) {
        add(length(*l));
    }
    add(length(b.width));
    add(length(b.height));
    for w in b.border {
        add(w.to_bits() as u64);
    }
    add(b.position as u64 | (b.float as u64) << 8 | (style.hidden as u64) << 16 | (style.content.is_some() as u64) << 17);
    add(style.vars.hash());
    crate::measure::mix(hash)
}

/// An element's name, id and classes, as the cascade counts them.
fn each_feature(name: &str, attributes: &[(String, String)], mut f: impl FnMut(usize)) {
    f(feature_slot(2, name));
    for (key, value) in attributes {
        match key.as_str() {
            "id" => f(feature_slot(0, value)),
            "class" => value.split_whitespace().for_each(|c| f(feature_slot(1, c))),
            _ => {}
        }
    }
}

/// Works out every element's style, from the browser's defaults, the
/// page's style sheets (those in `<style>`s, and `linked`, the fetched
/// ones), and `style` attributes.
pub fn compute(tree: &Tree, linked: &[(NodeId, Sheet)], env: &Env) -> Styles {
    let sheets = sheets(tree, linked, env);
    let styled = !sheets.is_empty();
    // Every rule whose media holds, and where to look for it: by its
    // element's id, class, or name, or anywhere.
    let mut rules: Vec<&Rule> = Vec::new();
    let mut media_cache: BTreeMap<&str, bool> = BTreeMap::new();
    for sheet in &sheets {
        for rule in sheet.sheet().rules.iter() {
            let holds = rule.media.iter().all(|condition| *media_cache.entry(condition.as_str()).or_insert_with(|| media_matches(condition, env)));
            if holds && rules.len() < MAX_RULES {
                rules.push(rule);
            }
        }
    }
    let (mut by_id, mut by_class, mut by_name, mut anywhere): (BTreeMap<String, Vec<usize>>, BTreeMap<String, Vec<usize>>, BTreeMap<String, Vec<usize>>, Vec<usize>) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), Vec::new());
    for (index, rule) in rules.iter().enumerate() {
        match rule.selector.key() {
            Key::Id(id) => by_id.entry(id).or_default().push(index),
            Key::Class(class) => by_class.entry(class).or_default().push(index),
            Key::Name(name) => by_name.entry(name).or_default().push(index),
            Key::Any => anywhere.push(index),
        }
    }
    let stateful = rules.iter().any(|r| r.stateful);
    // (Rules that only change a colour, an underline or the like aren't
    // worth styling the page again for: Browser marks links under the
    // pointer itself.)
    let cosmetic = |name: &str| {
        matches!(name, "color" | "cursor" | "fill" | "stroke" | "filter" | "box-shadow" | "text-shadow" | "caret-color" | "accent-color")
            || ["text-decoration", "outline", "transition", "animation", "border-color", "text-underline", "will-change"].iter().any(|p| name.starts_with(p))
    };
    let mut states: Vec<Selector> = Vec::new();
    for rule in rules.iter().filter(|r| r.stateful && r.declarations.iter().any(|d| !cosmetic(&d.name))) {
        for compound in rule.selector.state_compounds() {
            if !states.contains(&compound) && states.len() < 2000 {
                states.push(compound);
            }
        }
    }
    let mut styles = Styles { by_node: vec![None; tree.nodes.len()], pseudo: BTreeMap::new(), styled, stateful, states, env: *env };
    let root = Style::root();
    let mut root_size = 16.0;
    // Each element after its parent (no recursion: pages nest deeply).
    // Each element after its parent, entering it and leaving it after
    // what's inside (no recursion: pages nest deeply), counting the ids,
    // classes and names of the elements open around it.
    let mut stack: Vec<(NodeId, bool)> = tree.children(DOCUMENT).iter().rev().map(|&c| (c, true)).collect();
    let mut candidates: Vec<usize> = Vec::new();
    // How many of the elements open around this one have each name, id
    // and class (a counting filter: see `feature_slot`).
    let mut around = vec![0u32; FILTER];
    // Styles that came out the same are kept once: the last kept at each
    // depth (siblings', cousins') and the last few kept are tried.
    let mut depth = 0usize;
    // (Each with its `share_hash`, which is compared first: comparing whole
    // styles is slow where floats are done in software, as on Genesis.)
    let mut last_at: Vec<Option<(u64, Rc<Style>)>> = Vec::new();
    let mut recent: Vec<Option<(u64, Rc<Style>)>> = vec![None; SHARED];
    while let Some((node, entering)) = stack.pop() {
        let Data::Element { name, attributes } = &tree.nodes[node].data else { continue };
        if !entering {
            each_feature(name, attributes, |slot| around[slot] = around[slot].saturating_sub(1));
            depth = depth.saturating_sub(1);
            continue;
        }
        let parent: &Style = tree.parent(node).and_then(|p| styles.by_node.get(p)).and_then(|s| s.as_deref()).unwrap_or(&root);
        let mut style = Style::inherit(parent);
        defaults(&mut style, tree, node, name);
        candidates.clear();
        candidates.extend_from_slice(&anywhere);
        if let Some(list) = by_name.get(name.as_str()) {
            candidates.extend_from_slice(list);
        }
        for (key, value) in attributes {
            match key.as_str() {
                "id" => {
                    if let Some(list) = by_id.get(value.as_str()) {
                        candidates.extend_from_slice(list);
                    }
                }
                "class" => {
                    for class in value.split_whitespace() {
                        if let Some(list) = by_class.get(class) {
                            candidates.extend_from_slice(list);
                        }
                    }
                }
                _ => {}
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        // Which declarations win: important ones, then the style
        // attribute, then the most specific, then the last. (Those for
        // the element's ::before and ::after kept apart.)
        let mut winners: Winners = Vec::new();
        let mut parts: [Winners; 2] = [Vec::new(), Vec::new()];
        for &index in &candidates {
            let rule = rules[index];
            if rule.needs.iter().all(|&slot| around[slot as usize] > 0) && tree.matches(node, &rule.selector) {
                let list = match rule.part {
                    None => &mut winners,
                    Some(PseudoElement::Before) => &mut parts[0],
                    Some(PseudoElement::After) => &mut parts[1],
                };
                for declaration in rule.declarations.iter() {
                    list.push(((declaration.important, false, rule.specificity, index), declaration));
                }
            }
        }
        let inline = attributes.iter().find(|(k, _)| k == "style").map(|(_, v)| parse_declarations(v)).unwrap_or_default();
        for declaration in &inline {
            winners.push(((declaration.important, true, (0, 0, 0), usize::MAX), declaration));
        }
        let context = Context { parent, root_size, env, tree, node };
        let mut hiding = Hiding::default();
        cascade(&mut style, &mut hiding, &mut winners, &context);
        let screen_reader_only = hiding.positioned && (hiding.tiny || hiding.clipped || hiding.far);
        style.gone = style.display == Display::None || style.boxes.kind == Kind::None || hiding.transparent || screen_reader_only || hiding.clipped && hiding.tiny;
        style.hidden = style.gone || !style.visible;
        if name == "html" {
            root_size = style.size;
        }
        // Its ::before and ::after, if they have content.
        for (i, part) in [PseudoElement::Before, PseudoElement::After].into_iter().enumerate() {
            if parts[i].is_empty() || style.gone {
                continue;
            }
            let mut own = Style::inherit(&style);
            let context = Context { parent: &style, root_size, env, tree, node };
            let mut ignored = Hiding::default();
            cascade(&mut own, &mut ignored, &mut parts[i], &context);
            if own.content.is_some() && own.boxes.kind != Kind::None {
                own.gone = false;
                own.hidden = !own.visible;
                styles.pseudo.insert((node, part), own);
            }
        }
        if last_at.len() <= depth {
            last_at.resize(depth + 1, None);
        }
        let hash = share_hash(&style);
        let slot = hash as usize & (SHARED - 1);
        let same = |kept: &&(u64, Rc<Style>)| kept.0 == hash && *kept.1 == style;
        let same = last_at[depth].as_ref().filter(same).or_else(|| recent[slot].as_ref().filter(same)).map(|(_, kept)| kept.clone());
        let kept = match same {
            Some(kept) => kept,
            None => Rc::new(style),
        };
        recent[slot] = Some((hash, kept.clone()));
        last_at[depth] = Some((hash, kept.clone()));
        styles.by_node[node] = Some(kept);
        each_feature(name, attributes, |slot| around[slot] += 1);
        stack.push((node, false));
        depth += 1;
        stack.extend(tree.children(node).iter().rev().map(|&c| (c, true)));
    }
    styles
}

/// A declaration that applies to an element, and what decides whether it
/// wins: important, from the style attribute, specificity, order.
type Winner<'d> = ((bool, bool, (u32, u32, u32), usize), &'d Declaration);
type Winners<'d> = Vec<Winner<'d>>;

/// Applies the declarations that won, in the cascade's order: custom
/// properties first (so var() finds them whatever the order), then the
/// text's size (which `em` lengths need), then the rest.
fn cascade(style: &mut Style, hiding: &mut Hiding, winners: &mut [Winner], context: &Context) {
    winners.sort_by_key(|w| w.0);
    let sizing = |d: &Declaration| d.name == "font-size" || d.name == "font";
    for (_, declaration) in winners.iter().filter(|(_, d)| d.name.starts_with("--")) {
        apply(style, hiding, declaration, context);
    }
    for (_, declaration) in winners.iter().filter(|(_, d)| sizing(d)) {
        apply(style, hiding, declaration, context);
    }
    for (_, declaration) in winners.iter().filter(|(_, d)| !d.name.starts_with("--") && !sizing(d)) {
        apply(style, hiding, declaration, context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom;

    const ENV: Env = Env { width: 1000.0, height: 700.0, dark: false };

    fn styled(html: &str) -> (Tree, Styles) {
        let tree = dom::parse(html);
        let styles = compute(&tree, &[], &ENV);
        (tree, styles)
    }

    fn of<'a>(tree: &Tree, styles: &'a Styles, id: &str) -> &'a Style {
        styles.get(tree.by_id(DOCUMENT, id).unwrap()).unwrap()
    }

    #[test]
    fn reads_sheets() {
        let sheet = parse(
            "/* a comment { */ @charset 'utf-8'; @import url('more.css') screen; p, .a > b:hover { color: red !important; margin: 0 }
             @media (max-width: 600px) { p { color: blue } } @font-face { font-family: x; src: url(x.woff) }
             .x { &:hover { color: red } color: green; content: '{;}' } li::before { content: '-' } a{}",
        );
        // p and .a > b:hover are two rules, the one in @media a third, .x a
        // fourth, li::before a fifth (it never matches); a{} has nothing.
        assert_eq!(sheet.len(), 5);
        assert_eq!(sheet.imports, [(String::from("more.css"), String::from("screen"))]);
        assert_eq!(sheet.rules[0].declarations[0], Declaration { name: String::from("color"), value: String::from("red"), important: true });
        assert_eq!(sheet.rules[3].declarations.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["color", "content"]);
        assert_eq!(*sheet.rules[2].media, [String::from("(max-width: 600px)")]);
    }

    #[test]
    fn colors_and_lengths() {
        assert_eq!(color("#fff", None), Some((0xFFFFFF, 1.0)));
        assert_eq!(color("#336699", None), Some((0x336699, 1.0)));
        assert_eq!(color("rgb(255, 0, 128)", None), Some((0xFF0080, 1.0)));
        assert_eq!(color("rgb(255 0 128 / 50%)", None).map(|c| c.1), Some(0.5));
        assert_eq!(color("hsl(120, 100%, 25%)", None), Some((0x008000, 1.0)));
        assert_eq!(color("RebeccaPurple", None), Some((0x663399, 1.0)));
        assert_eq!(color("transparent", None).map(|c| c.1), Some(0.0));
        assert_eq!(color("currentColor", Some(0x123456)), Some((0x123456, 1.0)));
        let u = Units { em: 20.0, rem: 16.0, vw: 1000.0, vh: 700.0 };
        assert_eq!(length("1.5em", &u), Some(30.0));
        assert_eq!(length("2rem", &u), Some(32.0));
        assert_eq!(length("50vw", &u), Some(500.0));
        assert_eq!(length("calc(2em + 4px)", &u), Some(44.0));
        assert_eq!(length("clamp(10px, 2vw, 30px)", &u), Some(20.0));
        assert_eq!(box_length("calc(100% - 20px)", &u).and_then(|l| l.of(300.0)), Some(280.0));
        assert_eq!(box_length("min(100%, 600px)", &u).and_then(|l| l.of(1000.0)), Some(600.0));
        assert_eq!(box_length("min(100%, 600px)", &u).and_then(|l| l.of(400.0)), Some(400.0));
        assert_eq!(box_length("calc((100% - 3 * 10px) / 4)", &u).and_then(|l| l.of(430.0)), Some(100.0));
        assert_eq!(length("12pt", &u), Some(16.0));
        let mut vars = Rc::new(Vars::default());
        let shared = vars.clone();
        Vars::set(&mut vars, "--b", "#111");
        Vars::set(&mut vars, "--a", "var(--b)");
        Vars::set(&mut vars, "--b", "#222");
        assert!(Rc::ptr_eq(vars.parent.as_ref().unwrap(), &shared), "one scope over the inherited one");
        assert_eq!(substitute("1px solid var(--a)", &vars, 0).as_deref(), Some("1px solid #222"));
        assert_eq!(substitute("var(--missing, var(--b))", &vars, 0).as_deref(), Some("#222"));
        assert_eq!(substitute("var(--missing)", &vars, 0), None);
    }

    #[test]
    fn transparent_borders_take_room_unseen() {
        // (Wikipedia's quiet buttons have `border: 1px solid transparent`:
        // as wide as with a border, nothing drawn.)
        let (tree, styles) = styled(
            "<div id=a style='border:1px solid transparent'></div><div id=b style='border:2px solid red;border-color:transparent red'></div>\
             <div id=c style='border:1px solid transparent;border-top-color:blue'></div><button id=d>x</button><input id=e type=submit><input id=f>",
        );
        let a = &of(&tree, &styles, "a").boxes;
        assert_eq!((a.border, a.border_clear), ([1.0; 4], [true; 4]));
        let b = &of(&tree, &styles, "b").boxes;
        assert_eq!((b.border, b.border_clear), ([2.0; 4], [true, false, true, false]));
        let c = &of(&tree, &styles, "c").boxes;
        assert_eq!((c.border_clear, c.border_color[0]), ([false, true, true, true], Some(0x0000FF)));
        // Buttons' sizes include their padding and borders; text boxes' don't.
        assert!(of(&tree, &styles, "d").boxes.border_box && of(&tree, &styles, "e").boxes.border_box && !of(&tree, &styles, "f").boxes.border_box);
    }

    #[test]
    fn media_queries() {
        assert!(media_matches("screen and (min-width: 800px)", &ENV));
        assert!(!media_matches("(max-width: 600px)", &ENV));
        assert!(media_matches("print, (width >= 900px)", &ENV));
        assert!(!media_matches("print", &ENV));
        assert!(media_matches("not print", &ENV));
        assert!(!media_matches("(prefers-color-scheme: dark)", &ENV));
        assert!(media_matches("(400px <= width < 1200px)", &ENV));
        assert!(media_matches("", &ENV));
    }

    #[test]
    fn the_cascade() {
        let (tree, styles) = styled(
            "<style>
               :root { --text: #202122; --link: #36c }
               body { color: var(--text); background: #fff url(x.png) }
               p { color: green } .note { color: red } #special { color: purple } p.note { font-weight: bold }
               .big { font-size: 2em } .hide { display: none } .menu li { display: inline } .ghost { visibility: hidden }
               .ghost .seen { visibility: visible } .sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0) }
               .c { text-align: center; text-transform: uppercase } .imp { color: orange !important }
               @media (max-width: 600px) { p { color: blue } }
             </style>
             <body><p id=a>plain</p><p id=b class=note>note</p><p id=c class=note style='color: teal'>inline</p>
             <p id=special class='note imp' style='color: teal'>important</p><div class=big><span id=d>big</span></div>
             <div id=e class=hide><b id=f>gone</b></div><ul class=menu><li id=g>one</li></ul><div class=ghost><span id=h>x</span><span id=i class=seen>y</span></div>
             <span id=j class=sr>for screen readers</span><h1 id=k>title</h1><div id=l class=c>mid</div><b id=m>bold</b></body>",
        );
        assert!(styles.styled);
        let body = styles.get(tree.first_named("body").unwrap()).unwrap();
        assert_eq!((body.color, body.background), (Some(0x202122), Some(0xFFFFFF)));
        assert_eq!(of(&tree, &styles, "a").color, Some(0x008000), "p beats the inherited colour");
        assert_eq!(of(&tree, &styles, "b").color, Some(0xFF0000), "a class beats a name");
        assert!(of(&tree, &styles, "b").bold);
        assert_eq!(of(&tree, &styles, "c").color, Some(0x008080), "the style attribute beats rules");
        assert_eq!(of(&tree, &styles, "special").color, Some(0xFFA500), "!important beats the style attribute");
        let d = of(&tree, &styles, "d");
        assert_eq!((d.size, d.sized), (32.0, true), "inherited from 2em");
        assert!(of(&tree, &styles, "e").hidden);
        assert_eq!(of(&tree, &styles, "g").display, Display::Inline);
        assert!(of(&tree, &styles, "h").hidden && !of(&tree, &styles, "i").hidden);
        assert!(of(&tree, &styles, "j").hidden, "text only for screen readers");
        let k = of(&tree, &styles, "k");
        assert_eq!((k.bold, k.size, k.sized), (true, 32.0, false), "the browser's own h1");
        let l = of(&tree, &styles, "l");
        assert_eq!((l.align, l.transform), (Align::Center, Transform::Upper));
        assert!(of(&tree, &styles, "m").bold);
        // A page without style sheets isn't drawn in its own colours.
        let (_, plain) = styled("<p style='color: red'>x</p>");
        assert!(!plain.styled);
    }
}
