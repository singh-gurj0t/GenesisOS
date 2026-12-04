//! Pixels and painting: a canvas of premultiplied 0xAARRGGBB pixels;
//! filling coverage masks with a colour or a gradient (linear, or radial
//! with a focal point, each padded, reflected or repeated), and drawing
//! layers (for group opacity, clip paths and masks) back onto it.

use alloc::vec;
use alloc::vec::Vec;

use crate::color::Color;
use crate::math::sqrt;
use crate::path::{Point, Transform, point};
use crate::raster::Mask;

#[derive(Clone)]
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

/// a * b / 255, rounded.
#[inline(always)]
pub fn mul255(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Every channel of a premultiplied pixel times `k` / 255.
#[inline(always)]
fn scale(pixel: u32, k: u32) -> u32 {
    let mut rb = (pixel & 0x00FF_00FF) * k + 0x0080_0080;
    rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let mut ag = ((pixel >> 8) & 0x00FF_00FF) * k + 0x0080_0080;
    ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    rb | ag
}

/// `source` (premultiplied) over `destination`, with `coverage` of it.
#[inline(always)]
fn blend(destination: u32, source: u32, coverage: u32) -> u32 {
    let source = if coverage == 255 { source } else { scale(source, coverage) };
    let alpha = source >> 24;
    if alpha == 255 {
        return source;
    }
    source + scale(destination, 255 - alpha)
}

pub fn premultiply(color: Color, opacity: f32) -> u32 {
    let a = (color.a as f32 * opacity.clamp(0.0, 1.0) + 0.5) as u32;
    a << 24 | mul255(color.r as u32, a) << 16 | mul255(color.g as u32, a) << 8 | mul255(color.b as u32, a)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spread {
    Pad,
    Reflect,
    Repeat,
}

#[derive(Clone, Debug)]
pub enum Shape {
    /// `t` is (p - start) · direction.
    Linear { start: Point, direction: Point },
    /// Circles from the focal one (`focus`, `focal_radius`) at t = 0 to the
    /// outer one (`center`, `radius`) at t = 1.
    Radial { center: Point, radius: f32, focus: Point, focal_radius: f32 },
}

#[derive(Clone, Debug)]
pub struct Gradient {
    /// Colours from t = 0 to 1, premultiplied.
    lut: Vec<u32>,
    spread: Spread,
    shape: Shape,
    /// From canvas pixels to the gradient's space.
    inverse: Transform,
}

const LUT_SIZE: usize = 1024;

impl Gradient {
    /// `stops` are (offset, colour, opacity), offsets rising from 0 to 1.
    pub fn new(stops: &[(f32, Color, f32)], spread: Spread, shape: Shape, inverse: Transform) -> Gradient {
        let mut lut = vec![0u32; LUT_SIZE];
        // Interpolated without premultiplying, as browsers do for SVG.
        let channels = |c: Color, opacity: f32| [c.r as f32, c.g as f32, c.b as f32, c.a as f32 * opacity];
        for (i, entry) in lut.iter_mut().enumerate() {
            let t = i as f32 / (LUT_SIZE - 1) as f32;
            let after = stops.iter().position(|s| s.0 > t).unwrap_or(stops.len());
            let value = if after == 0 {
                channels(stops[0].1, stops[0].2)
            } else if after == stops.len() {
                let last = stops[stops.len() - 1];
                channels(last.1, last.2)
            } else {
                let (a, b) = (stops[after - 1], stops[after]);
                let f = if b.0 > a.0 { (t - a.0) / (b.0 - a.0) } else { 1.0 };
                let (ca, cb) = (channels(a.1, a.2), channels(b.1, b.2));
                core::array::from_fn(|k| ca[k] + (cb[k] - ca[k]) * f)
            };
            let alpha = value[3].clamp(0.0, 255.0);
            let byte = |v: f32| (v * alpha / 255.0 + 0.5).clamp(0.0, 255.0) as u32;
            *entry = ((alpha + 0.5) as u32) << 24 | byte(value[0]) << 16 | byte(value[1]) << 8 | byte(value[2]);
        }
        Gradient { lut, spread, shape, inverse }
    }

    /// The colour for t, in 1/65536ths.
    #[inline(always)]
    fn color(&self, t: i64) -> u32 {
        let t = match self.spread {
            Spread::Pad => t.clamp(0, 65536),
            Spread::Repeat => t & 0xFFFF,
            Spread::Reflect => {
                let r = t & 0x1_FFFF;
                if r > 0x1_0000 { 0x2_0000 - r } else { r }
            }
        };
        self.lut[((t * (LUT_SIZE as i64 - 1) + 32768) >> 16) as usize]
    }

    /// Colours for `count` pixels from (`x`, `y`) rightwards.
    fn row(&self, x: usize, y: usize, out: &mut [u32]) {
        let inv = &self.inverse;
        let p = inv.apply(point(x as f32 + 0.5, y as f32 + 0.5));
        let dx = point(inv.a, inv.b);
        match &self.shape {
            Shape::Linear { start, direction } => {
                let to_t = |v: f32| (v as f64 * 65536.0).clamp(-1e12, 1e12) as i64;
                let mut t = to_t((p - *start).dot(*direction));
                let step = to_t(dx.dot(*direction));
                for value in out.iter_mut() {
                    *value = self.color(t);
                    t += step;
                }
            }
            Shape::Radial { center, radius, focus, focal_radius } => {
                // |p - C(t)| = r(t), with C(t) = f + t (c - f) and
                // r(t) = fr + t (r - fr): a quadratic in t; the larger root
                // with r(t) >= 0.
                let cd = *center - *focus;
                let dr = radius - focal_radius;
                let a = cd.dot(cd) - dr * dr;
                let mut q = p - *focus;
                for value in out.iter_mut() {
                    let b = q.dot(cd) + focal_radius * dr;
                    let c = q.dot(q) - focal_radius * focal_radius;
                    let t = if a.abs() < 1e-6 * (cd.dot(cd) + dr * dr).max(1e-12) {
                        if b == 0.0 { None } else { Some(c / (2.0 * b)) }
                    } else {
                        let discriminant = b * b - a * c;
                        if discriminant < 0.0 {
                            None
                        } else {
                            let root = sqrt(discriminant);
                            let (t1, t2) = ((b + root) / a, (b - root) / a);
                            let (high, low) = if t1 > t2 { (t1, t2) } else { (t2, t1) };
                            if focal_radius + high * dr >= 0.0 {
                                Some(high)
                            } else if focal_radius + low * dr >= 0.0 {
                                Some(low)
                            } else {
                                None
                            }
                        }
                    };
                    *value = match t {
                        Some(t) if t.is_finite() => self.color((t as f64 * 65536.0).clamp(-1e12, 1e12) as i64),
                        _ => 0,
                    };
                    q = q + dx;
                }
            }
        }
    }
}

/// A picture to paint from: an `<image>` (its edges extended) or a
/// pattern's tile (repeated).
#[derive(Clone, Debug)]
pub struct Sampler {
    /// Premultiplied pixels.
    pub pixels: Vec<u32>,
    pub width: usize,
    pub height: usize,
    /// From canvas pixels to the picture's pixels.
    pub inverse: Transform,
    pub repeat: bool,
    /// Bilinear filtering (or the nearest pixel).
    pub smooth: bool,
    /// The pixels it may read (left, top, right, bottom, inclusive): all of
    /// them, or the part that shows when cropped.
    limits: [i32; 4],
}

impl Sampler {
    /// A sampler for `pixels`, drawn with `to_canvas` (picture pixels to
    /// canvas pixels). A picture shrunk a lot is halved first, as many times
    /// as needed, so that filtering stays smooth.
    pub fn new(mut pixels: Vec<u32>, mut width: usize, mut height: usize, mut to_canvas: Transform, repeat: bool, smooth: bool) -> Option<Sampler> {
        if width == 0 || height == 0 || pixels.len() != width * height {
            return None;
        }
        while smooth && !repeat && width > 1 && height > 1 {
            let sx = crate::math::hypot(to_canvas.a, to_canvas.b);
            let sy = crate::math::hypot(to_canvas.c, to_canvas.d);
            if sx >= 0.5 || sy >= 0.5 {
                break;
            }
            let (w, h) = (width / 2, height / 2);
            let mut half = vec![0u32; w * h];
            for y in 0..h {
                for x in 0..w {
                    let at = |dx: usize, dy: usize| pixels[(2 * y + dy) * width + 2 * x + dx];
                    let (p, q, r, t) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
                    let mut out = 0;
                    for shift in [0, 8, 16, 24] {
                        let sum = (p >> shift & 255) + (q >> shift & 255) + (r >> shift & 255) + (t >> shift & 255);
                        out |= ((sum + 2) / 4) << shift;
                    }
                    half[y * w + x] = out;
                }
            }
            to_canvas = to_canvas.pre(&Transform::scale(width as f32 / w as f32, height as f32 / h as f32));
            (pixels, width, height) = (half, w, h);
        }
        let limits = [0, 0, width as i32 - 1, height as i32 - 1];
        Some(Sampler { pixels, width, height, inverse: to_canvas.invert()?, repeat, smooth, limits })
    }

    /// Reads only the pixels that show within the canvas rectangle
    /// (`x0`, `y0`)-(`x1`, `y1`), as Chrome does for a cropped picture.
    pub fn crop(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        let corners = [point(x0, y0), point(x1, y0), point(x1, y1), point(x0, y1)].map(|p| self.inverse.apply(p));
        let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in corners {
            (l, t, r, b) = (l.min(p.x), t.min(p.y), r.max(p.x), b.max(p.y));
        }
        let (w, h) = (self.width as i32 - 1, self.height as i32 - 1);
        let first = |v: f32, max: i32| (crate::math::floor(v + 0.001) as i32).clamp(0, max);
        let last = |v: f32, max: i32| (crate::math::ceil(v - 0.001) as i32 - 1).clamp(0, max);
        self.limits = [first(l, w), first(t, h), last(r, w).max(first(l, w)), last(b, h).max(first(t, h))];
    }

    #[inline(always)]
    fn texel(&self, x: i32, y: i32) -> u32 {
        let (w, h) = (self.width as i32, self.height as i32);
        let [l, t, r, b] = self.limits;
        let (x, y) = if self.repeat { (x.rem_euclid(w), y.rem_euclid(h)) } else { (x.clamp(l, r), y.clamp(t, b)) };
        self.pixels[(y * w + x) as usize]
    }

    /// Colours for pixels from (`x`, `y`) rightwards.
    fn row(&self, x: usize, y: usize, out: &mut [u32]) {
        let inv = &self.inverse;
        let p = inv.apply(point(x as f32 + 0.5, y as f32 + 0.5));
        // In 16.16 fixed point, from texel centres.
        let fixed = |v: f32| (v as f64 * 65536.0).clamp(-1e15, 1e15) as i64;
        let (mut u, mut v) = (fixed(p.x - 0.5), fixed(p.y - 0.5));
        let (du, dv) = (fixed(inv.a), fixed(inv.b));
        // Repeating patterns stay near the tile, to keep within range.
        let (span_u, span_v) = ((self.width as i64) << 16, (self.height as i64) << 16);
        for value in out.iter_mut() {
            if self.repeat {
                u = u.rem_euclid(span_u);
                v = v.rem_euclid(span_v);
            }
            if self.smooth {
                let (x0, y0) = ((u >> 16) as i32, (v >> 16) as i32);
                let (fx, fy) = ((u >> 8 & 255) as u32, (v >> 8 & 255) as u32);
                let (a, b, c, d) = (self.texel(x0, y0), self.texel(x0 + 1, y0), self.texel(x0, y0 + 1), self.texel(x0 + 1, y0 + 1));
                let mut result = 0;
                for shift in [0, 8, 16, 24] {
                    let top = (a >> shift & 255) * (256 - fx) + (b >> shift & 255) * fx;
                    let bottom = (c >> shift & 255) * (256 - fx) + (d >> shift & 255) * fx;
                    result |= ((top * (256 - fy) + bottom * fy + 32768) >> 16) << shift;
                }
                *value = result;
            } else {
                *value = self.texel(((u + 32768) >> 16) as i32, ((v + 32768) >> 16) as i32);
            }
            u += du;
            v += dv;
        }
    }
}

pub enum Source<'a> {
    Solid(u32),
    Gradient(&'a Gradient),
    Picture(&'a Sampler),
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Canvas {
        Canvas { width, height, pixels: vec![0; width * height] }
    }

    /// Paints `source` where `mask` covers, times `opacity` (0 to 255) and,
    /// if given, a clip (one value per canvas pixel).
    pub fn fill(&mut self, mask: &Mask, source: &Source, opacity: u32, clip: Option<&[u8]>) {
        // A solid colour's row is filled once.
        let mut colors = vec![if let Source::Solid(color) = source { *color } else { 0 }; mask.width];
        for row in 0..mask.height {
            let y = mask.y + row;
            let coverage = &mask.data[row * mask.width..(row + 1) * mask.width];
            let line = &mut self.pixels[y * self.width + mask.x..y * self.width + mask.x + mask.width];
            let clip_row = clip.map(|c| &c[y * self.width + mask.x..y * self.width + mask.x + mask.width]);
            match source {
                Source::Solid(_) => {}
                Source::Gradient(gradient) => gradient.row(mask.x, y, &mut colors),
                Source::Picture(sampler) => sampler.row(mask.x, y, &mut colors),
            }
            for i in 0..mask.width {
                let mut c = coverage[i] as u32;
                if c == 0 {
                    continue;
                }
                if opacity != 255 {
                    c = mul255(c, opacity);
                }
                if let Some(clip_row) = clip_row {
                    c = mul255(c, clip_row[i] as u32);
                }
                if c != 0 {
                    line[i] = blend(line[i], colors[i], c);
                }
            }
        }
    }

    /// Draws a layer of the same size onto this canvas, times `opacity`
    /// and (if given) a clip and a mask (each one value per pixel).
    pub fn draw(&mut self, layer: &Canvas, opacity: u32, clip: Option<&[u8]>, mask: Option<&[u8]>) {
        for (i, (destination, &source)) in self.pixels.iter_mut().zip(&layer.pixels).enumerate() {
            if source == 0 {
                continue;
            }
            let mut c = opacity;
            if let Some(clip) = clip {
                c = mul255(c, clip[i] as u32);
            }
            if let Some(mask) = mask {
                c = mul255(c, mask[i] as u32);
            }
            if c != 0 {
                *destination = blend(*destination, source, c);
            }
        }
    }

    /// Draws `pixels` (`width` wide, premultiplied) with its top left at
    /// (`x0`, `y0`) onto this canvas, times `opacity` and (if given) a clip
    /// and a mask (each one value per canvas pixel).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_region(&mut self, pixels: &[u32], width: usize, x0: usize, y0: usize, opacity: u32, clip: Option<&[u8]>, mask: Option<&[u8]>) {
        let height = pixels.len() / width.max(1);
        for y in 0..height {
            let row = (y0 + y) * self.width + x0;
            for x in 0..width {
                let source = pixels[y * width + x];
                if source == 0 {
                    continue;
                }
                let i = row + x;
                let mut c = opacity;
                if let Some(clip) = clip {
                    c = mul255(c, clip[i] as u32);
                }
                if let Some(mask) = mask {
                    c = mul255(c, mask[i] as u32);
                }
                if c != 0 {
                    self.pixels[i] = blend(self.pixels[i], source, c);
                }
            }
        }
    }

    /// Each pixel's luminance times its alpha (for luminance masks).
    pub fn luminance(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .map(|&p| (((p >> 16 & 255) * 2125 + (p >> 8 & 255) * 7154 + (p & 255) * 721 + 5000) / 10000) as u8)
            .collect()
    }

    pub fn alpha(&self) -> Vec<u8> {
        self.pixels.iter().map(|&p| (p >> 24) as u8).collect()
    }

    /// The pixels, no longer premultiplied.
    pub fn unpremultiplied(&self) -> Vec<u32> {
        self.pixels
            .iter()
            .map(|&p| {
                let a = p >> 24;
                match a {
                    0 => 0,
                    255 => p,
                    _ => {
                        let channel = |shift: u32| (((p >> shift & 255) * 255 + a / 2) / a).min(255);
                        a << 24 | channel(16) << 16 | channel(8) << 8 | channel(0)
                    }
                }
            })
            .collect()
    }
}

/// Adds coverage `mask` into a whole-canvas clip (a union).
pub fn add_mask(clip: &mut [u8], width: usize, mask: &Mask) {
    for row in 0..mask.height {
        let start = (mask.y + row) * width + mask.x;
        for (out, &value) in clip[start..start + mask.width].iter_mut().zip(&mask.data[row * mask.width..(row + 1) * mask.width]) {
            *out = out.saturating_add(value);
        }
    }
}

/// Multiplies a whole-canvas clip by another (an intersection).
pub fn intersect(clip: &mut [u8], other: &[u8]) {
    for (a, &b) in clip.iter_mut().zip(other) {
        *a = mul255(*a as u32, b as u32) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blends() {
        assert_eq!(mul255(255, 255), 255);
        assert_eq!(mul255(128, 255), 128);
        assert_eq!(mul255(255, 0), 0);
        assert_eq!(scale(0xFF80_4020, 128), 0x8040_2010);
        // Half-transparent red over opaque blue.
        let red = premultiply(Color { r: 255, g: 0, b: 0, a: 255 }, 0.5);
        assert_eq!(red, 0x8080_0000);
        assert_eq!(blend(0xFF00_00FF, red, 255), 0xFF80_007F);
        let canvas = Canvas { width: 1, height: 1, pixels: vec![0x8080_0000] };
        assert_eq!(canvas.unpremultiplied(), [0x80FF_0000]);
    }

    #[test]
    fn samples_pictures() {
        // A 2x2 picture drawn 4 times bigger: smooth in between, nearest
        // when asked; repeated when a pattern.
        let pixels = vec![0xFF00_0000, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFF00_0000];
        let sampler = Sampler::new(pixels.clone(), 2, 2, Transform::scale(4.0, 4.0), false, true).unwrap();
        let mut row = vec![0; 8];
        sampler.row(0, 0, &mut row);
        assert_eq!(row[0], 0xFF00_0000);
        assert!(row[3] & 255 > 64 && row[3] & 255 < 192);
        assert_eq!(row[7], 0xFFFF_FFFF);
        let nearest = Sampler { smooth: false, ..sampler.clone() };
        nearest.row(0, 0, &mut row);
        assert_eq!(&row[..4], [0xFF00_0000; 4]);
        let tile = Sampler::new(pixels, 2, 2, Transform::IDENTITY, true, false).unwrap();
        tile.row(0, 0, &mut row);
        assert_eq!(row, [0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF]);
        // Between opaque and see-through, half see-through.
        let edge = Sampler::new(vec![0xFFFF_0000, 0], 2, 1, Transform::scale(4.0, 4.0), false, true).unwrap();
        edge.row(0, 0, &mut row);
        assert_eq!(row[0], 0xFFFF_0000);
        assert!(row[4] >> 24 > 64 && row[4] >> 24 < 192 && row[4] >> 16 & 255 == row[4] >> 24, "{:08x}", row[4]);
        assert_eq!(row[7], 0);
        // Shrunk a lot, it's halved first.
        let big = Sampler::new(vec![0xFF80_8080; 64 * 64], 64, 64, Transform::scale(0.1, 0.1), false, true).unwrap();
        assert!(big.width <= 16);
    }

    #[test]
    fn gradients() {
        let stops = [(0.0, Color::rgb(0x000000), 1.0), (1.0, Color::rgb(0xFFFFFF), 1.0)];
        let linear = Gradient::new(&stops, Spread::Pad, Shape::Linear { start: point(0.0, 0.0), direction: point(0.01, 0.0) }, Transform::IDENTITY);
        let mut row = vec![0; 120];
        linear.row(0, 0, &mut row);
        assert_eq!(row[0] & 255, 1);
        assert_eq!(row[50] & 255, 129);
        assert_eq!(row[110], 0xFFFF_FFFF);
        let repeat = Gradient { spread: Spread::Repeat, ..linear.clone() };
        repeat.row(0, 0, &mut row);
        assert_eq!(row[100] & 255, row[0] & 255);
        let radial = Gradient::new(&stops, Spread::Pad, Shape::Radial { center: point(50.0, 50.0), radius: 50.0, focus: point(50.0, 50.0), focal_radius: 0.0 }, Transform::IDENTITY);
        radial.row(0, 50, &mut row);
        assert!(row[50] & 255 <= 3);
        assert!(row[0] & 255 >= 250);
        assert_eq!(row[75] & 255, (row[24] & 255));
    }
}
