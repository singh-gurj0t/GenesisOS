//! Drawing a page: its content stream's operators (ISO 32000-1, 8-9 and
//! Annex A) run against a graphics state, onto a canvas of premultiplied
//! pixels, with genesis-svg's rasterizer, stroker and gradients.

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use genesis_image::svg::Color;
use genesis_image::svg::paint::{Canvas, FillRule, Gradient, LineCap, LineJoin, Mask, Path, Point, Sampler, Shape, Source, Spread, Stroke, Transform, add_mask, ceil, fill, floor, intersect, point, premultiply, round, sqrt, stroke};

use genesis_text::outline::{Cmd, Sink};

use crate::document::{Document, Page};
use crate::filter::Codec;
use crate::font::{Fallbacks, GlyphMask, PdfFont};
use crate::object::{Dict, Lexer, Object, Stream, Token};

/// How deep forms (and patterns) may nest.
const MAX_DEPTH: usize = 12;
/// The most pixels an image may have.
const MAX_PIXELS: usize = 64 << 20;

#[derive(Clone)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    Lab,
    /// A base space, the highest index, and the table.
    Indexed(Rc<Space>, usize, Rc<Vec<u8>>),
    /// Separation or DeviceN: inputs, the alternate space and the tint
    /// function.
    Tint(usize, Rc<Space>, Rc<Object>),
    Pattern,
}

impl Space {
    fn components(&self) -> usize {
        match self {
            Space::Gray | Space::Indexed(..) | Space::Pattern => 1,
            Space::Rgb | Space::Lab => 3,
            Space::Cmyk => 4,
            Space::Tint(n, ..) => *n,
        }
    }

    /// The colour these components (each 0 to 1, or an index) make.
    fn rgb(&self, doc: &Document, c: &[f32]) -> [f32; 3] {
        let get = |i: usize| c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        match self {
            Space::Gray | Space::Pattern => [get(0); 3],
            Space::Rgb => [get(0), get(1), get(2)],
            Space::Cmyk => cmyk_to_rgb([get(0), get(1), get(2), get(3)]),
            Space::Lab => {
                // L* only, as grey: enough to read.
                let l = c.first().copied().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
                [l; 3]
            }
            Space::Indexed(base, high, table) => {
                let i = (c.first().copied().unwrap_or(0.0).max(0.0) as usize).min(*high);
                let n = base.components().min(MAX_COMPONENTS);
                let mut entry = [0f32; MAX_COMPONENTS];
                for (k, v) in entry[..n].iter_mut().enumerate() {
                    *v = table.get(i * n + k).copied().unwrap_or(0) as f32 / 255.0;
                }
                base.rgb(doc, &entry[..n])
            }
            Space::Tint(_, alternate, function) => match evaluate(doc, function, c) {
                Some(out) => alternate.rgb(doc, &out),
                None => [1.0 - get(0); 3],
            },
        }
    }

    /// The initial colour's components.
    fn initial(&self) -> Vec<f32> {
        match self {
            Space::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
            Space::Tint(n, ..) => vec![1.0; *n],
            _ => vec![0.0; self.components()],
        }
    }
}

/// CMYK as a colour-managed renderer shows it: a cubic in c, m, y and k,
/// fitted (pdf/tools/cmyk_fit.py) to Windows' PDF renderer's colours for
/// 625 patches (5 levels of each ink); within 2.5 to 4.4 of 255 on
/// average. The terms: 1, then every product of one, two and three of
/// c, m, y, k (in that order, each with itself and those after it).
const CMYK: [[f32; 35]; 3] = [
    [256.0189, -239.4617, -31.9131, -0.1584, -213.1582, 7.3234, 88.8997, 26.4704, 166.2171, 8.3474, -11.3088, 22.8059, -0.2469, -30.0270, 81.2069, -44.4160, 48.3840, 6.1623, 29.5680, -23.2229, -7.6800, -108.1856, -17.9383, -11.5328, 81.2069, -5.3760, 1.8651, -2.2126, -0.3291, 27.5840, -0.6766, 2.6880, 11.4469, 2.9257, -109.1840],
    [253.8499, -106.4360, -218.3202, -23.6478, -195.8051, -3.5474, 118.5810, 16.3666, 86.2921, 23.8080, 31.5200, 169.0917, 2.9714, -0.1801, 37.1931, 12.8853, -16.4754, 0.5486, -25.2709, -5.7600, -6.8096, -99.9296, -8.7040, -0.4224, 37.9611, -13.6533, 9.1611, -18.8891, -17.8651, -13.1328, 50.7063, 3.7120, 8.4846, -4.5349, -79.5307],
    [247.3111, -26.7416, -124.7217, -219.3099, -180.9254, -16.0366, 10.4896, 64.0558, 2.5253, 1.4629, 139.5922, 74.0846, 35.2823, 147.1515, 35.6297, 9.6853, 6.1623, -10.3863, -5.2114, -1.0423, -35.4688, 3.0336, -0.6583, -30.4640, 26.7886, 8.5333, -18.3589, -8.6126, -6.6926, -91.3408, 38.2720, -20.0960, 7.5886, 25.1063, -83.2853],
];

fn cmyk_to_rgb(v: [f32; 4]) -> [f32; 3] {
    let mut terms = [0f32; 35];
    terms[0] = 1.0;
    let mut n = 1;
    for i in 0..4 {
        terms[n] = v[i];
        n += 1;
    }
    for i in 0..4 {
        for j in i..4 {
            terms[n] = v[i] * v[j];
            n += 1;
        }
    }
    for i in 0..4 {
        for j in i..4 {
            for k in j..4 {
                terms[n] = v[i] * v[j] * v[k];
                n += 1;
            }
        }
    }
    core::array::from_fn(|channel| (CMYK[channel].iter().zip(&terms).map(|(a, t)| a * t).sum::<f32>() / 255.0).clamp(0.0, 1.0))
}

/// Evaluates a function (types 0, 2 and 3) at `input`.
fn evaluate(doc: &Document, function: &Object, input: &[f32]) -> Option<Vec<f32>> {
    let function = doc.resolve(function);
    if let Object::Array(list) = &function {
        // One function per output.
        let mut out = Vec::new();
        for f in list {
            out.push(*evaluate(doc, f, input)?.first()?);
        }
        return Some(out);
    }
    let dict = function.as_dict()?;
    let numbers = |key: &[u8]| -> Vec<f32> { doc.get_in(dict, key).as_array().map(|a| a.iter().filter_map(|o| doc.resolve(o).as_f32()).collect()).unwrap_or_default() };
    let domain = numbers(b"Domain");
    let x = input.first().copied().unwrap_or(0.0).clamp(*domain.first().unwrap_or(&0.0), *domain.get(1).unwrap_or(&1.0));
    match doc.get_in(dict, b"FunctionType").as_i64()? {
        2 => {
            let c0 = numbers(b"C0");
            let c1 = numbers(b"C1");
            let n = doc.get_in(dict, b"N").as_f32().unwrap_or(1.0);
            let c0 = if c0.is_empty() { vec![0.0] } else { c0 };
            let c1 = if c1.is_empty() { vec![1.0] } else { c1 };
            let t = if (n - 1.0).abs() < 1e-6 { x } else { power(x, n) };
            Some(c0.iter().zip(c1.iter()).map(|(a, b)| a + t * (b - a)).collect())
        }
        3 => {
            let functions = doc.get_in(dict, b"Functions");
            let functions = functions.as_array()?;
            let bounds = numbers(b"Bounds");
            let encode = numbers(b"Encode");
            let (d0, d1) = (*domain.first().unwrap_or(&0.0), *domain.get(1).unwrap_or(&1.0));
            let k = bounds.iter().position(|&b| x < b).unwrap_or(bounds.len()).min(functions.len().saturating_sub(1));
            let low = if k == 0 { d0 } else { bounds[k - 1] };
            let high = if k < bounds.len() { bounds[k] } else { d1 };
            let (e0, e1) = (*encode.get(2 * k).unwrap_or(&0.0), *encode.get(2 * k + 1).unwrap_or(&1.0));
            let t = if high > low { e0 + (x - low) / (high - low) * (e1 - e0) } else { e0 };
            evaluate(doc, &functions[k], &[t])
        }
        0 => {
            let Object::Stream(s) = &function else { return None };
            let size = numbers(b"Size");
            let bits = doc.get_in(dict, b"BitsPerSample").as_i64().unwrap_or(8) as u32;
            let range = numbers(b"Range");
            let outputs = range.len() / 2;
            let samples = *size.first()? as usize;
            let data = doc.decode(s).ok()?;
            let encode = numbers(b"Encode");
            let decode = numbers(b"Decode");
            let (e0, e1) = (*encode.first().unwrap_or(&0.0), *encode.get(1).unwrap_or(&(samples as f32 - 1.0)));
            let (d0, d1) = (*domain.first().unwrap_or(&0.0), *domain.get(1).unwrap_or(&1.0));
            let e = (e0 + (x - d0) / (d1 - d0).max(1e-9) * (e1 - e0)).clamp(0.0, samples as f32 - 1.0);
            let max = ((1u64 << bits.min(32)) - 1) as f32;
            let sample = |i: usize, j: usize| -> f32 {
                let at = (i * outputs + j) as u64 * bits as u64;
                let mut v = 0u64;
                for b in 0..bits as u64 {
                    let bit = at + b;
                    let byte = data.get((bit / 8) as usize).copied().unwrap_or(0);
                    v = v << 1 | ((byte >> (7 - bit % 8)) & 1) as u64;
                }
                v as f32 / max
            };
            let (i0, f) = (e as usize, e - (e as usize) as f32);
            let i1 = (i0 + 1).min(samples - 1);
            Some(
                (0..outputs)
                    .map(|j| {
                        let s = sample(i0, j) * (1.0 - f) + sample(i1, j) * f;
                        let (r0, r1) = (*decode.get(2 * j).or(range.get(2 * j)).unwrap_or(&0.0), *decode.get(2 * j + 1).or(range.get(2 * j + 1)).unwrap_or(&1.0));
                        r0 + s * (r1 - r0)
                    })
                    .collect(),
            )
        }
        _ => None,
    }
}

/// x^n, for x in 0 to 1 (exp and log by series).
fn power(x: f32, n: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    // ln x = 2 atanh((x - 1) / (x + 1)).
    let y = (x - 1.0) / (x + 1.0);
    let (mut term, mut ln) = (y, 0.0f32);
    for k in 0..30 {
        ln += term / (2 * k + 1) as f32;
        term *= y * y;
    }
    let z = 2.0 * ln * n;
    let (mut e, mut t) = (1.0f32, 1.0f32);
    for k in 1..30 {
        t *= z / k as f32;
        e += t;
    }
    e
}

#[derive(Clone)]
enum Paint {
    Color([f32; 3]),
    /// A shading pattern, with the pattern's matrix applied.
    Gradient(Rc<Gradient>),
}

#[derive(Clone)]
struct State {
    ctm: Transform,
    clip: Option<Rc<Vec<u8>>>,
    fill_space: Space,
    stroke_space: Space,
    fill: Paint,
    stroke: Paint,
    fill_alpha: f32,
    stroke_alpha: f32,
    line_width: f32,
    cap: LineCap,
    join: LineJoin,
    miter: f32,
    dash: Option<(Vec<f32>, f32)>,
    font: Option<Rc<PdfFont>>,
    font_size: f32,
    char_spacing: f32,
    word_spacing: f32,
    h_scale: f32,
    leading: f32,
    rise: f32,
    render_mode: i64,
}

struct Renderer<'a> {
    doc: &'a Document,
    fallbacks: &'a Fallbacks,
    run: genesis_image::Run<'a>,
    canvas: Canvas,
    /// Page space to the canvas.
    base: Transform,
    state: State,
    stack: Vec<State>,
    path: Path,
    /// The point a path is at, and where its subpath began.
    current: Point,
    start: Point,
    /// W or W*: the path becomes a clip once painted.
    pending_clip: Option<FillRule>,
    text_matrix: Transform,
    line_matrix: Transform,
    /// Glyph outlines for text drawn in a clipping mode, until ET.
    text_clip: Vec<Vec<Point>>,
}

/// Draws page `index` of `doc` to a picture `width` pixels wide. Returns
/// its pixels (0x00RRGGBB) and height.
pub fn render(doc: &Document, index: usize, width: usize, fallbacks: &Fallbacks) -> (Vec<u32>, usize) {
    render_with(doc, index, width, fallbacks, &genesis_image::serial)
}

/// `render`, with work that splits up (decoding JPEG pictures) run through
/// `run`: at once on several threads, where the caller has them.
pub fn render_with(doc: &Document, index: usize, width: usize, fallbacks: &Fallbacks, run: genesis_image::Run) -> (Vec<u32>, usize) {
    let page = &doc.pages[index];
    let (w, h) = page.size();
    let width = width.clamp(1, 8192);
    let s = width as f32 / w.max(1.0);
    let height = ((h * s) as usize).clamp(1, 16384);
    let [x0, y0, x1, y1] = page.crop;
    let base = match page.rotate {
        1 => Transform { a: 0.0, b: s, c: s, d: 0.0, e: -y0 * s, f: -x0 * s },
        2 => Transform { a: -s, b: 0.0, c: 0.0, d: s, e: x1 * s, f: -y0 * s },
        3 => Transform { a: 0.0, b: -s, c: -s, d: 0.0, e: y1 * s, f: x1 * s },
        _ => Transform { a: s, b: 0.0, c: 0.0, d: -s, e: -x0 * s, f: y1 * s },
    };
    let canvas = Canvas { width, height, pixels: vec![0xFFFF_FFFF; width * height] };
    let state = State {
        ctm: base,
        clip: None,
        fill_space: Space::Gray,
        stroke_space: Space::Gray,
        fill: Paint::Color([0.0; 3]),
        stroke: Paint::Color([0.0; 3]),
        fill_alpha: 1.0,
        stroke_alpha: 1.0,
        line_width: 1.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter: 10.0,
        dash: None,
        font: None,
        font_size: 0.0,
        char_spacing: 0.0,
        word_spacing: 0.0,
        h_scale: 1.0,
        leading: 0.0,
        rise: 0.0,
        render_mode: 0,
    };
    let mut r = Renderer {
        doc,
        fallbacks,
        run,
        canvas,
        base,
        state,
        stack: Vec::new(),
        path: Path::default(),
        current: point(0.0, 0.0),
        start: point(0.0, 0.0),
        pending_clip: None,
        text_matrix: Transform::default(),
        line_matrix: Transform::default(),
        text_clip: Vec::new(),
    };
    let content = page_content(doc, page);
    r.run(&content, &page.resources, 0);
    let mut pixels = core::mem::take(&mut r.canvas.pixels);
    for p in &mut pixels {
        *p &= 0x00FF_FFFF;
    }
    (pixels, height)
}

/// A page's content: its streams, joined.
fn page_content(doc: &Document, page: &Page) -> Vec<u8> {
    let mut out = Vec::new();
    let contents = doc.get_in(&page.dict, b"Contents");
    let streams: Vec<Object> = match &contents {
        Object::Array(a) => a.iter().map(|o| doc.resolve(o)).collect(),
        other => vec![other.clone()],
    };
    for s in streams {
        if let Object::Stream(s) = s
            && let Ok(data) = doc.decode(&s)
        {
            out.extend_from_slice(&data);
            out.push(b'\n');
        }
    }
    out
}

fn number(o: &Object) -> f32 {
    o.as_f32().unwrap_or(0.0)
}

fn transform_of(values: &[f32]) -> Transform {
    let v = |i: usize| values.get(i).copied().unwrap_or(0.0);
    Transform { a: v(0), b: v(1), c: v(2), d: v(3), e: v(4), f: v(5) }
}

/// The most colour components a space has (DeviceN allows 32).
const MAX_COMPONENTS: usize = 32;

/// An opaque 0xAARRGGBB pixel.
fn rgb_pixel(rgb: [f32; 3]) -> u32 {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    0xFF00_0000 | ch(rgb[0]) << 16 | ch(rgb[1]) << 8 | ch(rgb[2])
}

fn to_color(rgb: [f32; 3]) -> Color {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    Color { r: c(rgb[0]), g: c(rgb[1]), b: c(rgb[2]), a: 255 }
}

/// Whether a polygon is a rectangle covering a `w` by `h` canvas (to
/// within 1/1024 of a pixel, which coverage can't tell apart).
fn covers(polygon: &[Point], w: f32, h: f32) -> bool {
    if !(4..=5).contains(&polygon.len()) {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in polygon {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    let on_corner = |p: &Point| (p.x == x0 || p.x == x1) && (p.y == y0 || p.y == y1);
    let e = 1.0 / 1024.0;
    polygon.iter().all(on_corner) && x0 <= e && y0 <= e && x1 >= w - e && y1 >= h - e
}

/// A glyph drawn through transform `t` (glyph units to the canvas): its
/// coverage and where that goes on the canvas, from the font's cache. The
/// position is rounded to a quarter of a pixel.
fn glyph_mask(font: &PdfFont, gid: u16, t: &Transform) -> Option<(GlyphMask, i32, i32)> {
    let (mut ox, mut oy) = (floor(t.e), floor(t.f));
    let (mut qx, mut qy) = (round((t.e - ox) * 4.0) as u8, round((t.f - oy) * 4.0) as u8);
    if qx == 4 {
        (ox, qx) = (ox + 1.0, 0);
    }
    if qy == 4 {
        (oy, qy) = (oy + 1.0, 0);
    }
    let key = (gid, [t.a.to_bits(), t.b.to_bits(), t.c.to_bits(), t.d.to_bits()], qx, qy);
    let cached = font.masks.borrow().get(&key).cloned();
    let found = match cached {
        Some(found) => found,
        None => {
            let drawn = draw_glyph(font, gid, &Transform { e: qx as f32 / 4.0, f: qy as f32 / 4.0, ..*t });
            let mut masks = font.masks.borrow_mut();
            // Kept from page to page, but not without end (each zoom
            // draws them anew).
            if masks.len() >= 8192 {
                masks.clear();
            }
            masks.insert(key, drawn.clone());
            drawn
        }
    }?;
    let (x, y) = (ox as i32 + found.1, oy as i32 + found.2);
    Some((found, x, y))
}

/// Rasterizes a glyph near the origin: its coverage, and the pixel offset
/// of the coverage's corner.
fn draw_glyph(font: &PdfFont, gid: u16, t: &Transform) -> Option<GlyphMask> {
    let outline = font.outline(gid)?;
    let mut path = Path::default();
    let mut sink = GlyphSink { path: &mut path, t: *t, last: point(0.0, 0.0) };
    for cmd in &outline.cmds {
        match *cmd {
            Cmd::Move(x, y) => sink.move_to(x, y),
            Cmd::Line(x, y) => sink.line_to(x, y),
            Cmd::Quad(x1, y1, x, y) => sink.quad_to(x1, y1, x, y),
            Cmd::Curve(x1, y1, x2, y2, x, y) => sink.curve_to(x1, y1, x2, y2, x, y),
            Cmd::Close => sink.close(),
        }
    }
    let mut polygons: Vec<Vec<Point>> = path.flatten(0.2).into_iter().map(|(p, _)| p).collect();
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in polygons.iter().flatten() {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    if x0 > x1 || !(x1 - x0 < 4096.0 && y1 - y0 < 4096.0) {
        return None;
    }
    let (bx, by) = (floor(x0), floor(y0));
    for p in polygons.iter_mut().flatten() {
        p.x -= bx;
        p.y -= by;
    }
    let (w, h) = (ceil(x1 - bx) as usize + 1, ceil(y1 - by) as usize + 1);
    let mask = fill(&polygons, FillRule::NonZero, w, h)?;
    let (dx, dy) = (bx as i32 + mask.x as i32, by as i32 + mask.y as i32);
    Some((Rc::new(Mask { x: 0, y: 0, ..mask }), dx, dy))
}

/// Glyph outlines into a path, through a transform.
struct GlyphSink<'a> {
    path: &'a mut Path,
    t: Transform,
    last: Point,
}

impl GlyphSink<'_> {
    fn p(&self, x: i32, y: i32) -> Point {
        self.t.apply(point(x as f32, y as f32))
    }
}

impl genesis_text::outline::Sink for GlyphSink<'_> {
    fn move_to(&mut self, x: i32, y: i32) {
        self.last = self.p(x, y);
        self.path.move_to(self.last);
    }
    fn line_to(&mut self, x: i32, y: i32) {
        self.last = self.p(x, y);
        self.path.line_to(self.last);
    }
    fn quad_to(&mut self, x1: i32, y1: i32, x: i32, y: i32) {
        let (q, end) = (self.p(x1, y1), self.p(x, y));
        let c1 = self.last + (q - self.last) * (2.0 / 3.0);
        let c2 = end + (q - end) * (2.0 / 3.0);
        self.path.cubic_to(c1, c2, end);
        self.last = end;
    }
    fn curve_to(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, x: i32, y: i32) {
        let end = self.p(x, y);
        self.path.cubic_to(self.p(x1, y1), self.p(x2, y2), end);
        self.last = end;
    }
    fn close(&mut self) {
        self.path.close();
    }
}

impl Renderer<'_> {
    fn space(&self, object: &Object, resources: &Dict, depth: usize) -> Space {
        if depth > 8 {
            return Space::Gray;
        }
        let object = self.doc.resolve(object);
        match &object {
            Object::Name(n) => match n.as_slice() {
                b"DeviceGray" | b"G" | b"CalGray" => Space::Gray,
                b"DeviceRGB" | b"RGB" | b"CalRGB" => Space::Rgb,
                b"DeviceCMYK" | b"CMYK" => Space::Cmyk,
                b"Pattern" => Space::Pattern,
                _ => {
                    // A named colour space in the resources.
                    let spaces = self.doc.get_in(resources, b"ColorSpace");
                    match spaces.as_dict().and_then(|d| d.get(n)) {
                        Some(o) => self.space(o, resources, depth + 1),
                        None => Space::Gray,
                    }
                }
            },
            Object::Array(a) => {
                let kind = a.first().and_then(|o| self.doc.resolve(o).as_name().map(<[u8]>::to_vec)).unwrap_or_default();
                match kind.as_slice() {
                    b"ICCBased" => {
                        let n = a.get(1).map(|s| self.doc.resolve(s)).and_then(|s| s.as_dict().and_then(|d| self.doc.get_in(d, b"N").as_i64())).unwrap_or(3);
                        match n {
                            1 => Space::Gray,
                            4 => Space::Cmyk,
                            _ => Space::Rgb,
                        }
                    }
                    b"CalGray" => Space::Gray,
                    b"CalRGB" => Space::Rgb,
                    b"Lab" => Space::Lab,
                    b"Indexed" | b"I" => {
                        let base = a.get(1).map_or(Space::Rgb, |b| self.space(b, resources, depth + 1));
                        let high = a.get(2).and_then(|h| self.doc.resolve(h).as_i64()).unwrap_or(0).clamp(0, 255) as usize;
                        let table = match a.get(3).map(|t| self.doc.resolve(t)) {
                            Some(Object::String(s)) => s,
                            Some(Object::Stream(s)) => self.doc.decode(&s).unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        Space::Indexed(Rc::new(base), high, Rc::new(table))
                    }
                    b"Separation" | b"DeviceN" => {
                        let inputs = if kind == b"Separation" { 1 } else { a.get(1).map(|n| self.doc.resolve(n)).and_then(|n| n.as_array().map(<[Object]>::len)).unwrap_or(1) };
                        let alternate = a.get(2).map_or(Space::Gray, |s| self.space(s, resources, depth + 1));
                        let function = a.get(3).cloned().unwrap_or(Object::Null);
                        Space::Tint(inputs.max(1), Rc::new(alternate), Rc::new(function))
                    }
                    b"Pattern" => Space::Pattern,
                    _ => Space::Rgb,
                }
            }
            _ => Space::Gray,
        }
    }

    /// A shading as a gradient, drawn through `matrix` (shading space to
    /// the canvas).
    fn gradient(&self, shading: &Object, matrix: Transform, resources: &Dict) -> Option<Gradient> {
        let shading = self.doc.resolve(shading);
        let dict = shading.as_dict()?;
        let kind = self.doc.get_in(dict, b"ShadingType").as_i64()?;
        if kind != 2 && kind != 3 {
            return None;
        }
        let numbers = |key: &[u8]| -> Vec<f32> { self.doc.get_in(dict, key).as_array().map(|a| a.iter().map(|o| number(&self.doc.resolve(o))).collect()).unwrap_or_default() };
        let coords = numbers(b"Coords");
        let domain = numbers(b"Domain");
        let (t0, t1) = (*domain.first().unwrap_or(&0.0), *domain.get(1).unwrap_or(&1.0));
        let space = self.space(dict.get(b"ColorSpace").unwrap_or(&Object::Null), resources, 0);
        let function = dict.get(b"Function").cloned().unwrap_or(Object::Null);
        let stops: Vec<(f32, Color, f32)> = (0..=32)
            .map(|i| {
                let f = i as f32 / 32.0;
                let t = t0 + f * (t1 - t0);
                let c = evaluate(self.doc, &function, &[t]).unwrap_or_else(|| vec![f]);
                (f, to_color(space.rgb(self.doc, &c)), 1.0)
            })
            .collect();
        let shape = if kind == 2 && coords.len() >= 4 {
            let start = point(coords[0], coords[1]);
            let d = point(coords[2] - coords[0], coords[3] - coords[1]);
            let length2 = d.x * d.x + d.y * d.y;
            if length2 <= 0.0 {
                return None;
            }
            Shape::Linear { start, direction: d * (1.0 / length2) }
        } else if coords.len() >= 6 {
            Shape::Radial { center: point(coords[3], coords[4]), radius: coords[5], focus: point(coords[0], coords[1]), focal_radius: coords[2] }
        } else {
            return None;
        };
        Some(Gradient::new(&stops, Spread::Pad, shape, matrix.invert()?))
    }

    fn set_color(&mut self, fill: bool, operands: &[Object], resources: &Dict) {
        let space = if fill { self.state.fill_space.clone() } else { self.state.stroke_space.clone() };
        let paint = if let (Space::Pattern, Some(Object::Name(name))) = (&space, operands.last()) {
            // A shading pattern (tiling patterns aren't drawn yet).
            let patterns = self.doc.get_in(resources, b"Pattern");
            let pattern = patterns.as_dict().and_then(|p| p.get(name)).map(|p| self.doc.resolve(p)).unwrap_or(Object::Null);
            match pattern.as_dict() {
                Some(p) if self.doc.get_in(p, b"PatternType").as_i64() == Some(2) => {
                    let matrix = self.doc.get_in(p, b"Matrix");
                    let values: Vec<f32> = matrix.as_array().map(|a| a.iter().map(number).collect()).unwrap_or_else(|| vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                    let to_canvas = transform_of(&values).then(&self.base);
                    match p.get(b"Shading").and_then(|s| self.gradient(s, to_canvas, resources)) {
                        Some(g) => Paint::Gradient(Rc::new(g)),
                        None => Paint::Color([0.5; 3]),
                    }
                }
                _ => Paint::Color([0.5; 3]),
            }
        } else {
            let c: Vec<f32> = operands.iter().filter_map(Object::as_f32).collect();
            Paint::Color(space.rgb(self.doc, &c))
        };
        if fill {
            self.state.fill = paint;
        } else {
            self.state.stroke = paint;
        }
    }

    fn set_space(&mut self, fill: bool, space: Space) {
        let initial = space.initial();
        let rgb = space.rgb(self.doc, &initial);
        if fill {
            (self.state.fill_space, self.state.fill) = (space, Paint::Color(rgb));
        } else {
            (self.state.stroke_space, self.state.stroke) = (space, Paint::Color(rgb));
        }
    }

    /// Fills `polygons` (canvas pixels) with `paint`.
    fn paint_polygons(&mut self, polygons: &[Vec<Point>], rule: FillRule, paint: &Paint, alpha: f32) {
        let Some(mask) = fill(polygons, rule, self.canvas.width, self.canvas.height) else { return };
        self.paint_mask(&mask, paint, alpha);
    }

    /// Paints `paint` where `mask` covers.
    fn paint_mask(&mut self, mask: &Mask, paint: &Paint, alpha: f32) {
        let opacity = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let clip = self.state.clip.clone();
        match paint {
            Paint::Color(rgb) => self.canvas.fill(mask, &Source::Solid(premultiply(to_color(*rgb), 1.0)), opacity, clip.as_deref().map(|c| c.as_slice())),
            Paint::Gradient(g) => self.canvas.fill(mask, &Source::Gradient(g), opacity, clip.as_deref().map(|c| c.as_slice())),
        }
    }

    fn tolerance(&self) -> f32 {
        0.2 / self.state.ctm.scale_factor().max(1e-6)
    }

    /// The path, flattened (user space).
    fn flattened(&self) -> Vec<(Vec<Point>, bool)> {
        self.path.flatten(self.tolerance())
    }

    fn device(&self, polygons: impl IntoIterator<Item = Vec<Point>>) -> Vec<Vec<Point>> {
        let t = self.state.ctm;
        polygons.into_iter().map(|p| p.into_iter().map(|q| t.apply(q)).collect()).collect()
    }

    /// Paints the path (filling and/or stroking), then makes it the clip if
    /// W asked.
    fn paint_path(&mut self, fill_rule: Option<FillRule>, do_stroke: bool) {
        let subpaths = self.flattened();
        if let Some(rule) = fill_rule {
            let polygons = self.device(subpaths.iter().map(|(p, _)| p.clone()));
            let paint = self.state.fill.clone();
            self.paint_polygons(&polygons, rule, &paint, self.state.fill_alpha);
        }
        if do_stroke {
            // At least a pixel wide.
            let scale = self.state.ctm.scale_factor().max(1e-6);
            let width = self.state.line_width.max(1.0 / scale);
            let style = Stroke { width, cap: self.state.cap, join: self.state.join, miter_limit: self.state.miter.max(1.0), dashes: self.state.dash.clone() };
            let outline = stroke(&subpaths, &style, self.tolerance());
            let polygons = self.device(outline);
            let paint = self.state.stroke.clone();
            self.paint_polygons(&polygons, FillRule::NonZero, &paint, self.state.stroke_alpha);
        }
        if let Some(rule) = self.pending_clip.take() {
            let polygons = self.device(subpaths.into_iter().map(|(p, _)| p));
            self.clip_to(&polygons, rule);
        }
        self.path = Path::default();
    }

    fn clip_to(&mut self, polygons: &[Vec<Point>], rule: FillRule) {
        let (w, h) = (self.canvas.width, self.canvas.height);
        // A rectangle over the whole canvas (pages often clip to their own
        // box, again and again) leaves the clip as it is.
        if let [polygon] = polygons
            && covers(polygon, w as f32, h as f32)
        {
            return;
        }
        let mut clip = vec![0u8; w * h];
        if let Some(mask) = fill(polygons, rule, w, h) {
            add_mask(&mut clip, w, &mask);
        }
        if let Some(old) = &self.state.clip {
            intersect(&mut clip, old);
        }
        self.state.clip = Some(Rc::new(clip));
    }

    fn font(&mut self, resources: &Dict, name: &[u8]) -> Option<Rc<PdfFont>> {
        let fonts = self.doc.get_in(resources, b"Font");
        let entry = fonts.as_dict()?.get(name)?.clone();
        let key = match entry {
            Object::Ref(n, _) => Some(n),
            _ => None,
        };
        if let Some(k) = key
            && let Some(f) = self.doc.fonts.borrow().get(&k)
        {
            return Some(f.clone());
        }
        let dict = self.doc.resolve(&entry);
        let font = Rc::new(PdfFont::load(self.doc, dict.as_dict()?, self.fallbacks));
        if let Some(k) = key {
            let mut fonts = self.doc.fonts.borrow_mut();
            // A file with a font for every page doesn't keep them all.
            if fonts.len() >= 64 {
                fonts.clear();
            }
            fonts.insert(k, font.clone());
        }
        Some(font)
    }

    /// Shows a string: each glyph drawn and the text matrix moved on.
    fn show(&mut self, bytes: &[u8]) {
        let Some(font) = self.state.font.clone() else { return };
        let s = &self.state;
        let (size, h_scale, rise) = (s.font_size, s.h_scale, s.rise);
        let mode = s.render_mode;
        let mut glyphs = Path::default();
        let mut placed: Vec<(GlyphMask, i32, i32)> = Vec::new();
        let step = if font.two_byte { 2 } else { 1 };
        let ctm = s.ctm;
        for chunk in bytes.chunks(step) {
            let code = chunk.iter().fold(0u32, |v, &b| v << 8 | b as u32);
            let (gid, width) = font.glyph(code);
            // Glyph units (1/64 of a font unit) to text space, then on.
            let unit = size / (64.0 * font.units_per_em);
            let glyph = Transform { a: unit * h_scale, b: 0.0, c: 0.0, d: unit, e: 0.0, f: rise }.then(&self.text_matrix).then(&ctm);
            // Filled glyphs up to 256 pixels an em come drawn from the
            // font's cache of them.
            let em = sqrt((glyph.a * glyph.d - glyph.b * glyph.c).abs()) * 64.0 * font.units_per_em;
            if mode == 0 && gid != 0 && em < 256.0 && glyph.e.is_finite() && glyph.f.is_finite() {
                if let Some(at) = glyph_mask(&font, gid, &glyph) {
                    placed.push(at);
                }
            } else if mode != 3
                && gid != 0
                && let Some(outline) = font.outline(gid)
            {
                let mut sink = GlyphSink { path: &mut glyphs, t: glyph, last: point(0.0, 0.0) };
                for cmd in &outline.cmds {
                    match *cmd {
                        Cmd::Move(x, y) => sink.move_to(x, y),
                        Cmd::Line(x, y) => sink.line_to(x, y),
                        Cmd::Quad(x1, y1, x, y) => sink.quad_to(x1, y1, x, y),
                        Cmd::Curve(x1, y1, x2, y2, x, y) => sink.curve_to(x1, y1, x2, y2, x, y),
                        Cmd::Close => sink.close(),
                    }
                }
            }
            let spacing = self.state.char_spacing + if !font.two_byte && code == 32 { self.state.word_spacing } else { 0.0 };
            let advance = (width / 1000.0 * size + spacing) * h_scale;
            self.text_matrix = Transform::translate(advance, 0.0).then(&self.text_matrix);
        }
        if !placed.is_empty() {
            self.paint_glyphs(&placed);
        }
        let polygons: Vec<Vec<Point>> = glyphs.flatten(0.2).into_iter().map(|(p, _)| p).collect();
        if polygons.is_empty() {
            return;
        }
        if matches!(mode, 0 | 2 | 4 | 6) {
            let paint = self.state.fill.clone();
            self.paint_polygons(&polygons, FillRule::NonZero, &paint, self.state.fill_alpha);
        }
        if matches!(mode, 1 | 2 | 5 | 6) {
            let style = Stroke { width: 1.0, cap: LineCap::Butt, join: LineJoin::Miter, miter_limit: 10.0, dashes: None };
            let closed: Vec<(Vec<Point>, bool)> = polygons.iter().map(|p| (p.clone(), true)).collect();
            let outline = stroke(&closed, &style, 0.2);
            let paint = self.state.stroke.clone();
            self.paint_polygons(&outline, FillRule::NonZero, &paint, self.state.stroke_alpha);
        }
        if mode >= 4 {
            self.text_clip.extend(polygons);
        }
    }

    /// Fills glyph masks placed on the canvas (their coverage added up)
    /// with the fill paint.
    fn paint_glyphs(&mut self, placed: &[(GlyphMask, i32, i32)]) {
        let (cw, ch) = (self.canvas.width as i32, self.canvas.height as i32);
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for ((m, _, _), x, y) in placed {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(x + m.width as i32);
            y1 = y1.max(y + m.height as i32);
        }
        let (x0, y0, x1, y1) = (x0.max(0), y0.max(0), x1.min(cw), y1.min(ch));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let mut data = vec![0u8; w * h];
        for ((m, _, _), x, y) in placed {
            for row in 0..m.height as i32 {
                let cy = y + row;
                if cy < y0 || cy >= y1 {
                    continue;
                }
                let (from, to) = ((*x).max(x0), (x + m.width as i32).min(x1));
                if from >= to {
                    continue;
                }
                let src = &m.data[(row as usize) * m.width + (from - x) as usize..(row as usize) * m.width + (to - x) as usize];
                let at = (cy - y0) as usize * w + (from - x0) as usize;
                for (out, &v) in data[at..at + src.len()].iter_mut().zip(src) {
                    *out = out.saturating_add(v);
                }
            }
        }
        let mask = Mask { x: x0 as usize, y: y0 as usize, width: w, height: h, data };
        let paint = self.state.fill.clone();
        self.paint_mask(&mask, &paint, self.state.fill_alpha);
    }

    fn next_line(&mut self, tx: f32, ty: f32) {
        self.line_matrix = Transform::translate(tx, ty).then(&self.line_matrix);
        self.text_matrix = self.line_matrix;
    }

    fn run(&mut self, content: &[u8], resources: &Dict, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let mut lexer = Lexer::new(content, 0);
        let mut operands: Vec<Object> = Vec::new();
        while let Some(token) = lexer.token() {
            match token {
                Token::Keyword(op) => {
                    if op == b"BI" {
                        self.inline_image(&mut lexer, resources);
                    } else {
                        self.operator(&op, &operands, resources, depth);
                    }
                    operands.clear();
                }
                other => {
                    if let Some(o) = lexer.object_from(other, 0) {
                        operands.push(o);
                    }
                    if operands.len() > 64 {
                        operands.clear();
                    }
                }
            }
        }
    }

    fn operator(&mut self, op: &[u8], o: &[Object], resources: &Dict, depth: usize) {
        let n = |i: usize| o.get(i).map_or(0.0, number);
        let p = |i: usize| point(n(i), n(i + 1));
        match op {
            b"q" => {
                if self.stack.len() < 256 {
                    self.stack.push(self.state.clone());
                }
            }
            b"Q" => {
                if let Some(s) = self.stack.pop() {
                    self.state = s;
                }
            }
            b"cm" if o.len() >= 6 => {
                let m = transform_of(&[n(0), n(1), n(2), n(3), n(4), n(5)]);
                self.state.ctm = m.then(&self.state.ctm);
            }
            b"w" => self.state.line_width = n(0),
            b"J" => self.state.cap = [LineCap::Butt, LineCap::Round, LineCap::Square][(n(0) as usize).min(2)],
            b"j" => self.state.join = [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel][(n(0) as usize).min(2)],
            b"M" => self.state.miter = n(0),
            b"d" => {
                let dashes: Vec<f32> = o.first().and_then(Object::as_array).map(|a| a.iter().map(number).collect()).unwrap_or_default();
                self.state.dash = if dashes.is_empty() || dashes.iter().all(|&d| d <= 0.0) {
                    None
                } else {
                    let even = if dashes.len() % 2 == 1 { [dashes.clone(), dashes].concat() } else { dashes };
                    Some((even, n(1)))
                };
            }
            b"gs" => {
                if let Some(Object::Name(name)) = o.first() {
                    let states = self.doc.get_in(resources, b"ExtGState");
                    if let Some(gs) = states.as_dict().and_then(|s| s.get(name)).map(|g| self.doc.resolve(g)) {
                        self.ext_state(gs.as_dict().cloned().unwrap_or_default());
                    }
                }
            }
            // Paths.
            b"m" => {
                self.current = p(0);
                self.start = self.current;
                self.path.move_to(self.current);
            }
            b"l" => {
                self.current = p(0);
                self.path.line_to(self.current);
            }
            b"c" => {
                self.path.cubic_to(p(0), p(2), p(4));
                self.current = p(4);
            }
            b"v" => {
                self.path.cubic_to(self.current, p(0), p(2));
                self.current = p(2);
            }
            b"y" => {
                self.path.cubic_to(p(0), p(2), p(2));
                self.current = p(2);
            }
            b"h" => {
                self.path.close();
                self.current = self.start;
            }
            b"re" => {
                let (x, y, w, h) = (n(0), n(1), n(2), n(3));
                self.path.move_to(point(x, y));
                self.path.line_to(point(x + w, y));
                self.path.line_to(point(x + w, y + h));
                self.path.line_to(point(x, y + h));
                self.path.close();
                self.current = point(x, y);
                self.start = self.current;
            }
            b"S" => self.paint_path(None, true),
            b"s" => {
                self.path.close();
                self.paint_path(None, true);
            }
            b"f" | b"F" => self.paint_path(Some(FillRule::NonZero), false),
            b"f*" => self.paint_path(Some(FillRule::EvenOdd), false),
            b"B" => self.paint_path(Some(FillRule::NonZero), true),
            b"B*" => self.paint_path(Some(FillRule::EvenOdd), true),
            b"b" => {
                self.path.close();
                self.paint_path(Some(FillRule::NonZero), true);
            }
            b"b*" => {
                self.path.close();
                self.paint_path(Some(FillRule::EvenOdd), true);
            }
            b"n" => self.paint_path(None, false),
            b"W" => self.pending_clip = Some(FillRule::NonZero),
            b"W*" => self.pending_clip = Some(FillRule::EvenOdd),
            // Colours.
            b"CS" | b"cs" => {
                let space = self.space(o.first().unwrap_or(&Object::Null), resources, 0);
                self.set_space(op == b"cs", space);
            }
            b"SC" | b"SCN" => self.set_color(false, o, resources),
            b"sc" | b"scn" => self.set_color(true, o, resources),
            b"G" | b"g" => {
                self.set_space(op == b"g", Space::Gray);
                self.set_color(op == b"g", o, resources);
            }
            b"RG" | b"rg" => {
                self.set_space(op == b"rg", Space::Rgb);
                self.set_color(op == b"rg", o, resources);
            }
            b"K" | b"k" => {
                self.set_space(op == b"k", Space::Cmyk);
                self.set_color(op == b"k", o, resources);
            }
            b"sh" => {
                if let Some(Object::Name(name)) = o.first() {
                    let shadings = self.doc.get_in(resources, b"Shading");
                    let shading = shadings.as_dict().and_then(|s| s.get(name)).cloned().unwrap_or(Object::Null);
                    if let Some(g) = self.gradient(&shading, self.state.ctm, resources) {
                        let (w, h) = (self.canvas.width as f32, self.canvas.height as f32);
                        let all = vec![vec![point(0.0, 0.0), point(w, 0.0), point(w, h), point(0.0, h)]];
                        let alpha = self.state.fill_alpha;
                        self.paint_polygons(&all, FillRule::NonZero, &Paint::Gradient(Rc::new(g)), alpha);
                    }
                }
            }
            // Text.
            b"BT" => {
                self.text_matrix = Transform::default();
                self.line_matrix = Transform::default();
                self.text_clip.clear();
            }
            b"ET" => {
                if !self.text_clip.is_empty() {
                    let polygons = core::mem::take(&mut self.text_clip);
                    self.clip_to(&polygons, FillRule::NonZero);
                }
            }
            b"Tc" => self.state.char_spacing = n(0),
            b"Tw" => self.state.word_spacing = n(0),
            b"Tz" => self.state.h_scale = n(0) / 100.0,
            b"TL" => self.state.leading = n(0),
            b"Ts" => self.state.rise = n(0),
            b"Tr" => self.state.render_mode = n(0) as i64,
            b"Tf" => {
                if let Some(Object::Name(name)) = o.first() {
                    self.state.font = self.font(resources, name);
                }
                self.state.font_size = n(1);
            }
            b"Td" => self.next_line(n(0), n(1)),
            b"TD" => {
                self.state.leading = -n(1);
                self.next_line(n(0), n(1));
            }
            b"Tm" if o.len() >= 6 => {
                self.line_matrix = transform_of(&[n(0), n(1), n(2), n(3), n(4), n(5)]);
                self.text_matrix = self.line_matrix;
            }
            b"T*" => self.next_line(0.0, -self.state.leading),
            b"Tj" => {
                if let Some(s) = o.first().and_then(Object::as_bytes) {
                    self.show(s);
                }
            }
            b"'" => {
                self.next_line(0.0, -self.state.leading);
                if let Some(s) = o.first().and_then(Object::as_bytes) {
                    self.show(s);
                }
            }
            b"\"" => {
                self.state.word_spacing = n(0);
                self.state.char_spacing = n(1);
                self.next_line(0.0, -self.state.leading);
                if let Some(s) = o.get(2).and_then(Object::as_bytes) {
                    self.show(s);
                }
            }
            b"TJ" => {
                for item in o.first().and_then(Object::as_array).unwrap_or(&[]) {
                    match item {
                        Object::String(s) => self.show(s),
                        other => {
                            let adjust = number(other);
                            let tx = -adjust / 1000.0 * self.state.font_size * self.state.h_scale;
                            self.text_matrix = Transform::translate(tx, 0.0).then(&self.text_matrix);
                        }
                    }
                }
            }
            // Pictures and forms.
            b"Do" => {
                if let Some(Object::Name(name)) = o.first() {
                    let objects = self.doc.get_in(resources, b"XObject");
                    if let Some(Object::Stream(s)) = objects.as_dict().and_then(|x| x.get(name)).map(|x| self.doc.resolve(x)) {
                        match s.dict.get(b"Subtype").and_then(Object::as_name) {
                            Some(b"Image") => self.image(&s, resources),
                            Some(b"Form") => self.form(&s, resources, depth),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn ext_state(&mut self, gs: Dict) {
        for (key, value) in &gs.0 {
            let value = self.doc.resolve(value);
            match key.as_slice() {
                b"LW" => self.state.line_width = number(&value),
                b"LC" => self.state.cap = [LineCap::Butt, LineCap::Round, LineCap::Square][(number(&value) as usize).min(2)],
                b"LJ" => self.state.join = [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel][(number(&value) as usize).min(2)],
                b"ML" => self.state.miter = number(&value),
                b"CA" => self.state.stroke_alpha = number(&value),
                b"ca" => self.state.fill_alpha = number(&value),
                _ => {}
            }
        }
    }

    fn form(&mut self, stream: &Stream, resources: &Dict, depth: usize) {
        let Ok(content) = self.doc.decode(stream) else { return };
        let dict = &stream.dict;
        let saved = (self.state.clone(), self.stack.len());
        let matrix: Vec<f32> = self.doc.get_in(dict, b"Matrix").as_array().map(|a| a.iter().map(number).collect()).unwrap_or_default();
        if matrix.len() == 6 {
            self.state.ctm = transform_of(&matrix).then(&self.state.ctm);
        }
        let bbox: Vec<f32> = self.doc.get_in(dict, b"BBox").as_array().map(|a| a.iter().map(|o| number(&self.doc.resolve(o))).collect()).unwrap_or_default();
        if bbox.len() == 4 {
            let t = self.state.ctm;
            let corners = [point(bbox[0], bbox[1]), point(bbox[2], bbox[1]), point(bbox[2], bbox[3]), point(bbox[0], bbox[3])];
            let polygon = corners.iter().map(|&c| t.apply(c)).collect();
            self.clip_to(&[polygon], FillRule::NonZero);
        }
        let own = self.doc.get_in(dict, b"Resources");
        let resources = own.as_dict().unwrap_or(resources).clone();
        let path = core::mem::take(&mut self.path);
        self.run(&content, &resources, depth + 1);
        self.path = path;
        self.stack.truncate(saved.1);
        self.state = saved.0;
    }

    /// An image XObject (or inline image) drawn in the unit square.
    fn image(&mut self, stream: &Stream, resources: &Dict) {
        let dict = &stream.dict;
        let mask_image = self.doc.get_in(dict, b"ImageMask") == Object::Bool(true) || self.doc.get_in(dict, b"IM") == Object::Bool(true);
        let Some((mut pixels, w, h)) = self.image_pixels(stream, resources, mask_image) else { return };
        // A soft mask: its greys are the picture's alpha.
        if let Object::Stream(soft) = self.doc.get_in(dict, b"SMask")
            && let Some((alpha, sw, sh)) = self.image_pixels(&soft, resources, false)
        {
            for y in 0..h {
                for x in 0..w {
                    let a = alpha[(y * sh / h) * sw + x * sw / w] & 0xFF;
                    let p = &mut pixels[y * w + x];
                    let scale = |c: u32| c * a / 255;
                    *p = a << 24 | scale(*p >> 16 & 0xFF) << 16 | scale(*p >> 8 & 0xFF) << 8 | scale(*p & 0xFF);
                }
            }
        }
        let t = self.state.ctm;
        let to_canvas = Transform::scale(1.0 / w as f32, -1.0 / h as f32).then(&Transform::translate(0.0, 1.0)).then(&t);
        let Some(sampler) = Sampler::new(pixels, w, h, to_canvas, false, true) else { return };
        let square = vec![[point(0.0, 0.0), point(1.0, 0.0), point(1.0, 1.0), point(0.0, 1.0)].iter().map(|&c| t.apply(c)).collect()];
        let Some(mask) = fill(&square, FillRule::NonZero, self.canvas.width, self.canvas.height) else { return };
        let opacity = (self.state.fill_alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let clip = self.state.clip.clone();
        self.canvas.fill(&mask, &Source::Picture(&sampler), opacity, clip.as_deref().map(|c| c.as_slice()));
    }

    /// An image's pixels (premultiplied 0xAARRGGBB), width and height.
    fn image_pixels(&self, stream: &Stream, resources: &Dict, mask_image: bool) -> Option<(Vec<u32>, usize, usize)> {
        let dict = &stream.dict;
        let get = |long: &[u8], short: &[u8]| {
            let v = self.doc.get_in(dict, long);
            if v == Object::Null { self.doc.get_in(dict, short) } else { v }
        };
        let w = get(b"Width", b"W").as_i64()?.clamp(1, 1 << 16) as usize;
        let h = get(b"Height", b"H").as_i64()?.clamp(1, 1 << 16) as usize;
        if w * h > MAX_PIXELS {
            return None;
        }
        let (data, codec) = self.doc.decode_with_codec(stream).ok()?;
        match codec {
            Some(Codec::Jpeg) => {
                let samples = genesis_image::jpeg::decode_samples_with(&data, self.run).ok()?;
                // "Decode [1 0 ...]" inverts: Adobe's CMYK, and some scans.
                let decode: Vec<f32> = get(b"Decode", b"D").as_array().map(|a| a.iter().map(number).collect()).unwrap_or_default();
                let invert = decode.first() == Some(&1.0);
                let pixels = if samples.channels == 4 {
                    let mut last = ([0u8; 4], None);
                    samples
                        .data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|p| {
                            if last.1.is_some() && last.0 == *p {
                                return last.1.unwrap_or(0);
                            }
                            let v = |b: u8| if invert { 1.0 - b as f32 / 255.0 } else { b as f32 / 255.0 };
                            let pixel = rgb_pixel(cmyk_to_rgb([v(p[0]), v(p[1]), v(p[2]), v(p[3])]));
                            last = (*p, Some(pixel));
                            pixel
                        })
                        .collect()
                } else {
                    samples.to_image().pixels.iter().map(|&p| if invert { 0xFF00_0000 | !p & 0x00FF_FFFF } else { p | 0xFF00_0000 }).collect()
                };
                return Some((pixels, samples.width, samples.height));
            }
            Some(Codec::Other) => {
                // A codec not read yet (JPEG 2000, fax, JBIG2): a light grey.
                return Some((vec![0xFFD8_D8D8], 1, 1));
            }
            None => {}
        }
        let bits = if mask_image { 1 } else { get(b"BitsPerComponent", b"BPC").as_i64().unwrap_or(8).clamp(1, 16) as usize };
        let decode: Vec<f32> = get(b"Decode", b"D").as_array().map(|a| a.iter().map(number).collect()).unwrap_or_default();
        if mask_image {
            // Stencil: paint the fill colour where samples are 0 (or 1, if
            // Decode is [1 0]).
            let paint_where = if decode.first() == Some(&1.0) { 1 } else { 0 };
            let Paint::Color(rgb) = self.state.fill.clone() else { return None };
            let colour = premultiply(to_color(rgb), 1.0);
            let row = w.div_ceil(8);
            let mut pixels = vec![0u32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let byte = data.get(y * row + x / 8).copied().unwrap_or(0);
                    if (byte >> (7 - x % 8)) & 1 == paint_where {
                        pixels[y * w + x] = colour;
                    }
                }
            }
            return Some((pixels, w, h));
        }
        let space_object = get(b"ColorSpace", b"CS");
        let space = self.space(&space_object, resources, 0);
        let n = space.components();
        let row = (w * n * bits).div_ceil(8);
        let max = ((1u32 << bits) - 1) as f32;
        let indexed = matches!(space, Space::Indexed(..));
        let mut pixels = vec![0u32; w * h];
        if n == 0 || n > MAX_COMPONENTS {
            return None;
        }
        let mut c = [0f32; MAX_COMPONENTS];
        // Fast paths for the common 8-bit greys and colours.
        if bits == 8 && decode.is_empty() && matches!(space, Space::Gray | Space::Rgb) {
            for y in 0..h {
                let line = data.get(y * row..(y + 1) * row).unwrap_or(&[]);
                for x in 0..w {
                    let at = x * n;
                    let (r, g, b) = if n == 1 {
                        let v = line.get(at).copied().unwrap_or(0) as u32;
                        (v, v, v)
                    } else {
                        (line.get(at).copied().unwrap_or(0) as u32, line.get(at + 1).copied().unwrap_or(0) as u32, line.get(at + 2).copied().unwrap_or(0) as u32)
                    };
                    pixels[y * w + x] = 0xFF00_0000 | r << 16 | g << 8 | b;
                }
            }
            return Some((pixels, w, h));
        }
        let ranges: Vec<(f32, f32)> = (0..n)
            .map(|k| match (decode.get(2 * k), decode.get(2 * k + 1)) {
                (Some(&a), Some(&b)) => (a, b),
                _ if indexed => (0.0, max),
                _ => (0.0, 1.0),
            })
            .collect();
        // An indexed image's colours, worked out once (when Decode leaves
        // its indices as they are).
        let palette: Option<Vec<u32>> = match &space {
            Space::Indexed(_, high, _) if ranges[0] == (0.0, max) => Some((0..=(*high).min(4095)).map(|i| rgb_pixel(space.rgb(self.doc, &[i as f32]))).collect()),
            _ => None,
        };
        // A pixel the same as the one before has its colour.
        let mut raw = [0u32; MAX_COMPONENTS];
        let mut last: Option<([u32; MAX_COMPONENTS], u32)> = None;
        for y in 0..h {
            let line = data.get(y * row..).unwrap_or(&[]);
            for x in 0..w {
                for (k, v) in raw[..n].iter_mut().enumerate() {
                    *v = if bits == 8 {
                        line.get(x * n + k).copied().unwrap_or(0) as u32
                    } else {
                        let bit = (x * n + k) * bits;
                        let mut v = 0u32;
                        for b in 0..bits {
                            let at = bit + b;
                            let byte = line.get(at / 8).copied().unwrap_or(0);
                            v = v << 1 | ((byte >> (7 - at % 8)) & 1) as u32;
                        }
                        v
                    };
                }
                let pixel = match (&palette, last) {
                    (Some(colours), _) => *colours.get(raw[0] as usize).or(colours.last()).unwrap_or(&0xFF00_0000),
                    (None, Some((seen, colour))) if seen[..n] == raw[..n] => colour,
                    _ => {
                        for k in 0..n {
                            let (d0, d1) = ranges[k];
                            c[k] = d0 + raw[k] as f32 / max * (d1 - d0);
                        }
                        let colour = rgb_pixel(space.rgb(self.doc, &c[..n]));
                        last = Some((raw, colour));
                        colour
                    }
                };
                pixels[y * w + x] = pixel;
            }
        }
        Some((pixels, w, h))
    }

    /// BI ... ID data EI: an image in the content stream.
    fn inline_image(&mut self, lexer: &mut Lexer, resources: &Dict) {
        let mut dict = Dict::default();
        loop {
            match lexer.token() {
                Some(Token::Keyword(k)) if k == b"ID" => break,
                Some(Token::Object(Object::Name(key))) => {
                    let value = lexer.token().and_then(|t| lexer.object_from(t, 0)).unwrap_or(Object::Null);
                    dict.0.push((key, value));
                }
                None => return,
                _ => {}
            }
        }
        // One white-space byte, then the data, up to "EI" between spaces.
        let start = lexer.at + 1;
        let data = lexer.data;
        let mut end = start;
        while end + 2 <= data.len() {
            if &data[end..end + 2] == b"EI" && (end == 0 || crate::object::is_white(data[end - 1])) && data.get(end + 2).is_none_or(|&b| crate::object::is_white(b)) {
                break;
            }
            end += 1;
        }
        lexer.at = (end + 2).min(data.len());
        let mut body = data[start.min(end)..end].to_vec();
        while body.last().is_some_and(|&b| crate::object::is_white(b)) && body.len() > 1 {
            body.pop();
        }
        // Abbreviations: F for Filter, DP for DecodeParms (filters too).
        let expand = |v: &Object| -> Object {
            let name = |n: &[u8]| -> Object {
                Object::Name(
                    match n {
                        b"AHx" => &b"ASCIIHexDecode"[..],
                        b"A85" => b"ASCII85Decode",
                        b"LZW" => b"LZWDecode",
                        b"Fl" => b"FlateDecode",
                        b"RL" => b"RunLengthDecode",
                        b"DCT" => b"DCTDecode",
                        b"G" => b"DeviceGray",
                        b"RGB" => b"DeviceRGB",
                        b"CMYK" => b"DeviceCMYK",
                        b"I" => b"Indexed",
                        other => other,
                    }
                    .to_vec(),
                )
            };
            match v {
                Object::Name(n) => name(n),
                Object::Array(a) => Object::Array(a.iter().map(|o| if let Object::Name(n) = o { name(n) } else { o.clone() }).collect()),
                other => other.clone(),
            }
        };
        let mut full = Dict::default();
        for (k, v) in dict.0 {
            let key = match k.as_slice() {
                b"F" => b"Filter".to_vec(),
                b"DP" => b"DecodeParms".to_vec(),
                b"CS" => b"ColorSpace".to_vec(),
                _ => k,
            };
            full.0.push((key, expand(&v)));
        }
        let stream = Stream { dict: full, data: body };
        self.image(&stream, resources);
    }
}
