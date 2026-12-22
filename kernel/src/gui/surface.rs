//! Pixel surfaces: the screen itself, and off-screen pictures that windows
//! and the console draw into before they're copied to the screen.
//!
//! Besides rectangles and text, surfaces draw smooth shapes (rounded
//! rectangles, circles, lines) and soft shadows. Shapes are described by
//! how far each pixel is from their edge, which gives smooth, anti-aliased
//! edges with integer maths only.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use common::boot_info::PixelOrder;
use genesis_fonts::Face;
use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    /// Blends toward `other`; `amount` 0 keeps `self`, 255 gives `other`.
    pub const fn mix(self, other: Color, amount: u8) -> Color {
        const fn mix(a: u8, b: u8, amount: u8) -> u8 {
            ((a as u16 * (255 - amount as u16) + b as u16 * amount as u16) / 255) as u8
        }
        Color(mix(self.0, other.0, amount), mix(self.1, other.1, amount), mix(self.2, other.2, amount))
    }

    fn pixel(self) -> u32 {
        let Color(r, g, b) = self;
        if BGR.load(Relaxed) { u32::from_le_bytes([b, g, r, 0]) } else { u32::from_le_bytes([r, g, b, 0]) }
    }

    fn from_pixel(pixel: u32) -> Color {
        let [x, g, y, _] = pixel.to_le_bytes();
        if BGR.load(Relaxed) { Color(y, g, x) } else { Color(x, g, y) }
    }
}

pub const BLACK: Color = Color(0, 0, 0);
pub const WHITE: Color = Color(255, 255, 255);

/// Whether the screen stores pixels blue first. Every surface uses the
/// screen's order, so copying to it is a plain copy.
static BGR: AtomicBool = AtomicBool::new(true);

pub fn set_pixel_order(order: PixelOrder) {
    BGR.store(matches!(order, PixelOrder::Bgr), Relaxed);
}

/// Turns pixels in the usual 0x00RRGGBB form, as programs draw them, into
/// the screen's order.
pub fn from_xrgb(pixels: &mut [u32]) {
    // Stored little-endian, 0x00RRGGBB is blue first: the BGR order.
    if !BGR.load(Relaxed) {
        for pixel in pixels {
            *pixel = (*pixel & 0x00FF00) | (*pixel >> 16 & 0xFF) | (*pixel & 0xFF) << 16;
        }
    }
}

/// A font in one weight and size.
#[derive(Clone, Copy)]
pub enum Font {
    /// Noto Sans Mono: every character is as wide as the next, for the
    /// terminal and text files.
    Mono(FontWeight, RasterHeight),
    /// Noto Sans, for everything else.
    Sans(&'static Face),
}

pub const MONO: Font = Font::Mono(FontWeight::Regular, RasterHeight::Size16);
pub const CONSOLE: Font = Font::Mono(FontWeight::Regular, RasterHeight::Size20);
pub const CONSOLE_HEADING: Font = Font::Mono(FontWeight::Bold, RasterHeight::Size32);
/// 13 pixels: small print.
pub const CAPTION: Font = Font::Sans(&genesis_fonts::CAPTION);
/// 14 pixels: window titles, menus, labels.
pub const UI: Font = Font::Sans(&genesis_fonts::UI);
/// 15 pixels: the text inside apps.
pub const BODY: Font = Font::Sans(&genesis_fonts::BODY);
pub const BODY_STRONG: Font = Font::Sans(&genesis_fonts::BODY_STRONG);
/// 20 pixels, bold: headings.
pub const SUBTITLE: Font = Font::Sans(&genesis_fonts::SUBTITLE);
/// 30 pixels, bold.
pub const TITLE: Font = Font::Sans(&genesis_fonts::TITLE);
/// 56 pixels, bold: big clocks.
pub const DISPLAY: Font = Font::Sans(&genesis_fonts::DISPLAY);

impl Font {
    /// Pixels from one line to the next.
    pub const fn height(self) -> usize {
        match self {
            Font::Mono(_, size) => size.val(),
            Font::Sans(face) => face.line_height as usize,
        }
    }

    /// How wide each character is, for monospaced fonts (an average for
    /// the others).
    pub const fn char_width(self) -> usize {
        match self {
            Font::Mono(weight, size) => get_raster_width(weight, size),
            Font::Sans(face) => face.line_height as usize / 2,
        }
    }

    pub fn width(self, text: &str) -> usize {
        match self {
            Font::Mono(..) => text.chars().count() * self.char_width(),
            Font::Sans(face) => face.width(text),
        }
    }

    /// Where to draw a line of text so it sits centred in a box `height`
    /// pixels tall starting at `top`.
    pub fn centered_top(self, top: i32, height: i32) -> i32 {
        match self {
            Font::Mono(_, size) => top + (height - size.val() as i32) / 2,
            Font::Sans(face) => face.centered_top(top, height),
        }
    }

    /// `text`, cut short with "…" if it's wider than `max_width`.
    pub fn ellipsize(self, text: &str, max_width: usize) -> String {
        if self.width(text) <= max_width {
            return String::from(text);
        }
        let mut cut = String::new();
        for c in text.chars() {
            cut.push(c);
            cut.push('…');
            if self.width(&cut) > max_width {
                cut.pop();
                cut.pop();
                break;
            }
            cut.pop();
        }
        cut.push('…');
        cut
    }
}

/// Bit flags naming the corners of a rectangle.
pub mod corners {
    pub const TOP_LEFT: u8 = 1;
    pub const TOP_RIGHT: u8 = 2;
    pub const BOTTOM_RIGHT: u8 = 4;
    pub const BOTTOM_LEFT: u8 = 8;
    pub const TOP: u8 = TOP_LEFT | TOP_RIGHT;
    pub const BOTTOM: u8 = BOTTOM_LEFT | BOTTOM_RIGHT;
    pub const ALL: u8 = TOP | BOTTOM;
}

/// Shapes as signed distances: how far a point is outside the shape's
/// edge (negative inside). Everything is in 1/16ths of a pixel.
pub mod shape {
    /// One pixel.
    pub const PX: i32 = 16;

    pub fn length(dx: i32, dy: i32) -> i32 {
        if dx == 0 {
            return dy.abs();
        }
        if dy == 0 {
            return dx.abs();
        }
        ((dx as i64 * dx as i64 + dy as i64 * dy as i64) as u64).isqrt() as i32
    }

    pub fn circle(px: i32, py: i32, cx: i32, cy: i32, radius: i32) -> i32 {
        length(px - cx, py - cy) - radius
    }

    /// A `w` by `h` rectangle at (x, y), corners rounded by `r`.
    pub fn round_rect(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32, r: i32) -> i32 {
        let qx = (2 * (px - x) - w).abs() / 2 - w / 2 + r;
        let qy = (2 * (py - y) - h).abs() / 2 - h / 2 + r;
        length(qx.max(0), qy.max(0)) + qx.max(qy).min(0) - r
    }

    /// The distance to the line segment from (ax, ay) to (bx, by).
    pub fn segment(px: i32, py: i32, ax: i32, ay: i32, bx: i32, by: i32) -> i32 {
        let (pax, pay, bax, bay) = ((px - ax) as i64, (py - ay) as i64, (bx - ax) as i64, (by - ay) as i64);
        let along = pax * bax + pay * bay;
        let squared = bax * bax + bay * bay;
        if along <= 0 || squared == 0 {
            return length(px - ax, py - ay);
        }
        if along >= squared {
            return length(px - bx, py - by);
        }
        ((pax * bay - pay * bax).abs() / length(bax as i32, bay as i32).max(1) as i64) as i32
    }
}

/// A rectangle of pixels in memory.
pub struct Surface {
    pixels: *mut u32,
    pub width: usize,
    pub height: usize,
    /// Pixels from one row to the next; can be more than `width`.
    stride: usize,
    /// The memory, when the surface owns it (it doesn't for the screen).
    _memory: Option<Vec<u32>>,
    /// Drawing only touches pixels inside this: left, top, right, bottom.
    clip: (i32, i32, i32, i32),
}

// SAFETY: a surface's pixels are only reached through the surface.
unsafe impl Send for Surface {}

impl Surface {
    /// An off-screen surface, filled with black.
    pub fn new(width: usize, height: usize) -> Surface {
        let mut memory = vec![0; width * height];
        let clip = (0, 0, width as i32, height as i32);
        Surface { pixels: memory.as_mut_ptr(), width, height, stride: width, _memory: Some(memory), clip }
    }

    /// A surface over memory someone else owns, such as the screen.
    ///
    /// # Safety
    /// `pixels` must point to `height` rows of `stride` pixels that stay
    /// valid as long as the surface is used.
    pub unsafe fn from_raw(pixels: *mut u32, width: usize, height: usize, stride: usize) -> Surface {
        Surface { pixels, width, height, stride, _memory: None, clip: (0, 0, width as i32, height as i32) }
    }

    /// Keeps all drawing inside the `w` by `h` rectangle at (x, y), until
    /// `reset_clip`.
    pub fn set_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let (width, height) = (self.width as i32, self.height as i32);
        // (An empty rectangle, of no width or less, lets nothing through.)
        let (left, top) = (x.clamp(0, width), y.clamp(0, height));
        self.clip = (left, top, x.saturating_add(w.max(0)).clamp(left, width), y.saturating_add(h.max(0)).clamp(top, height));
    }

    /// The rectangle drawing is kept inside: x, y, width and height.
    pub fn clip_area(&self) -> (i32, i32, i32, i32) {
        let (left, top, right, bottom) = self.clip;
        (left, top, right - left, bottom - top)
    }

    pub fn reset_clip(&mut self) {
        self.clip = (0, 0, self.width as i32, self.height as i32);
    }

    fn visible(&self, x: i32, y: i32) -> bool {
        let (left, top, right, bottom) = self.clip;
        (left..right).contains(&x) && (top..bottom).contains(&y)
    }

    fn row(&self, y: usize) -> &[u32] {
        unsafe { core::slice::from_raw_parts(self.pixels.add(y * self.stride), self.width) }
    }

    /// The pixels in `rect` (clipped to the surface), row after row, as
    /// 0x00RRGGBB (for saving: a screenshot), with its size.
    pub fn copy_xrgb(&self, (x, y, w, h): (i32, i32, i32, i32)) -> (usize, usize, Vec<u32>) {
        let (x0, y0) = (x.max(0) as usize, y.max(0) as usize);
        let x1 = ((x + w).max(0) as usize).min(self.width);
        let y1 = ((y + h).max(0) as usize).min(self.height);
        let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        let mut pixels = Vec::with_capacity(w * h);
        for row in y0..y0 + h {
            pixels.extend_from_slice(&self.row(row)[x0..x0 + w]);
        }
        // The screen's order to the usual one (the same swap).
        from_xrgb(&mut pixels);
        (w, h, pixels)
    }

    pub fn row_mut(&mut self, y: usize) -> &mut [u32] {
        unsafe { core::slice::from_raw_parts_mut(self.pixels.add(y * self.stride), self.width) }
    }

    /// The part of the `w` by `h` rectangle at (x, y) inside the surface
    /// and its clip, as row and column ranges. When none of it is inside,
    /// both are empty (and start at 0): a rectangle wholly beside the clip
    /// would otherwise get its rows, and empty columns at the clip's edge,
    /// far from the rectangle, which callers working out where in their
    /// source those columns fall would read past its end.
    fn clip(&self, x: i32, y: i32, w: i32, h: i32) -> (core::ops::Range<usize>, core::ops::Range<usize>) {
        let (clip_left, clip_top, clip_right, clip_bottom) = self.clip;
        let (left, right) = (x.clamp(clip_left, clip_right) as usize, x.saturating_add(w).clamp(clip_left, clip_right) as usize);
        let (top, bottom) = (y.clamp(clip_top, clip_bottom) as usize, y.saturating_add(h).clamp(clip_top, clip_bottom) as usize);
        if right <= left || bottom <= top {
            return (0..0, 0..0);
        }
        (top..bottom, left..right)
    }

    pub fn put_pixel(&mut self, x: i32, y: i32, color: Color) {
        if self.visible(x, y) {
            self.row_mut(y as usize)[x as usize] = color.pixel();
        }
    }

    pub fn get_pixel(&self, x: i32, y: i32) -> Option<Color> {
        if (0..self.width as i32).contains(&x) && (0..self.height as i32).contains(&y) {
            return Some(Color::from_pixel(self.row(y as usize)[x as usize]));
        }
        None
    }

    fn blend_pixel(&mut self, x: usize, y: usize, color: Color, amount: u8) {
        let pixel = &mut self.row_mut(y)[x];
        *pixel = match amount {
            255 => color.pixel(),
            _ => Color::from_pixel(*pixel).mix(color, amount).pixel(),
        };
    }

    pub fn fill(&mut self, color: Color) {
        self.fill_rect(0, 0, self.width as i32, self.height as i32, color);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let (rows, columns) = self.clip(x, y, w, h);
        let pixel = color.pixel();
        for row in rows {
            self.row_mut(row)[columns.clone()].fill(pixel);
        }
    }

    /// Mixes `color` over a rectangle; `amount` 255 covers it completely.
    pub fn blend_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color, amount: u8) {
        if amount == 255 {
            return self.fill_rect(x, y, w, h, color);
        }
        let (rows, columns) = self.clip(x, y, w, h);
        // (The same sums as `Color::mix`, a row at a time.)
        let color = color.pixel();
        for row in rows {
            fast::blend_color(&mut self.row_mut(row)[columns.clone()], color, amount);
        }
    }

    /// Paints `color` over the pixels in `left..right`, `top..bottom` that
    /// fall inside a shape. `distance` gets each pixel's centre, in 1/16ths
    /// of a pixel, and says how far it is outside the shape; pixels on the
    /// edge are blended for smoothness. `amount` 255 is fully opaque.
    pub fn draw_shape(
        &mut self,
        bounds: (i32, i32, i32, i32),
        color: Color,
        amount: u8,
        distance: impl Fn(i32, i32) -> i32,
    ) {
        self.draw_shape_with(bounds, amount, distance, |_, _| color);
    }

    /// Like `draw_shape`, with each pixel's colour from `color` (given the
    /// pixel's position).
    pub fn draw_shape_with(
        &mut self,
        (left, top, right, bottom): (i32, i32, i32, i32),
        amount: u8,
        distance: impl Fn(i32, i32) -> i32,
        color: impl Fn(i32, i32) -> Color,
    ) {
        let (rows, columns) = self.clip(left, top, right - left, bottom - top);
        for py in rows {
            for px in columns.clone() {
                let d = distance(px as i32 * shape::PX + shape::PX / 2, py as i32 * shape::PX + shape::PX / 2);
                let coverage = (shape::PX / 2 - d).clamp(0, shape::PX) as u32;
                if coverage > 0 {
                    let color = color(px as i32, py as i32);
                    self.blend_pixel(px, py, color, (amount as u32 * coverage / shape::PX as u32) as u8);
                }
            }
        }
    }


    /// A ring `width` thick, mixed in by `amount`; coordinates in 1/16ths
    /// of a pixel.
    pub fn faint_circle(&mut self, cx: i32, cy: i32, radius: i32, width: i32, color: Color, amount: u8) {
        let bounds = bounds_around(cx, cy, radius + width);
        self.draw_shape(bounds, color, amount, |px, py| shape::circle(px, py, cx, cy, radius).abs() - width / 2);
    }

    /// A rectangle with smoothly rounded `corners` (see `corners`), mixed
    /// over what's there by `amount`.
    #[allow(clippy::too_many_arguments)]
    pub fn round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color, amount: u8, which: u8) {
        let r = r.min(w / 2).min(h / 2).max(0);
        if r == 0 {
            return self.blend_rect(x, y, w, h, color, amount);
        }
        // The straight parts in one go...
        self.blend_rect(x, y + r, w, h - 2 * r, color, amount);
        self.blend_rect(x + r, y, w - 2 * r, r, color, amount);
        self.blend_rect(x + r, y + h - r, w - 2 * r, r, color, amount);
        // ...and the corners pixel by pixel.
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        let squares = [
            (corners::TOP_LEFT, x, y),
            (corners::TOP_RIGHT, x + w - r, y),
            (corners::BOTTOM_RIGHT, x + w - r, y + h - r),
            (corners::BOTTOM_LEFT, x, y + h - r),
        ];
        for (corner, cx, cy) in squares {
            if which & corner != 0 {
                let distance = |px, py| shape::round_rect(px, py, sx, sy, sw, sh, sr);
                self.draw_shape((cx, cy, cx + r, cy + r), color, amount, distance);
            } else {
                self.blend_rect(cx, cy, r, r, color, amount);
            }
        }
    }

    pub fn fill_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color) {
        self.round_rect(x, y, w, h, r, color, 255, corners::ALL);
    }


    /// A one-pixel rounded outline, drawn just inside the rectangle.
    pub fn round_outline(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color, amount: u8) {
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        let ring = |px, py| (shape::round_rect(px, py, sx, sy, sw, sh, sr) + shape::PX / 2).abs() - shape::PX / 2;
        let r = r.max(1);
        // The four edges between the corners, then the corners.
        self.blend_rect(x + r, y, w - 2 * r, 1, color, amount);
        self.blend_rect(x + r, y + h - 1, w - 2 * r, 1, color, amount);
        self.blend_rect(x, y + r, 1, h - 2 * r, color, amount);
        self.blend_rect(x + w - 1, y + r, 1, h - 2 * r, color, amount);
        for (cx, cy) in [(x, y), (x + w - r, y), (x + w - r, y + h - r), (x, y + h - r)] {
            self.draw_shape((cx, cy, cx + r, cy + r), color, amount, ring);
        }
    }

    /// A disc; coordinates in 1/16ths of a pixel.
    pub fn fill_circle(&mut self, cx: i32, cy: i32, radius: i32, color: Color) {
        let bounds = bounds_around(cx, cy, radius);
        self.draw_shape(bounds, color, 255, |px, py| shape::circle(px, py, cx, cy, radius));
    }

    /// A ring `width` thick; coordinates in 1/16ths of a pixel.
    pub fn stroke_circle(&mut self, cx: i32, cy: i32, radius: i32, width: i32, color: Color) {
        let bounds = bounds_around(cx, cy, radius + width);
        self.draw_shape(bounds, color, 255, |px, py| shape::circle(px, py, cx, cy, radius).abs() - width / 2);
    }

    /// A line `width` thick with round ends; coordinates in 1/16ths of a
    /// pixel.
    pub fn line(&mut self, (ax, ay): (i32, i32), (bx, by): (i32, i32), width: i32, color: Color) {
        let pad = width + shape::PX;
        let bounds = (
            (ax.min(bx) - pad).div_euclid(shape::PX),
            (ay.min(by) - pad).div_euclid(shape::PX),
            (ax.max(bx) + pad).div_euclid(shape::PX) + 1,
            (ay.max(by) + pad).div_euclid(shape::PX) + 1,
        );
        self.draw_shape(bounds, color, 255, |px, py| shape::segment(px, py, ax, ay, bx, by) - width / 2);
    }

    /// A soft shadow cast by a rounded rectangle above the surface: dark
    /// (by `strength`, 0-255) at its edge, fading out over `spread` pixels.
    /// The rectangle itself is shaded too, except where `covered` says the
    /// thing casting it will be drawn anyway: a shadow dropped below a
    /// window, say, fills the strip just under it.
    #[allow(clippy::too_many_arguments)]
    pub fn drop_shadow(&mut self, (x, y, w, h): (i32, i32, i32, i32), r: i32, spread: i32, strength: u8, covered: (i32, i32, i32, i32)) {
        self.halo(x, y, w, h, r, spread, strength);
        let r = r.min(w / 2).min(h / 2).max(0);
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        let (rows, columns) = self.clip(x, y, w, h);
        let (cx, cy, cw, ch) = covered;
        for py in rows {
            let row_covered = (cy..cy + ch).contains(&(py as i32));
            let corner_row = (py as i32) < y + r || py as i32 >= y + h - r;
            let spans = if row_covered {
                [(columns.start as i32, cx.min(columns.end as i32)), ((cx + cw).max(columns.start as i32), columns.end as i32)]
            } else {
                [(columns.start as i32, columns.end as i32), (0, 0)]
            };
            for (from, to) in spans {
                let from = from.max(0);
                if from >= to {
                    continue;
                }
                if !corner_row {
                    // Darkening is mixing toward black.
                    fast::mix_color(&mut self.row_mut(py)[from as usize..to as usize], 0, strength as u32);
                    continue;
                }
                for px in from..to {
                    let pixel = &mut self.row_mut(py)[px as usize];
                    if corner_row && (px < x + r || px >= x + w - r) {
                        // In a rounded corner: `halo` shaded what's outside.
                        let center = |v: i32| v * shape::PX + shape::PX / 2;
                        let d = shape::round_rect(center(px), center(py as i32), sx, sy, sw, sh, sr);
                        let coverage = (shape::PX / 2 - d).clamp(0, shape::PX) as u32;
                        if d > 0 || coverage == 0 {
                            continue;
                        }
                        *pixel = darken(*pixel, (strength as u32 * coverage / shape::PX as u32) as u8);
                    } else {
                        *pixel = darken(*pixel, strength);
                    }
                }
            }
        }
    }

    /// Darkens the pixels around a rounded rectangle, by an amount that
    /// fades from `strength` at its edge to nothing `spread` pixels out.
    #[allow(clippy::too_many_arguments)]
    fn halo(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, spread: i32, strength: u8) {
        let r = r.min(w / 2).min(h / 2).max(0);
        let reach = (spread * shape::PX) as u32;
        // How strong the halo is `d` (in 1/16ths of a pixel) from the edge.
        let fade = |d: i32| -> u8 {
            if d <= 0 || d as u32 >= reach {
                return 0;
            }
            let t = reach - d as u32;
            (strength as u32 * t / reach * t / reach) as u8
        };
        let shade_rect = |surface: &mut Surface, x: i32, y: i32, w: i32, h: i32, amount: u8| {
            if amount == 0 {
                return;
            }
            let (rows, columns) = surface.clip(x, y, w, h);
            for row in rows {
                fast::mix_color(&mut surface.row_mut(row)[columns.clone()], 0, amount as u32);
            }
        };
        // Along the straight edges, the amount only depends on the
        // distance, so it's worked out once per row or column.
        for k in 0..spread {
            let amount = fade(k * shape::PX + shape::PX / 2);
            shade_rect(self, x + r, y - 1 - k, w - 2 * r, 1, amount);
            shade_rect(self, x + r, y + h + k, w - 2 * r, 1, amount);
            shade_rect(self, x - 1 - k, y + r, 1, h - 2 * r, amount);
            shade_rect(self, x + w + k, y + r, 1, h - 2 * r, amount);
        }
        // The corners, pixel by pixel.
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        let size = spread + r;
        for (cx, cy) in [(x - spread, y - spread), (x + w - r, y - spread), (x + w - r, y + h - r), (x - spread, y + h - r)] {
            let (rows, columns) = self.clip(cx, cy, size, size);
            for py in rows {
                for px in columns.clone() {
                    let center = |v: usize| v as i32 * shape::PX + shape::PX / 2;
                    let amount = fade(shape::round_rect(center(px), center(py), sx, sy, sw, sh, sr));
                    if amount > 0 {
                        let pixel = &mut self.row_mut(py)[px];
                        *pixel = darken(*pixel, amount);
                    }
                }
            }
        }
    }
    /// Draws `text` with its line's top-left corner at (x, y) and returns
    /// the x just past it. Without a `background`, the letters are blended
    /// over what's already there.
    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, font: Font, color: Color, background: Option<Color>) -> i32 {
        match font {
            Font::Mono(weight, size) => self.draw_mono(x, y, text, weight, size, color, background),
            Font::Sans(face) => {
                let baseline = y + face.ascent as i32;
                x + face.layout(text, |offset, glyph, _| {
                    let bitmap = face.bitmap(glyph);
                    let (left, top) = (x + offset + glyph.left as i32, baseline - glyph.top as i32);
                    let width = glyph.width as usize;
                    for (row, coverage) in bitmap.chunks(width.max(1)).enumerate() {
                        let py = top + row as i32;
                        if !(self.clip.1..self.clip.3).contains(&py) {
                            continue;
                        }
                        for (column, &amount) in coverage.iter().enumerate() {
                            let px = left + column as i32;
                            if amount == 0 || !(self.clip.0..self.clip.2).contains(&px) {
                                continue;
                            }
                            let pixel = &mut self.row_mut(py as usize)[px as usize];
                            let under = background.unwrap_or_else(|| Color::from_pixel(*pixel));
                            *pixel = under.mix(color, amount).pixel();
                        }
                    }
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_mono(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        weight: FontWeight,
        size: RasterHeight,
        color: Color,
        background: Option<Color>,
    ) -> i32 {
        let mut x = x;
        for c in text.chars() {
            let glyph = get_raster(c, weight, size)
                .or_else(|| get_raster('\u{FFFD}', weight, size))
                .expect("the font is missing the replacement character");
            for (dy, row) in glyph.raster().iter().enumerate() {
                let py = y + dy as i32;
                if !(self.clip.1..self.clip.3).contains(&py) {
                    continue;
                }
                for (dx, &intensity) in row.iter().enumerate() {
                    let px = x + dx as i32;
                    if !(self.clip.0..self.clip.2).contains(&px) {
                        continue;
                    }
                    let pixel = &mut self.row_mut(py as usize)[px as usize];
                    let under = background.unwrap_or_else(|| Color::from_pixel(*pixel));
                    *pixel = under.mix(color, intensity).pixel();
                }
            }
            x += glyph.width() as i32;
        }
        x
    }

    /// Mixes the `area` of `source` (a surface the same size) over the
    /// same area of this one: `t` of 256 of it.
    pub fn mix_part(&mut self, source: &Surface, (x, y, w, h): (i32, i32, i32, i32), t: u32) {
        let (rows, columns) = self.clip(x, y, w, h);
        let columns = columns.start.min(source.width)..columns.end.min(source.width);
        if columns.is_empty() {
            return;
        }
        for row in rows.filter(|&row| row < source.height) {
            let from = &source.row(row)[columns.clone()];
            fast::mix_into(&mut self.row_mut(row)[columns.clone()], from, t);
        }
    }

    /// Copies all of `source` onto this surface with its top-left corner at
    /// (x, y), cutting off whatever falls outside.
    pub fn blit(&mut self, source: &Surface, x: i32, y: i32) {
        self.blit_part(source, (0, 0, source.width as i32, source.height as i32), x, y);
    }

    /// Copies the `w` by `h` part of `source` at (sx, sy) to (x, y).
    pub fn blit_part(&mut self, source: &Surface, (sx, sy, w, h): (i32, i32, i32, i32), x: i32, y: i32) {
        // Keep to the part of the source that exists.
        let (x, y, sx, sy, w, h) = {
            let (dx, dy) = ((-sx).max(0), (-sy).max(0));
            let w = (w - dx).min(source.width as i32 - sx - dx);
            let h = (h - dy).min(source.height as i32 - sy - dy);
            (x + dx, y + dy, sx + dx, sy + dy, w, h)
        };
        let (rows, columns) = self.clip(x, y, w, h);
        if columns.is_empty() {
            return; // nothing of it is inside the clip
        }
        for row in rows {
            let source_row = source.row((row as i32 - y + sy) as usize);
            let from = (columns.start as i32 - x + sx) as usize;
            self.row_mut(row)[columns.clone()].copy_from_slice(&source_row[from..from + columns.len()]);
        }
    }

    /// Copies the `w` by `h` part of `source` at (sx, sy) to (x, y), with
    /// the chosen `corners` rounded by `r` and smoothed.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_round(&mut self, source: &Surface, (sx, sy): (i32, i32), (x, y, w, h): (i32, i32, i32, i32), r: i32, which: u8) {
        let r = r.min(w / 2).min(h / 2).max(0);
        self.blit_part(source, (sx, sy + r, w, h - 2 * r), x, y + r);
        self.blit_part(source, (sx + r, sy, w - 2 * r, r), x + r, y);
        self.blit_part(source, (sx + r, sy + h - r, w - 2 * r, r), x + r, y + h - r);
        let (fx, fy, fw, fh, fr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        let squares = [
            (corners::TOP_LEFT, 0, 0),
            (corners::TOP_RIGHT, w - r, 0),
            (corners::BOTTOM_RIGHT, w - r, h - r),
            (corners::BOTTOM_LEFT, 0, h - r),
        ];
        for (corner, dx, dy) in squares {
            if which & corner == 0 {
                self.blit_part(source, (sx + dx, sy + dy, r, r), x + dx, y + dy);
                continue;
            }
            let (rows, columns) = self.clip(x + dx, y + dy, r, r);
            for py in rows {
                for px in columns.clone() {
                    let center = |v: usize| v as i32 * shape::PX + shape::PX / 2;
                    let d = shape::round_rect(center(px), center(py), fx, fy, fw, fh, fr);
                    let coverage = (shape::PX / 2 - d).clamp(0, shape::PX) as u32;
                    if coverage > 0
                        && let Some(color) = source.get_pixel(px as i32 - x + sx, py as i32 - y + sy)
                    {
                        self.blend_pixel(px, py, color, (255 * coverage / shape::PX as u32) as u8);
                    }
                }
            }
        }
    }
    /// Frosted glass: blurs what's already drawn in the `w` by `h`
    /// rectangle at (x, y) heavily, brightens its colours a little, mixes
    /// in `tint` by `amount`, and puts it back with its corners rounded by
    /// `r`. Whatever is drawn there next sits on the glass.
    pub fn frost(&mut self, (x, y, w, h): (i32, i32, i32, i32), r: i32, tint: Color, amount: u8) {
        // Nothing to do if none of it is inside the clip: blurring is the
        // costly part, so it's not done for glass that isn't being drawn.
        if w <= 0 || h <= 0 || self.clip(x, y, w, h).1.is_empty() || self.clip(x, y, w, h).0.is_empty() {
            return;
        }
        // Read a little beyond the glass, so its edges blur what's next to
        // them too.
        let margin = 24;
        let (width, height) = (self.width as i32, self.height as i32);
        let region = ((x - margin).max(0), (y - margin).max(0), (x + w + margin).min(width), (y + h + margin).min(height));
        if region.0 >= region.2 || region.1 >= region.3 {
            return;
        }
        let mut small = Small::shrink(self, region, 4);
        small.blur(3, 3);
        let tint = tint.pixel();
        // The colour is finished on the small picture, a sixteenth of the
        // pixels; stretching it back up then only mixes.
        small.finish(|pixel| mix_pixels(saturate(pixel, 282), tint, amount as u32 + 1));
        self.spread(&small, (x, y, w, h), r);
    }

    /// Makes this surface a heavily blurred copy of `source` (the same
    /// size), with `tint` mixed in by `amount`: the wallpaper seen through
    /// frosted glass.
    pub fn blur_from(&mut self, source: &Surface, tint: Color, amount: u8) {
        let mut small = Small::shrink(source, (0, 0, source.width as i32, source.height as i32), 8);
        small.blur(3, 3);
        let tint = tint.pixel();
        small.finish(|pixel| mix_pixels(saturate(pixel, 270), tint, amount as u32 + 1));
        let all = (0, 0, self.width as i32, self.height as i32);
        self.spread(&small, all, 0);
    }

    /// Fills `rect` from a small blurred picture, stretched smoothly;
    /// corners rounded by `r`.
    fn spread(&mut self, small: &Small, (x, y, w, h): (i32, i32, i32, i32), r: i32) {
        let (rows, columns) = self.clip(x, y, w, h);
        if columns.is_empty() {
            return;
        }
        let r = r.min(w / 2).min(h / 2).max(0);
        // For each column (and row): the two small pixels it falls between,
        // and how far along, in 1/256ths.
        let weights = |pos: usize, origin: i32, count: usize| -> (usize, usize, u32) {
            let at = (((pos as i32 - origin) * 256 + 128) / small.factor as i32 - 128).clamp(0, (count as i32 - 1) * 256);
            let first = (at >> 8) as usize;
            (first, (first + 1).min(count - 1), (at & 255) as u32)
        };
        let mut stretch = Stretch::new(columns.clone().map(|px| weights(px, small.origin.0, small.width)));
        let small_row = |i: usize| &small.pixels[i * small.width..][..small.width];
        let mut line = vec![0; columns.len()];
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        for py in rows {
            let between = weights(py, small.origin.1, small.height);
            // Rows that cross a rounded corner check each pixel's coverage.
            let in_corner_rows = r > 0 && ((py as i32) < y + r || py as i32 >= y + h - r);
            if !in_corner_rows {
                stretch.row(&mut self.row_mut(py)[columns.clone()], between, small_row);
                continue;
            }
            stretch.row(&mut line, between, small_row);
            let row = self.row_mut(py);
            for (&pixel, px) in line.iter().zip(columns.clone()) {
                if (px as i32) < x + r || px as i32 >= x + w - r {
                    let center = |v: usize| v as i32 * shape::PX + shape::PX / 2;
                    let d = shape::round_rect(center(px), center(py), sx, sy, sw, sh, sr);
                    let coverage = (shape::PX / 2 - d).clamp(0, shape::PX) as u32;
                    row[px] = mix_pixels(row[px], pixel, coverage * 16);
                } else {
                    row[px] = pixel;
                }
            }
        }
    }

    /// Draws all of `source` stretched (smoothly) to fill the `w` by `h`
    /// rectangle at (x, y), corners rounded by `r`, mixed over what's there
    /// by `alpha`.
    pub fn blit_scaled(&mut self, source: &Surface, (x, y, w, h): (i32, i32, i32, i32), r: i32, alpha: u8) {
        if w <= 0 || h <= 0 || source.width == 0 || source.height == 0 || alpha == 0 {
            return;
        }
        let (rows, columns) = self.clip(x, y, w, h);
        if columns.is_empty() {
            return;
        }
        let r = r.min(w / 2).min(h / 2).max(0);
        let (source_w, source_h) = (source.width as i64, source.height as i64);
        let weights = |pos: usize, origin: i32, size: i32, count: i64| -> (usize, usize, u32) {
            let at = (((pos as i32 - origin) as i64 * 2 + 1) * count * 128 / size as i64 - 128).clamp(0, (count - 1) * 256);
            let first = (at >> 8) as usize;
            (first, (first + 1).min(count as usize - 1), (at & 255) as u32)
        };
        let mut stretch = Stretch::new(columns.clone().map(|px| weights(px, x, w, source_w)));
        let mut line = vec![0; columns.len()];
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        let alpha = alpha as u32 + 1;
        for py in rows {
            let between = weights(py, y, h, source_h);
            let in_corner_rows = r > 0 && ((py as i32) < y + r || py as i32 >= y + h - r);
            if alpha >= 256 && !in_corner_rows {
                stretch.row(&mut self.row_mut(py)[columns.clone()], between, |i| source.row(i));
                continue;
            }
            stretch.row(&mut line, between, |i| source.row(i));
            let row = self.row_mut(py);
            if !in_corner_rows {
                fast::mix_into(&mut row[columns.clone()], &line, alpha);
                continue;
            }
            for (&pixel, px) in line.iter().zip(columns.clone()) {
                let mut amount = alpha;
                if in_corner_rows && ((px as i32) < x + r || px as i32 >= x + w - r) {
                    let center = |v: usize| v as i32 * shape::PX + shape::PX / 2;
                    let d = shape::round_rect(center(px), center(py), sx, sy, sw, sh, sr);
                    amount = amount * (shape::PX / 2 - d).clamp(0, shape::PX) as u32 / shape::PX as u32;
                }
                row[px] = if amount >= 256 { pixel } else { mix_pixels(row[px], pixel, amount) };
            }
        }
    }

    /// Replaces every pixel of exactly the colour `key` in the `w` by `h`
    /// rectangle at (x, y) with the pixel of `from` at the same place,
    /// moved by `offset`: the frosted glass behind an app's sidebar.
    pub fn see_through(&mut self, (x, y, w, h): (i32, i32, i32, i32), key: Color, from: &Surface, (ox, oy): (i32, i32)) {
        let key = key.pixel();
        let (rows, columns) = self.clip(x, y, w, h);
        for py in rows {
            let fy = py as i32 + oy;
            if !(0..from.height as i32).contains(&fy) {
                continue;
            }
            let source = from.row(fy as usize);
            let row = self.row_mut(py);
            for px in columns.clone() {
                let fx = px as i32 + ox;
                if row[px] == key && (0..from.width as i32).contains(&fx) {
                    row[px] = source[fx as usize];
                }
            }
        }
    }

    /// A copy of the `w` by `h` part at (x, y), to put back later with
    /// `fade_toward`.
    pub fn copy_part(&self, (x, y, w, h): (i32, i32, i32, i32)) -> Surface {
        let mut copy = Surface::new(w.max(0) as usize, h.max(0) as usize);
        copy.blit_part(self, (x, y, w, h), 0, 0);
        copy
    }

    /// Mixes the part of this surface under `saved` (copied from (x, y)
    /// with `copy_part`) back toward it by `amount`: 255 puts it back as
    /// it was. Drawing something and then fading toward what was there
    /// before draws it see-through.
    pub fn fade_toward(&mut self, saved: &Surface, (x, y): (i32, i32), amount: u8) {
        let (rows, columns) = self.clip(x, y, saved.width as i32, saved.height as i32);
        if columns.is_empty() {
            return; // nothing of it is inside the clip
        }
        let amount = amount as u32 + 1;
        for py in rows {
            let from = saved.row((py as i32 - y) as usize);
            let start = (columns.start as i32 - x) as usize;
            fast::mix_into(&mut self.row_mut(py)[columns.clone()], &from[start..start + columns.len()], amount);
        }
    }

    /// Draws a `size` by `size` picture whose pixels carry their own
    /// opacity, colours already scaled by it.
    pub fn draw_picture(&mut self, x: i32, y: i32, size: i32, picture: &[(Color, u8)]) {
        let (rows, columns) = self.clip(x, y, size, size);
        for py in rows {
            let start = (py as i32 - y) as usize * size as usize;
            for px in columns.clone() {
                let (color, opacity) = picture[start + (px as i32 - x) as usize];
                match opacity {
                    0 => {}
                    255 => self.row_mut(py)[px] = color.pixel(),
                    _ => {
                        let pixel = &mut self.row_mut(py)[px];
                        let under = Color::from_pixel(darken(*pixel, opacity));
                        let add = |a: u8, b: u8| a.saturating_add(b);
                        *pixel = Color(add(under.0, color.0), add(under.1, color.1), add(under.2, color.2)).pixel();
                    }
                }
            }
        }
    }
    /// Moves rows `top + amount .. bottom` up by `amount` and fills the
    /// rows that opens up at the bottom with `fill`.
    pub fn scroll_up(&mut self, top: usize, bottom: usize, amount: usize, fill: Color) {
        for row in top..bottom - amount {
            unsafe {
                let source = self.pixels.add((row + amount) * self.stride);
                core::ptr::copy_nonoverlapping(source, self.pixels.add(row * self.stride), self.width);
            }
        }
        self.fill_rect(0, (bottom - amount) as i32, self.width as i32, amount as i32, fill);
    }

    /// The opposite of `scroll_up`: moves the rows from `top` to `bottom`
    /// down by `amount`, filling those it leaves at the top with `fill`.
    pub fn scroll_down(&mut self, top: usize, bottom: usize, amount: usize, fill: Color) {
        for row in (top + amount..bottom).rev() {
            unsafe {
                let source = self.pixels.add((row - amount) * self.stride);
                core::ptr::copy_nonoverlapping(source, self.pixels.add(row * self.stride), self.width);
            }
        }
        self.fill_rect(0, top as i32, self.width as i32, amount as i32, fill);
    }

    /// `len` pixels from (x, y) on, running on into the rows below (each
    /// `stride` pixels after the last), cut short at the end of the
    /// surface.
    fn span(&self, x: usize, y: usize, len: usize) -> &[u32] {
        let start = (y * self.stride + x).min(self.height * self.stride);
        // The last row may end at `width`, short of a whole `stride`.
        let end = (self.height * self.stride).saturating_sub(self.stride - self.width);
        unsafe { core::slice::from_raw_parts(self.pixels.add(start), len.min(end.saturating_sub(start))) }
    }
}

/// Stretches a picture smoothly (bilinear), a row at a time: each row out
/// mixes two rows of the picture, each first stretched across. Rows of
/// the picture are stretched once and kept while they're still needed.
struct Stretch {
    /// For each column out: the two columns of the picture it falls
    /// between, and how far toward the second, in 1/256ths.
    left: Vec<usize>,
    right: Vec<usize>,
    weights: Vec<u16>,
    /// Scratch: a row's pixels at `left`, and at `right`.
    at_left: Vec<u32>,
    at_right: Vec<u32>,
    /// The last two rows stretched across, and which rows they were.
    across: [(usize, Vec<u32>); 2],
}

impl Stretch {
    fn new(columns: impl Iterator<Item = (usize, usize, u32)>) -> Stretch {
        let (mut left, mut right, mut weights) = (Vec::new(), Vec::new(), Vec::new());
        for (first, second, weight) in columns {
            left.push(first);
            right.push(second);
            weights.push(weight as u16);
        }
        let n = left.len();
        let across = [(usize::MAX, vec![0; n]), (usize::MAX, vec![0; n])];
        Stretch { left, right, weights, at_left: vec![0; n], at_right: vec![0; n], across }
    }

    /// Fills `out` with picture rows `top` and `bottom` (from `row`),
    /// stretched, mixed by `t` (out of 256).
    fn row<'a>(&mut self, out: &mut [u32], (top, bottom, t): (usize, usize, u32), row: impl Fn(usize) -> &'a [u32]) {
        if self.across[0].0 != top {
            if self.across[1].0 == top {
                self.across.swap(0, 1);
            } else {
                self.stretch(0, top, row(top));
            }
        }
        if self.across[1].0 != bottom {
            self.stretch(1, bottom, row(bottom));
        }
        fast::mix_rows(out, &self.across[0].1, &self.across[1].1, t);
    }

    fn stretch(&mut self, slot: usize, index: usize, line: &[u32]) {
        for (((a, b), &left), &right) in self.at_left.iter_mut().zip(&mut self.at_right).zip(&self.left).zip(&self.right) {
            (*a, *b) = (line[left], line[right]);
        }
        fast::lerp_rows(&mut self.across[slot].1, &self.at_left, &self.at_right, &self.weights);
        self.across[slot].0 = index;
    }
}

/// The pixels a shape of `radius` around (cx, cy) can touch, all in 1/16ths
/// of a pixel in and whole pixels out.
fn bounds_around(cx: i32, cy: i32, radius: i32) -> (i32, i32, i32, i32) {
    let reach = radius + shape::PX;
    (
        (cx - reach).div_euclid(shape::PX),
        (cy - reach).div_euclid(shape::PX),
        (cx + reach).div_euclid(shape::PX) + 1,
        (cy + reach).div_euclid(shape::PX) + 1,
    )
}


/// A small copy of part of a surface, each pixel the average of a square
/// of them, for blurring cheaply: blurring a quarter-size picture and
/// stretching it back looks the same as blurring the whole, for a
/// sixteenth of the work.
struct Small {
    width: usize,
    height: usize,
    /// How many pixels of the original each pixel stands for, each way.
    factor: usize,
    /// Where its top-left corner is on the surface it came from.
    origin: (i32, i32),
    pixels: Vec<u32>,
}

impl Small {
    /// Shrinks the part of `source` from (x0, y0) to (x1, y1), which must
    /// be on it, by `factor`.
    fn shrink(source: &Surface, (x0, y0, x1, y1): (i32, i32, i32, i32), factor: usize) -> Small {
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let (width, height) = (w.div_ceil(factor), h.div_ceil(factor));
        let mut pixels = vec![0u32; width * height];
        // How many whole squares fit across.
        let whole = w / factor;
        // The sums of each column of squares' three colour channels. (Pixels
        // are handled channel by channel, whichever colour each is.)
        let mut sums = vec![0u32; width * 3];
        for sy in 0..height {
            let first = y0 as usize + sy * factor;
            let last = (first + factor).min(y1 as usize);
            let out = &mut pixels[sy * width..][..width];
            // A row of whole squares goes the fast way...
            let mut done = 0;
            if last - first == factor && whole > 0 {
                let area = source.span(x0 as usize, first, (factor - 1) * source.stride + whole * factor);
                fast::shrink(&mut out[..whole], area, source.stride, factor);
                done = whole;
            }
            if done == width {
                continue;
            }
            // ...and what's left (part squares, at the right and bottom
            // edges) a pixel at a time.
            sums.fill(0);
            for row in first..last {
                for (i, chunk) in source.row(row)[x0 as usize + done * factor..x1 as usize].chunks(factor).enumerate() {
                    for &pixel in chunk {
                        sums[i * 3] += pixel & 0xFF;
                        sums[i * 3 + 1] += pixel >> 8 & 0xFF;
                        sums[i * 3 + 2] += pixel >> 16 & 0xFF;
                    }
                }
            }
            let rows = (last - first) as u32;
            for (j, i) in (done..width).enumerate() {
                let count = rows * (w - i * factor).min(factor) as u32;
                out[i] = sums[j * 3] / count | (sums[j * 3 + 1] / count) << 8 | (sums[j * 3 + 2] / count) << 16;
            }
        }
        Small { width, height, factor, origin: (x0, y0), pixels }
    }

    /// Passes every pixel through `f`.
    fn finish(&mut self, f: impl Fn(u32) -> u32) {
        for pixel in &mut self.pixels {
            *pixel = f(*pixel);
        }
    }

    /// Box blurs `passes` times each way, which together come close to a
    /// smooth (Gaussian) blur. Down the columns first; then across, as
    /// down the columns of the picture turned on its side.
    fn blur(&mut self, radius: usize, passes: usize) {
        let (width, height) = (self.width, self.height);
        if width == 0 || height == 0 {
            return;
        }
        let mut other = vec![0; width * height];
        for _ in 0..passes {
            fast::blur_columns(&mut other, &self.pixels, width, height, radius);
            core::mem::swap(&mut self.pixels, &mut other);
        }
        turn(&self.pixels, &mut other, width, height);
        for _ in 0..passes {
            fast::blur_columns(&mut self.pixels, &other, height, width, radius);
            core::mem::swap(&mut self.pixels, &mut other);
        }
        turn(&other, &mut self.pixels, height, width);
    }
}

/// Turns a `width` by `height` picture on its side (rows become columns)
/// into `out`.
fn turn(picture: &[u32], out: &mut [u32], width: usize, height: usize) {
    for (y, row) in picture.chunks_exact(width).take(height).enumerate() {
        for (x, &pixel) in row.iter().enumerate() {
            out[x * height + y] = pixel;
        }
    }
}

/// Mixes pixel `b` into `a` by `t`, from 0 (all `a`) to 256 (all `b`),
/// all three channels at once.
pub fn mix_pixels(a: u32, b: u32, t: u32) -> u32 {
    genesis_gfx::mix(a, b, t)
}

/// Pixel maths on whole rows, with SSE, four pixels at a time (see
/// `genesis_gfx`), or in plain Rust when `set_enabled(false)` asks (to
/// compare the two, as the `gfxbench` command does). Both give exactly the
/// same pixels.
pub mod fast {
    use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

    use genesis_gfx::{scalar, sse};

    static ENABLED: AtomicBool = AtomicBool::new(true);

    pub fn set_enabled(on: bool) {
        ENABLED.store(on, Relaxed);
    }

    pub fn enabled() -> bool {
        ENABLED.load(Relaxed)
    }

    /// Fewer pixels than this go the plain way: for a handful, setting up
    /// costs more than SSE saves.
    const FEW: usize = 16;

    macro_rules! row_operation {
        ($name:ident($($arg:ident: $type:ty),*), $pixels:expr) => {
            pub fn $name($($arg: $type),*) {
                if ENABLED.load(Relaxed) && $pixels >= FEW {
                    // SAFETY: every core turns SSE on before it runs any
                    // threads (`vectors::enable_this_cpu`); with interrupts
                    // off, nothing else runs on this core (or uses the
                    // vector registers) until the routine is done, and a
                    // program thread's own registers are saved around it.
                    crate::vectors::with_registers(|| unsafe { sse::$name($($arg),*) })
                } else {
                    scalar::$name($($arg),*)
                }
            }
        };
    }

    row_operation!(mix_rows(out: &mut [u32], a: &[u32], b: &[u32], t: u32), out.len());
    row_operation!(mix_into(dst: &mut [u32], src: &[u32], t: u32), dst.len());
    row_operation!(lerp_rows(out: &mut [u32], a: &[u32], b: &[u32], weights: &[u16]), out.len());
    row_operation!(mix_color(dst: &mut [u32], color: u32, t: u32), dst.len());
    row_operation!(blend_color(dst: &mut [u32], color: u32, amount: u8), dst.len());
    row_operation!(shrink(out: &mut [u32], area: &[u32], stride: usize, factor: usize), out.len() * factor * factor);
    row_operation!(blur_columns(dst: &mut [u32], src: &[u32], width: usize, height: usize, radius: usize), width * height);
}

/// Makes a pixel's colour stronger (`amount` above 256) or weaker
/// (below), keeping its brightness.
fn saturate(pixel: u32, amount: i32) -> u32 {
    let (a, b, c) = ((pixel & 0xFF) as i32, (pixel >> 8 & 0xFF) as i32, (pixel >> 16 & 0xFF) as i32);
    let gray = (a + b + c) / 3;
    let push = |v: i32| (gray + (v - gray) * amount / 256).clamp(0, 255) as u32;
    push(a) | push(b) << 8 | push(c) << 16
}

/// Darkens a pixel toward black by `amount` (0-255).
fn darken(pixel: u32, amount: u8) -> u32 {
    // Each channel times keep/256, all three at once: red and blue in one
    // multiplication, green in another.
    let keep = 256 - amount as u32;
    let red_blue = ((pixel & 0xFF00FF) * keep >> 8) & 0xFF00FF;
    let green = ((pixel & 0x00FF00) * keep >> 8) & 0x00FF00;
    red_blue | green
}
