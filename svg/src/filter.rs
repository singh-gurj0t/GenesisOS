//! Filter effects' pixel work: Gaussian blur, offset, flood, compositing,
//! merging, blend modes and colour matrices, on premultiplied 0xAARRGGBB
//! pixels over the filter region, in sRGB or linear RGB. Per-pixel work is
//! integer arithmetic.

use alloc::vec;
use alloc::vec::Vec;

use crate::canvas::mul255;
use crate::math::{ceil, floor};

/// Premultiplied pixels over the filter region.
#[derive(Clone, Debug)]
pub struct Pixels {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u32>,
    /// Whether the colours are linear RGB (rather than sRGB).
    pub linear: bool,
}

const TO_LINEAR: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8,
    8, 9, 9, 9, 10, 10, 10, 11, 11, 12, 12, 12, 13, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 17, 18, 18, 19, 19, 20, 20, 21, 22, 22, 23, 23, 24, 24, 25, 25,
    26, 27, 27, 28, 29, 29, 30, 30, 31, 32, 32, 33, 34, 35, 35, 36, 37, 37, 38, 39, 40, 41, 41, 42, 43, 44, 45, 45, 46, 47, 48, 49, 50, 51, 51, 52, 53, 54,
    55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 76, 77, 78, 79, 80, 81, 82, 84, 85, 86, 87, 88, 90, 91, 92, 93, 95, 96,
    97, 99, 100, 101, 103, 104, 105, 107, 108, 109, 111, 112, 114, 115, 116, 118, 119, 121, 122, 124, 125, 127, 128, 130, 131, 133, 134, 136, 138, 139, 141,
    142, 144, 146, 147, 149, 151, 152, 154, 156, 157, 159, 161, 163, 164, 166, 168, 170, 171, 173, 175, 177, 179, 181, 183, 184, 186, 188, 190, 192, 194,
    196, 198, 200, 202, 204, 206, 208, 210, 212, 214, 216, 218, 220, 222, 224, 226, 229, 231, 233, 235, 237, 239, 242, 244, 246, 248, 250, 253, 255,
];

const TO_SRGB: [u8; 256] = [
    0, 13, 22, 28, 34, 38, 42, 46, 50, 53, 56, 59, 61, 64, 66, 69, 71, 73, 75, 77, 79, 81, 83, 85, 86, 88, 90, 92, 93, 95, 96, 98, 99, 101, 102, 104, 105, 106,
    108, 109, 110, 112, 113, 114, 115, 117, 118, 119, 120, 121, 122, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140,
    141, 142, 143, 144, 145, 146, 147, 148, 148, 149, 150, 151, 152, 153, 154, 155, 155, 156, 157, 158, 159, 159, 160, 161, 162, 163, 163, 164, 165, 166,
    167, 167, 168, 169, 170, 170, 171, 172, 173, 173, 174, 175, 175, 176, 177, 178, 178, 179, 180, 180, 181, 182, 182, 183, 184, 185, 185, 186, 187, 187,
    188, 189, 189, 190, 190, 191, 192, 192, 193, 194, 194, 195, 196, 196, 197, 197, 198, 199, 199, 200, 200, 201, 202, 202, 203, 203, 204, 205, 205, 206,
    206, 207, 208, 208, 209, 209, 210, 210, 211, 212, 212, 213, 213, 214, 214, 215, 215, 216, 216, 217, 218, 218, 219, 219, 220, 220, 221, 221, 222, 222,
    223, 223, 224, 224, 225, 226, 226, 227, 227, 228, 228, 229, 229, 230, 230, 231, 231, 232, 232, 233, 233, 234, 234, 235, 235, 236, 236, 237, 237, 238,
    238, 238, 239, 239, 240, 240, 241, 241, 242, 242, 243, 243, 244, 244, 245, 245, 246, 246, 246, 247, 247, 248, 248, 249, 249, 250, 250, 251, 251, 251,
    252, 252, 253, 253, 254, 254, 255, 255,
];

#[inline(always)]
fn channels(p: u32) -> [u32; 4] {
    [p >> 24, p >> 16 & 255, p >> 8 & 255, p & 255]
}

#[inline(always)]
fn pack(c: [u32; 4]) -> u32 {
    c[0] << 24 | c[1] << 16 | c[2] << 8 | c[3]
}

/// A premultiplied pixel without its alpha folded in.
#[inline(always)]
fn unpremultiply(p: u32) -> [u32; 4] {
    let [a, r, g, b] = channels(p);
    match a {
        0 => [0; 4],
        255 => [a, r, g, b],
        _ => [a, (r * 255 + a / 2) / a, (g * 255 + a / 2) / a, (b * 255 + a / 2) / a].map(|v| v.min(255)),
    }
}

#[inline(always)]
fn premultiply(c: [u32; 4]) -> u32 {
    let a = c[0];
    pack([a, mul255(c[1], a), mul255(c[2], a), mul255(c[3], a)])
}

impl Pixels {
    pub fn new(width: usize, height: usize, linear: bool) -> Pixels {
        Pixels { width, height, data: vec![0; width * height], linear }
    }

    /// The same pixels in linear RGB or sRGB.
    pub fn in_space(&self, linear: bool) -> Pixels {
        if self.linear == linear {
            return self.clone();
        }
        let table = if linear { &TO_LINEAR } else { &TO_SRGB };
        let data = self
            .data
            .iter()
            .map(|&p| {
                if p == 0 {
                    return 0;
                }
                let [a, r, g, b] = unpremultiply(p);
                premultiply([a, table[r as usize] as u32, table[g as usize] as u32, table[b as usize] as u32])
            })
            .collect();
        Pixels { width: self.width, height: self.height, data, linear }
    }

    /// Only the alpha (as SourceAlpha is).
    pub fn alpha(&self) -> Pixels {
        Pixels { data: self.data.iter().map(|&p| p & 0xFF00_0000).collect(), ..self.clone() }
    }

    /// Clears everything outside the rectangle `(x0, y0)`-`(x1, y1)`.
    pub fn keep(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        for y in 0..self.height {
            let row = &mut self.data[y * self.width..(y + 1) * self.width];
            if y < y0 || y >= y1 {
                row.fill(0);
            } else {
                row[..x0.min(self.width)].fill(0);
                row[x1.min(self.width)..].fill(0);
            }
        }
    }
}

/// A colour, premultiplied, in linear RGB if asked.
pub fn flood_color(argb: u32, linear: bool) -> u32 {
    let [a, r, g, b] = channels(argb);
    if linear {
        premultiply([a, TO_LINEAR[r as usize] as u32, TO_LINEAR[g as usize] as u32, TO_LINEAR[b as usize] as u32])
    } else {
        premultiply([a, r, g, b])
    }
}

// ---------------------------------------------------------------------------
// Blur.

/// Blurs one line of `count` pixels `step` apart, starting at `start`, by
/// a box `left` + 1 + `right` wide (outside the line counts as clear).
fn box_line(data: &mut [u32], start: usize, step: usize, count: usize, left: usize, right: usize, line: &mut Vec<u32>) {
    line.clear();
    line.extend((0..count).map(|i| data[start + i * step]));
    let size = (left + right + 1) as u32;
    let mut sums = [0u32; 4];
    // The window for pixel i is i - left ..= i + right.
    for &p in line.iter().take(right.min(count)) {
        let c = channels(p);
        for k in 0..4 {
            sums[k] += c[k];
        }
    }
    for i in 0..count {
        if i + right < count {
            let c = channels(line[i + right]);
            for k in 0..4 {
                sums[k] += c[k];
            }
        }
        data[start + i * step] = pack(sums.map(|s| (s + size / 2) / size));
        if i >= left {
            let c = channels(line[i - left]);
            for k in 0..4 {
                sums[k] -= c[k];
            }
        }
    }
}

/// A Gaussian kernel's weights from -radius to radius, in 1/65536ths.
fn gaussian_kernel(sigma: f32) -> Vec<u32> {
    let radius = ceil(3.0 * sigma) as i32;
    let weights: Vec<f64> = (-radius..=radius).map(|i| crate::math::exp(-((i * i) as f64) / (2.0 * (sigma * sigma) as f64))).collect();
    let total: f64 = weights.iter().sum();
    weights.iter().map(|w| (w / total * 65536.0 + 0.5) as u32).collect()
}

fn kernel_line(data: &mut [u32], start: usize, step: usize, count: usize, kernel: &[u32], line: &mut Vec<u32>) {
    line.clear();
    line.extend((0..count).map(|i| data[start + i * step]));
    let radius = kernel.len() / 2;
    for i in 0..count {
        let mut sums = [0u32; 4];
        for (j, &w) in kernel.iter().enumerate() {
            let at = i as isize + j as isize - radius as isize;
            if at >= 0 && (at as usize) < count {
                let c = channels(line[at as usize]);
                for k in 0..4 {
                    sums[k] += c[k] * w;
                }
            }
        }
        data[start + i * step] = pack(sums.map(|s| ((s + 32768) >> 16).min(255)));
    }
}

/// Blurs along one direction by `sigma` pixels: three box blurs for wide
/// ones (as the SVG specification describes), a true Gaussian for narrow.
fn blur_direction(pixels: &mut Pixels, sigma: f32, horizontal: bool) {
    let (w, h) = (pixels.width, pixels.height);
    let (lines, count, line_step, step) = if horizontal { (h, w, w, 1) } else { (w, h, 1, w) };
    let mut line = Vec::with_capacity(count);
    if sigma >= 2.0 {
        let d = floor(sigma * 1.879_971 + 0.5) as usize;
        let passes: [(usize, usize); 3] = if d % 2 == 1 {
            [(d / 2, d / 2); 3]
        } else {
            [(d / 2, d / 2 - 1), (d / 2 - 1, d / 2), (d / 2, d / 2)]
        };
        for l in 0..lines {
            for &(left, right) in &passes {
                box_line(&mut pixels.data, l * line_step, step, count, left, right, &mut line);
            }
        }
    } else if sigma > 0.0 {
        let kernel = gaussian_kernel(sigma);
        for l in 0..lines {
            kernel_line(&mut pixels.data, l * line_step, step, count, &kernel, &mut line);
        }
    }
}

/// A Gaussian blur, `sx` and `sy` pixels across and down.
pub fn blur(input: &Pixels, sx: f32, sy: f32) -> Pixels {
    let mut out = input.clone();
    if sx > 0.0 {
        blur_direction(&mut out, sx, true);
    }
    if sy > 0.0 {
        blur_direction(&mut out, sy, false);
    }
    // Rounding can leave colour a little over alpha.
    for p in &mut out.data {
        let [a, r, g, b] = channels(*p);
        *p = pack([a, r.min(a), g.min(a), b.min(a)]);
    }
    out
}

/// Moved by whole pixels.
pub fn offset(input: &Pixels, dx: i32, dy: i32) -> Pixels {
    let mut out = Pixels::new(input.width, input.height, input.linear);
    let (w, h) = (input.width as i32, input.height as i32);
    for y in 0..h {
        let sy = y - dy;
        if sy < 0 || sy >= h {
            continue;
        }
        for x in 0..w {
            let sx = x - dx;
            if sx >= 0 && sx < w {
                out.data[(y * w + x) as usize] = input.data[(sy * w + sx) as usize];
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Combining two images.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Operator {
    Over,
    In,
    Out,
    Atop,
    Xor,
    Arithmetic([f32; 4]),
}

/// `a` composited with `b` (feComposite's in and in2).
pub fn composite(a: &Pixels, b: &Pixels, operator: Operator) -> Pixels {
    let mut out = Pixels::new(a.width, a.height, a.linear);
    for (o, (&pa, &pb)) in out.data.iter_mut().zip(a.data.iter().zip(&b.data)) {
        let (ca, cb) = (channels(pa), channels(pb));
        let (aa, ab) = (ca[0], cb[0]);
        *o = match operator {
            Operator::Over => pack(core::array::from_fn(|k| ca[k] + mul255(cb[k], 255 - aa))),
            Operator::In => pack(ca.map(|c| mul255(c, ab))),
            Operator::Out => pack(ca.map(|c| mul255(c, 255 - ab))),
            Operator::Atop => pack(core::array::from_fn(|k| mul255(ca[k], ab) + mul255(cb[k], 255 - aa))),
            Operator::Xor => pack(core::array::from_fn(|k| mul255(ca[k], 255 - ab) + mul255(cb[k], 255 - aa))),
            Operator::Arithmetic([k1, k2, k3, k4]) => {
                if pa == 0 && pb == 0 && k4 <= 0.0 {
                    0
                } else {
                    let value = |x: u32, y: u32| {
                        let (x, y) = (x as f32 / 255.0, y as f32 / 255.0);
                        ((k1 * x * y + k2 * x + k3 * y + k4).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
                    };
                    let alpha = value(aa, ab);
                    pack([alpha, value(ca[1], cb[1]).min(alpha), value(ca[2], cb[2]).min(alpha), value(ca[3], cb[3]).min(alpha)])
                }
            }
        };
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BlendMode {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
}

impl BlendMode {
    pub fn parse(text: &str) -> BlendMode {
        match text.trim() {
            "multiply" => BlendMode::Multiply,
            "screen" => BlendMode::Screen,
            "overlay" => BlendMode::Overlay,
            "darken" => BlendMode::Darken,
            "lighten" => BlendMode::Lighten,
            "color-dodge" => BlendMode::ColorDodge,
            "color-burn" => BlendMode::ColorBurn,
            "hard-light" => BlendMode::HardLight,
            "soft-light" => BlendMode::SoftLight,
            "difference" => BlendMode::Difference,
            "exclusion" => BlendMode::Exclusion,
            _ => BlendMode::Normal,
        }
    }

    /// The separable blend function on unpremultiplied 0-1 values (`b`
    /// backdrop, `s` source).
    fn mix(self, b: f32, s: f32) -> f32 {
        let hard = |b: f32, s: f32| if s <= 0.5 { b * 2.0 * s } else { let t = 2.0 * s - 1.0; b + t - b * t };
        match self {
            BlendMode::Normal => s,
            BlendMode::Multiply => b * s,
            BlendMode::Screen => b + s - b * s,
            BlendMode::Overlay => hard(s, b),
            BlendMode::Darken => b.min(s),
            BlendMode::Lighten => b.max(s),
            BlendMode::ColorDodge => {
                if b == 0.0 {
                    0.0
                } else if s >= 1.0 {
                    1.0
                } else {
                    (b / (1.0 - s)).min(1.0)
                }
            }
            BlendMode::ColorBurn => {
                if b >= 1.0 {
                    1.0
                } else if s <= 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - b) / s).min(1.0)
                }
            }
            BlendMode::HardLight => hard(b, s),
            BlendMode::SoftLight => {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { crate::math::sqrt(b) };
                    b + (2.0 * s - 1.0) * (d - b)
                }
            }
            BlendMode::Difference => (b - s).abs(),
            BlendMode::Exclusion => b + s - 2.0 * b * s,
        }
    }
}

/// `source` blended onto `backdrop` (feBlend's in and in2).
pub fn blend(source: &Pixels, backdrop: &Pixels, mode: BlendMode) -> Pixels {
    let mut out = Pixels::new(source.width, source.height, source.linear);
    for (o, (&ps, &pb)) in out.data.iter_mut().zip(source.data.iter().zip(&backdrop.data)) {
        let (cs, cb) = (channels(ps), channels(pb));
        let (a_s, a_b) = (cs[0], cb[0]);
        let alpha = a_s + a_b - mul255(a_s, a_b);
        *o = match mode {
            BlendMode::Normal => pack(core::array::from_fn(|k| cs[k] + mul255(cb[k], 255 - a_s))),
            BlendMode::Multiply => pack(core::array::from_fn(|k| if k == 0 { alpha } else { (mul255(cs[k], 255 - a_b) + mul255(cb[k], 255 - a_s) + mul255(cs[k], cb[k])).min(alpha) })),
            BlendMode::Screen => pack(core::array::from_fn(|k| if k == 0 { alpha } else { cs[k] + cb[k] - mul255(cs[k], cb[k]) })),
            BlendMode::Darken | BlendMode::Lighten => pack(core::array::from_fn(|k| {
                if k == 0 {
                    return alpha;
                }
                let (x, y) = (mul255(cs[k], a_b), mul255(cb[k], a_s));
                let pick = if mode == BlendMode::Darken { x.min(y) } else { x.max(y) };
                (pick + mul255(cs[k], 255 - a_b) + mul255(cb[k], 255 - a_s)).min(alpha)
            })),
            _ => {
                if ps == 0 {
                    pb
                } else if pb == 0 {
                    ps
                } else {
                    let (fs, fb) = (a_s as f32 / 255.0, a_b as f32 / 255.0);
                    let us = unpremultiply(ps);
                    let ub = unpremultiply(pb);
                    pack(core::array::from_fn(|k| {
                        if k == 0 {
                            return alpha;
                        }
                        let (s, b) = (us[k] as f32 / 255.0, ub[k] as f32 / 255.0);
                        let value = (1.0 - fb) * fs * s + (1.0 - fs) * fb * b + fs * fb * mode.mix(b, s);
                        ((value * 255.0 + 0.5) as u32).min(alpha)
                    }))
                }
            }
        };
    }
    out
}

/// Applies a 5x4 colour matrix (rows R, G, B, A; columns R, G, B, A, 1) to
/// unpremultiplied colours.
pub fn color_matrix(input: &Pixels, matrix: &[f32; 20]) -> Pixels {
    let fixed: [i32; 20] = core::array::from_fn(|i| (matrix[i] * 65536.0 + if matrix[i] < 0.0 { -0.5 } else { 0.5 }) as i32);
    // A transparent pixel stays transparent unless the matrix adds alpha.
    let adds_alpha = fixed[19] > 0;
    let mut out = Pixels::new(input.width, input.height, input.linear);
    for (o, &p) in out.data.iter_mut().zip(&input.data) {
        if p == 0 && !adds_alpha {
            continue;
        }
        let [a, r, g, b] = unpremultiply(p).map(|v| v as i64);
        let row = |i: usize| {
            let m = &fixed[i * 5..i * 5 + 5];
            let value = m[0] as i64 * r + m[1] as i64 * g + m[2] as i64 * b + m[3] as i64 * a + m[4] as i64 * 255;
            ((value + 32768) >> 16).clamp(0, 255) as u32
        };
        *o = premultiply([row(3), row(0), row(1), row(2)]);
    }
    out
}

/// The matrix for feColorMatrix type="saturate".
pub fn saturate_matrix(s: f32) -> [f32; 20] {
    [
        0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0,
        0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0,
        0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0,
        0.0, 0.0, 0.0, 1.0, 0.0,
    ]
}

/// The matrix for feColorMatrix type="hueRotate", by `degrees`.
pub fn hue_rotate_matrix(degrees: f32) -> [f32; 20] {
    let (s, c) = crate::math::sin_cos(degrees * core::f32::consts::PI / 180.0);
    [
        0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928, 0.0, 0.0,
        0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.140, 0.072 - c * 0.072 - s * 0.283, 0.0, 0.0,
        0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072, 0.0, 0.0,
        0.0, 0.0, 0.0, 1.0, 0.0,
    ]
}

/// The matrix for feColorMatrix type="luminanceToAlpha".
pub const LUMINANCE_TO_ALPHA: [f32; 20] = [
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.2125, 0.7154, 0.0721, 0.0, 0.0,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: usize, height: usize, data: Vec<u32>) -> Pixels {
        Pixels { width, height, data, linear: false }
    }

    #[test]
    fn blurs_keep_their_total() {
        // A solid square in the middle: blurring keeps its total and its
        // symmetry, and falls off away from it.
        let mut data = vec![0u32; 61 * 61];
        for y in 26..35 {
            for x in 26..35 {
                data[y * 61 + x] = 0xFFFF_FFFF;
            }
        }
        for sigma in [0.7, 1.5, 2.0, 3.3, 6.0] {
            let blurred = blur(&image(61, 61, data.clone()), sigma, sigma);
            let total: u32 = blurred.data.iter().map(|p| p >> 24).sum();
            assert!((total as i32 - 81 * 255).abs() < 81 * 255 / 30, "{sigma}: {total}");
            let alpha = |x: usize, y: usize| blurred.data[y * 61 + x] >> 24;
            assert_eq!(alpha(25, 30), alpha(35, 30), "{sigma}");
            assert_eq!(alpha(30, 25), alpha(30, 35), "{sigma}");
            assert!(alpha(30, 30) >= alpha(34, 30) && alpha(34, 30) > alpha(35, 30) && alpha(35, 30) >= alpha(37, 30), "{sigma}");
        }
    }

    #[test]
    fn combines() {
        let red = image(1, 1, vec![0xFFFF_0000]);
        let half_blue = image(1, 1, vec![0x8000_0080]);
        assert_eq!(composite(&half_blue, &red, Operator::Over).data, [0xFF7F_0080]);
        assert_eq!(composite(&red, &half_blue, Operator::In).data, [0x8080_0000]);
        assert_eq!(composite(&red, &half_blue, Operator::Out).data, [0x7F7F_0000]);
        assert_eq!(blend(&half_blue, &red, BlendMode::Normal).data, [0xFF7F_0080]);
        assert_eq!(blend(&red, &red, BlendMode::Multiply).data, [0xFFFF_0000]);
        assert_eq!(offset(&image(2, 1, vec![1, 2]), 1, 0).data, [0, 1]);
        let gray = color_matrix(&red, &saturate_matrix(0.0));
        assert_eq!(gray.data[0] >> 24, 255);
        assert_eq!(gray.data[0] >> 16 & 255, gray.data[0] & 255);
        let linear = red.in_space(true);
        assert_eq!(linear.in_space(false).data, red.data);
        assert_eq!(image(1, 1, vec![0xFF80_8080]).in_space(true).data, [0xFF37_3737]);
    }
}
