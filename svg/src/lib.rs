//! SVG pictures: reading them (our own XML reader) and drawing them at any
//! size, anti-aliased, into 0xAARRGGBB pixels.
//!
//! What's drawn is the part of SVG that sites' icons and logos use:
//! `path` (every command, arcs included), the basic shapes, `g`, `defs`,
//! `use`, `symbol` and nested `svg`, `viewBox` and `preserveAspectRatio`,
//! transforms, fill and stroke (joins, caps, dashes, miter limit),
//! opacity, linear and radial gradients, clip paths, masks, presentation
//! attributes, `style` attributes and `<style>` sheets with simple
//! selectors, `currentColor`, CSS variables, filters (blur, offset, flood,
//! composite, merge, blend, colour matrix, drop shadow), `<image>` (from
//! `data:` URLs, decoded through a hook) and patterns. Not yet: text
//! (waiting for the fonts work), markers, and the rarer filters.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod canvas;
mod color;
mod filter;
mod math;
mod path;
mod raster;
mod render;
mod stroke;
mod style;
mod uri;
mod xml;

use alloc::vec::Vec;

pub use color::Color;
pub use render::Svg;

/// The drawing underneath, for other formats that draw vector pictures
/// (PDF): paths and transforms, the rasterizer, the stroker, gradients and
/// a canvas of premultiplied pixels with clip masks.
pub mod paint {
    pub use crate::canvas::{Canvas, Gradient, Sampler, Shape, Source, Spread, add_mask, intersect, premultiply};
    pub use crate::path::{Path, Point, Transform, point};
    pub use crate::math::{ceil, floor, round, sqrt};
    pub use crate::raster::{FillRule, Mask, fill};
    pub use crate::stroke::{Stroke, stroke};
    pub use crate::style::{LineCap, LineJoin};
}

/// A picture: 0xAARRGGBB pixels (alpha 255 is opaque, not premultiplied),
/// row after row, as `genesis_image::Image` has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

/// Whether `data` looks like an SVG file: its first element (after any XML
/// declaration, comments and DOCTYPE) is `svg`.
pub fn is_svg(data: &[u8]) -> bool {
    let mut rest = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    // Only the start is looked at.
    rest = &rest[..rest.len().min(16384)];
    let skip_past = |rest: &[u8], end: &[u8]| rest.windows(end.len()).position(|w| w == end).map(|i| i + end.len());
    loop {
        let start = rest.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(rest.len());
        rest = &rest[start..];
        if rest.starts_with(b"<?") {
            let Some(end) = skip_past(rest, b"?>") else { return false };
            rest = &rest[end..];
        } else if rest.starts_with(b"<!--") {
            let Some(end) = skip_past(rest, b"-->") else { return false };
            rest = &rest[end..];
        } else if rest.starts_with(b"<!") {
            // A DOCTYPE, perhaps with an internal subset in brackets.
            let mut depth = 0;
            let end = rest.iter().position(|&b| {
                match b {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    b'>' if depth <= 0 => return true,
                    _ => {}
                }
                false
            });
            let Some(end) = end else { return false };
            rest = &rest[end + 1..];
        } else {
            let name_end = rest.iter().position(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/').unwrap_or(rest.len());
            let name = &rest[..name_end];
            return name == b"<svg" || (name.starts_with(b"<") && name.ends_with(b":svg"));
        }
    }
}

impl Svg {
    /// Sets how pictures in `<image>` elements (PNG, JPEG...) are decoded
    /// (genesis-image's `parse_svg` does this). Without it they're left
    /// out; SVG pictures inside SVG pictures are drawn anyway.
    pub fn set_image_decoder(&mut self, decoder: fn(&[u8]) -> Option<Picture>) {
        self.decoder = Some(decoder);
    }

    /// Draws it at its own size (see [`Svg::size`]), at most [`MAX_SIDE`]
    /// pixels a side.
    pub fn draw_own_size(&self) -> Picture {
        let (w, h) = self.size();
        let shrink = (MAX_SIDE / w.max(h)).min(1.0);
        self.draw(math::round(w * shrink).max(1.0) as usize, math::round(h * shrink).max(1.0) as usize)
    }

    /// Draws it at `width` by `height` pixels, `currentColor` starting
    /// black.
    pub fn draw(&self, width: usize, height: usize) -> Picture {
        self.draw_with_color(width, height, Color::BLACK)
    }

    /// Draws it with `currentColor` starting as `color` (for an inline
    /// `<svg>`, the page's text colour).
    pub fn draw_with_color(&self, width: usize, height: usize, color: Color) -> Picture {
        let canvas = self.render(width, height, color);
        Picture { width, height, pixels: canvas.unpremultiplied() }
    }
}

/// The biggest side [`decode`] draws at; bigger pictures are drawn smaller,
/// keeping their shape (a page scales them anyway).
pub const MAX_SIDE: f32 = 2048.0;

/// Reads an SVG file and draws it at its own size (see [`Svg::size`]).
pub fn decode(data: &[u8]) -> Result<Picture, &'static str> {
    Ok(Svg::parse(data).ok_or("it isn't an SVG picture")?.draw_own_size())
}

#[cfg(test)]
mod tests;
