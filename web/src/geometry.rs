//! The page's geometry, as scripts see it: where elements are and how big
//! (`getBoundingClientRect`, `offsetWidth` and the rest), how far things
//! are scrolled (and scrolling them), each element's computed style, the
//! window's size and media queries, and observers that hear of boxes
//! changing size (`ResizeObserver`) or coming into view
//! (`IntersectionObserver`).
//!
//! Scripts get a layout of their own: the page is laid out (as
//! [`crate::boxes`] does for the browser) when a script first asks where
//! something is, and again whenever a script asks after changing the page
//! (the tree counts its changes). The browser tells it the style sheets,
//! the window's size, how far the page is scrolled and how big pictures
//! are, and takes what scripts ask for: the page scrolled somewhere, boxes
//! scrolled.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis_js::interp::{Interp, Thrown, truthy};
use genesis_js::value::{Kind, Obj, Value};

use crate::boxes;
#[allow(unused_imports)]
use crate::boxes::Whole;
use crate::css::{self, Align, Env, Length, LineHeight, Overflow, Position, Sheet, Side, Style, Styles};
use crate::dom::{DOCUMENT, NodeId, PseudoElement, Tree};
use crate::html;
use crate::layout::{Frame, Page, Shown};
use crate::measure::Measure;
use crate::script::{Scripts, Shared, arg, method, node_of, property, shared, text_arg, wrap};

/// The most layouts one run of scripts may ask for (a page that changes
/// itself and measures, over and over, gets what was laid out last).
const MAX_LAYOUTS_PER_RUN: u32 = 30;

/// What scripts see of the page's layout, and what the browser tells it.
pub struct State {
    laid: Option<Laid>,
    /// The page's fetched style sheets (those in `<style>`s are read from
    /// the tree each time).
    sheets: Rc<Vec<(NodeId, Sheet)>>,
    /// The window (its width and height) and colour scheme.
    pub env: Env,
    /// How far the page is scrolled, across and down.
    pub scroll: (f32, f32),
    /// Pictures' sizes, by address.
    pictures: BTreeMap<String, (usize, usize)>,
    /// Where a script asked the page to scroll to.
    scroll_request: Option<(f32, f32)>,
    /// How far boxes are scrolled, by element; and those a script scrolled
    /// (for the browser to scroll too).
    box_scrolls: BTreeMap<NodeId, (i32, i32)>,
    scrolled_boxes: Vec<NodeId>,
    observers: Vec<Observer>,
    /// Layouts done (since the counter was last reset).
    pub layouts: u32,
    /// What text is measured with (as the browser lays the page out);
    /// Genesis's ready-made faces if not set.
    measure: Option<Rc<dyn Measure>>,
}

impl Default for State {
    fn default() -> State {
        State {
            laid: None,
            sheets: Rc::new(Vec::new()),
            env: Env { width: 1024.0, height: 768.0, dark: false },
            scroll: (0.0, 0.0),
            pictures: BTreeMap::new(),
            scroll_request: None,
            box_scrolls: BTreeMap::new(),
            scrolled_boxes: Vec::new(),
            observers: Vec::new(),
            layouts: 0,
            measure: None,
        }
    }
}

/// A layout, and the tree's change count it was done for.
struct Laid {
    page: Page,
    styles: Styles,
    generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Watching {
    Resize,
    Intersection,
}

/// An observer: its object (holding its callback), what it watches and
/// what was last reported of each.
struct Observer {
    object: Obj,
    kind: Watching,
    targets: Vec<(NodeId, Option<(f32, f32)>)>,
    /// IntersectionObserver: the box it's in view of (the window if none),
    /// how far round it counts, and the fractions in view to report at.
    root: Option<NodeId>,
    margin: [f32; 4],
    thresholds: Vec<f32>,
}

impl State {
    /// The layout, done again if the page changed since.
    fn laid(&mut self, tree: &Tree) -> &Laid {
        let stale = self.laid.as_ref().is_none_or(|l| l.generation != tree.generation);
        if stale && (self.layouts < MAX_LAYOUTS_PER_RUN || self.laid.is_none()) {
            self.layouts += 1;
            let styles = css::compute(tree, &self.sheets, &self.env);
            let document = html::document_whole(tree, &styles);
            let pictures = &self.pictures;
            let shown = |i: usize| match document.images.get(i).and_then(|p| pictures.get(&p.source)) {
                Some(&(w, h)) => Shown::Loaded(w, h),
                None => Shown::Waiting,
            };
            let mut page = match &self.measure {
                Some(measure) => boxes::layout_with(tree, &styles, &document, self.env.width, &**measure, &shown),
                None => boxes::layout(tree, &styles, &document, self.env.width as i32, &shown),
            };
            for (&node, &(x, y)) in &self.box_scrolls {
                if let Some(m) = page.scroller_of(node) {
                    page.scroll_box_to(m, x, y);
                }
            }
            page.set_scroll(self.scroll.1.round() as i32);
            // Scripts need where boxes are, not what's drawn in them: the
            // text, decorations and pictures go (and the layers' ranges of
            // them), to keep memory down.
            for layer in page.layers.iter_mut() {
                (layer.pieces, layer.decorations, layer.images, layer.fields) = (0..0, 0..0, 0..0, 0..0);
            }
            page.pieces = Vec::new();
            page.decorations = Vec::new();
            page.images = Vec::new();
            page.fields = Vec::new();
            self.laid = Some(Laid { page, styles, generation: tree.generation });
        }
        self.laid.as_ref().expect("a layout")
    }

    fn forget(&mut self) {
        self.laid = None;
    }
}

/// An element's box as `getBoundingClientRect` gives it (in the window,
/// as scrolled): x, y, width, height.
fn client_rect(state: &mut State, tree: &Tree, node: NodeId) -> [f32; 4] {
    let scroll = state.scroll;
    let laid = state.laid(tree);
    match laid.page.frame(node) {
        Some(f) => [f.x - scroll.0, f.y - scroll.1, f.width, f.height],
        None => [0.0; 4],
    }
}

/// The element `offsetTop` and `offsetLeft` are measured from: the
/// nearest positioned ancestor, or cell or table, or the body.
pub fn offset_parent(styles: &Styles, tree: &Tree, node: NodeId) -> Option<NodeId> {
    let style = styles.get(node)?;
    if style.gone || matches!(tree.name(node), Some("body" | "html")) || style.boxes.position == Position::Fixed {
        return None;
    }
    let mut current = tree.parent(node);
    while let Some(p) = current {
        if p == DOCUMENT {
            break;
        }
        let name = tree.name(p);
        if name == Some("body") {
            return Some(p);
        }
        let positioned = styles.get(p).is_some_and(|s| s.boxes.position != Position::Static);
        if positioned || matches!(name, Some("td" | "th" | "table")) && style.boxes.position == Position::Static {
            return Some(p);
        }
        current = tree.parent(p);
    }
    tree.first_named("body")
}

/// What scripts read of an element's box: offset, client and scroll
/// sizes. `None` for no box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measures {
    pub offset: [f32; 4],
    pub client: [f32; 4],
    pub scroll: [f32; 4],
}

fn measures(state: &mut State, tree: &Tree, node: NodeId) -> Option<Measures> {
    let viewport = (state.env.width, state.env.height);
    let page_scroll = state.scroll;
    let laid = state.laid(tree);
    measures_in(&laid.page, &laid.styles, tree, node, viewport, page_scroll)
}

/// An element's offset, client and scroll measures in a page laid out
/// with these styles, for a window `viewport` big scrolled to
/// `page_scroll`.
pub fn measures_in(page: &Page, styles: &Styles, tree: &Tree, node: NodeId, viewport: (f32, f32), page_scroll: (f32, f32)) -> Option<Measures> {
    let root = tree.name(node) == Some("html");
    let frame = *page.frame(node)?;
    let parent = offset_parent(styles, tree, node);
    // From the offset parent's padding box (or the page, for the body).
    let (px, py) = match parent.filter(|p| tree.name(*p) != Some("body")).and_then(|p| page.frame(p)) {
        Some(p) => (p.x + p.border[3], p.y + p.border[0]),
        None => (0.0, 0.0),
    };
    // Where the box would be unscrolled by its offset parent's chain is
    // what offsetTop gives: frames are where they're shown now.
    let offset = [(frame.x - px).round(), (frame.y - py).round(), frame.width.round(), frame.height.round()];
    if frame.inline {
        return Some(Measures { offset, client: [0.0; 4], scroll: [0.0; 4] });
    }
    let client_width = frame.width - frame.border[1] - frame.border[3];
    let client_height = frame.height - frame.border[0] - frame.border[2];
    let mut client = [frame.border[3].round(), frame.border[0].round(), client_width.floor().max(0.0), client_height.floor().max(0.0)];
    let mut scroll = [0.0, 0.0, frame.content.0.max(client_width).round(), frame.content.1.max(client_height).round()];
    if let Some(m) = frame.scroller {
        let (x, y) = page.box_scroll(m as usize);
        scroll[0] = x as f32;
        scroll[1] = y as f32;
    } else if !root {
        // A box that doesn't cut off what's in it: how far that reaches
        // (what scripts filling a box until it overflows look for).
        let (left, top) = (frame.x + frame.border[3], frame.y + frame.border[0]);
        let (mut right, mut bottom) = (left + client_width, top + client_height);
        for d in tree.descendants(node).into_iter().take(20_000) {
            if let Some(f) = page.frame(d).filter(|f| f.width > 0.0 || f.height > 0.0) {
                right = right.max(f.x + f.width);
                bottom = bottom.max(f.y + f.height);
            }
        }
        scroll[2] = (right - left).round();
        scroll[3] = (bottom - top).round();
    }
    if root {
        // The root's client box is the window; it scrolls the page.
        client = [0.0, 0.0, viewport.0, viewport.1];
        scroll = [page_scroll.0, page_scroll.1, viewport.0.max(frame.width), (page.height as f32 - 24.0).max(viewport.1)];
    }
    Some(Measures { offset, client, scroll })
}

/// A colour as CSS gives it back: `rgb(r, g, b)`.
fn rgb(color: Option<u32>, fallback: &str) -> String {
    match color {
        Some(c) => format!("rgb({}, {}, {})", c >> 16 & 0xFF, c >> 8 & 0xFF, c & 0xFF),
        None => fallback.to_string(),
    }
}

fn px(value: f32) -> String {
    let rounded = (value * 100.0).round_ties() / 100.0;
    if rounded == (rounded as i64) as f32 { format!("{}px", rounded as i64) } else { format!("{rounded}px") }
}

/// Rounding without the standard library.
trait Round {
    fn round_ties(self) -> f32;
}

impl Round for f32 {
    fn round_ties(self) -> f32 {
        if self >= 0.0 { (self + 0.5) as i64 as f32 } else { (self - 0.5) as i64 as f32 }
    }
}

fn length_text(length: Length, whole: f32) -> String {
    match length {
        Length::Auto => String::from("auto"),
        Length::Percent(p) => format!("{p}%"),
        other => px(other.of(whole).unwrap_or(0.0)),
    }
}

/// The value `getComputedStyle` gives for a property (in its CSS name).
fn computed(style: &Style, frame: Option<&Frame>, name: &str) -> String {
    let b = &style.boxes;
    let sides = ["top", "right", "bottom", "left"];
    let side = |prefix: &str| sides.iter().position(|s| name == format!("{prefix}-{s}"));
    if let Some(i) = side("margin") {
        return length_text(b.margin[i], frame.map_or(0.0, |f| f.width));
    }
    if let Some(i) = side("padding") {
        return frame.map_or_else(|| length_text(b.padding[i], 0.0), |f| px(f.padding[i]));
    }
    if let Some(i) = sides.iter().position(|s| name == format!("border-{s}-width")) {
        return px(b.border[i]);
    }
    if let Some(i) = sides.iter().position(|s| name == format!("border-{s}-color")) {
        return rgb(b.border_color[i].or(style.color), "rgb(0, 0, 0)");
    }
    if let Some(i) = sides.iter().position(|s| name == *s) {
        return length_text(b.inset[i], 0.0);
    }
    match name {
        "display" => {
            if style.gone {
                return String::from("none");
            }
            String::from(match b.kind {
                crate::css::Kind::Inline => "inline",
                crate::css::Kind::Block => "block",
                crate::css::Kind::InlineBlock => "inline-block",
                crate::css::Kind::Flex => "flex",
                crate::css::Kind::InlineFlex => "inline-flex",
                crate::css::Kind::Grid => "grid",
                crate::css::Kind::InlineGrid => "inline-grid",
                crate::css::Kind::Table => "table",
                crate::css::Kind::InlineTable => "inline-table",
                crate::css::Kind::Row => "table-row",
                crate::css::Kind::Cell => "table-cell",
                crate::css::Kind::ListItem => "list-item",
                crate::css::Kind::Contents => "contents",
                crate::css::Kind::FlowRoot => "flow-root",
                crate::css::Kind::None => "none",
            })
        }
        "position" => String::from(match b.position {
            Position::Static => "static",
            Position::Relative => "relative",
            Position::Absolute => "absolute",
            Position::Fixed => "fixed",
            Position::Sticky => "sticky",
        }),
        "float" => String::from(match b.float {
            Side::Left => "left",
            Side::Right => "right",
            _ => "none",
        }),
        "width" | "height" => match frame {
            Some(f) if !f.inline => {
                let (size, edges) = if name == "width" { (f.width, f.border[1] + f.border[3] + f.padding[1] + f.padding[3]) } else { (f.height, f.border[0] + f.border[2] + f.padding[0] + f.padding[2]) };
                px(if b.border_box { size } else { (size - edges).max(0.0) })
            }
            _ => String::from("auto"),
        },
        "min-width" => length_text(b.min_width, 0.0),
        "max-width" => if b.max_width == Length::Auto { String::from("none") } else { length_text(b.max_width, 0.0) },
        "min-height" => length_text(b.min_height, 0.0),
        "max-height" => if b.max_height == Length::Auto { String::from("none") } else { length_text(b.max_height, 0.0) },
        "box-sizing" => String::from(if b.border_box { "border-box" } else { "content-box" }),
        "color" => rgb(style.color, "rgb(0, 0, 0)"),
        "background-color" => rgb(style.background, "rgba(0, 0, 0, 0)"),
        "font-size" => px(style.size),
        "font-weight" => style.weight.to_string(),
        "font-style" => String::from(if style.italic { "italic" } else { "normal" }),
        "font-family" => String::from(if style.mono { "monospace" } else { "\"Noto Sans\", sans-serif" }),
        "line-height" => match style.line_height {
            LineHeight::Normal => String::from("normal"),
            LineHeight::Factor(f) => px(f * style.size),
            LineHeight::Px(p) => px(p),
        },
        "text-align" => String::from(match style.align {
            Align::Start => "start",
            Align::Center => "center",
            Align::End => "right",
            Align::Justify => "justify",
        }),
        "visibility" => String::from(if style.visible { "visible" } else { "hidden" }),
        "opacity" => format!("{}", b.opacity),
        "z-index" => b.z_index.map_or_else(|| String::from("auto"), |z| z.to_string()),
        "overflow" | "overflow-x" | "overflow-y" => {
            let o = if name == "overflow-y" { b.overflow.1 } else { b.overflow.0 };
            String::from(match o {
                Overflow::Visible => "visible",
                Overflow::Hidden => "hidden",
                Overflow::Clip => "clip",
                Overflow::Scroll => "scroll",
                Overflow::Auto => "auto",
            })
        }
        "white-space" => String::from(match style.space {
            css::Space::Normal => "normal",
            css::Space::NoWrap => "nowrap",
            css::Space::Pre => "pre",
            css::Space::PreWrap => "pre-wrap",
            css::Space::PreLine => "pre-line",
        }),
        "flex-direction" => String::from(match (b.row, b.reverse) {
            (true, false) => "row",
            (true, true) => "row-reverse",
            (false, false) => "column",
            (false, true) => "column-reverse",
        }),
        "flex-grow" => format!("{}", b.grow),
        "flex-shrink" => format!("{}", b.shrink),
        "transform" => match b.moved {
            None => String::from("none"),
            Some(m) => format!("matrix({}, 0, 0, {}, {}, {})", m.scale.0, m.scale.1, m.x.of(frame.map_or(0.0, |f| f.width)).unwrap_or(0.0), m.y.of(frame.map_or(0.0, |f| f.height)).unwrap_or(0.0)),
        },
        "content" => match &style.content {
            Some(text) => format!("\"{text}\""),
            None => String::from("none"),
        },
        "text-decoration" | "text-decoration-line" => String::from(if style.underline { "underline" } else if style.strike { "line-through" } else { "none" }),
        "text-transform" => String::from(match style.transform {
            css::Transform::Upper => "uppercase",
            css::Transform::Lower => "lowercase",
            css::Transform::Capitalize => "capitalize",
            css::Transform::None => "none",
        }),
        "letter-spacing" => if style.letter_spacing == 0.0 { String::from("normal") } else { px(style.letter_spacing) },
        "pointer-events" => String::from("auto"),
        "cursor" => String::from("auto"),
        _ => String::new(),
    }
}

/// The properties a computed style lists (by their CSS names).
const COMPUTED: &[&str] = &[
    "display", "position", "float", "width", "height", "min-width", "max-width", "min-height", "max-height", "box-sizing", "margin-top", "margin-right",
    "margin-bottom", "margin-left", "padding-top", "padding-right", "padding-bottom", "padding-left", "border-top-width", "border-right-width",
    "border-bottom-width", "border-left-width", "border-top-color", "border-right-color", "border-bottom-color", "border-left-color", "top", "right",
    "bottom", "left", "color", "background-color", "font-size", "font-weight", "font-style", "font-family", "line-height", "text-align", "visibility",
    "opacity", "z-index", "overflow", "overflow-x", "overflow-y", "white-space", "flex-direction", "flex-grow", "flex-shrink", "transform", "content",
    "text-decoration", "text-decoration-line", "text-transform", "letter-spacing", "pointer-events", "cursor",
];

fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

// What scripts call.

fn this_element(i: &Interp, this: &Value) -> Thrown<NodeId> {
    node_of(this).ok_or_else(|| i.error("TypeError", "Illegal invocation"))
}

/// Runs `f` with the page's tree and the geometry (laid out if needed).
fn with<R>(page: &Shared, f: impl FnOnce(&mut State, &Tree) -> R) -> R {
    let mut p = page.borrow_mut();
    let p = &mut *p;
    f(&mut p.geometry, &p.tree)
}

fn rect_object(i: &Interp, r: [f32; 4]) -> Value {
    let o = i.object();
    let [x, y, w, h] = r.map(|v| v as f64);
    for (key, value) in [("x", x), ("y", y), ("width", w), ("height", h), ("top", y.min(y + h)), ("left", x.min(x + w)), ("right", x.max(x + w)), ("bottom", y.max(y + h))] {
        o.define(key, Value::Number(value), true);
    }
    method(i, &o, "toJSON", 0, |_, this, _| Ok(this.clone()));
    Value::Object(o)
}

/// Each element measure scripts read: which part of [`Measures`].
const READINGS: &[(&str, u8, usize)] = &[
    ("offsetLeft", 0, 0),
    ("offsetTop", 0, 1),
    ("offsetWidth", 0, 2),
    ("offsetHeight", 0, 3),
    ("clientLeft", 1, 0),
    ("clientTop", 1, 1),
    ("clientWidth", 1, 2),
    ("clientHeight", 1, 3),
    ("scrollWidth", 2, 2),
    ("scrollHeight", 2, 3),
];

fn reading(i: &mut Interp, this: &Value, which: u8, index: usize) -> Thrown<Value> {
    let page = shared(i)?;
    let id = this_element(i, this)?;
    let m = with(&page, |state, tree| measures(state, tree, id));
    Ok(Value::Number(m.map_or(0.0, |m| [m.offset, m.client, m.scroll][which as usize][index]) as f64))
}

/// Scrolls an element's box (or, for the root or body, the page) to
/// (x, y); `None` keeps that direction as it is.
fn scroll_element(page: &Shared, id: NodeId, x: Option<f32>, y: Option<f32>) {
    with(page, |state, tree| {
        let root = matches!(tree.name(id), Some("html" | "body"));
        if root {
            let (sx, sy) = state.scroll;
            let wanted = (x.unwrap_or(sx).max(0.0), y.unwrap_or(sy).max(0.0));
            state.scroll_request = Some(wanted);
            state.scroll = wanted;
            let scroll = wanted.1.round() as i32;
            if let Some(l) = state.laid.as_mut() {
                l.page.set_scroll(scroll);
            }
            return;
        }
        let laid = state.laid(tree);
        let Some(m) = laid.page.scroller_of(id) else { return };
        let (sx, sy) = laid.page.box_scroll(m);
        let wanted = (x.map_or(sx, |v| v.round() as i32), y.map_or(sy, |v| v.round() as i32));
        if let Some(l) = state.laid.as_mut() {
            l.page.scroll_box_to(m, wanted.0, wanted.1);
            let now = l.page.box_scroll(m);
            state.box_scrolls.insert(id, now);
            if !state.scrolled_boxes.contains(&id) {
                state.scrolled_boxes.push(id);
            }
        }
    });
}

/// `scrollTo(x, y)` or `scrollTo({ left, top })`, as a target.
fn scroll_target(i: &mut Interp, args: &[Value], current: (f32, f32), by: bool) -> Thrown<(Option<f32>, Option<f32>)> {
    let first = arg(args, 0);
    let (x, y) = if let Value::Object(_) = first {
        let left = i.get(&first, "left")?;
        let top = i.get(&first, "top")?;
        let x = if matches!(left, Value::Undefined) { None } else { Some(i.to_number(&left)? as f32) };
        let y = if matches!(top, Value::Undefined) { None } else { Some(i.to_number(&top)? as f32) };
        (x, y)
    } else {
        let x = if matches!(first, Value::Undefined) { None } else { Some(i.to_number(&first)? as f32) };
        let second = arg(args, 1);
        let y = if matches!(second, Value::Undefined) { None } else { Some(i.to_number(&second)? as f32) };
        (x, y)
    };
    let fix = |v: Option<f32>| v.filter(|v| v.is_finite());
    let (x, y) = (fix(x), fix(y));
    Ok(if by { (Some(current.0 + x.unwrap_or(0.0)), Some(current.1 + y.unwrap_or(0.0))) } else { (x, y) })
}

/// Installs what scripts reach the geometry through: on elements, the
/// window and the document; `getComputedStyle`, `matchMedia`, and the
/// observers.
pub(crate) fn install(i: &mut Interp, page: &Shared) {
    let global = Value::Object(i.global.clone());
    let Ok(element) = i.get(&global, "Element").and_then(|c| i.get(&c, "prototype")) else { return };
    let Value::Object(element) = element else { return };
    for &(name, which, index) in READINGS {
        let get: genesis_js::value::Captured = |i, data, this, _| {
            let Value::Number(code) = data.first().cloned().unwrap_or(Value::Undefined) else { return Ok(Value::Undefined) };
            let code = code as usize;
            reading(i, this, (code / 4) as u8, code % 4)
        };
        let set: genesis_js::value::Captured = |_, _, _, _| Ok(Value::Undefined);
        let getter = i.captured(name, 0, get, vec![Value::Number((which as usize * 4 + index) as f64)]);
        let setter = i.captured(name, 1, set, vec![]);
        i.define_accessor(&element, name, Some(getter), Some(setter), false);
    }
    property(
        i,
        &element,
        "offsetParent",
        |i, this, _| {
            let page = shared(i)?;
            let id = this_element(i, this)?;
            let parent = with(&page, |state, tree| {
                let laid = state.laid(tree);
                laid.page.frame(id)?;
                offset_parent(&laid.styles, tree, id)
            });
            Ok(parent.map_or(Value::Null, |p| wrap(&page, p)))
        },
        None,
    );
    for (name, vertical) in [("scrollTop", true), ("scrollLeft", false)] {
        let get: genesis_js::value::Native = if vertical {
            |i, this, _| {
                let page = shared(i)?;
                let id = this_element(i, this)?;
                let m = with(&page, |state, tree| measures(state, tree, id));
                Ok(Value::Number(m.map_or(0.0, |m| m.scroll[1]) as f64))
            }
        } else {
            |i, this, _| {
                let page = shared(i)?;
                let id = this_element(i, this)?;
                let m = with(&page, |state, tree| measures(state, tree, id));
                Ok(Value::Number(m.map_or(0.0, |m| m.scroll[0]) as f64))
            }
        };
        let set: genesis_js::value::Native = if vertical {
            |i, this, a| {
                let page = shared(i)?;
                let id = this_element(i, this)?;
                let v = i.to_number(&arg(a, 0))? as f32;
                scroll_element(&page, id, None, Some(if v.is_finite() { v } else { 0.0 }));
                Ok(Value::Undefined)
            }
        } else {
            |i, this, a| {
                let page = shared(i)?;
                let id = this_element(i, this)?;
                let v = i.to_number(&arg(a, 0))? as f32;
                scroll_element(&page, id, Some(if v.is_finite() { v } else { 0.0 }), None);
                Ok(Value::Undefined)
            }
        };
        property(i, &element, name, get, Some(set));
    }
    method(i, &element, "getBoundingClientRect", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_element(i, this)?;
        let r = with(&page, |state, tree| client_rect(state, tree, id));
        Ok(rect_object(i, r))
    });
    method(i, &element, "getClientRects", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_element(i, this)?;
        let r = with(&page, |state, tree| {
            let rect = client_rect(state, tree, id);
            state.laid(tree).page.frame(id).map(|_| rect)
        });
        let items = r.map(|r| vec![rect_object(i, r)]).unwrap_or_default();
        Ok(i.array(items))
    });
    for name in ["scrollTo", "scroll", "scrollBy"] {
        let f: genesis_js::value::Native = if name == "scrollBy" {
            |i, this, a| {
                let page = shared(i)?;
                let id = this_element(i, this)?;
                let current = with(&page, |state, tree| measures(state, tree, id)).map_or((0.0, 0.0), |m| (m.scroll[0], m.scroll[1]));
                let (x, y) = scroll_target(i, a, current, true)?;
                scroll_element(&page, id, x, y);
                Ok(Value::Undefined)
            }
        } else {
            |i, this, a| {
                let page = shared(i)?;
                let id = this_element(i, this)?;
                let (x, y) = scroll_target(i, a, (0.0, 0.0), false)?;
                scroll_element(&page, id, x, y);
                Ok(Value::Undefined)
            }
        };
        method(i, &element, name, 2, f);
    }
    method(i, &element, "scrollIntoView", 1, |i, this, a| {
        let page = shared(i)?;
        let id = this_element(i, this)?;
        // To the top of the window (or its middle or bottom, if asked),
        // scrolling the boxes it's in first.
        let block = match arg(a, 0) {
            Value::Object(_) => {
                let b = i.get(&arg(a, 0), "block")?;
                if matches!(b, Value::Undefined) { String::from("start") } else { i.to_string(&b)?.to_string() }
            }
            Value::Bool(false) => String::from("end"),
            _ => String::from("start"),
        };
        scroll_into_view(&page, id, &block);
        Ok(Value::Undefined)
    });
    method(i, &element, "scrollIntoViewIfNeeded", 0, |i, this, _| {
        let page = shared(i)?;
        let id = this_element(i, this)?;
        let r = with(&page, |state, tree| client_rect(state, tree, id));
        let height = with(&page, |state, _| state.env.height);
        if r[1] < 0.0 || r[1] + r[3] > height {
            scroll_into_view(&page, id, "center");
        }
        Ok(Value::Undefined)
    });

    // The window.
    let window = i.global.clone();
    for (name, which) in [("innerWidth", 0u8), ("innerHeight", 1), ("outerWidth", 0), ("outerHeight", 1)] {
        let get: genesis_js::value::Native = if which == 0 {
            |i, _, _| Ok(Value::Number(shared(i)?.borrow().geometry.env.width as f64))
        } else {
            |i, _, _| Ok(Value::Number(shared(i)?.borrow().geometry.env.height as f64))
        };
        property(i, &window, name, get, None);
    }
    for name in ["scrollX", "pageXOffset"] {
        property(i, &window, name, |i, _, _| Ok(Value::Number(shared(i)?.borrow().geometry.scroll.0 as f64)), None);
    }
    for name in ["scrollY", "pageYOffset"] {
        property(i, &window, name, |i, _, _| Ok(Value::Number(shared(i)?.borrow().geometry.scroll.1 as f64)), None);
    }
    for name in ["scrollTo", "scroll", "scrollBy"] {
        let f: genesis_js::value::Native = if name == "scrollBy" {
            |i, _, a| {
                let page = shared(i)?;
                let current = page.borrow().geometry.scroll;
                let (x, y) = scroll_target(i, a, current, true)?;
                let root = page.borrow().tree.first_named("html");
                if let Some(root) = root {
                    scroll_element(&page, root, x, y);
                }
                Ok(Value::Undefined)
            }
        } else {
            |i, _, a| {
                let page = shared(i)?;
                let (x, y) = scroll_target(i, a, (0.0, 0.0), false)?;
                let root = page.borrow().tree.first_named("html");
                if let Some(root) = root {
                    scroll_element(&page, root, x, y);
                }
                Ok(Value::Undefined)
            }
        };
        method(i, &window, name, 2, f);
    }
    method(i, &window, "getComputedStyle", 2, |i, _, a| {
        let page = shared(i)?;
        let Some(id) = node_of(&arg(a, 0)) else { return i.throw("TypeError", "parameter 1 is not of type 'Element'") };
        let part = match arg(a, 1) {
            Value::Undefined | Value::Null => None,
            other => {
                let text = i.to_string(&other)?.to_string();
                match text.trim_start_matches(':') {
                    "before" => Some(PseudoElement::Before),
                    "after" => Some(PseudoElement::After),
                    _ => None,
                }
            }
        };
        let values: Vec<(&str, String)> = with(&page, |state, tree| {
            let laid = state.laid(tree);
            let style = match part {
                Some(part) => laid.styles.pseudo(id, part),
                None => laid.styles.get(id),
            };
            let frame = if part.is_none() { laid.page.frame(id) } else { None };
            match style {
                Some(style) => COMPUTED.iter().map(|&name| (name, computed(style, frame, name))).collect(),
                None => COMPUTED.iter().map(|&name| (name, String::new())).collect(),
            }
        });
        let o = i.object();
        let all = i.object();
        for (name, value) in &values {
            o.define(&camel(name), Value::string(value.clone()), true);
            all.define(name, Value::string(value.clone()), false);
        }
        o.define("length", Value::Number(values.len() as f64), false);
        o.define("__values", Value::Object(all), false);
        method(i, &o, "getPropertyValue", 1, |i, this, a| {
            let name = text_arg(i, a, 0)?.to_ascii_lowercase();
            let all = i.get(this, "__values")?;
            let v = i.get(&all, &name)?;
            Ok(if matches!(v, Value::Undefined) { Value::str("") } else { v })
        });
        method(i, &o, "getPropertyPriority", 1, |_, _, _| Ok(Value::str("")));
        Ok(Value::Object(o))
    });
    method(i, &window, "matchMedia", 1, |i, _, a| {
        let page = shared(i)?;
        let query = text_arg(i, a, 0)?;
        let env = page.borrow().geometry.env;
        let list = i.object();
        list.define("matches", Value::Bool(css::media_matches(&query, &env)), true);
        list.define("media", Value::string(query), true);
        list.define("onchange", Value::Null, true);
        for name in ["addListener", "removeListener", "addEventListener", "removeEventListener"] {
            method(i, &list, name, 1, |_, _, _| Ok(Value::Undefined));
        }
        method(i, &list, "dispatchEvent", 1, |_, _, _| Ok(Value::Bool(true)));
        Ok(Value::Object(list))
    });
    window.define("devicePixelRatio", Value::Number(1.0), false);
    // What scrolls the page, for scripts: the root element.
    if let Ok(Value::Object(document)) = i.get(&global, "Document").and_then(|c| i.get(&c, "prototype")) {
        property(
            i,
            &document,
            "scrollingElement",
            |i, _, _| {
                let page = shared(i)?;
                let root = page.borrow().tree.first_named("html");
                Ok(root.map_or(Value::Null, |r| wrap(&page, r)))
            },
            None,
        );
    }
    install_observers(i);
    let _ = page;
}

/// Scrolls the boxes `id` is in, then the page, so it's in view.
fn scroll_into_view(page: &Shared, id: NodeId, block: &str) {
    // The boxes that scroll around it, innermost first.
    let chain: Vec<NodeId> = with(page, |state, tree| {
        let laid = state.laid(tree);
        let mut out = Vec::new();
        let mut current = tree.parent(id);
        while let Some(p) = current {
            if laid.page.scroller_of(p).is_some() {
                out.push(p);
            }
            current = tree.parent(p);
        }
        out
    });
    for scroller in chain {
        let target = with(page, |state, tree| {
            let laid = state.laid(tree);
            let (f, s) = (laid.page.frame(id)?, laid.page.frame(scroller)?);
            let m = laid.page.scroller_of(scroller)?;
            let (_, sy) = laid.page.box_scroll(m);
            Some(sy as f32 + (f.y - (s.y + s.border[0])))
        });
        if let Some(y) = target {
            scroll_element(page, scroller, None, Some(y.max(0.0)));
        }
    }
    let wanted = with(page, |state, tree| {
        let scroll = state.scroll.1;
        let height = state.env.height;
        let laid = state.laid(tree);
        let f = laid.page.frame(id)?;
        // (Frames are where they're shown, with the page scrolled.)
        let top = f.y;
        Some(match block {
            "center" => top + f.height / 2.0 - height / 2.0,
            "end" => top + f.height - height,
            "nearest" if top >= scroll && top + f.height <= scroll + height => scroll,
            _ => top,
        })
    });
    if let Some(y) = wanted {
        let root = page.borrow().tree.first_named("html");
        if let Some(root) = root {
            scroll_element(page, root, None, Some(y.max(0.0)));
        }
    }
}

// Observers.

fn install_observers(i: &mut Interp) {
    let object = i.protos.object.clone();
    for (name, kind) in [("ResizeObserver", Watching::Resize), ("IntersectionObserver", Watching::Intersection)] {
        let proto = Obj::new(Some(object.clone()), Kind::Plain);
        method(i, &proto, "observe", 1, |i, this, a| {
            let page = shared(i)?;
            let Some(target) = node_of(&arg(a, 0)) else { return Ok(Value::Undefined) };
            let Value::Object(me) = this else { return Ok(Value::Undefined) };
            let mut p = page.borrow_mut();
            if let Some(o) = p.geometry.observers.iter_mut().find(|o| o.object.same(me))
                && !o.targets.iter().any(|(t, _)| *t == target)
            {
                o.targets.push((target, None));
            }
            Ok(Value::Undefined)
        });
        method(i, &proto, "unobserve", 1, |i, this, a| {
            let page = shared(i)?;
            let Some(target) = node_of(&arg(a, 0)) else { return Ok(Value::Undefined) };
            let Value::Object(me) = this else { return Ok(Value::Undefined) };
            let mut p = page.borrow_mut();
            if let Some(o) = p.geometry.observers.iter_mut().find(|o| o.object.same(me)) {
                o.targets.retain(|(t, _)| *t != target);
            }
            Ok(Value::Undefined)
        });
        method(i, &proto, "disconnect", 0, |i, this, _| {
            let page = shared(i)?;
            let Value::Object(me) = this else { return Ok(Value::Undefined) };
            let mut p = page.borrow_mut();
            if let Some(o) = p.geometry.observers.iter_mut().find(|o| o.object.same(me)) {
                o.targets.clear();
            }
            Ok(Value::Undefined)
        });
        method(i, &proto, "takeRecords", 0, |i, _, _| Ok(i.array(Vec::new())));
        let make: genesis_js::value::Native = match kind {
            Watching::Resize => |i, this, a| new_observer(i, this, a, Watching::Resize),
            Watching::Intersection => |i, this, a| new_observer(i, this, a, Watching::Intersection),
        };
        crate::script::constructor(i, name, &proto, make);
    }
}

fn new_observer(i: &mut Interp, this: &Value, args: &[Value], kind: Watching) -> Thrown<Value> {
    let page = shared(i)?;
    let Value::Object(me) = this.clone() else { return i.throw("TypeError", "Illegal constructor") };
    let callback = arg(args, 0);
    me.define("__callback", callback, false);
    let options = arg(args, 1);
    let mut root = None;
    let mut margin = [0.0; 4];
    let mut thresholds = vec![0.0];
    if kind == Watching::Intersection && let Value::Object(_) = options {
        root = node_of(&i.get(&options, "root")?);
        let text = i.get(&options, "rootMargin")?;
        if !matches!(text, Value::Undefined) {
            let text = i.to_string(&text)?.to_string();
            let parts: Vec<f32> = text.split_whitespace().map(|p| p.trim_end_matches("px").trim_end_matches('%').parse::<f32>().unwrap_or(0.0)).collect();
            margin = match parts.as_slice() {
                [a] => [*a; 4],
                [a, b] => [*a, *b, *a, *b],
                [a, b, c] => [*a, *b, *c, *b],
                [a, b, c, d, ..] => [*a, *b, *c, *d],
                [] => margin,
            };
        }
        let t = i.get(&options, "threshold")?;
        match t {
            Value::Number(n) => thresholds = vec![n as f32],
            Value::Object(_) => {
                let length = i.get(&t, "length")?;
                let n = i.to_number(&length)? as usize;
                thresholds.clear();
                for k in 0..n.min(101) {
                    let v = i.get(&t, &k.to_string())?;
                    thresholds.push(i.to_number(&v)? as f32);
                }
                if thresholds.is_empty() {
                    thresholds.push(0.0);
                }
            }
            _ => {}
        }
    }
    page.borrow_mut().geometry.observers.push(Observer { object: me, kind, targets: Vec::new(), root, margin, thresholds });
    Ok(this.clone())
}

/// What an observer has to report: (target, entry values).
enum Report {
    Resize { target: NodeId, content: [f32; 4], border: (f32, f32) },
    Intersection { target: NodeId, ratio: f32, intersecting: bool, bounds: [f32; 4], intersection: [f32; 4], root: [f32; 4] },
}

/// What each observer has to report since it last did (and remembers it).
fn observations(state: &mut State, tree: &Tree) -> Vec<(Obj, Vec<Report>)> {
    if state.observers.iter().all(|o| o.targets.is_empty()) {
        return Vec::new();
    }
    let scroll = state.scroll;
    let viewport = (state.env.width, state.env.height);
    state.laid(tree);
    let Some(laid) = state.laid.as_ref() else { return Vec::new() };
    let page = &laid.page;
    let mut out = Vec::new();
    for observer in state.observers.iter_mut() {
        let mut reports = Vec::new();
        for (target, last) in observer.targets.iter_mut() {
            let frame = page.frame(*target).filter(|_| tree.connected(*target));
            match observer.kind {
                Watching::Resize => {
                    let (content, border) = match frame {
                        Some(f) => {
                            let w = (f.width - f.border[1] - f.border[3] - f.padding[1] - f.padding[3]).max(0.0);
                            let h = (f.height - f.border[0] - f.border[2] - f.padding[0] - f.padding[2]).max(0.0);
                            ([f.padding[3], f.padding[0], w, h], (f.width, f.height))
                        }
                        None => ([0.0; 4], (0.0, 0.0)),
                    };
                    let now = (content[2], content[3]);
                    if *last != Some(now) {
                        *last = Some(now);
                        reports.push(Report::Resize { target: *target, content, border });
                    }
                }
                Watching::Intersection => {
                    // The root's box: the window, or the root element's
                    // padding box; grown by the margin.
                    let root = match observer.root.and_then(|r| page.frame(r)) {
                        Some(r) => [r.x + r.border[3] - scroll.0, r.y + r.border[0] - scroll.1, r.width - r.border[1] - r.border[3], r.height - r.border[0] - r.border[2]],
                        None => [0.0, 0.0, viewport.0, viewport.1],
                    };
                    let m = observer.margin;
                    let root = [root[0] - m[3], root[1] - m[0], root[2] + m[1] + m[3], root[3] + m[0] + m[2]];
                    let bounds = frame.map_or([0.0; 4], |f| [f.x - scroll.0, f.y - scroll.1, f.width, f.height]);
                    let left = bounds[0].max(root[0]);
                    let top = bounds[1].max(root[1]);
                    let right = (bounds[0] + bounds[2]).min(root[0] + root[2]);
                    let bottom = (bounds[1] + bounds[3]).min(root[1] + root[3]);
                    let touching = frame.is_some() && right >= left && bottom >= top;
                    let intersection = if touching { [left, top, right - left, bottom - top] } else { [0.0; 4] };
                    let area = bounds[2] * bounds[3];
                    let ratio = if !touching {
                        0.0
                    } else if area > 0.0 {
                        (intersection[2] * intersection[3] / area).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    // Which thresholds it's past: reported when that changes.
                    let passed = observer.thresholds.iter().filter(|&&t| ratio >= t && (touching || t > 0.0)).count() as f32;
                    let now = (passed, if touching { 1.0 } else { 0.0 });
                    if *last != Some(now) {
                        *last = Some(now);
                        reports.push(Report::Intersection { target: *target, ratio, intersecting: touching, bounds, intersection, root });
                    }
                }
            }
        }
        if !reports.is_empty() {
            out.push((observer.object.clone(), reports));
        }
    }
    out
}

impl Scripts {
    /// Gives scripts the page's fetched style sheets and the window's
    /// size and colours (before they run, so their first measurements
    /// are right).
    /// What the page's text is measured with, as the browser lays it out
    /// (so what scripts measure is what's drawn).
    pub fn set_measure(&mut self, measure: Rc<dyn Measure>) {
        let mut p = self.page.borrow_mut();
        p.geometry.measure = Some(measure);
        p.geometry.forget();
    }

    pub fn set_style_sheets(&mut self, sheets: &[(NodeId, Sheet)], env: Env) {
        let mut p = self.page.borrow_mut();
        p.geometry.sheets = Rc::new(sheets.to_vec());
        p.geometry.env = env;
        p.size = (env.width as i32, env.height as i32);
        p.geometry.forget();
    }

    /// A picture's size, now it's here (by its address).
    pub fn picture_size(&mut self, source: &str, width: usize, height: usize) {
        let mut p = self.page.borrow_mut();
        if p.geometry.pictures.insert(source.to_string(), (width, height)) != Some((width, height)) {
            p.geometry.forget();
        }
    }

    /// Keeps scripts' view up to date with the browser's: the window
    /// (`env`), how far the page is scrolled (`scroll`), and the boxes the
    /// user scrolled in `page` (the browser's layout); and scrolls the
    /// boxes in `page` that scripts scrolled. Returns where scripts want
    /// the page scrolled to, if they asked.
    pub fn sync_view(&mut self, page: &mut Page, env: Env, scroll: i32) -> Option<i32> {
        let mut p = self.page.borrow_mut();
        let state = &mut p.geometry;
        if (state.env.width, state.env.height, state.env.dark) != (env.width, env.height, env.dark) {
            state.env = env;
            state.forget();
        }
        let request = state.scroll_request.take();
        if request.is_none() {
            state.scroll = (0.0, scroll as f32);
        }
        for node in core::mem::take(&mut state.scrolled_boxes) {
            if let (Some(m), Some(&(x, y))) = (page.scroller_of(node), state.box_scrolls.get(&node)) {
                page.scroll_box_to(m, x, y);
            }
        }
        // What the user scrolled, scripts see.
        for (m, mover) in page.movers.iter().enumerate() {
            if let crate::layout::Moving::Scroll { node, .. } = mover.kind {
                let now = page.box_scroll(m);
                if state.box_scrolls.get(&node).copied().unwrap_or((0, 0)) != now {
                    state.box_scrolls.insert(node, now);
                    if let Some(laid) = state.laid.as_mut()
                        && let Some(own) = laid.page.scroller_of(node)
                    {
                        laid.page.scroll_box_to(own, now.0, now.1);
                    }
                }
            }
        }
        if let Some(laid) = state.laid.as_mut() {
            laid.page.set_scroll(state.scroll.1.round() as i32);
        }
        p.size = (env.width as i32, env.height as i32);
        request.map(|(_, y)| y.round() as i32)
    }

    /// Tells observers what changed since they last heard (boxes resized,
    /// coming into view or going out of it), running their callbacks.
    /// Returns whether any ran (the page may have changed).
    pub fn observe(&mut self) -> bool {
        let page = self.page.clone();
        let reports = {
            let mut p = page.borrow_mut();
            let p = &mut *p;
            p.geometry.layouts = 0;
            observations(&mut p.geometry, &p.tree)
        };
        if reports.is_empty() {
            return false;
        }
        self.interp.reset_steps();
        let now = self.interp.queue.time;
        for (object, list) in reports {
            let observer = Value::Object(object.clone());
            let Ok(callback) = self.interp.get(&observer, "__callback") else { continue };
            let mut entries = Vec::new();
            for report in list {
                let entry = self.interp.object();
                match report {
                    Report::Resize { target, content, border } => {
                        entry.define("target", wrap(&page, target), true);
                        entry.define("contentRect", rect_object(&self.interp, content), true);
                        let size = |i: &Interp, w: f32, h: f32| {
                            let s = i.object();
                            s.define("inlineSize", Value::Number(w as f64), true);
                            s.define("blockSize", Value::Number(h as f64), true);
                            i.array(vec![Value::Object(s)])
                        };
                        entry.define("borderBoxSize", size(&self.interp, border.0, border.1), true);
                        entry.define("contentBoxSize", size(&self.interp, content[2], content[3]), true);
                        entry.define("devicePixelContentBoxSize", size(&self.interp, content[2], content[3]), true);
                    }
                    Report::Intersection { target, ratio, intersecting, bounds, intersection, root } => {
                        entry.define("target", wrap(&page, target), true);
                        entry.define("isIntersecting", Value::Bool(intersecting), true);
                        entry.define("isVisible", Value::Bool(intersecting), true);
                        entry.define("intersectionRatio", Value::Number(ratio as f64), true);
                        entry.define("boundingClientRect", rect_object(&self.interp, bounds), true);
                        entry.define("intersectionRect", rect_object(&self.interp, intersection), true);
                        entry.define("rootBounds", rect_object(&self.interp, root), true);
                        entry.define("time", Value::Number(now), true);
                    }
                }
                entries.push(Value::Object(entry));
            }
            let list = self.interp.array(entries);
            if truthy(&callback)
                && let Err(problem) = self.interp.call(&callback, observer.clone(), vec![list, observer])
            {
                let text = self.interp.to_string(&problem).map(|s| s.to_string()).unwrap_or_else(|_| String::from("an error"));
                self.log(&format!("Uncaught {text}"));
            }
        }
        let now = self.interp.queue.time;
        self.interp.run_ready(now);
        true
    }

    /// How many layouts scripts asked for (since the browser last asked
    /// observers): for tests.
    pub fn layouts(&self) -> u32 {
        self.page.borrow().geometry.layouts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom;

    fn run(html: &str, code: &str) -> Vec<String> {
        let mut scripts = Scripts::new(dom::parse(html), "https://example.com/");
        scripts.set_style_sheets(&[], Env { width: 800.0, height: 600.0, dark: false });
        scripts.run_code(code);
        scripts.page.borrow().console.clone()
    }

    #[test]
    fn scripts_measure_the_page() {
        let log = run(
            "<style>body{margin:0} #a{position:relative;width:200px;height:50px;padding:5px;border:2px solid;margin:10px 20px}
             #b{position:absolute;top:4px;left:6px;width:30px;height:20px} #s{overflow:auto;height:40px} #s div{height:100px}</style>
             <div id=a><div id=b></div></div><div id=s><div></div></div>",
            "var a = document.getElementById('a'), b = document.getElementById('b'), r = a.getBoundingClientRect();
             console.log([r.x, r.y, r.width, r.height].join(' '));
             console.log([a.offsetWidth, a.offsetHeight, a.clientWidth, a.clientHeight, a.clientLeft].join(' '));
             console.log([b.offsetLeft, b.offsetTop, b.offsetParent === a].join(' '));
             var s = document.getElementById('s');
             console.log([s.scrollHeight, s.clientHeight, s.scrollTop].join(' '));
             s.scrollTop = 30; console.log(s.scrollTop);
             var a2 = document.getElementById('a'); var tall = document.createElement('div'); tall.style.height = '200px'; b.appendChild(tall);
             console.log('overflow ' + (a2.scrollHeight > a2.clientHeight));
             s.scrollTop = 500; console.log(s.scrollTop);
             console.log([innerWidth, innerHeight, matchMedia('(min-width: 700px)').matches, matchMedia('(max-width: 700px)').matches, document.scrollingElement === document.documentElement].join(' '));
             console.log(getComputedStyle(a).width + ' ' + getComputedStyle(a).position + ' ' + getComputedStyle(b).getPropertyValue('top'));",
        );
        assert_eq!(log[0], "20 10 214 64");
        assert_eq!(log[1], "214 64 210 60 2");
        assert_eq!(log[2], "6 4 true");
        assert_eq!(log[3], "100 40 0");
        assert_eq!(log[4], "30");
        assert_eq!(log[5], "overflow true", "what sticks out counts in scrollHeight");
        let log: Vec<String> = log.into_iter().filter(|l| !l.starts_with("overflow")).collect();
        assert_eq!(log[5], "60");
        assert_eq!(log[6], "800 600 true false true");
        assert_eq!(log[7], "200px relative 4px");
    }

    #[test]
    fn layout_follows_changes() {
        let log = run(
            "<style>body{margin:0} .wide{width:300px}</style><div id=a style='width:100px;height:10px'></div><p id=p>x</p>",
            "var a = document.getElementById('a');
             console.log(a.offsetWidth);
             a.className = 'wide'; a.style.width = '';
             console.log(a.offsetWidth);
             a.style.display = 'none';
             console.log(a.offsetWidth + ' ' + a.getBoundingClientRect().height);
             var d = document.createElement('div'); d.style.height = '25px'; document.body.insertBefore(d, a);
             a.style.display = 'block';
             console.log(a.getBoundingClientRect().top);",
        );
        assert_eq!(log, ["100", "300", "0 0", "25"]);
    }

    #[test]
    fn observers_hear_of_changes() {
        let mut scripts = Scripts::new(
            dom::parse("<style>body{margin:0}</style><div id=a style='width:100px;height:50px'></div><div style='height:1000px'></div><div id=far style='height:10px'></div>"),
            "https://example.com/",
        );
        scripts.set_style_sheets(&[], Env { width: 800.0, height: 600.0, dark: false });
        scripts.run_code(
            "var a = document.getElementById('a');
             new ResizeObserver(function (entries) { console.log('size ' + entries[0].contentRect.width + ' ' + entries[0].borderBoxSize[0].blockSize); }).observe(a);
             new IntersectionObserver(function (entries) { entries.forEach(function (e) { console.log('seen ' + e.target.id + ' ' + e.isIntersecting); }); }).observe(document.getElementById('far'));",
        );
        assert!(scripts.observe());
        scripts.run_code("a.style.width = '120px';");
        assert!(scripts.observe());
        assert!(!scripts.observe(), "nothing new");
        // Scrolled down to it, it's seen.
        let mut page = Page::default();
        scripts.sync_view(&mut page, Env { width: 800.0, height: 600.0, dark: false }, 600);
        assert!(scripts.observe());
        let log = scripts.page.borrow().console.clone();
        assert_eq!(log, ["size 100 50", "seen far false", "size 120 50", "seen far true"]);
    }

    #[test]
    fn scripts_scroll_the_page() {
        let mut scripts = Scripts::new(dom::parse("<style>body{margin:0}</style><div style='height:2000px'></div><p id=p style='margin:0'>here</p>"), "https://example.com/");
        scripts.set_style_sheets(&[], Env { width: 800.0, height: 600.0, dark: false });
        scripts.run_code("document.getElementById('p').scrollIntoView(); console.log(scrollY);");
        let mut page = Page::default();
        assert_eq!(scripts.sync_view(&mut page, Env { width: 800.0, height: 600.0, dark: false }, 0), Some(2000));
        scripts.run_code("window.scrollTo(0, 100); console.log(pageYOffset);");
        assert_eq!(scripts.page.borrow().console, ["2000", "100"]);
    }
}
