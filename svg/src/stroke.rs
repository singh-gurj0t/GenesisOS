//! Stroking: turns polylines into the outlines of their strokes, to be
//! filled with the non-zero rule: joins (miter with its limit, round,
//! bevel), caps (butt, round, square) and dashes.
//!
//! Each subpath's outline runs along its left side and back along its right
//! (a closed one gives two loops), so every part of every stroke winds the
//! same way and overlaps add up rather than cancel. On the inside of a turn
//! the two sides are cut where they cross, when the segments are long
//! enough, so the inner edge comes out clean.

use alloc::vec;
use alloc::vec::Vec;
use core::f32::consts::PI;

use crate::math::{ceil, sin_cos, sqrt};
use crate::path::{Point, point};
use crate::style::{LineCap, LineJoin};

pub struct Stroke {
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
    /// Dash lengths (an even number of them) and the offset into them.
    pub dashes: Option<(Vec<f32>, f32)>,
}

fn perp(d: Point) -> Point {
    point(-d.y, d.x)
}

fn normalize(v: Point) -> Point {
    let length = v.length();
    if length == 0.0 { v } else { v * (1.0 / length) }
}

struct Stroker {
    half: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    /// The angle between points on round joins and caps.
    step: f32,
    out: Vec<Vec<Point>>,
}

impl Stroker {
    /// Points along an arc round `center`, from `from` (relative to it)
    /// turning by `angle`, not counting the start.
    fn arc(&self, side: &mut Vec<Point>, center: Point, from: Point, angle: f32) {
        let steps = (ceil(angle.abs() / self.step) as usize).clamp(1, 1000);
        let (s, c) = sin_cos(angle / steps as f32);
        let mut v = from;
        for _ in 0..steps {
            v = point(v.x * c - v.y * s, v.x * s + v.y * c);
            side.push(center + v);
        }
    }

    /// The cap at `p`, heading `d`, from the left side round to the right.
    fn cap(&self, outline: &mut Vec<Point>, p: Point, d: Point) {
        let n = perp(d) * self.half;
        match self.cap {
            LineCap::Butt => {}
            LineCap::Square => {
                let ahead = d * self.half;
                outline.push(p + n + ahead);
                outline.push(p - n + ahead);
            }
            LineCap::Round => {
                self.arc(outline, p, n, -PI);
                outline.pop();
            }
        }
    }

    /// The join at `p` between a segment heading `d0` (`l0` long) and one
    /// heading `d1` (`l1` long).
    fn join(&self, left: &mut Vec<Point>, right: &mut Vec<Point>, p: Point, d0: Point, d1: Point, l0: f32, l1: f32) {
        let (n0, n1) = (perp(d0) * self.half, perp(d1) * self.half);
        let cross = d0.cross(d1);
        let dot = d0.dot(d1);
        if cross.abs() < 1e-6 && dot > 0.0 {
            left.push(p + n1);
            right.push(p - n1);
            return;
        }
        let middle = (n0 + n1) * 0.5;
        let middle_squared = middle.dot(middle);
        // The outer side is the one the path turns away from.
        let (outer, inner, sign) = if cross < 0.0 { (left, right, 1.0) } else { (right, left, -1.0) };
        // The outer corner.
        outer.push(p + n0 * sign);
        match self.join {
            LineJoin::Bevel => {}
            LineJoin::Miter => {
                let ratio_squared = 2.0 / (1.0 + dot).max(1e-12);
                if ratio_squared <= self.miter_limit * self.miter_limit && middle_squared > 1e-12 {
                    outer.push(p + middle * (sign * self.half * self.half / middle_squared));
                }
            }
            LineJoin::Round => {
                let angle = crate::math::atan2(cross, dot);
                self.arc(outer, p, n0 * sign, angle);
                outer.pop();
            }
        }
        outer.push(p + n1 * sign);
        // The inner corner: where the sides cross, if that's within the
        // segments; otherwise round by the point itself.
        if middle_squared > 1e-12 && self.half * cross.abs() <= (1.0 + dot) * 0.5 * l0.min(l1) {
            inner.push(p - middle * (sign * self.half * self.half / middle_squared));
        } else {
            inner.push(p - n0 * sign);
            inner.push(p);
            inner.push(p - n1 * sign);
        }
    }

    fn polyline(&mut self, points: &[Point], closed: bool) {
        let mut pts: Vec<Point> = Vec::with_capacity(points.len());
        for &p in points {
            if pts.last().is_none_or(|&last: &Point| (p - last).length() > 1e-5 * (1.0 + p.x.abs() + p.y.abs())) {
                pts.push(p);
            }
        }
        if closed && pts.len() > 2 && (pts[0] - pts[pts.len() - 1]).length() < 1e-5 * (1.0 + pts[0].x.abs() + pts[0].y.abs()) {
            pts.pop();
        }
        let n = pts.len();
        if n == 0 {
            return;
        }
        if n == 1 {
            // A dot: drawn only by round and square caps.
            let p = pts[0];
            let mut dot = Vec::new();
            match self.cap {
                LineCap::Butt => return,
                LineCap::Square => {
                    let h = self.half;
                    dot.extend([point(p.x - h, p.y - h), point(p.x - h, p.y + h), point(p.x + h, p.y + h), point(p.x + h, p.y - h)]);
                }
                LineCap::Round => {
                    dot.push(p + point(self.half, 0.0));
                    self.arc(&mut dot, p, point(self.half, 0.0), -2.0 * PI);
                    dot.pop();
                }
            }
            self.out.push(dot);
            return;
        }
        let segments = if closed { n } else { n - 1 };
        let direction: Vec<Point> = (0..segments).map(|i| normalize(pts[(i + 1) % n] - pts[i])).collect();
        let length: Vec<f32> = (0..segments).map(|i| (pts[(i + 1) % n] - pts[i]).length()).collect();
        let (mut left, mut right) = (Vec::new(), Vec::new());
        if closed {
            for i in 0..n {
                let previous = (i + segments - 1) % segments;
                self.join(&mut left, &mut right, pts[i], direction[previous], direction[i], length[previous], length[i]);
            }
            right.reverse();
            self.out.push(left);
            self.out.push(right);
        } else {
            let n0 = perp(direction[0]) * self.half;
            left.push(pts[0] + n0);
            right.push(pts[0] - n0);
            for i in 1..n - 1 {
                self.join(&mut left, &mut right, pts[i], direction[i - 1], direction[i], length[i - 1], length[i]);
            }
            let last = direction[segments - 1];
            let n1 = perp(last) * self.half;
            left.push(pts[n - 1] + n1);
            right.push(pts[n - 1] - n1);
            let mut outline = left;
            self.cap(&mut outline, pts[n - 1], last);
            right.reverse();
            outline.extend(right);
            self.cap(&mut outline, pts[0], point(-direction[0].x, -direction[0].y));
            self.out.push(outline);
        }
    }
}

/// Cuts polylines into dashes.
fn dash(subpaths: &[(Vec<Point>, bool)], pattern: &[f32], offset: f32) -> Vec<(Vec<Point>, bool)> {
    let total: f32 = pattern.iter().sum();
    let mut out = Vec::new();
    for (points, closed) in subpaths {
        if points.is_empty() {
            continue;
        }
        let mut phase = offset % total;
        if phase < 0.0 {
            phase += total;
        }
        let mut index = 0;
        while phase >= pattern[index] && phase > 0.0 {
            phase -= pattern[index];
            index = (index + 1) % pattern.len();
            if index == 0 && phase >= total {
                break;
            }
        }
        let mut left = pattern[index] - phase;
        let mut on = index % 2 == 0;
        let starts_on = on;
        let mut current: Vec<Point> = if on { vec![points[0]] } else { Vec::new() };
        let mut dashes: Vec<Vec<Point>> = Vec::new();
        let count = points.len() + *closed as usize;
        let mut cuts = 0;
        for i in 1..count {
            let (a, b) = (points[i - 1], points[i % points.len()]);
            let length = (b - a).length();
            let mut position = 0.0;
            while length - position > left {
                position += left;
                let p = a.lerp(b, if length > 0.0 { position / length } else { 0.0 });
                if on {
                    current.push(p);
                    dashes.push(core::mem::take(&mut current));
                } else {
                    current.push(p);
                }
                on = !on;
                index = (index + 1) % pattern.len();
                left = pattern[index];
                cuts += 1;
                if cuts > 200_000 {
                    return subpaths.to_vec();
                }
            }
            left -= length - position;
            if on {
                current.push(b);
            }
        }
        if on && !current.is_empty() {
            // A closed path that starts and ends in a dash joins them.
            if *closed && starts_on && !dashes.is_empty() {
                let first = dashes.remove(0);
                current.extend_from_slice(&first[1..]);
            }
            dashes.push(current);
        }
        out.extend(dashes.into_iter().map(|d| (d, false)));
    }
    out
}

/// The outline of polylines' stroke (each with whether it's closed), as
/// polygons to fill with the non-zero rule. `tolerance` is how far round
/// joins and caps may stray from true arcs.
pub fn stroke(subpaths: &[(Vec<Point>, bool)], style: &Stroke, tolerance: f32) -> Vec<Vec<Point>> {
    let half = style.width / 2.0;
    if !(half > 0.0) || !half.is_finite() {
        return Vec::new();
    }
    let step = (2.0 * sqrt(2.0 * tolerance / half)).clamp(0.01, PI / 4.0);
    let mut stroker = Stroker { half, cap: style.cap, join: style.join, miter_limit: style.miter_limit, step, out: Vec::new() };
    let dashed;
    let pieces = match &style.dashes {
        Some((pattern, offset)) if pattern.iter().sum::<f32>() > 0.0 => {
            dashed = dash(subpaths, pattern, *offset);
            &dashed
        }
        _ => subpaths,
    };
    for (points, closed) in pieces {
        stroker.polyline(points, *closed);
    }
    stroker.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::{FillRule, fill};

    fn area(polygons: &[Vec<Point>]) -> f32 {
        let mask = fill(polygons, FillRule::NonZero, 200, 200).unwrap();
        mask.data.iter().map(|&v| v as f32 / 255.0).sum()
    }

    fn style(width: f32, cap: LineCap, join: LineJoin) -> Stroke {
        Stroke { width, cap, join, miter_limit: 4.0, dashes: None }
    }

    #[test]
    fn strokes_have_the_right_area() {
        let line = [(vec![point(20.0, 20.0), point(120.0, 20.0)], false)];
        assert!((area(&stroke(&line, &style(10.0, LineCap::Butt, LineJoin::Miter), 0.1)) - 1000.0).abs() < 1.0);
        assert!((area(&stroke(&line, &style(10.0, LineCap::Square, LineJoin::Miter), 0.1)) - 1100.0).abs() < 1.0);
        let round = 1000.0 + PI * 25.0;
        assert!((area(&stroke(&line, &style(10.0, LineCap::Round, LineJoin::Miter), 0.05)) - round).abs() < 1.0);
        // A right angle: the miter fills the corner square, a bevel half
        // of it, a round join a quarter circle.
        let corner = [(vec![point(20.0, 20.0), point(120.0, 20.0), point(120.0, 120.0)], false)];
        // The two bands overlap in a 5 by 5 square inside the corner.
        let base = 1975.0;
        assert!((area(&stroke(&corner, &style(10.0, LineCap::Butt, LineJoin::Miter), 0.05)) - (base + 25.0)).abs() < 1.0);
        assert!((area(&stroke(&corner, &style(10.0, LineCap::Butt, LineJoin::Bevel), 0.05)) - (base + 12.5)).abs() < 1.0);
        assert!((area(&stroke(&corner, &style(10.0, LineCap::Butt, LineJoin::Round), 0.05)) - (base + PI * 25.0 / 4.0)).abs() < 1.0);
        // A closed square's stroke is a frame.
        let square = [(vec![point(50.0, 50.0), point(150.0, 50.0), point(150.0, 150.0), point(50.0, 150.0)], true)];
        assert!((area(&stroke(&square, &style(10.0, LineCap::Butt, LineJoin::Miter), 0.05)) - (110.0 * 110.0 - 90.0 * 90.0)).abs() < 1.0);
        // Either way round.
        let backwards = [(vec![point(50.0, 50.0), point(50.0, 150.0), point(150.0, 150.0), point(150.0, 50.0)], true)];
        assert!((area(&stroke(&backwards, &style(10.0, LineCap::Butt, LineJoin::Miter), 0.05)) - 4000.0).abs() < 1.0);
    }

    #[test]
    fn miter_limit_bevels_sharp_corners() {
        let sharp = [(vec![point(20.0, 100.0), point(180.0, 90.0), point(20.0, 80.0)], false)];
        let mitered = area(&stroke(&sharp, &Stroke { miter_limit: 100.0, ..style(4.0, LineCap::Butt, LineJoin::Miter) }, 0.05));
        let limited = area(&stroke(&sharp, &style(4.0, LineCap::Butt, LineJoin::Miter), 0.05));
        assert!(mitered > limited + 10.0, "{mitered} {limited}");
    }

    #[test]
    fn dashes() {
        let line = [(vec![point(10.0, 10.0), point(110.0, 10.0)], false)];
        let dashed = Stroke { dashes: Some((vec![10.0, 10.0], 0.0)), ..style(4.0, LineCap::Butt, LineJoin::Miter) };
        assert!((area(&stroke(&line, &dashed, 0.1)) - 200.0).abs() < 1.0);
        let offset = Stroke { dashes: Some((vec![10.0, 10.0], 5.0)), ..style(4.0, LineCap::Butt, LineJoin::Miter) };
        assert!((area(&stroke(&line, &offset, 0.1)) - 200.0).abs() < 1.0);
        // Zero-length dashes with round caps are dots.
        let dots = Stroke { dashes: Some((vec![0.0, 20.0], 0.0)), ..style(4.0, LineCap::Round, LineJoin::Miter) };
        let pieces = stroke(&line, &dots, 0.05);
        assert_eq!(pieces.len(), 5, "{pieces:?}");
        // (Polygons inside the true circles, within the tolerance.)
        assert!((area(&pieces) - 5.0 * PI * 4.0).abs() < 2.5, "{}", area(&pieces));
        // A closed path's first and last dashes join up.
        let square = [(vec![point(10.0, 10.0), point(50.0, 10.0), point(50.0, 50.0), point(10.0, 50.0)], true)];
        let pieces = dash(&square, &[30.0, 10.0], 0.0);
        assert_eq!(pieces.len(), 4);
    }
}
