//! Reading pictures: PNG, JPEG (baseline and progressive), GIF (its first
//! frame), BMP and WebP (lossy, lossless, with alpha, and animated), into
//! 32-bit pixels, turned the right way up as their EXIF says ([`exif`]);
//! and writing PNGs (screenshots). Each decoder and encoder is our own;
//! PNG's compression (DEFLATE) is in [`inflate`] and [`deflate`].

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod bmp;
pub mod deflate;
pub mod exif;
pub mod gif;
pub mod inflate;
pub mod jpeg;
pub mod png;
pub mod webp;
pub mod zip;

/// SVG, for drawing one at a size of your choosing ([`parse_svg`], then
/// `draw`); [`decode`] draws them at their own size.
pub use genesis_svg as svg;

use alloc::vec;
use alloc::vec::Vec;

/// The biggest picture read: 16384 pixels each way, 40 million in all.
pub const MAX_SIDE: usize = 16384;
pub const MAX_PIXELS: usize = 40 << 20;

/// A picture: 0xAARRGGBB pixels (alpha 255 is opaque), row after row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

pub type Result<T> = core::result::Result<T, &'static str>;

/// Runs `job(0)` to `job(count - 1)` and returns once every one has: at
/// once on several threads where the caller has them (an app passes
/// `genesis::thread::parallel`), or one after another (`serial`).
pub type Run<'a> = &'a dyn Fn(usize, &(dyn Fn(usize) + Sync));

/// Runs a job's parts one after another.
pub fn serial(count: usize, job: &(dyn Fn(usize) + Sync)) {
    (0..count).for_each(job);
}

/// Which kind of picture `data` holds, from its first bytes.
pub fn format(data: &[u8]) -> Option<&'static str> {
    Some(match data {
        [0x89, b'P', b'N', b'G', ..] => "PNG",
        [0xFF, 0xD8, 0xFF, ..] => "JPEG",
        [b'G', b'I', b'F', b'8', ..] => "GIF",
        [b'B', b'M', ..] => "BMP",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "WebP",
        _ if genesis_svg::is_svg(data) => "SVG",
        _ => return None,
    })
}

/// Reads a picture of any kind Genesis knows, the right way up: a phone
/// photo taken sideways is turned as its EXIF says, as browsers and photo
/// viewers do.
pub fn decode(data: &[u8]) -> Result<Image> {
    decode_with(data, &serial)
}

/// `decode`, with the work that can be split up (a JPEG's last stage) run
/// through `run`.
pub fn decode_with(data: &[u8], run: Run) -> Result<Image> {
    let image = match format(data) {
        Some("JPEG") => jpeg::decode_with(data, run)?,
        _ => decode_as_stored(data)?,
    };
    Ok(image.oriented(exif::orientation(data)))
}

/// Reads a picture as it's stored, ignoring EXIF's orientation.
pub fn decode_as_stored(data: &[u8]) -> Result<Image> {
    match format(data) {
        Some("PNG") => png::decode(data),
        Some("JPEG") => jpeg::decode(data),
        Some("GIF") => gif::decode(data),
        Some("BMP") => bmp::decode(data),
        Some("WebP") => webp::decode(data),
        // Drawn at its own size; to draw one at another size, use
        // `parse_svg`.
        Some("SVG") => {
            let picture = parse_svg(data).ok_or("it isn't an SVG picture")?.draw_own_size();
            Ok(Image { width: picture.width, height: picture.height, pixels: picture.pixels })
        }
        _ => Err("it isn't a picture Genesis knows"),
    }
}

/// Reads an SVG file, ready to draw at any size (`draw(width, height)`),
/// with the pictures it holds (PNG, JPEG, GIF, BMP, WebP) decoded here.
pub fn parse_svg(data: &[u8]) -> Option<svg::Svg> {
    let mut picture = svg::Svg::parse(data)?;
    picture.set_image_decoder(picture_in_svg);
    Some(picture)
}

/// Decodes a picture inside an SVG file (SVG ones are genesis-svg's).
fn picture_in_svg(data: &[u8]) -> Option<svg::Picture> {
    if format(data) == Some("SVG") {
        return None;
    }
    decode(data).ok().map(|image| svg::Picture { width: image.width, height: image.height, pixels: image.pixels })
}

/// Checks a picture's size before decoding it.
pub(crate) fn check_size(width: usize, height: usize) -> Result<()> {
    if width == 0 || height == 0 {
        return Err("the picture has no size");
    }
    if width > MAX_SIDE || height > MAX_SIDE || width * height > MAX_PIXELS {
        return Err("the picture is too big");
    }
    Ok(())
}

impl Image {
    /// The picture at `width` by `height`: each pixel the average of those
    /// it covers when shrinking, the nearest when growing.
    pub fn resized(&self, width: usize, height: usize) -> Image {
        let (width, height) = (width.max(1), height.max(1));
        let mut pixels = vec![0u32; width * height];
        for y in 0..height {
            let y0 = y * self.height / height;
            let y1 = ((y + 1) * self.height / height).max(y0 + 1).min(self.height);
            for x in 0..width {
                let x0 = x * self.width / width;
                let x1 = ((x + 1) * self.width / width).max(x0 + 1).min(self.width);
                let mut sum = [0u32; 4];
                for row in y0..y1 {
                    for &pixel in &self.pixels[row * self.width + x0..row * self.width + x1] {
                        for (channel, total) in sum.iter_mut().enumerate() {
                            *total += pixel >> (24 - 8 * channel) & 0xFF;
                        }
                    }
                }
                let count = ((y1 - y0) * (x1 - x0)) as u32;
                pixels[y * width + x] = sum.iter().fold(0, |out, total| out << 8 | (total + count / 2) / count);
            }
        }
        Image { width, height, pixels }
    }

    /// The picture over a `background` colour (0x00RRGGBB), as opaque
    /// 0x00RRGGBB pixels.
    pub fn over(&self, background: u32) -> Vec<u32> {
        self.pixels
            .iter()
            .map(|&pixel| {
                let alpha = pixel >> 24;
                match alpha {
                    255 => pixel & 0xFF_FFFF,
                    0 => background,
                    _ => (0..3).fold(0, |out, channel| {
                        let shift = 16 - 8 * channel;
                        let (front, back) = (pixel >> shift & 0xFF, background >> shift & 0xFF);
                        out << 8 | (front * alpha + back * (255 - alpha) + 127) / 255
                    }),
                }
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A test picture's file, and what Pillow decoded it to.
    pub fn load(name: &str) -> (Vec<u8>, Vec<u32>) {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/");
        let file = std::fs::read(alloc::format!("{folder}{name}")).unwrap();
        let rgba = std::fs::read(alloc::format!("{folder}{name}.rgba")).unwrap();
        let expected = rgba.chunks(4).map(|p| (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32).collect();
        (file, expected)
    }

    /// Decodes a test picture and compares it with Pillow's decoding: the
    /// average and largest difference in any channel must be within those
    /// given (0, 0 for lossless formats).
    pub fn check(name: &str, mean: f64, max: u32) {
        let (file, expected) = load(name);
        let image = decode(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((image.width, image.height), (61, 37), "{name}");
        let (mut total, mut worst) = (0u64, 0u32);
        for (&got, &want) in image.pixels.iter().zip(&expected) {
            // Colour doesn't matter where it's fully see-through.
            let (got, want) = if want >> 24 == 0 { (got & 0xFF00_0000, 0) } else { (got, want) };
            for shift in [0, 8, 16, 24] {
                let difference = ((got >> shift & 0xFF) as i32 - (want >> shift & 0xFF) as i32).unsigned_abs();
                total += difference as u64;
                worst = worst.max(difference);
            }
        }
        let average = total as f64 / (expected.len() * 4) as f64;
        assert!(average <= mean && worst <= max, "{name}: average difference {average:.2}, largest {worst}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_formats() {
        assert_eq!(format(&testing::load("rgba.png").0), Some("PNG"));
        assert_eq!(format(&testing::load("baseline.jpg").0), Some("JPEG"));
        assert_eq!(format(&testing::load("plain.gif").0), Some("GIF"));
        assert_eq!(format(b"RIFF\0\0\0\0WEBPVP8 "), Some("WebP"));
        assert!(decode(b"RIFF\0\0\0\0WEBPVP8 ").is_err());
    }

    #[test]
    fn resizes_and_blends() {
        let image = Image { width: 2, height: 2, pixels: alloc::vec![0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF] };
        assert_eq!(image.resized(1, 1).pixels, [0xFF80_8080]);
        assert_eq!(image.resized(4, 2).pixels.len(), 8);
        let half = Image { width: 1, height: 1, pixels: alloc::vec![0x80FF_0000] };
        assert_eq!(half.over(0x0000_00FF), [0x0080_007F]);
    }
}
