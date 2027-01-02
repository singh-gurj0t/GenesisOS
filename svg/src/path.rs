//! Geometry: points, affine transforms (and SVG's `transform` lists), paths
//! (SVG's path data, every command, arcs turned into Béziers), and
//! flattening paths into polygons.

use alloc::vec::Vec;
use core::f32::consts::PI;

use crate::math::{ceil, hypot, sin_cos, sqrt, tan};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

pub const fn point(x: f32, y: f32) -> Point {
    Point { x, y }
}

impl core::ops::Add for Point {
    type Output = Point;
    fn add(self, o: Point) -> Point {
        point(self.x + o.x, self.y + o.y)
    }
}

impl core::ops::Sub for Point {
    type Output = Point;
    fn sub(self, o: Point) -> Point {
        point(self.x - o.x, self.y - o.y)
    }
}

impl core::ops::Mul<f32> for Point {
    type Output = Point;
    fn mul(self, s: f32) -> Point {
        point(self.x * s, self.y * s)
    }
}

impl Point {
    pub fn length(self) -> f32 {
        hypot(self.x, self.y)
    }

    pub fn dot(self, o: Point) -> f32 {
        self.x * o.x + self.y * o.y
    }

    pub fn cross(self, o: Point) -> f32 {
        self.x * o.y - self.y * o.x
    }

    pub fn lerp(self, o: Point, t: f32) -> Point {
        point(self.x + (o.x - self.x) * t, self.y + (o.y - self.y) * t)
    }
}

/// An affine transform: (x, y) goes to (a x + c y + e, b x + d y + f).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform = Transform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub fn translate(x: f32, y: f32) -> Transform {
        Transform { e: x, f: y, ..Transform::IDENTITY }
    }

    pub fn scale(x: f32, y: f32) -> Transform {
        Transform { a: x, d: y, ..Transform::IDENTITY }
    }

    pub fn rotate(degrees: f32) -> Transform {
        let (s, c) = sin_cos(degrees * PI / 180.0);
        Transform { a: c, b: s, c: -s, d: c, e: 0.0, f: 0.0 }
    }

    /// `self` applied after `inner`: points go through `inner` first.
    pub fn then(&self, outer: &Transform) -> Transform {
        Transform {
            a: outer.a * self.a + outer.c * self.b,
            b: outer.b * self.a + outer.d * self.b,
            c: outer.a * self.c + outer.c * self.d,
            d: outer.b * self.c + outer.d * self.d,
            e: outer.a * self.e + outer.c * self.f + outer.e,
            f: outer.b * self.e + outer.d * self.f + outer.f,
        }
    }

    /// `inner` applied first, then `self` (as SVG nests transforms).
    pub fn pre(&self, inner: &Transform) -> Transform {
        inner.then(self)
    }

    pub fn apply(&self, p: Point) -> Point {
        point(self.a * p.x + self.c * p.y + self.e, self.b * p.x + self.d * p.y + self.f)
    }

    pub fn determinant(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    pub fn invert(&self) -> Option<Transform> {
        let det = self.determinant();
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Transform { a, b, c, d, e: -(a * self.e + c * self.f), f: -(b * self.e + d * self.f) })
    }

    /// How much it stretches lengths, at most.
    pub fn scale_factor(&self) -> f32 {
        sqrt((self.a * self.a + self.b * self.b).max(self.c * self.c + self.d * self.d))
    }
}

// ---------------------------------------------------------------------------
// Numbers in SVG's attribute syntax.

/// A scanner over numbers separated by spaces and commas.
pub struct Numbers<'a> {
    text: &'a [u8],
    pub at: usize,
}

impl<'a> Numbers<'a> {
    pub fn new(text: &'a str) -> Self {
        Numbers { text: text.as_bytes(), at: 0 }
    }

    pub fn skip_separators(&mut self) {
        while self.at < self.text.len() && (self.text[self.at].is_ascii_whitespace() || self.text[self.at] == b',') {
            self.at += 1;
        }
    }

    pub fn peek(&mut self) -> Option<u8> {
        self.skip_separators();
        self.text.get(self.at).copied()
    }

    pub fn number(&mut self) -> Option<f32> {
        self.skip_separators();
        let start = self.at;
        let t = self.text;
        let mut i = start;
        if i < t.len() && (t[i] == b'+' || t[i] == b'-') {
            i += 1;
        }
        let digits = i;
        while i < t.len() && t[i].is_ascii_digit() {
            i += 1;
        }
        if i < t.len() && t[i] == b'.' {
            i += 1;
            while i < t.len() && t[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i == digits || (i == digits + 1 && t[digits] == b'.') {
            return None;
        }
        if i < t.len() && (t[i] == b'e' || t[i] == b'E') {
            let mut j = i + 1;
            if j < t.len() && (t[j] == b'+' || t[j] == b'-') {
                j += 1;
            }
            if j < t.len() && t[j].is_ascii_digit() {
                while j < t.len() && t[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        let value = core::str::from_utf8(&t[start..i]).ok()?.parse::<f32>().ok()?;
        self.at = i;
        value.is_finite().then_some(value)
    }

    /// An arc's flag: a lone `0` or `1`.
    fn flag(&mut self) -> Option<bool> {
        self.skip_separators();
        let flag = match self.text.get(self.at)? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.at += 1;
        Some(flag)
    }
}

/// Parses a `transform` attribute: a list of matrix, translate, scale,
/// rotate, skewX and skewY.
pub fn parse_transform(text: &str) -> Transform {
    let mut result = Transform::IDENTITY;
    let mut rest = text.trim();
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim_matches(|c: char| c.is_whitespace() || c == ',');
        let Some(close) = rest[open..].find(')') else { break };
        let mut numbers = Numbers::new(&rest[open + 1..open + close]);
        let mut v = alloc::vec::Vec::new();
        while let Some(n) = numbers.number() {
            v.push(n);
        }
        let t = match (name, v.len()) {
            ("matrix", 6) => Transform { a: v[0], b: v[1], c: v[2], d: v[3], e: v[4], f: v[5] },
            ("translate", 1) => Transform::translate(v[0], 0.0),
            ("translate", 2) => Transform::translate(v[0], v[1]),
            ("scale", 1) => Transform::scale(v[0], v[0]),
            ("scale", 2) => Transform::scale(v[0], v[1]),
            ("rotate", 1) => Transform::rotate(v[0]),
            ("rotate", 3) => Transform::translate(v[1], v[2]).pre(&Transform::rotate(v[0])).pre(&Transform::translate(-v[1], -v[2])),
            ("skewX", 1) => Transform { c: tan(v[0] * PI / 180.0), ..Transform::IDENTITY },
            ("skewY", 1) => Transform { b: tan(v[0] * PI / 180.0), ..Transform::IDENTITY },
            // A broken list counts as none at all.
            _ => return Transform::IDENTITY,
        };
        result = result.pre(&t);
        rest = &rest[open + close + 1..];
    }
    result
}

// ---------------------------------------------------------------------------
// Paths.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Move(Point),
    Line(Point),
    Quad(Point, Point),
    Cubic(Point, Point, Point),
    Close,
}

#[derive(Clone, Debug, Default)]
pub struct Path {
    pub segments: Vec<Segment>,
}

impl Path {
    pub fn move_to(&mut self, p: Point) {
        self.segments.push(Segment::Move(p));
    }
    pub fn line_to(&mut self, p: Point) {
        self.segments.push(Segment::Line(p));
    }
    pub fn cubic_to(&mut self, a: Point, b: Point, p: Point) {
        self.segments.push(Segment::Cubic(a, b, p));
    }
    pub fn close(&mut self) {
        self.segments.push(Segment::Close);
    }

    /// Appends an elliptical arc from `from` (SVG's arc syntax, implementation
    /// notes F.6), as cubic Béziers.
    #[allow(clippy::too_many_arguments)]
    pub fn arc_to(&mut self, from: Point, rx: f32, ry: f32, rotation: f32, large: bool, sweep: bool, to: Point) {
        if from == to {
            return;
        }
        let (mut rx, mut ry) = (rx.abs(), ry.abs());
        if rx == 0.0 || ry == 0.0 {
            self.line_to(to);
            return;
        }
        let (s, c) = sin_cos(rotation * PI / 180.0);
        let (dx, dy) = ((from.x - to.x) / 2.0, (from.y - to.y) / 2.0);
        let (x1, y1) = (c * dx + s * dy, -s * dx + c * dy);
        let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
        if lambda > 1.0 {
            let grow = sqrt(lambda);
            rx *= grow;
            ry *= grow;
        }
        let numerator = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
        let denominator = rx * rx * y1 * y1 + ry * ry * x1 * x1;
        let mut coefficient = if denominator == 0.0 { 0.0 } else { sqrt((numerator / denominator).max(0.0)) };
        if large == sweep {
            coefficient = -coefficient;
        }
        let (cx1, cy1) = (coefficient * rx * y1 / ry, -coefficient * ry * x1 / rx);
        let center = point(c * cx1 - s * cy1 + (from.x + to.x) / 2.0, s * cx1 + c * cy1 + (from.y + to.y) / 2.0);
        let angle = |u: Point, v: Point| crate::math::atan2(u.cross(v), u.dot(v));
        let start_vector = point((x1 - cx1) / rx, (y1 - cy1) / ry);
        let end_vector = point((-x1 - cx1) / rx, (-y1 - cy1) / ry);
        let start = angle(point(1.0, 0.0), start_vector);
        let mut sweep_angle = angle(start_vector, end_vector);
        if !sweep && sweep_angle > 0.0 {
            sweep_angle -= 2.0 * PI;
        } else if sweep && sweep_angle < 0.0 {
            sweep_angle += 2.0 * PI;
        }
        let pieces = ceil((sweep_angle.abs() / (PI / 2.0)) - 0.001).max(1.0) as usize;
        let step = sweep_angle / pieces as f32;
        let k = 4.0 / 3.0 * tan(step / 4.0);
        let map = |u: f32, v: f32| point(center.x + rx * u * c - ry * v * s, center.y + rx * u * s + ry * v * c);
        let (mut sin0, mut cos0) = sin_cos(start);
        for i in 0..pieces {
            let (sin1, cos1) = sin_cos(start + step * (i + 1) as f32);
            let end = if i + 1 == pieces { to } else { map(cos1, sin1) };
            self.cubic_to(map(cos0 - k * sin0, sin0 + k * cos0), map(cos1 + k * sin1, sin1 - k * cos1), end);
            (sin0, cos0) = (sin1, cos1);
        }
    }

    /// An ellipse, as four Béziers.
    pub fn ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32) {
        const K: f32 = 0.552_284_8;
        let (kx, ky) = (rx * K, ry * K);
        self.move_to(point(cx + rx, cy));
        self.cubic_to(point(cx + rx, cy + ky), point(cx + kx, cy + ry), point(cx, cy + ry));
        self.cubic_to(point(cx - kx, cy + ry), point(cx - rx, cy + ky), point(cx - rx, cy));
        self.cubic_to(point(cx - rx, cy - ky), point(cx - kx, cy - ry), point(cx, cy - ry));
        self.cubic_to(point(cx + kx, cy - ry), point(cx + rx, cy - ky), point(cx + rx, cy));
        self.close();
    }

    /// A rectangle, its corners rounded by `rx` and `ry`.
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) {
        if rx <= 0.0 || ry <= 0.0 {
            self.move_to(point(x, y));
            self.line_to(point(x + w, y));
            self.line_to(point(x + w, y + h));
            self.line_to(point(x, y + h));
            self.close();
            return;
        }
        const K: f32 = 1.0 - 0.552_284_8;
        let (kx, ky) = (rx * K, ry * K);
        self.move_to(point(x + rx, y));
        self.line_to(point(x + w - rx, y));
        self.cubic_to(point(x + w - kx, y), point(x + w, y + ky), point(x + w, y + ry));
        self.line_to(point(x + w, y + h - ry));
        self.cubic_to(point(x + w, y + h - ky), point(x + w - kx, y + h), point(x + w - rx, y + h));
        self.line_to(point(x + rx, y + h));
        self.cubic_to(point(x + kx, y + h), point(x, y + h - ky), point(x, y + h - ry));
        self.line_to(point(x, y + ry));
        self.cubic_to(point(x, y + ky), point(x + kx, y), point(x + rx, y));
        self.close();
    }

    /// The path in another coordinate system.
    pub fn transformed(&self, t: &Transform) -> Path {
        let map = |p: Point| t.apply(p);
        Path {
            segments: self
                .segments
                .iter()
                .map(|s| match *s {
                    Segment::Move(p) => Segment::Move(map(p)),
                    Segment::Line(p) => Segment::Line(map(p)),
                    Segment::Quad(a, p) => Segment::Quad(map(a), map(p)),
                    Segment::Cubic(a, b, p) => Segment::Cubic(map(a), map(b), map(p)),
                    Segment::Close => Segment::Close,
                })
                .collect(),
        }
    }

    /// The path as polylines, curves cut into lines no further than
    /// `tolerance` from them; each with whether it was closed.
    pub fn flatten(&self, tolerance: f32) -> Vec<(Vec<Point>, bool)> {
        let mut out: Vec<(Vec<Point>, bool)> = Vec::new();
        let mut current: Vec<Point> = Vec::new();
        let mut start = point(0.0, 0.0);
        let mut last = point(0.0, 0.0);
        let finish = |current: &mut Vec<Point>, out: &mut Vec<(Vec<Point>, bool)>, closed: bool| {
            if !current.is_empty() {
                out.push((core::mem::take(current), closed));
            }
        };
        for segment in &self.segments {
            match *segment {
                Segment::Move(p) => {
                    finish(&mut current, &mut out, false);
                    current.push(p);
                    start = p;
                    last = p;
                }
                Segment::Line(p) => {
                    if current.is_empty() {
                        current.push(last);
                    }
                    current.push(p);
                    last = p;
                }
                Segment::Quad(a, p) => {
                    if current.is_empty() {
                        current.push(last);
                    }
                    let dd = (last - a * 2.0 + p).length();
                    let n = (ceil(sqrt(dd * 0.25 / tolerance)) as usize).clamp(1, 500);
                    for i in 1..n {
                        let t = i as f32 / n as f32;
                        let (u, v) = (last.lerp(a, t), a.lerp(p, t));
                        current.push(u.lerp(v, t));
                    }
                    current.push(p);
                    last = p;
                }
                Segment::Cubic(a, b, p) => {
                    if current.is_empty() {
                        current.push(last);
                    }
                    let dd = (last - a * 2.0 + b).length().max((a - b * 2.0 + p).length());
                    let n = (ceil(sqrt(dd * 0.75 / tolerance)) as usize).clamp(1, 500);
                    for i in 1..n {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                        current.push(point(w0 * last.x + w1 * a.x + w2 * b.x + w3 * p.x, w0 * last.y + w1 * a.y + w2 * b.y + w3 * p.y));
                    }
                    current.push(p);
                    last = p;
                }
                Segment::Close => {
                    if current.is_empty() {
                        current.push(last);
                    }
                    finish(&mut current, &mut out, true);
                    last = start;
                }
            }
        }
        finish(&mut current, &mut out, false);
        out
    }

    /// The smallest rectangle holding the path: (left, top, right, bottom),
    /// from the curves' end points and extremes.
    pub fn bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let mut bounds: Option<(f32, f32, f32, f32)> = None;
        let mut add = |p: Point| {
            bounds = Some(match bounds {
                None => (p.x, p.y, p.x, p.y),
                Some((l, t, r, b)) => (l.min(p.x), t.min(p.y), r.max(p.x), b.max(p.y)),
            });
        };
        let (mut start, mut last) = (point(0.0, 0.0), point(0.0, 0.0));
        for segment in &self.segments {
            match *segment {
                Segment::Move(p) => {
                    add(p);
                    start = p;
                    last = p;
                }
                Segment::Line(p) => {
                    add(last);
                    add(p);
                    last = p;
                }
                Segment::Quad(a, p) => {
                    add(last);
                    add(p);
                    // Where the derivative is zero, on each axis.
                    for axis in [0, 1] {
                        let (p0, p1, p2) = if axis == 0 { (last.x, a.x, p.x) } else { (last.y, a.y, p.y) };
                        let denominator = p0 - 2.0 * p1 + p2;
                        if denominator != 0.0 {
                            let t = (p0 - p1) / denominator;
                            if t > 0.0 && t < 1.0 {
                                let (u, v) = (last.lerp(a, t), a.lerp(p, t));
                                add(u.lerp(v, t));
                            }
                        }
                    }
                    last = p;
                }
                Segment::Cubic(a, b, p) => {
                    add(last);
                    add(p);
                    for axis in [0, 1] {
                        let (p0, p1, p2, p3) = if axis == 0 { (last.x, a.x, b.x, p.x) } else { (last.y, a.y, b.y, p.y) };
                        // The derivative, a quadratic: qa t² + qb t + qc.
                        let qa = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
                        let qb = 2.0 * (p0 - 2.0 * p1 + p2);
                        let qc = p1 - p0;
                        let mut roots = [f32::NAN; 2];
                        if qa.abs() < 1e-12 {
                            if qb != 0.0 {
                                roots[0] = -qc / qb;
                            }
                        } else {
                            let discriminant = qb * qb - 4.0 * qa * qc;
                            if discriminant >= 0.0 {
                                let root = sqrt(discriminant);
                                roots = [(-qb + root) / (2.0 * qa), (-qb - root) / (2.0 * qa)];
                            }
                        }
                        for t in roots {
                            if t > 0.0 && t < 1.0 {
                                let u = 1.0 - t;
                                let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                                add(point(w0 * last.x + w1 * a.x + w2 * b.x + w3 * p.x, w0 * last.y + w1 * a.y + w2 * b.y + w3 * p.y));
                            }
                        }
                    }
                    last = p;
                }
                Segment::Close => last = start,
            }
        }
        bounds
    }
}

/// Parses SVG path data, up to the first error (as SVG asks).
pub fn parse_path(data: &str) -> Path {
    let mut path = Path::default();
    let mut numbers = Numbers::new(data);
    let mut current = point(0.0, 0.0);
    let mut start = point(0.0, 0.0);
    // The last control point, for S and T.
    let mut last_cubic: Option<Point> = None;
    let mut last_quad: Option<Point> = None;
    let mut command = 0u8;
    let mut first_after_move = false;
    loop {
        let Some(next) = numbers.peek() else { break };
        if next.is_ascii_alphabetic() {
            command = next;
            numbers.at += 1;
            first_after_move = matches!(command, b'M' | b'm');
            if matches!(command, b'Z' | b'z') {
                path.close();
                current = start;
                last_cubic = None;
                last_quad = None;
                continue;
            }
        } else if command == 0 || matches!(command, b'Z' | b'z') {
            break;
        } else if matches!(command, b'M' | b'm') && !first_after_move {
            // Pairs after a moveto are linetos.
            command = if command == b'M' { b'L' } else { b'l' };
        }
        let relative = command.is_ascii_lowercase();
        let base = if relative { current } else { point(0.0, 0.0) };
        let pair = |numbers: &mut Numbers| -> Option<Point> { Some(point(numbers.number()?, numbers.number()?) + base) };
        let (mut cubic, mut quad) = (None, None);
        match command.to_ascii_uppercase() {
            b'M' => {
                let Some(p) = pair(&mut numbers) else { break };
                path.move_to(p);
                current = p;
                start = p;
                first_after_move = false;
            }
            b'L' => {
                let Some(p) = pair(&mut numbers) else { break };
                path.line_to(p);
                current = p;
            }
            b'H' => {
                let Some(x) = numbers.number() else { break };
                current = point(if relative { current.x + x } else { x }, current.y);
                path.line_to(current);
            }
            b'V' => {
                let Some(y) = numbers.number() else { break };
                current = point(current.x, if relative { current.y + y } else { y });
                path.line_to(current);
            }
            b'C' => {
                let (Some(a), Some(b), Some(p)) = (pair(&mut numbers), pair(&mut numbers), pair(&mut numbers)) else { break };
                path.cubic_to(a, b, p);
                cubic = Some(b);
                current = p;
            }
            b'S' => {
                let (Some(b), Some(p)) = (pair(&mut numbers), pair(&mut numbers)) else { break };
                let a = last_cubic.map_or(current, |c| current * 2.0 - c);
                path.cubic_to(a, b, p);
                cubic = Some(b);
                current = p;
            }
            b'Q' => {
                let (Some(a), Some(p)) = (pair(&mut numbers), pair(&mut numbers)) else { break };
                path.segments.push(Segment::Quad(a, p));
                quad = Some(a);
                current = p;
            }
            b'T' => {
                let Some(p) = pair(&mut numbers) else { break };
                let a = last_quad.map_or(current, |c| current * 2.0 - c);
                path.segments.push(Segment::Quad(a, p));
                quad = Some(a);
                current = p;
            }
            b'A' => {
                let (Some(rx), Some(ry), Some(rotation)) = (numbers.number(), numbers.number(), numbers.number()) else { break };
                let (Some(large), Some(sweep)) = (numbers.flag(), numbers.flag()) else { break };
                let Some(p) = pair(&mut numbers) else { break };
                if path.segments.is_empty() {
                    path.move_to(current);
                }
                path.arc_to(current, rx, ry, rotation, large, sweep, p);
                current = p;
            }
            _ => break,
        }
        last_cubic = cubic;
        last_quad = quad;
    }
    // A path must start with a moveto.
    if !matches!(path.segments.first(), Some(Segment::Move(_))) {
        path.segments.clear();
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Point, b: Point) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn parses_paths() {
        let path = parse_path("M10-20l5.5.5h-1v2zm1,1 2,2C1 2 3 4 5 6s7 8 9 10Q1 1 2 2t3 3");
        let s = &path.segments;
        assert_eq!(s[0], Segment::Move(point(10.0, -20.0)));
        assert_eq!(s[1], Segment::Line(point(15.5, -19.5)));
        assert_eq!(s[2], Segment::Line(point(14.5, -19.5)));
        assert_eq!(s[3], Segment::Line(point(14.5, -17.5)));
        assert_eq!(s[4], Segment::Close);
        assert_eq!(s[5], Segment::Move(point(11.0, -19.0)));
        assert_eq!(s[6], Segment::Line(point(13.0, -17.0)));
        assert_eq!(s[7], Segment::Cubic(point(1.0, 2.0), point(3.0, 4.0), point(5.0, 6.0)));
        // s reflects the last control point; its numbers are relative.
        assert_eq!(s[8], Segment::Cubic(point(7.0, 8.0), point(12.0, 14.0), point(14.0, 16.0)));
        assert_eq!(s[9], Segment::Quad(point(1.0, 1.0), point(2.0, 2.0)));
        assert_eq!(s[10], Segment::Quad(point(3.0, 3.0), point(5.0, 5.0)));
        // Errors stop it, keeping what came before.
        assert_eq!(parse_path("M1 1L2 2L3").segments.len(), 2);
        assert!(parse_path("L1 1").segments.is_empty());
        // Arcs' flags may run into the numbers.
        let arc = parse_path("M0 0a5 5 0 1010 0");
        assert!(near(match arc.segments.last() { Some(Segment::Cubic(_, _, p)) => *p, _ => panic!() }, point(10.0, 0.0)));
        assert!(arc.segments.len() >= 3);
    }

    #[test]
    fn arcs_stay_on_the_ellipse() {
        let mut path = Path::default();
        path.move_to(point(0.0, 0.0));
        path.arc_to(point(0.0, 0.0), 10.0, 5.0, 30.0, false, true, point(12.0, 4.0));
        let (s, c) = sin_cos(30.0 * PI / 180.0);
        // Every flattened point lies on one ellipse: find its centre from
        // two points... simpler: the distance in the ellipse's own frame
        // from the centre must be the same for all.
        let points = &path.flatten(0.01)[0].0;
        let to_frame = |p: Point| point(c * p.x + s * p.y, -s * p.x + c * p.y);
        let centre = {
            // Least squares would be overkill; the arc's centre comes from
            // the parameterisation above, so check the radius equation for
            // the centre that fits the first, middle and last points.
            let ps: Vec<Point> = [points[0], points[points.len() / 2], points[points.len() - 1]].iter().map(|&p| to_frame(p)).collect();
            // Solve for centre (h, k) with (x-h)²/100 + (y-k)²/25 equal for all three.
            let eq = |p: Point, q: Point| {
                // (px-h)²/100+(py-k)²/25 = (qx-h)²/100+(qy-k)²/25, linear in h, k.
                let a = 2.0 * (q.x - p.x) / 100.0;
                let b = 2.0 * (q.y - p.y) / 25.0;
                let r = (q.x * q.x - p.x * p.x) / 100.0 + (q.y * q.y - p.y * p.y) / 25.0;
                (a, b, r)
            };
            let (a1, b1, r1) = eq(ps[0], ps[1]);
            let (a2, b2, r2) = eq(ps[0], ps[2]);
            let det = a1 * b2 - a2 * b1;
            point((r1 * b2 - r2 * b1) / det, (a1 * r2 - a2 * r1) / det)
        };
        for &p in points {
            let q = to_frame(p) - centre;
            let value = q.x * q.x / 100.0 + q.y * q.y / 25.0;
            assert!((value - 1.0).abs() < 0.01, "{value}");
        }
    }

    #[test]
    fn finds_bounds() {
        let mut circle = Path::default();
        circle.ellipse(10.0, 20.0, 5.0, 3.0);
        let (l, t, r, b) = circle.bounds().unwrap();
        assert!((l - 5.0).abs() < 1e-4 && (t - 17.0).abs() < 1e-4 && (r - 15.0).abs() < 1e-4 && (b - 23.0).abs() < 1e-4);
        // A curve bulging past its end points, and a quadratic.
        let path = parse_path("M0 0 C0 -10 10 -10 10 0 Q15 5 10 10");
        let (l, t, r, b) = path.bounds().unwrap();
        assert!((t + 7.5).abs() < 1e-4 && l == 0.0 && (r - 12.5).abs() < 1e-4 && b == 10.0, "{l} {t} {r} {b}");
    }

    #[test]
    fn parses_transforms() {
        let t = parse_transform("translate(10,20) scale(2) rotate(90)");
        assert!(near(t.apply(point(1.0, 0.0)), point(10.0, 22.0)));
        let r = parse_transform("rotate(90 5 5)");
        assert!(near(r.apply(point(5.0, 0.0)), point(10.0, 5.0)));
        let m = parse_transform("matrix(1 0 0 1 3 4)");
        assert!(near(m.apply(point(0.0, 0.0)), point(3.0, 4.0)));
        assert!(near(parse_transform("skewX(45)").apply(point(0.0, 1.0)), point(1.0, 1.0)));
        assert_eq!(parse_transform("rotate(1, 2)"), Transform::IDENTITY);
        let inverse = t.invert().unwrap();
        assert!(near(inverse.apply(t.apply(point(3.0, -7.0))), point(3.0, -7.0)));
    }
}
