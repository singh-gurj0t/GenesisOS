//! Drawing a document: viewports (`viewBox`, `preserveAspectRatio`), groups,
//! `use` and `symbol`, the shapes, fill and stroke with colours and
//! gradients, group opacity, clip paths and masks.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::canvas::{self, Canvas, Gradient, Shape, Source, Spread, premultiply};
use crate::filter::{self, Pixels};
use crate::color::Color;
use crate::path::{Numbers, Path, Point, Transform, parse_path, parse_transform, point};
use crate::raster::{self, FillRule};
use crate::stroke::{self, Stroke};
use crate::style::{self, Length, Paint, Sheet, Style, Unit, parse_declarations, parse_length};
use crate::xml::{Document, Element};

/// How far curves may stray from their true shape, in pixels.
const TOLERANCE: f32 = 0.025;
/// How deep `use` may nest.
const MAX_DEPTH: usize = 24;
/// How deep elements may nest and still be drawn (each level takes stack).
const MAX_NESTING: usize = 100;

pub struct Svg {
    pub(crate) document: Document,
    sheet: Sheet,
    ids: BTreeMap<String, usize>,
    /// Decodes pictures in `<image>` elements (PNG, JPEG...).
    pub(crate) decoder: Option<fn(&[u8]) -> Option<crate::Picture>>,
    /// How deep inside other SVG pictures this one is drawn.
    pub(crate) depth: usize,
}

const SHAPES: [&str; 7] = ["path", "rect", "circle", "ellipse", "line", "polyline", "polygon"];

/// What 100% means: the viewport's width and height.
#[derive(Clone, Copy)]
struct State {
    transform: Transform,
    width: f32,
    height: f32,
}

impl State {
    fn diagonal(&self) -> f32 {
        crate::math::sqrt((self.width * self.width + self.height * self.height) / 2.0)
    }
}

type Bounds = (f32, f32, f32, f32);

fn union(a: Option<Bounds>, b: Option<Bounds>) -> Option<Bounds> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))),
        (a, None) => a,
        (None, b) => b,
    }
}

/// A viewBox: x, y, width, height.
fn view_box(element: &Element) -> Option<(f32, f32, f32, f32)> {
    let mut numbers = Numbers::new(element.attribute("viewBox")?);
    let v = (numbers.number()?, numbers.number()?, numbers.number()?, numbers.number()?);
    Some(v)
}

/// The transform from a viewBox into a viewport, by preserveAspectRatio.
fn fit(view: (f32, f32, f32, f32), aspect: Option<&str>, x: f32, y: f32, width: f32, height: f32) -> Transform {
    let (vx, vy, vw, vh) = view;
    let (sx, sy) = (width / vw, height / vh);
    let aspect = aspect.unwrap_or("xMidYMid meet").trim();
    let aspect = aspect.strip_prefix("defer").unwrap_or(aspect).trim();
    let mut words = aspect.split_whitespace();
    let align = words.next().unwrap_or("xMidYMid");
    if align == "none" {
        return Transform { a: sx, b: 0.0, c: 0.0, d: sy, e: x - vx * sx, f: y - vy * sy };
    }
    let slice = words.next() == Some("slice");
    let s = if slice { sx.max(sy) } else { sx.min(sy) };
    let position = |part: &str| {
        if part.contains("Min") {
            0.0
        } else if part.contains("Max") {
            1.0
        } else {
            0.5
        }
    };
    let (ax, ay) = if align.len() >= 8 { (position(&align[..4]), position(&align[4..])) } else { (0.5, 0.5) };
    Transform { a: s, b: 0.0, c: 0.0, d: s, e: x - vx * s + (width - vw * s) * ax, f: y - vy * s + (height - vh * s) * ay }
}

impl Svg {
    pub fn parse(data: &[u8]) -> Option<Svg> {
        let text = alloc::string::String::from_utf8_lossy(data);
        let document = crate::xml::parse(&text);
        if document.root()?.name != "svg" {
            return None;
        }
        let mut sheet = Sheet::default();
        let mut ids = BTreeMap::new();
        for (index, element) in document.elements.iter().enumerate() {
            if element.name == "style" && element.attribute("type").is_none_or(|t| t.trim().eq_ignore_ascii_case("text/css")) {
                sheet.add(&element.text());
            }
            if let Some(id) = element.attribute("id") {
                ids.entry(id.into()).or_insert(index);
            }
        }
        Some(Svg { document, sheet, ids, decoder: None, depth: 0 })
    }

    /// The root's width and height as given, in pixels (not percentages).
    fn given_size(&self) -> (Option<f32>, Option<f32>) {
        let root = &self.document.elements[0];
        let absolute = |name| parse_length(root.attribute(name)?).filter(|l| l.unit != Unit::Percent && l.value > 0.0).map(|l| l.resolve(0.0, 16.0));
        (absolute("width"), absolute("height"))
    }

    /// The size to draw it at when nothing else says: its width and height,
    /// or (as for an `<img>` in a browser) 300 by 150 fitted to its
    /// viewBox's shape.
    pub fn size(&self) -> (f32, f32) {
        let ratio = view_box(&self.document.elements[0]).filter(|v| v.2 > 0.0 && v.3 > 0.0).map(|v| v.2 / v.3);
        match (self.given_size(), ratio) {
            ((Some(w), Some(h)), _) => (w, h),
            ((Some(w), None), Some(r)) => (w, w / r),
            ((None, Some(h)), Some(r)) => (h * r, h),
            ((Some(w), None), None) => (w, 150.0),
            ((None, Some(h)), None) => (300.0, h),
            ((None, None), Some(r)) => {
                if r >= 2.0 {
                    (300.0, 300.0 / r)
                } else {
                    (150.0 * r, 150.0)
                }
            }
            ((None, None), None) => (300.0, 150.0),
        }
    }

    /// Draws it into a `width` by `height` canvas; `color` is what
    /// `currentColor` starts as.
    pub fn render(&self, width: usize, height: usize, color: Color) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        if width == 0 || height == 0 {
            return canvas;
        }
        let root = &self.document.elements[0];
        let (w, h) = (width as f32, height as f32);
        // Without a viewBox, the given size stands in for one, so the
        // picture scales to the size asked for.
        let view = view_box(root).or_else(|| match self.given_size() {
            (Some(gw), Some(gh)) => Some((0.0, 0.0, gw, gh)),
            _ => None,
        });
        let (transform, vw, vh) = match view {
            Some(v) if v.2 > 0.0 && v.3 > 0.0 => (fit(v, root.attribute("preserveAspectRatio"), 0.0, 0.0, w, h), v.2, v.3),
            Some(_) => return canvas,
            None => (Transform::IDENTITY, w, h),
        };
        let mut renderer = Renderer { svg: self, width, height, active: Vec::new(), nesting: 0, pictures: BTreeMap::new() };
        let state = State { transform, width: vw, height: vh };
        let style = renderer.style(0, &Style::initial(color));
        let state = State { transform: state.transform.pre(&root.attribute("transform").map(parse_transform).unwrap_or_default()), ..state };
        if style.display {
            renderer.with_effects(0, &style, &state, &mut canvas, |r, canvas| r.children(0, &style, &state, canvas));
        }
        canvas
    }
}

struct Renderer<'a> {
    svg: &'a Svg,
    width: usize,
    height: usize,
    /// Elements being drawn through `use`, to stop loops.
    active: Vec<usize>,
    /// How deep the drawing is.
    nesting: usize,
    /// Pictures from `<image>` elements, decoded and premultiplied.
    pictures: BTreeMap<usize, Option<(Vec<u32>, usize, usize)>>,
}

impl<'a> Renderer<'a> {
    fn element(&self, index: usize) -> &'a Element {
        &self.svg.document.elements[index]
    }

    /// An element's style, cascaded and inherited from `parent`.
    fn style(&self, index: usize, parent: &Style) -> Style {
        let element = self.element(index);
        let mut style = parent.inherit();
        for (name, value) in &element.attributes {
            if style::PROPERTIES.contains(&name.as_str()) {
                style.apply(name, value, parent);
            }
        }
        let rules = if self.svg.sheet.is_empty() { Vec::new() } else { self.svg.sheet.matching(&self.svg.document, index) };
        let inline = element.attribute("style").map(parse_declarations).unwrap_or_default();
        // Custom properties first, so that any declaration can use them.
        for custom in [true, false] {
            for important in [false, true] {
                for (_, _, (name, value, i)) in &rules {
                    if *i == important && name.starts_with("--") == custom {
                        style.apply(name, value, parent);
                    }
                }
                for (name, value, i) in &inline {
                    if *i == important && name.starts_with("--") == custom {
                        style.apply(name, value, parent);
                    }
                }
            }
        }
        style
    }

    /// The style of any element, inherited down from the root.
    fn computed_style(&self, index: usize) -> Style {
        let mut chain = vec![index];
        while let Some(parent) = self.element(*chain.last().unwrap()).parent {
            chain.push(parent);
        }
        let mut style = Style::initial(Color::BLACK);
        for &i in chain.iter().rev() {
            style = self.style(i, &style);
        }
        style
    }

    fn length(&self, element: &Element, name: &str, reference: f32, style: &Style, default: f32) -> f32 {
        element.attribute(name).and_then(parse_length).map_or(default, |l| l.resolve(reference, style.font_size))
    }

    fn lookup(&self, reference: &str) -> Option<usize> {
        let id = reference.trim().strip_prefix('#')?;
        self.svg.ids.get(id).copied()
    }

    fn children(&mut self, index: usize, style: &Style, state: &State, canvas: &mut Canvas) {
        if self.nesting >= MAX_NESTING {
            return;
        }
        self.nesting += 1;
        let children: Vec<usize> = self.svg.document.children(index).collect();
        for child in children {
            self.draw(child, style, state, canvas);
        }
        self.nesting -= 1;
    }

    /// Draws with group opacity, a clip path and a mask, through a layer
    /// when it needs one.
    fn with_effects(&mut self, index: usize, style: &Style, state: &State, canvas: &mut Canvas, draw: impl FnOnce(&mut Self, &mut Canvas)) {
        self.with_effects_clipped(index, style, state, canvas, None, draw)
    }

    /// The same, clipped to `viewport` too (coverage over the canvas).
    fn with_effects_clipped(&mut self, index: usize, style: &Style, state: &State, canvas: &mut Canvas, viewport: Option<Vec<u8>>, draw: impl FnOnce(&mut Self, &mut Canvas)) {
        let mut clip = style.clip_path.as_ref().and_then(|id| self.clip(id, index, state, 0));
        if let Some(viewport) = viewport {
            match &mut clip {
                Some(clip) => canvas::intersect(clip, &viewport),
                None => clip = Some(viewport),
            }
        }
        let mask = style.mask.as_ref().and_then(|id| self.mask(id, index, state));
        // A filter that isn't there is ignored.
        let filter = style.filter.as_ref().and_then(|id| self.svg.ids.get(id.as_str()).copied()).filter(|&f| self.element(f).name == "filter");
        if style.opacity >= 1.0 && clip.is_none() && mask.is_none() && filter.is_none() {
            draw(self, canvas);
            return;
        }
        if style.opacity <= 0.0 {
            return;
        }
        let mut layer = Canvas::new(canvas.width, canvas.height);
        draw(self, &mut layer);
        let opacity = (style.opacity * 255.0 + 0.5) as u32;
        // The filter first, then clip, mask and opacity.
        match filter {
            Some(filter) => {
                if let Some((pixels, x0, y0)) = self.apply_filter(filter, index, state, &layer) {
                    canvas.draw_region(&pixels.data, pixels.width, x0, y0, opacity, clip.as_deref(), mask.as_deref());
                }
            }
            None => canvas.draw(&layer, opacity, clip.as_deref(), mask.as_deref()),
        }
    }

    fn draw(&mut self, index: usize, parent: &Style, state: &State, canvas: &mut Canvas) {
        let element = self.element(index);
        let name = element.name.as_str();
        let renderable = matches!(name, "svg" | "g" | "a" | "switch" | "use" | "image") || SHAPES.contains(&name);
        if !renderable {
            return;
        }
        let style = self.style(index, parent);
        if !style.display {
            return;
        }
        let local = element.attribute("transform").map(parse_transform).unwrap_or_default();
        let mut state = State { transform: state.transform.pre(&local), ..*state };
        match name {
            "svg" => {
                let x = self.length(element, "x", state.width, &style, 0.0);
                let y = self.length(element, "y", state.height, &style, 0.0);
                let width = self.length(element, "width", state.width, &style, state.width);
                let height = self.length(element, "height", state.height, &style, state.height);
                if width <= 0.0 || height <= 0.0 {
                    return;
                }
                let outer = state.transform;
                match view_box(element) {
                    Some(v) if v.2 > 0.0 && v.3 > 0.0 => {
                        state.transform = state.transform.pre(&fit(v, element.attribute("preserveAspectRatio"), x, y, width, height));
                        (state.width, state.height) = (v.2, v.3);
                    }
                    Some(_) => return,
                    None => {
                        state.transform = state.transform.pre(&Transform::translate(x, y));
                        (state.width, state.height) = (width, height);
                    }
                }
                let viewport = self.viewport_clip(&outer, (x, y, width, height), index, index, &state);
                self.with_effects_clipped(index, &style, &state, canvas, viewport, |r, canvas| r.children(index, &style, &state, canvas));
            }
            "g" | "a" => self.with_effects(index, &style, &state, canvas, |r, canvas| r.children(index, &style, &state, canvas)),
            "switch" => {
                // The first child that may be drawn (conditions aren't
                // checked).
                let first = self.svg.document.children(index).find(|&c| {
                    let e = self.element(c);
                    e.attribute("systemLanguage").is_none_or(|l| l.split(',').any(|l| l.trim().starts_with("en"))) && e.attribute("requiredExtensions").is_none()
                });
                if let Some(child) = first {
                    self.with_effects(index, &style, &state, canvas, |r, canvas| r.draw(child, &style, &state, canvas));
                }
            }
            "use" => self.draw_use(index, &style, &state, canvas),
            "image" => self.draw_image(index, &style, &state, canvas),
            _ => self.draw_shape(index, &style, &state, canvas),
        }
    }

    fn draw_use(&mut self, index: usize, style: &Style, state: &State, canvas: &mut Canvas) {
        let element = self.element(index);
        let Some(target) = element.attribute("href").and_then(|h| self.lookup(h)) else { return };
        // No loops: not itself, an ancestor, or something already being drawn.
        let mut ancestor = Some(index);
        while let Some(a) = ancestor {
            if a == target {
                return;
            }
            ancestor = self.element(a).parent;
        }
        if self.active.contains(&target) || self.active.len() >= MAX_DEPTH {
            return;
        }
        let x = self.length(element, "x", state.width, style, 0.0);
        let y = self.length(element, "y", state.height, style, 0.0);
        let state = State { transform: state.transform.pre(&Transform::translate(x, y)), ..*state };
        let target_element = self.element(target);
        self.active.push(target);
        match target_element.name.as_str() {
            "symbol" | "svg" => {
                // A new viewport, its size from the use (or the symbol).
                let size = |name: &str, reference: f32| {
                    element
                        .attribute(name)
                        .or_else(|| target_element.attribute(name))
                        .and_then(parse_length)
                        .map_or(reference, |l| l.resolve(reference, style.font_size))
                };
                let (width, height) = (size("width", state.width), size("height", state.height));
                let target_style = self.style(target, style);
                if width > 0.0 && height > 0.0 && target_style.display {
                    let mut inner = state;
                    if target_element.name == "svg" {
                        let tx = self.length(target_element, "x", state.width, style, 0.0);
                        let ty = self.length(target_element, "y", state.height, style, 0.0);
                        inner.transform = inner.transform.pre(&Transform::translate(tx, ty));
                    }
                    match view_box(target_element) {
                        Some(v) if v.2 > 0.0 && v.3 > 0.0 => {
                            inner.transform = inner.transform.pre(&fit(v, target_element.attribute("preserveAspectRatio"), 0.0, 0.0, width, height));
                            (inner.width, inner.height) = (v.2, v.3);
                        }
                        Some(_) => {}
                        None => (inner.width, inner.height) = (width, height),
                    }
                    if let Some(t) = target_element.attribute("transform").filter(|_| target_element.name == "symbol") {
                        inner.transform = inner.transform.pre(&parse_transform(t));
                    }
                    let viewport = self.viewport_clip(&state.transform, (0.0, 0.0, width, height), target, target, &inner);
                    self.with_effects(index, style, &state, canvas, |r, canvas| {
                        r.with_effects_clipped(target, &target_style, &inner, canvas, viewport, |r, canvas| r.children(target, &target_style, &inner, canvas))
                    });
                }
            }
            _ => self.with_effects(index, style, &state, canvas, |r, canvas| r.draw(target, style, &state, canvas)),
        }
        self.active.pop();
    }

    /// The clip for a nested viewport (`rect` in the space `outer`), unless
    /// its overflow is visible or what's in it (`content`, drawn with
    /// `inner`) stays inside anyway.
    fn viewport_clip(&mut self, outer: &Transform, rect: (f32, f32, f32, f32), element: usize, content: usize, inner: &State) -> Option<Vec<u8>> {
        let e = self.element(element);
        let overflow = e.attribute("overflow").map(str::trim).map(str::to_ascii_lowercase).or_else(|| {
            e.attribute("style").and_then(|s| parse_declarations(s).into_iter().find(|(n, _, _)| n == "overflow").map(|(_, v, _)| v.to_ascii_lowercase()))
        });
        if matches!(overflow.as_deref(), Some("visible" | "auto")) {
            return None;
        }
        let (x, y, w, h) = rect;
        let corners = |t: &Transform, (l, top, r, b): Bounds| [point(l, top), point(r, top), point(r, b), point(l, b)].map(|p| t.apply(p));
        let device_box = |points: [Point; 4]| points.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |(l, t, r, b), p| (l.min(p.x), t.min(p.y), r.max(p.x), b.max(p.y)));
        let area = corners(outer, (x, y, x + w, y + h));
        let axis_aligned = outer.b == 0.0 && outer.c == 0.0;
        if axis_aligned {
            let (l, t, r, b) = device_box(area);
            match self.bounds(content, inner, 0) {
                None => return None,
                Some(content_box) => {
                    // Strokes reach a little past the shapes' own boxes.
                    let (cl, ct, cr, cb) = device_box(corners(&inner.transform, content_box));
                    let margin = 2.0 + 0.5 * inner.transform.scale_factor() * 8.0;
                    if cl - margin >= l && ct - margin >= t && cr + margin <= r && cb + margin <= b {
                        return None;
                    }
                }
            }
        }
        let mask = raster::fill(&[area.to_vec()], FillRule::NonZero, self.width, self.height);
        let mut coverage = vec![0u8; self.width * self.height];
        if let Some(mask) = mask {
            canvas::add_mask(&mut coverage, self.width, &mask);
        }
        Some(coverage)
    }

    /// A shape's outline, in its user space.
    fn shape_path(&self, index: usize, style: &Style, state: &State) -> Option<Path> {
        let element = self.element(index);
        let (w, h, diagonal) = (state.width, state.height, state.diagonal());
        let length = |name: &str, reference: f32| self.length(element, name, reference, style, 0.0);
        let mut path = Path::default();
        match element.name.as_str() {
            "path" => path = parse_path(element.attribute("d")?),
            "rect" => {
                let (x, y, width, height) = (length("x", w), length("y", h), length("width", w), length("height", h));
                if width <= 0.0 || height <= 0.0 {
                    return None;
                }
                let radius = |name: &str, reference: f32| element.attribute(name).and_then(parse_length).filter(|l| l.value >= 0.0).map(|l| l.resolve(reference, style.font_size));
                let (rx, ry) = match (radius("rx", w), radius("ry", h)) {
                    (Some(rx), Some(ry)) => (rx, ry),
                    (Some(r), None) | (None, Some(r)) => (r, r),
                    (None, None) => (0.0, 0.0),
                };
                path.rect(x, y, width, height, rx.min(width / 2.0), ry.min(height / 2.0));
            }
            "circle" => {
                let r = length("r", diagonal);
                if r <= 0.0 {
                    return None;
                }
                path.ellipse(length("cx", w), length("cy", h), r, r);
            }
            "ellipse" => {
                let radius = |name: &str, reference: f32| element.attribute(name).and_then(parse_length).map(|l| l.resolve(reference, style.font_size));
                let (rx, ry) = match (radius("rx", w), radius("ry", h)) {
                    (Some(rx), Some(ry)) => (rx, ry),
                    (Some(r), None) | (None, Some(r)) => (r, r),
                    (None, None) => return None,
                };
                if rx <= 0.0 || ry <= 0.0 {
                    return None;
                }
                path.ellipse(length("cx", w), length("cy", h), rx, ry);
            }
            "line" => {
                path.move_to(point(length("x1", w), length("y1", h)));
                path.line_to(point(length("x2", w), length("y2", h)));
            }
            "polyline" | "polygon" => {
                let mut numbers = Numbers::new(element.attribute("points")?);
                let mut first = true;
                while let (Some(x), Some(y)) = (numbers.number(), numbers.number()) {
                    if first {
                        path.move_to(point(x, y));
                        first = false;
                    } else {
                        path.line_to(point(x, y));
                    }
                }
                if first {
                    return None;
                }
                if element.name == "polygon" {
                    path.close();
                }
            }
            _ => return None,
        }
        (!path.segments.is_empty()).then_some(path)
    }

    fn draw_shape(&mut self, index: usize, style: &Style, state: &State, canvas: &mut Canvas) {
        if !style.visible {
            return;
        }
        let Some(path) = self.shape_path(index, style, state) else { return };
        let fills = style.fill != Paint::None && !matches!(self.element(index).name.as_str(), "line");
        let strokes = style.stroke != Paint::None;
        // Opacity on a shape that's both filled and stroked applies to the
        // two together; otherwise it can go straight into the paint.
        let layered = style.opacity < 1.0 && fills && strokes || style.filter.is_some();
        let opacity = if layered { 1.0 } else { style.opacity };
        let mut layered_style = style.clone();
        if !layered {
            layered_style.opacity = 1.0;
        }
        let clip_path = if layered { None } else { layered_style.clip_path.take() };
        let clip = clip_path.as_ref().and_then(|id| self.clip(id, index, state, 0));
        // The box only matters for gradients.
        let needs_box = matches!(style.fill, Paint::Server(..)) || matches!(style.stroke, Paint::Server(..));
        let bounds = if needs_box { path.bounds() } else { None };
        self.with_effects(index, &layered_style, state, canvas, |r, canvas| {
            let paint_fill = |r: &mut Renderer, canvas: &mut Canvas| {
                if fills {
                    let device = path.transformed(&state.transform);
                    let polygons: Vec<Vec<Point>> = device.flatten(TOLERANCE).into_iter().map(|(p, _)| p).collect();
                    if let Some(mask) = raster::fill(&polygons, style.fill_rule, r.width, r.height) {
                        r.paint(&style.fill, style, bounds, state, style.fill_opacity * opacity, canvas, &mask, clip.as_deref());
                    }
                }
            };
            let paint_stroke = |r: &mut Renderer, canvas: &mut Canvas| {
                if strokes {
                    if let Some(mask) = r.stroke_mask(&path, style, state) {
                        r.paint(&style.stroke, style, bounds, state, style.stroke_opacity * opacity, canvas, &mask, clip.as_deref());
                    }
                }
            };
            if style.stroke_first {
                paint_stroke(r, canvas);
                paint_fill(r, canvas);
            } else {
                paint_fill(r, canvas);
                paint_stroke(r, canvas);
            }
        });
    }

    /// The coverage of a path's stroke.
    fn stroke_mask(&self, path: &Path, style: &Style, state: &State) -> Option<raster::Mask> {
        let diagonal = state.diagonal();
        let width = style.stroke_width.resolve(diagonal, style.font_size);
        if !(width > 0.0) {
            return None;
        }
        let dashes = style.dashes.as_ref().and_then(|list| {
            let mut values: Vec<f32> = list.iter().map(|l| l.resolve(diagonal, style.font_size)).collect();
            if values.iter().any(|&v| v < 0.0) || values.iter().sum::<f32>() <= 0.0 {
                return None;
            }
            if values.len() % 2 == 1 {
                values.extend_from_within(..);
            }
            Some((values, style.dash_offset.resolve(diagonal, style.font_size)))
        });
        let stroke = Stroke { width, cap: style.line_cap, join: style.line_join, miter_limit: style.miter_limit, dashes };
        let outline: Vec<Vec<Point>> = if style.non_scaling_stroke {
            let device = path.transformed(&state.transform);
            stroke::stroke(&device.flatten(TOLERANCE), &stroke, TOLERANCE)
        } else {
            let scale = state.transform.scale_factor().max(1e-6);
            let tolerance = TOLERANCE / scale;
            let mut outline = stroke::stroke(&path.flatten(tolerance), &stroke, tolerance);
            for polygon in &mut outline {
                for p in polygon.iter_mut() {
                    *p = state.transform.apply(*p);
                }
            }
            outline
        };
        raster::fill(&outline, FillRule::NonZero, self.width, self.height)
    }

    /// Paints `mask` with a paint (a colour, or a gradient fitted to
    /// `bounds`, the shape's box in its user space).
    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, paint: &Paint, style: &Style, bounds: Option<Bounds>, state: &State, opacity: f32, canvas: &mut Canvas, mask: &raster::Mask, clip: Option<&[u8]>) {
        match paint {
            Paint::None => {}
            Paint::Color(color) => canvas.fill(mask, &Source::Solid(premultiply(*color, opacity)), 255, clip),
            Paint::CurrentColor => canvas.fill(mask, &Source::Solid(premultiply(style.color, opacity)), 255, clip),
            Paint::Server(id, fallback) => match self.svg.ids.get(id.as_str()).copied() {
                Some(server) if matches!(self.element(server).name.as_str(), "linearGradient" | "radialGradient") => {
                    match self.gradient(server, bounds, state, opacity) {
                        Some(Ok(gradient)) => canvas.fill(mask, &Source::Gradient(&gradient), 255, clip),
                        Some(Err(color)) => canvas.fill(mask, &Source::Solid(color), 255, clip),
                        None => {}
                    }
                }
                Some(server) if self.element(server).name == "pattern" => {
                    if let Some(sampler) = self.pattern(server, bounds, state) {
                        canvas.fill(mask, &Source::Picture(&sampler), (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32, clip);
                    }
                }
                _ => {
                    let fallback = (**fallback).clone();
                    if !matches!(fallback, Paint::Server(..)) {
                        self.paint(&fallback, style, bounds, state, opacity, canvas, mask, clip);
                    }
                }
            },
        }
    }

    /// A gradient attribute, from the gradient or those it refers to.
    fn gradient_attribute(&self, chain: &[usize], name: &str) -> Option<&'a str> {
        chain.iter().find_map(|&i| self.element(i).attribute(name))
    }

    /// A gradient (or, for one that's a single colour, that colour); `None`
    /// paints nothing.
    fn gradient(&self, index: usize, bounds: Option<Bounds>, state: &State, opacity: f32) -> Option<Result<Gradient, u32>> {
        // Follow hrefs to gradients this one borrows from.
        let mut chain = vec![index];
        while chain.len() < 16 {
            let last = self.element(*chain.last().unwrap());
            match last.attribute("href").and_then(|h| self.lookup(h)) {
                Some(next) if !chain.contains(&next) && self.element(next).name.ends_with("Gradient") => chain.push(next),
                _ => break,
            }
        }
        let kind = self.element(index).name.as_str();
        // The stops: of the first in the chain that has any.
        let stop_owner = chain.iter().copied().find(|&i| self.svg.document.children(i).any(|c| self.element(c).name == "stop"))?;
        let owner_style = self.computed_style(stop_owner);
        let mut stops: Vec<(f32, Color, f32)> = Vec::new();
        for child in self.svg.document.children(stop_owner) {
            if self.element(child).name != "stop" {
                continue;
            }
            let stop_style = self.style(child, &owner_style);
            let offset = self.element(child).attribute("offset").and_then(|o| {
                let o = o.trim();
                match o.strip_suffix('%') {
                    Some(p) => p.trim().parse::<f32>().ok().map(|p| p / 100.0),
                    None => o.parse::<f32>().ok(),
                }
            });
            let offset = offset.unwrap_or(0.0).clamp(0.0, 1.0).max(stops.last().map_or(0.0, |s| s.0));
            stops.push((offset, stop_style.stop_color.unwrap_or(stop_style.color), stop_style.stop_opacity * opacity));
        }
        if stops.is_empty() {
            return None;
        }
        if stops.len() == 1 {
            return Some(Err(premultiply(stops[0].1, stops[0].2)));
        }
        let bounding = self.gradient_attribute(&chain, "gradientUnits").is_none_or(|u| u.trim() != "userSpaceOnUse");
        let mut space = state.transform;
        if bounding {
            let (l, t, r, b) = bounds?;
            if r - l <= 0.0 || b - t <= 0.0 {
                return None;
            }
            space = space.pre(&Transform { a: r - l, b: 0.0, c: 0.0, d: b - t, e: l, f: t });
        }
        if let Some(t) = self.gradient_attribute(&chain, "gradientTransform") {
            space = space.pre(&parse_transform(t));
        }
        let inverse = space.invert()?;
        let value = |name: &str, default: f32, reference: f32| -> f32 {
            match self.gradient_attribute(&chain, name).and_then(parse_length) {
                Some(Length { value, unit: Unit::Percent }) => value / 100.0 * if bounding { 1.0 } else { reference },
                Some(l) => l.resolve(reference, 16.0),
                None => default * if bounding { 1.0 } else { reference },
            }
        };
        let spread = match self.gradient_attribute(&chain, "spreadMethod").map(str::trim) {
            Some("reflect") => Spread::Reflect,
            Some("repeat") => Spread::Repeat,
            _ => Spread::Pad,
        };
        let (w, h, diagonal) = (state.width, state.height, state.diagonal());
        let last = stops[stops.len() - 1];
        let shape = if kind == "linearGradient" {
            let start = point(value("x1", 0.0, w), value("y1", 0.0, h));
            let end = point(value("x2", 1.0, w), value("y2", 0.0, h));
            let d = end - start;
            let squared = d.dot(d);
            if squared == 0.0 {
                return Some(Err(premultiply(last.1, last.2)));
            }
            Shape::Linear { start, direction: d * (1.0 / squared) }
        } else {
            let center = point(value("cx", 0.5, w), value("cy", 0.5, h));
            let radius = value("r", 0.5, diagonal);
            let focus = point(
                self.gradient_attribute(&chain, "fx").map_or(center.x, |_| value("fx", 0.5, w)),
                self.gradient_attribute(&chain, "fy").map_or(center.y, |_| value("fy", 0.5, h)),
            );
            let focal_radius = value("fr", 0.0, diagonal);
            if radius <= 0.0 {
                return Some(Err(premultiply(last.1, last.2)));
            }
            Shape::Radial { center, radius, focus, focal_radius }
        };
        Some(Ok(Gradient::new(&stops, spread, shape, inverse)))
    }

    /// An element's box in its user space (for objectBoundingBox units).
    fn bounds(&self, index: usize, state: &State, depth: usize) -> Option<Bounds> {
        if depth > MAX_DEPTH {
            return None;
        }
        let element = self.element(index);
        let style = self.computed_style(index);
        if SHAPES.contains(&element.name.as_str()) {
            return self.shape_path(index, &style, state)?.bounds();
        }
        if element.name == "image" {
            let own = if element.attribute("width").is_some() && element.attribute("height").is_some() {
                None
            } else {
                self.image_source(element).map(|(_, w, h)| (w, h))
            };
            let (x, y, w, h) = self.image_rect(element, &style, state, own)?;
            return Some((x, y, x + w, y + h));
        }
        let children: Vec<(usize, Transform)> = match element.name.as_str() {
            "use" => {
                let target = element.attribute("href").and_then(|h| self.lookup(h))?;
                let x = self.length(element, "x", state.width, &style, 0.0);
                let y = self.length(element, "y", state.height, &style, 0.0);
                vec![(target, Transform::translate(x, y))]
            }
            "g" | "a" | "svg" | "symbol" | "switch" => self.svg.document.children(index).map(|c| (c, Transform::IDENTITY)).collect(),
            _ => return None,
        };
        let mut total = None;
        for (child, extra) in children {
            let local = self.element(child).attribute("transform").map(parse_transform).unwrap_or_default();
            let t = extra.pre(&local);
            if let Some((l, top, r, b)) = self.bounds(child, state, depth + 1) {
                let corners = [point(l, top), point(r, top), point(r, b), point(l, b)].map(|p| t.apply(p));
                let b = corners.iter().fold(None, |acc: Option<Bounds>, p| union(acc, Some((p.x, p.y, p.x, p.y))));
                total = union(total, b);
            }
        }
        total
    }

    /// The picture an `<image>` holds, premultiplied (raster pictures are
    /// decoded once and kept): pixels, width, height.
    fn raster_picture(&mut self, index: usize, bytes: &[u8]) -> Option<(Vec<u32>, usize, usize)> {
        if let Some(found) = self.pictures.get(&index) {
            return found.clone();
        }
        let picture = self.svg.decoder.and_then(|decode| decode(bytes)).filter(|p| p.width > 0 && p.height > 0 && p.pixels.len() == p.width * p.height);
        let result = picture.map(|p| {
            let pixels = p
                .pixels
                .iter()
                .map(|&c| {
                    let a = c >> 24;
                    a << 24 | canvas::mul255(c >> 16 & 255, a) << 16 | canvas::mul255(c >> 8 & 255, a) << 8 | canvas::mul255(c & 255, a)
                })
                .collect();
            (pixels, p.width, p.height)
        });
        self.pictures.insert(index, result.clone());
        result
    }

    /// An `<image>`'s bytes and its own size, without drawing it.
    fn image_source(&self, element: &Element) -> Option<(Vec<u8>, f32, f32)> {
        let bytes = crate::uri::data(element.attribute("href")?)?;
        if crate::is_svg(&bytes) {
            let nested = Svg::parse(&bytes)?;
            let (w, h) = nested.size();
            return Some((bytes, w, h));
        }
        let picture = self.svg.decoder.and_then(|decode| decode(&bytes))?;
        Some((bytes, picture.width as f32, picture.height as f32))
    }

    /// An `<image>`'s rectangle (x, y, width, height), its width and height
    /// from the picture where not given.
    fn image_rect(&self, element: &Element, style: &Style, state: &State, own: Option<(f32, f32)>) -> Option<(f32, f32, f32, f32)> {
        let x = self.length(element, "x", state.width, style, 0.0);
        let y = self.length(element, "y", state.height, style, 0.0);
        let given = |name: &str, reference: f32| element.attribute(name).filter(|v| v.trim() != "auto").and_then(parse_length).map(|l| l.resolve(reference, style.font_size));
        let (w, h) = match (given("width", state.width), given("height", state.height), own) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some((ow, oh))) if ow > 0.0 => (w, w * oh / ow),
            (None, Some(h), Some((ow, oh))) if oh > 0.0 => (h * ow / oh, h),
            (None, None, Some(own)) => own,
            _ => return None,
        };
        (w > 0.0 && h > 0.0).then_some((x, y, w, h))
    }

    fn draw_image(&mut self, index: usize, style: &Style, state: &State, canvas: &mut Canvas) {
        if !style.visible {
            return;
        }
        let element = self.element(index);
        let Some((bytes, own_w, own_h)) = self.image_source(element) else { return };
        let Some((x, y, w, h)) = self.image_rect(element, style, state, Some((own_w, own_h))) else { return };
        if !(own_w > 0.0 && own_h > 0.0) {
            return;
        }
        let aspect = element.attribute("preserveAspectRatio");
        let fitted = fit((0.0, 0.0, own_w, own_h), aspect, x, y, w, h);
        let to_canvas = state.transform.pre(&fitted);
        // Pixels, and how they map onto the picture's own size.
        let (pixels, pw, ph) = if crate::is_svg(&bytes) {
            if self.svg.depth >= 3 {
                return;
            }
            let Some(mut nested) = Svg::parse(&bytes) else { return };
            nested.decoder = self.svg.decoder;
            nested.depth = self.svg.depth + 1;
            // Drawn at the size it has on the canvas.
            let dw = (crate::math::ceil(own_w * crate::math::hypot(to_canvas.a, to_canvas.b)) as usize).clamp(1, 4096);
            let dh = (crate::math::ceil(own_h * crate::math::hypot(to_canvas.c, to_canvas.d)) as usize).clamp(1, 4096);
            let drawn = nested.render(dw, dh, style.color);
            (drawn.pixels, dw, dh)
        } else {
            match self.raster_picture(index, &bytes) {
                Some(p) => p,
                None => return,
            }
        };
        let to_canvas = to_canvas.pre(&Transform::scale(own_w / pw as f32, own_h / ph as f32));
        let Some(mut sampler) = canvas::Sampler::new(pixels, pw, ph, to_canvas, false, style.smooth_images) else { return };
        let outline = |t: &Transform, (x, y, w, h): (f32, f32, f32, f32)| vec![[point(x, y), point(x + w, y), point(x + w, y + h), point(x, y + h)].map(|p| t.apply(p)).to_vec()];
        let Some(mask) = raster::fill(&outline(&to_canvas, (0.0, 0.0, pw as f32, ph as f32)), FillRule::NonZero, self.width, self.height) else { return };
        // With "slice", the viewport crops it.
        let sliced = aspect.is_some_and(|a| a.contains("slice"));
        if sliced {
            let corners = [point(x, y), point(x + w, y + h)].map(|p| state.transform.apply(p));
            sampler.crop(corners[0].x.min(corners[1].x), corners[0].y.min(corners[1].y), corners[0].x.max(corners[1].x), corners[0].y.max(corners[1].y));
        }
        let crop = sliced.then(|| {
            let mut coverage = vec![0u8; self.width * self.height];
            if let Some(m) = raster::fill(&outline(&state.transform, (x, y, w, h)), FillRule::NonZero, self.width, self.height) {
                canvas::add_mask(&mut coverage, self.width, &m);
            }
            coverage
        });
        self.with_effects(index, style, state, canvas, |_, canvas| canvas.fill(&mask, &Source::Picture(&sampler), 255, crop.as_deref()));
    }

    /// A pattern's tile, ready to paint with, for a shape whose box is
    /// `bounds`.
    fn pattern(&mut self, index: usize, bounds: Option<Bounds>, state: &State) -> Option<canvas::Sampler> {
        if self.active.contains(&index) || self.active.len() >= MAX_DEPTH {
            return None;
        }
        let mut chain = vec![index];
        while chain.len() < 16 {
            match self.element(*chain.last().unwrap()).attribute("href").and_then(|h| self.lookup(h)) {
                Some(next) if !chain.contains(&next) && self.element(next).name == "pattern" => chain.push(next),
                _ => break,
            }
        }
        let attribute = |name: &str| chain.iter().find_map(|&i| self.element(i).attribute(name));
        let owner = chain.iter().copied().find(|&i| self.svg.document.children(i).next().is_some())?;
        let units_box = attribute("patternUnits").is_none_or(|u| u.trim() != "userSpaceOnUse");
        let content_box = attribute("patternContentUnits").is_some_and(|u| u.trim() == "objectBoundingBox");
        let (bl, bt, br, bb) = bounds.unwrap_or((0.0, 0.0, 0.0, 0.0));
        let (bw, bh) = (br - bl, bb - bt);
        if (units_box || content_box) && (bw <= 0.0 || bh <= 0.0) {
            return None;
        }
        let value = |name: &str, reference: f32| match attribute(name).and_then(parse_length) {
            Some(Length { value, unit: Unit::Percent }) => value / 100.0 * if units_box { 1.0 } else { reference },
            Some(l) => l.resolve(reference, 16.0),
            None => 0.0,
        };
        let (x, y, w, h) = if units_box {
            (bl + value("x", 1.0) * bw, bt + value("y", 1.0) * bh, value("width", 1.0) * bw, value("height", 1.0) * bh)
        } else {
            (value("x", state.width), value("y", state.height), value("width", state.width), value("height", state.height))
        };
        if !(w > 0.0 && h > 0.0) {
            return None;
        }
        let space = state.transform.pre(&attribute("patternTransform").map(parse_transform).unwrap_or_default());
        // The contents' coordinates within the tile.
        let view = attribute("viewBox").and_then(|v| {
            let mut n = Numbers::new(v);
            Some((n.number()?, n.number()?, n.number()?, n.number()?))
        });
        let (content, inner_w, inner_h) = match view {
            Some(v) if v.2 > 0.0 && v.3 > 0.0 => (fit(v, attribute("preserveAspectRatio"), 0.0, 0.0, w, h), v.2, v.3),
            Some(_) => return None,
            None if content_box => (Transform::scale(bw, bh), state.width, state.height),
            None => (Transform::IDENTITY, state.width, state.height),
        };
        // The tile, in pixels the size it has on the canvas.
        let tw = (crate::math::ceil(w * crate::math::hypot(space.a, space.b)) as usize).clamp(1, 2048);
        let th = (crate::math::ceil(h * crate::math::hypot(space.c, space.d)) as usize).clamp(1, 2048);
        if tw * th > 1 << 22 {
            return None;
        }
        let mut tile = Canvas::new(tw, th);
        let tile_state = State { transform: Transform::scale(tw as f32 / w, th as f32 / h).pre(&content), width: inner_w, height: inner_h };
        let owner_style = self.computed_style(owner);
        let (saved_w, saved_h) = (self.width, self.height);
        (self.width, self.height) = (tw, th);
        self.active.push(index);
        self.children(owner, &owner_style, &tile_state, &mut tile);
        self.active.pop();
        (self.width, self.height) = (saved_w, saved_h);
        let to_canvas = space.pre(&Transform::translate(x, y)).pre(&Transform::scale(w / tw as f32, h / th as f32));
        canvas::Sampler::new(tile.pixels, tw, th, to_canvas, true, true)
    }

    /// A filter's result for element `target` drawn into `source`: the
    /// pixels over the filter region (sRGB), and where that region starts.
    /// `None` draws nothing.
    fn apply_filter(&mut self, filter_index: usize, target: usize, state: &State, source: &Canvas) -> Option<(Pixels, usize, usize)> {
        let (width, height) = (self.width, self.height);
        let element = self.element(filter_index);
        let filter_style = self.computed_style(filter_index);
        let units_box = element.attribute("filterUnits").is_none_or(|u| u.trim() != "userSpaceOnUse");
        let primitive_box = element.attribute("primitiveUnits").is_some_and(|u| u.trim() == "objectBoundingBox");
        let bounds = self.bounds(target, state, 0);
        let (bl, bt, br, bb) = bounds.unwrap_or((0.0, 0.0, 0.0, 0.0));
        let (bw, bh) = (br - bl, bb - bt);
        if (units_box || primitive_box) && (bw <= 0.0 || bh <= 0.0) {
            return None;
        }
        let font_size = filter_style.font_size;
        // A length in the filter's or a primitive's units: in a box's
        // units 1 is `size` from `origin`; otherwise 100% is `reference`.
        let length = |e: &Element, name: &str, fallback: f32, in_box: bool, origin: f32, size: f32, reference: f32| -> f32 {
            match e.attribute(name).and_then(parse_length) {
                Some(Length { value, unit: Unit::Percent }) if in_box => origin + value / 100.0 * size,
                Some(l) if in_box => origin + l.value * size,
                Some(l) => l.resolve(reference, font_size),
                None => fallback,
            }
        };
        let (fx, fy, fw, fh) = if units_box {
            (
                length(element, "x", bl - 0.1 * bw, true, bl, bw, 0.0),
                length(element, "y", bt - 0.1 * bh, true, bt, bh, 0.0),
                length(element, "width", 1.2 * bw, true, 0.0, bw, 0.0),
                length(element, "height", 1.2 * bh, true, 0.0, bh, 0.0),
            )
        } else {
            (
                length(element, "x", -0.1 * state.width, false, 0.0, 0.0, state.width),
                length(element, "y", -0.1 * state.height, false, 0.0, 0.0, state.height),
                length(element, "width", 1.2 * state.width, false, 0.0, 0.0, state.width),
                length(element, "height", 1.2 * state.height, false, 0.0, 0.0, state.height),
            )
        };
        if !(fw > 0.0 && fh > 0.0) {
            return None;
        }
        // The region in canvas pixels.
        let t = state.transform;
        let device_rect = |x: f32, y: f32, w: f32, h: f32| {
            let corners = [point(x, y), point(x + w, y), point(x + w, y + h), point(x, y + h)].map(|p| t.apply(p));
            let (mut l, mut top, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for p in corners {
                (l, top, r, b) = (l.min(p.x), top.min(p.y), r.max(p.x), b.max(p.y));
            }
            (l, top, r, b)
        };
        let (l, top, r, b) = device_rect(fx, fy, fw, fh);
        let x0 = crate::math::floor(l).clamp(0.0, width as f32) as usize;
        let y0 = crate::math::floor(top).clamp(0.0, height as f32) as usize;
        let x1 = crate::math::ceil(r).clamp(0.0, width as f32) as usize;
        let y1 = crate::math::ceil(b).clamp(0.0, height as f32) as usize;
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        let (rw, rh) = (x1 - x0, y1 - y0);
        let mut graphic = Pixels::new(rw, rh, false);
        for y in 0..rh {
            graphic.data[y * rw..(y + 1) * rw].copy_from_slice(&source.pixels[(y0 + y) * width + x0..(y0 + y) * width + x1]);
        }
        let (scale_x, scale_y) = (crate::math::hypot(t.a, t.b), crate::math::hypot(t.c, t.d));
        let (unit_x, unit_y) = if primitive_box { (bw, bh) } else { (1.0, 1.0) };
        let numbers = |text: Option<&str>| -> Vec<f32> {
            let mut n = Numbers::new(text.unwrap_or(""));
            let mut out = Vec::new();
            while let Some(v) = n.number() {
                out.push(v);
            }
            out
        };
        let mut results: Vec<(String, Pixels)> = Vec::new();
        let mut last: Option<Pixels> = None;
        let children: Vec<usize> = self.svg.document.children(filter_index).collect();
        for child in children {
            let e = self.element(child);
            if !e.name.starts_with("fe") {
                continue;
            }
            let style = self.style(child, &filter_style);
            let linear = style.linear_filters;
            // An input by name: the source, its alpha, an earlier result,
            // or (by default) the previous one.
            let named = |name: Option<&str>| -> Pixels {
                let picked = match name.map(str::trim) {
                    Some("SourceGraphic") => graphic.clone(),
                    Some("SourceAlpha") => graphic.alpha(),
                    Some("BackgroundImage" | "BackgroundAlpha" | "FillPaint" | "StrokePaint") => Pixels::new(rw, rh, linear),
                    Some(other) => results
                        .iter()
                        .rev()
                        .find(|(n, _)| n == other)
                        .map(|(_, p)| p.clone())
                        .or_else(|| last.clone())
                        .unwrap_or_else(|| graphic.clone()),
                    None => last.clone().unwrap_or_else(|| graphic.clone()),
                };
                picked.in_space(linear)
            };
            let input = |attribute: &str| named(e.attribute(attribute));
            let flood = |style: &Style| {
                let c = style.flood_color.unwrap_or(style.color);
                let a = (c.a as f32 * style.flood_opacity + 0.5) as u32;
                filter::flood_color(a << 24 | (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32, linear)
            };
            let deviation = |default: f32| -> (f32, f32) {
                let v = numbers(e.attribute("stdDeviation"));
                let (sx, sy) = match v.as_slice() {
                    [] => (default, default),
                    [s] => (*s, *s),
                    [sx, sy, ..] => (*sx, *sy),
                };
                (sx * unit_x * scale_x, sy * unit_y * scale_y)
            };
            let shift = |default: f32| -> (i32, i32) {
                let dx = e.attribute("dx").and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(default) * unit_x;
                let dy = e.attribute("dy").and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(default) * unit_y;
                let (x, y) = (t.a * dx + t.c * dy, t.b * dx + t.d * dy);
                (crate::math::round(x) as i32, crate::math::round(y) as i32)
            };
            let mut result = match e.name.as_str() {
                "feGaussianBlur" => {
                    let (sx, sy) = deviation(0.0);
                    if sx < 0.0 || sy < 0.0 { Pixels::new(rw, rh, linear) } else { filter::blur(&input("in"), sx, sy) }
                }
                "feOffset" => {
                    let (dx, dy) = shift(0.0);
                    filter::offset(&input("in"), dx, dy)
                }
                "feFlood" => {
                    let mut p = Pixels::new(rw, rh, linear);
                    p.data.fill(flood(&style));
                    p
                }
                "feComposite" => {
                    let k = |name: &str| e.attribute(name).and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0);
                    let operator = match e.attribute("operator").map(str::trim) {
                        Some("in") => filter::Operator::In,
                        Some("out") => filter::Operator::Out,
                        Some("atop") => filter::Operator::Atop,
                        Some("xor") => filter::Operator::Xor,
                        Some("arithmetic") => filter::Operator::Arithmetic([k("k1"), k("k2"), k("k3"), k("k4")]),
                        _ => filter::Operator::Over,
                    };
                    filter::composite(&input("in"), &input("in2"), operator)
                }
                "feMerge" => {
                    let mut merged = Pixels::new(rw, rh, linear);
                    for node in self.svg.document.children(child) {
                        let n = self.element(node);
                        if n.name == "feMergeNode" {
                            merged = filter::composite(&named(n.attribute("in")), &merged, filter::Operator::Over);
                        }
                    }
                    merged
                }
                "feBlend" => filter::blend(&input("in"), &input("in2"), filter::BlendMode::parse(e.attribute("mode").unwrap_or("normal"))),
                "feColorMatrix" => {
                    let values = numbers(e.attribute("values"));
                    let matrix = match e.attribute("type").map(str::trim).unwrap_or("matrix") {
                        "saturate" => Some(filter::saturate_matrix(values.first().copied().unwrap_or(1.0))),
                        "hueRotate" => Some(filter::hue_rotate_matrix(values.first().copied().unwrap_or(0.0))),
                        "luminanceToAlpha" => Some(filter::LUMINANCE_TO_ALPHA),
                        _ if values.len() == 20 => Some(core::array::from_fn(|i| values[i])),
                        _ => None,
                    };
                    match matrix {
                        Some(m) => filter::color_matrix(&input("in"), &m),
                        None => input("in"),
                    }
                }
                "feDropShadow" => {
                    let original = input("in");
                    let (sx, sy) = deviation(2.0);
                    let blurred = filter::blur(&original.alpha(), sx.max(0.0), sy.max(0.0));
                    let (dx, dy) = shift(2.0);
                    let moved = filter::offset(&blurred, dx, dy);
                    let mut color = Pixels::new(rw, rh, linear);
                    color.data.fill(flood(&style));
                    let shadow = filter::composite(&color, &moved, filter::Operator::In);
                    filter::composite(&original, &shadow, filter::Operator::Over)
                }
                // Not drawn yet: they pass their input on.
                _ => input("in"),
            };
            // A primitive's own region, if it gives one.
            if ["x", "y", "width", "height"].iter().any(|n| e.attribute(n).is_some()) {
                let px = length(e, "x", fx, primitive_box, bl, bw, state.width);
                let py = length(e, "y", fy, primitive_box, bt, bh, state.height);
                let pw = length(e, "width", fx + fw - px, primitive_box, 0.0, bw, state.width);
                let ph = length(e, "height", fy + fh - py, primitive_box, 0.0, bh, state.height);
                let (l, top, r, b) = device_rect(px, py, pw, ph);
                let clamp = |v: f32, base: usize, size: usize| (crate::math::round(v) - base as f32).clamp(0.0, size as f32) as usize;
                result.keep(clamp(l, x0, rw), clamp(top, y0, rh), clamp(r, x0, rw), clamp(b, y0, rh));
            }
            if let Some(name) = e.attribute("result") {
                results.push((name.trim().into(), result.clone()));
            }
            last = Some(result);
        }
        // A filter with no primitives draws nothing.
        Some((last?.in_space(false), x0, y0))
    }

    /// A clip path's coverage over the canvas, for element `target`.
    fn clip(&mut self, id: &str, target: usize, state: &State, depth: usize) -> Option<Vec<u8>> {
        let clip_index = *self.svg.ids.get(id)?;
        if self.element(clip_index).name != "clipPath" || depth > 4 {
            return None;
        }
        let clip_element = self.element(clip_index);
        let clip_style = self.computed_style(clip_index);
        let mut space = state.transform.pre(&clip_element.attribute("transform").map(parse_transform).unwrap_or_default());
        if clip_element.attribute("clipPathUnits").is_some_and(|u| u.trim() == "objectBoundingBox") {
            let Some((l, t, r, b)) = self.bounds(target, state, 0) else { return Some(vec![0; self.width * self.height]) };
            space = space.pre(&Transform { a: r - l, b: 0.0, c: 0.0, d: b - t, e: l, f: t });
        }
        let mut coverage = vec![0u8; self.width * self.height];
        let children: Vec<usize> = self.svg.document.children(clip_index).collect();
        for child in children {
            let mut shape = child;
            let mut child_style = self.style(child, &clip_style);
            let mut child_space = space.pre(&self.element(child).attribute("transform").map(parse_transform).unwrap_or_default());
            if self.element(child).name == "use" {
                // A use in a clip path may only point at a shape.
                let use_element = self.element(child);
                let Some(t) = use_element.attribute("href").and_then(|h| self.lookup(h)) else { continue };
                if !SHAPES.contains(&self.element(t).name.as_str()) {
                    continue;
                }
                let x = self.length(use_element, "x", state.width, &child_style, 0.0);
                let y = self.length(use_element, "y", state.height, &child_style, 0.0);
                child_space = child_space.pre(&Transform::translate(x, y)).pre(&self.element(t).attribute("transform").map(parse_transform).unwrap_or_default());
                child_style = self.style(t, &child_style);
                shape = t;
            }
            if !SHAPES.contains(&self.element(shape).name.as_str()) || !child_style.display || !child_style.visible {
                continue;
            }
            let child_state = State { transform: child_space, ..*state };
            let Some(path) = self.shape_path(shape, &child_style, &child_state) else { continue };
            let polygons: Vec<Vec<Point>> = path.transformed(&child_space).flatten(TOLERANCE).into_iter().map(|(p, _)| p).collect();
            if let Some(mask) = raster::fill(&polygons, child_style.clip_rule, self.width, self.height) {
                match child_style.clip_path.clone().and_then(|id| self.clip(&id, shape, &child_state, depth + 1)) {
                    Some(inner) => {
                        let mut own = vec![0u8; self.width * self.height];
                        canvas::add_mask(&mut own, self.width, &mask);
                        canvas::intersect(&mut own, &inner);
                        for (a, b) in coverage.iter_mut().zip(own) {
                            *a = a.saturating_add(b);
                        }
                    }
                    None => canvas::add_mask(&mut coverage, self.width, &mask),
                }
            }
        }
        // A clip path may itself be clipped.
        if let Some(inner) = clip_style.clip_path.as_ref().filter(|i| i.as_str() != id).and_then(|i| self.clip(i, target, state, depth + 1)) {
            canvas::intersect(&mut coverage, &inner);
        }
        Some(coverage)
    }

    /// A mask's values over the canvas, for element `target`.
    fn mask(&mut self, id: &str, target: usize, state: &State) -> Option<Vec<u8>> {
        let mask_index = *self.svg.ids.get(id)?;
        if self.element(mask_index).name != "mask" || self.active.contains(&mask_index) || self.active.len() >= MAX_DEPTH {
            return None;
        }
        let element = self.element(mask_index);
        let mask_style = self.computed_style(mask_index);
        let bounds = self.bounds(target, state, 0);
        // The area it covers: by default the box, 10% bigger each way.
        let units_box = element.attribute("maskUnits").is_none_or(|u| u.trim() != "userSpaceOnUse");
        let area = |name: &str, default: f32, reference: f32, offset: f32, size: f32| -> f32 {
            match element.attribute(name).and_then(parse_length) {
                Some(Length { value, unit: Unit::Percent }) if units_box => offset + value / 100.0 * size,
                Some(l) if units_box => offset + l.value * size,
                Some(l) => l.resolve(reference, mask_style.font_size),
                None if units_box => offset + default * size,
                None => default * reference,
            }
        };
        let (l, t, r, b) = match bounds {
            Some(b) => b,
            None if units_box => return Some(vec![0; self.width * self.height]),
            None => (0.0, 0.0, 0.0, 0.0),
        };
        let (bw, bh) = (r - l, b - t);
        let x = area("x", -0.1, state.width, l, bw);
        let y = area("y", -0.1, state.height, t, bh);
        let w = if units_box { area("width", 1.2, state.width, 0.0, bw) } else { area("width", 1.2, state.width, 0.0, 0.0) };
        let h = if units_box { area("height", 1.2, state.height, 0.0, bh) } else { area("height", 1.2, state.height, 0.0, 0.0) };
        let mut content = *state;
        if element.attribute("maskContentUnits").is_some_and(|u| u.trim() == "objectBoundingBox") {
            content.transform = content.transform.pre(&Transform { a: bw, b: 0.0, c: 0.0, d: bh, e: l, f: t });
        }
        let mut layer = Canvas::new(self.width, self.height);
        self.active.push(mask_index);
        self.children(mask_index, &mask_style, &content, &mut layer);
        self.active.pop();
        let alpha = element.attribute("mask-type").map(str::trim) == Some("alpha")
            || element.attribute("style").is_some_and(|s| parse_declarations(s).iter().any(|(n, v, _)| n == "mask-type" && v == "alpha"));
        let mut values = if alpha { layer.alpha() } else { layer.luminance() };
        // Outside its area, the mask hides everything.
        let mut rect = Path::default();
        rect.rect(x, y, w.max(0.0), h.max(0.0), 0.0, 0.0);
        let polygons: Vec<Vec<Point>> = rect.transformed(&state.transform).flatten(TOLERANCE).into_iter().map(|(p, _)| p).collect();
        let mut inside = vec![0u8; self.width * self.height];
        if let Some(m) = raster::fill(&polygons, FillRule::NonZero, self.width, self.height) {
            canvas::add_mask(&mut inside, self.width, &m);
        }
        canvas::intersect(&mut values, &inside);
        Some(values)
    }
}
