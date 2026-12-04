//! Pictures kept on the boot drive, in `genesis\assets`: the wallpapers and
//! the app icons, painted in far more detail than shapes drawn in code can
//! be. They're optional: without them, Genesis draws its own.
//!
//! - `wallpaper-dark.jpg` and `wallpaper-light.jpg`: the Aurora wallpaper
//!   in dark and light mode, stretched to cover the screen.
//! - `icons/<app>.png`: app icons, square, with see-through corners.

use alloc::format;

use genesis_image::Image;

use super::surface::{Color, Surface};
use crate::fs;

const FOLDER: &str = "/boot/genesis/assets";

/// Reads and decodes the picture `name` from the assets folder.
pub fn load(name: &str) -> Option<Image> {
    let bytes = fs::read(&format!("{FOLDER}/{name}")).ok()?;
    genesis_image::decode(&bytes).ok()
}

/// Fills `surface` with `image`, scaled smoothly to cover all of it and
/// cut evenly from the sides (or top and bottom) that don't fit.
pub fn cover(surface: &mut Surface, image: &Image) {
    let (width, height) = (surface.width as i64, surface.height as i64);
    let (iw, ih) = (image.width as i64, image.height as i64);
    if iw == 0 || ih == 0 {
        return;
    }
    // The part of the picture shown, in 1/256ths of its pixels.
    let (shown_w, shown_h) = if iw * height > ih * width { (ih * width * 256 / height, ih * 256) } else { (iw * 256, iw * height * 256 / width) };
    let (left, top) = ((iw * 256 - shown_w) / 2, (ih * 256 - shown_h) / 2);
    // Where each column and row of the screen falls in the picture: the
    // two pixels it's between, and how far along (0-255).
    let place = |position: i64, size: i64, start: i64, shown: i64, count: i64| {
        let at = (start + (2 * position + 1) * shown / (2 * size) - 128).clamp(0, (count - 1) * 256);
        let first = (at >> 8) as usize;
        (first, (first + 1).min(count as usize - 1), (at & 255) as u32)
    };
    let columns: alloc::vec::Vec<_> = (0..width).map(|x| place(x, width, left, shown_w, iw)).collect();
    let mix = |a: u32, b: u32, t: u32| -> u32 {
        let channel = |shift: u32| ((a >> shift & 0xFF) * (256 - t) + (b >> shift & 0xFF) * t) >> 8;
        channel(16) << 16 | channel(8) << 8 | channel(0)
    };
    for y in 0..height {
        let (row_a, row_b, fy) = place(y, height, top, shown_h, ih);
        let (upper, lower) = (&image.pixels[row_a * image.width..][..image.width], &image.pixels[row_b * image.width..][..image.width]);
        for (x, &(a, b, fx)) in columns.iter().enumerate() {
            let pixel = mix(mix(upper[a], upper[b], fx), mix(lower[a], lower[b], fx), fy);
            surface.put_pixel(x as i32, y as i32, Color((pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8));
        }
    }
}
