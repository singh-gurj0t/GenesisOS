//! An anti-aliased scan-line rasterizer. Each pixel row is sampled along 16
//! lines; on each line the edges' crossings, sorted, give the spans that are
//! inside by the fill rule (non-zero or even-odd, from the true winding
//! there), and each span adds its exact width to the pixels it covers.
//! Overlapping parts of a path (duplicated outlines, a stroke's overlapping
//! pieces) are counted once, as they should be.
//!
//! The edges' geometry comes in as f32, but the stepping from line to line
//! and all the per-pixel work are integers (16.16 fixed point), which keeps
//! it quick where floating point is done in software.

use alloc::vec;
use alloc::vec::Vec;

use crate::math::{ceil, floor};
use crate::path::Point;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

/// Coverage (0 to 255) over a rectangle of the canvas.
#[derive(Clone, Debug)]
pub struct Mask {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Sample lines per pixel row.
const LINES: i64 = 16;
const ONE: i64 = 1 << 16;

#[derive(Clone, Copy, Debug)]
struct Edge {
    /// The first sample line it crosses, and the one after its last.
    first: i64,
    end: i64,
    /// Where it crosses the current line, and how far it moves per line
    /// (32.32 pixels, so that the steps don't add up to an error).
    x: i64,
    step: i64,
    winding: i32,
}

/// Rasterizes closed polygons (in canvas pixels) within a `width` by
/// `height` canvas.
pub fn fill(polygons: &[Vec<Point>], rule: FillRule, width: usize, height: usize) -> Option<Mask> {
    let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in polygons.iter().flatten() {
        if p.x.is_finite() && p.y.is_finite() {
            left = left.min(p.x);
            top = top.min(p.y);
            right = right.max(p.x);
            bottom = bottom.max(p.y);
        }
    }
    if left > right {
        return None;
    }
    let x0 = floor(left).clamp(0.0, width as f32) as usize;
    let y0 = floor(top).clamp(0.0, height as f32) as usize;
    let x1 = ceil(right).clamp(0.0, width as f32) as usize;
    let y1 = ceil(bottom).clamp(0.0, height as f32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let lines = h as i64 * LINES;

    // The edges, in sample lines from the mask's top.
    let mut edges: Vec<Edge> = Vec::with_capacity(polygons.iter().map(Vec::len).sum());
    // Limits that keep 16.16 arithmetic far from overflowing.
    let limit = 1.0e7f32;
    for polygon in polygons {
        if polygon.len() < 2 {
            continue;
        }
        let mut previous = polygon[polygon.len() - 1];
        for &p in polygon {
            let (a, b) = (previous, p);
            previous = p;
            if !(a.x.is_finite() && a.y.is_finite() && b.x.is_finite() && b.y.is_finite()) || a.y == b.y {
                continue;
            }
            let (winding, upper, lower) = if a.y < b.y { (1, a, b) } else { (-1, b, a) };
            // Sample line k sits at y = (k + 0.5) / LINES below the top.
            let to_line = |y: f32| ceil(((y - y0 as f32) * LINES as f32 - 0.5).clamp(-limit, limit)) as i64;
            let first = to_line(upper.y).max(0);
            let end = to_line(lower.y).min(lines);
            if first >= end {
                continue;
            }
            let dxdy = (lower.x - upper.x) / (lower.y - upper.y);
            let y_first = y0 as f32 + (first as f32 + 0.5) / LINES as f32;
            let x = (upper.x + (y_first - upper.y) * dxdy - x0 as f32).clamp(-limit, limit);
            let step = (dxdy / LINES as f32).clamp(-limit, limit);
            let fixed = |v: f32| (v as f64 * 4_294_967_296.0) as i64;
            edges.push(Edge { first, end, x: fixed(x), step: fixed(step), winding });
        }
    }
    if edges.is_empty() {
        return None;
    }
    edges.sort_unstable_by_key(|e| e.first);

    let mut data = vec![0u8; w * h];
    // Per row: coverage added straight to pixels, and the starts and ends
    // of runs of whole pixels (summed along the row).
    let mut partial = vec![0i64; w + 1];
    let mut runs = vec![0i64; w + 2];
    let mut active: Vec<Edge> = Vec::new();
    let mut next = 0;
    let right_edge = w as i64 * ONE;
    for row in 0..h {
        let mut touched = false;
        for line in row as i64 * LINES..(row as i64 + 1) * LINES {
            while next < edges.len() && edges[next].first <= line {
                active.push(edges[next]);
                next += 1;
            }
            active.retain(|e| e.end > line);
            if active.is_empty() {
                if next >= edges.len() {
                    break;
                }
                continue;
            }
            // Kept in order of where they cross; nearly sorted from line to
            // line, so insertion sort.
            for i in 1..active.len() {
                let mut j = i;
                while j > 0 && active[j - 1].x > active[j].x {
                    active.swap(j - 1, j);
                    j -= 1;
                }
            }
            let mut winding = 0;
            let mut start = 0i64;
            for edge in &mut active {
                let x = edge.x >> 16;
                edge.x += edge.step;
                let was = match rule {
                    FillRule::NonZero => winding != 0,
                    FillRule::EvenOdd => winding & 1 != 0,
                };
                winding += edge.winding;
                let is = match rule {
                    FillRule::NonZero => winding != 0,
                    FillRule::EvenOdd => winding & 1 != 0,
                };
                if !was && is {
                    start = x;
                } else if was && !is {
                    let (a, b) = (start.clamp(0, right_edge), x.clamp(0, right_edge));
                    if b > a {
                        touched = true;
                        let (ia, ib) = ((a >> 16) as usize, (b >> 16) as usize);
                        if ia == ib {
                            partial[ia] += b - a;
                        } else {
                            partial[ia] += ONE - (a & 0xFFFF);
                            runs[ia + 1] += ONE;
                            runs[ib] -= ONE;
                            partial[ib] += b & 0xFFFF;
                        }
                    }
                }
            }
        }
        if touched {
            let out = &mut data[row * w..(row + 1) * w];
            let mut run = 0i64;
            for x in 0..w {
                run += runs[x];
                let total = run + partial[x];
                // LINES * ONE is full coverage.
                out[x] = ((total * 255 + (LINES * ONE) / 2) / (LINES * ONE)).clamp(0, 255) as u8;
            }
            partial.fill(0);
            runs.fill(0);
        }
        if active.is_empty() && next >= edges.len() {
            break;
        }
    }
    Some(Mask { x: x0, y: y0, width: w, height: h, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::point;

    fn total(mask: &Mask) -> f32 {
        mask.data.iter().map(|&v| v as f32 / 255.0).sum()
    }

    fn polygon(points: &[(f32, f32)]) -> Vec<Point> {
        points.iter().map(|&(x, y)| point(x, y)).collect()
    }

    #[test]
    fn covers_the_right_areas() {
        // A square on pixel boundaries is solid.
        let mask = fill(&[polygon(&[(2.0, 2.0), (6.0, 2.0), (6.0, 6.0), (2.0, 6.0)])], FillRule::NonZero, 10, 10).unwrap();
        assert_eq!((mask.x, mask.y, mask.width, mask.height), (2, 2, 4, 4));
        assert!(mask.data.iter().all(|&v| v == 255));
        // Edges across a pixel cover it by the part inside: exactly, across
        // a row; to a sixteenth, down a column.
        let mask = fill(&[polygon(&[(1.5, 1.0), (4.5, 1.0), (4.5, 2.0), (1.5, 2.0)])], FillRule::NonZero, 10, 10).unwrap();
        assert_eq!(mask.data, [128, 255, 255, 128]);
        let mask = fill(&[polygon(&[(1.0, 1.25), (2.0, 1.25), (2.0, 3.0), (1.0, 3.0)])], FillRule::NonZero, 10, 10).unwrap();
        assert_eq!(mask.data, [191, 255]);
        // A triangle's area comes out right, whichever way it winds.
        for points in [[(0.3, 0.7), (9.1, 2.2), (4.4, 8.9)], [(4.4, 8.9), (9.1, 2.2), (0.3, 0.7)]] {
            let mask = fill(&[polygon(&points)], FillRule::NonZero, 10, 10).unwrap();
            let area = 0.5 * ((9.1f32 - 0.3) * (8.9 - 0.7) - (4.4 - 0.3) * (2.2 - 0.7)).abs();
            assert!((total(&mask) - area).abs() < 0.2, "{} vs {area}", total(&mask));
        }
    }

    #[test]
    fn follows_the_fill_rule() {
        let outer = polygon(&[(0.0, 0.0), (8.0, 0.0), (8.0, 8.0), (0.0, 8.0)]);
        let inner = polygon(&[(2.0, 2.0), (6.0, 2.0), (6.0, 6.0), (2.0, 6.0)]);
        // Both wound the same way: non-zero fills the middle, even-odd
        // doesn't.
        let nonzero = fill(&[outer.clone(), inner.clone()], FillRule::NonZero, 8, 8).unwrap();
        let evenodd = fill(&[outer, inner], FillRule::EvenOdd, 8, 8).unwrap();
        assert_eq!(nonzero.data[4 * 8 + 4], 255);
        assert_eq!(evenodd.data[4 * 8 + 4], 0);
        assert_eq!(evenodd.data[0], 255);
    }

    #[test]
    fn counts_overlaps_once() {
        // The same shape twice, its edges between pixels: half covered,
        // not twice that; and with even-odd, not at all.
        let square = polygon(&[(1.5, 1.5), (4.5, 1.5), (4.5, 4.5), (1.5, 4.5)]);
        let twice = [square.clone(), square];
        let nonzero = fill(&twice, FillRule::NonZero, 8, 8).unwrap();
        assert_eq!(nonzero.data[1 * nonzero.width], 128);
        let evenodd = fill(&twice, FillRule::EvenOdd, 8, 8).unwrap();
        assert!(evenodd.data.iter().all(|&v| v == 0));
    }

    #[test]
    fn clips_to_the_canvas() {
        // Mostly off the canvas, on every side.
        let mask = fill(&[polygon(&[(-50.0, -30.0), (60.0, -20.0), (40.0, 70.0), (-20.0, 50.0)])], FillRule::NonZero, 10, 10).unwrap();
        assert_eq!((mask.x, mask.y, mask.width, mask.height), (0, 0, 10, 10));
        assert!(mask.data.iter().all(|&v| v == 255));
        assert!(fill(&[polygon(&[(20.0, 20.0), (30.0, 20.0), (30.0, 30.0)])], FillRule::NonZero, 10, 10).is_none());
        // A thin sliver left of the canvas doesn't spill into it.
        let mask = fill(&[polygon(&[(-5.0, 0.0), (-4.0, 0.0), (-4.0, 5.0), (-5.0, 5.0)]), polygon(&[(1.0, 0.0), (2.0, 0.0), (2.0, 1.0)])], FillRule::NonZero, 10, 10).unwrap();
        assert_eq!(mask.data[0], 0);
    }
}
