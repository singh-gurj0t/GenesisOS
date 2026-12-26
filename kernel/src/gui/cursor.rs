//! The mouse pointer: a black arrow with a white edge and a soft shadow
//! under it, drawn once with smooth edges, then copied wherever the
//! pointer is.

use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::surface::{Color, Surface, shape};

/// The picture's size, and how far up and left of the arrow's tip it
/// starts (for the white edge).
const SIZE: i32 = 32;
const OFFSET: i32 = 3;

/// The arrow's outline, tip first, in 1/16ths of a pixel from the tip.
const ARROW: [(i32, i32); 7] = [(0, 0), (0, 344), (78, 270), (136, 408), (197, 384), (138, 248), (237, 248)];

type Picture = Arc<Vec<(Color, u8)>>;

static PICTURE: Mutex<Option<Picture>> = Mutex::new(None);

/// Draws the arrow with its tip at (x, y).
pub fn draw(target: &mut Surface, x: i32, y: i32) {
    let picture = PICTURE.lock().get_or_insert_with(|| Arc::new(render())).clone();
    target.draw_picture(x - OFFSET, y - OFFSET, SIZE, &picture);
}

/// Each pixel's colour (scaled by its opacity, as `draw_picture` wants)
/// and opacity: the shadow, the white edge over it, and the black arrow on
/// top, a pixel and a bit inside the edge.
fn render() -> Vec<(Color, u8)> {
    let points: Vec<(i32, i32)> = ARROW.iter().map(|&(x, y)| (OFFSET * shape::PX + x, OFFSET * shape::PX + y)).collect();
    // How far a point is outside the arrow (negative inside).
    let distance = |px: i32, py: i32| {
        let mut nearest = i32::MAX;
        let mut inside = false;
        for (i, &(ax, ay)) in points.iter().enumerate() {
            let (bx, by) = points[(i + 1) % points.len()];
            nearest = nearest.min(shape::segment(px, py, ax, ay, bx, by));
            // Crossings of a ray going right from the point.
            if (ay > py) != (by > py) && px < ax + (bx - ax) * (py - ay) / (by - ay) {
                inside = !inside;
            }
        }
        if inside { -nearest } else { nearest }
    };
    // 0-256: how much of a pixel `d` from the edge is inside an edge `edge`
    // further out.
    let coverage = |d: i32, edge: i32| ((shape::PX / 2 - (d - edge)).clamp(0, shape::PX) * 16) as u32;
    let mut picture = Vec::with_capacity((SIZE * SIZE) as usize);
    for py in 0..SIZE {
        for px in 0..SIZE {
            let (cx, cy) = (px * shape::PX + shape::PX / 2, py * shape::PX + shape::PX / 2);
            let d = distance(cx, cy);
            // The shadow falls a little down and right, and fades out over
            // a few pixels.
            let shade = (44 - distance(cx - 10, cy - 26)).clamp(0, 88) as u32;
            let mut alpha = shade * shade * 100 / (88 * 88);
            let mut gray = 0u32;
            let white = coverage(d, 0);
            gray = (255 * white + gray * (256 - white)) / 256;
            alpha = (255 * white + alpha * (256 - white)) / 256;
            let black = coverage(d, -18);
            gray = gray * (256 - black) / 256;
            alpha = (255 * black + alpha * (256 - black)) / 256;
            let gray = gray.min(alpha) as u8;
            picture.push((Color(gray, gray, gray), alpha as u8));
        }
    }
    picture
}
