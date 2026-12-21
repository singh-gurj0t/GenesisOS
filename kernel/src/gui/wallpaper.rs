//! The desktop background. The default is Dunes: sculpted dunes at
//! twilight, or at dawn in light mode. Aurora (ribbons and glows of colour
//! over a deep background, or a pale one in light mode) and Lagoon (clear
//! shallow water over rippled sand, by moonlight or in midday sun) are
//! pictures on the boot drive too (see `assets`); without the pictures,
//! all three are glows worked out here. There's also a
//! topographic map (contour lines over invented terrain, every fifth line
//! a little stronger, as on a survey map), a fine dot grid, and plain.
//!
//! The terrain is smooth noise worked out on a half-size grid, in fixed
//! point. Each pixel then finds how far it is from the nearest contour
//! (from the height and how steeply it changes there), so the lines come
//! out the same thin width everywhere, with smooth edges.
//!
//! Alongside comes the "glass": the wallpaper blurred and covered by the
//! title bar colour, for the front window's title bar, which then only
//! needs copying (it's the wallpaper seen through frosted glass, wherever
//! the window is); and the backdrop, the wallpaper blurred, for the lock
//! screen. Together they're a [`Scenery`].
//!
//! Drawing a scenery takes a while (reading and decoding the picture,
//! scaling it to the screen, blurring it twice), so the desktop doesn't
//! wait for it: [`prepare`] draws one on a thread of its own, on another
//! core, ahead of time (the other appearance, ready for a switch between
//! dark and light), and [`take_prepared`] hands it over.

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use spin::Mutex;

use super::surface::{Color, Surface, WHITE};
use super::theme::{Accent, Appearance, Palette};
use crate::scheduler;

/// The wallpapers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scene {
    /// Glows of colour.
    Aurora,
    /// Dunes at twilight (dawn, in light mode).
    Dunes,
    /// Shallow water over rippled sand.
    Lagoon,
    /// Contour lines, like a survey map.
    Contours,
    /// A fine grid of dots.
    Dots,
    /// Just the background colour.
    Plain,
}

/// One contour step, in the terrain's fixed-point heights.
const UNIT: i64 = 1 << 16;
/// Sixteenths of a pixel, for distances.
const SUB: i64 = 16;

/// The background, the lines, and every fifth line.
fn colors(palette: &Palette) -> (Color, Color, Color) {
    let base = palette.layer.mix(Color(0, 0, 0), if palette.text.0 > 128 { 40 } else { 14 });
    let line = base.mix(palette.text, 22);
    let index = base.mix(palette.text, 40);
    (base, line, index)
}

/// What a scenery shows: its wallpaper, in which appearance, and the
/// accent it was drawn with (`None` where the accent doesn't show: only
/// Genesis's own Aurora glows use it, not the pictures).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Look {
    pub scene: Scene,
    pub appearance: Appearance,
    pub accent: Option<Accent>,
}

impl Look {
    /// Whether it's what these settings show.
    pub fn fits(&self, scene: Scene, appearance: Appearance, accent: Accent) -> bool {
        self.scene == scene && self.appearance == appearance && self.accent.is_none_or(|a| a == accent)
    }
}

/// The wallpaper, and the glass for title bars, for one look.
pub struct Scenery {
    pub look: Look,
    pub wallpaper: Surface,
    pub glass: Surface,
}

/// The backdrop for the lock screen, Task View and shutting down: the
/// wallpaper blurred, in the colours in effect. Made when one of those
/// needs it (it takes a millisecond or two) rather than kept, as it's
/// a whole screen's worth of memory.
pub fn backdrop(wallpaper: &Surface) -> Surface {
    let mut backdrop = Surface::new(wallpaper.width, wallpaper.height);
    backdrop.blur_from(wallpaper, super::theme::palette().glass, 70);
    backdrop
}

impl Scenery {
    /// Draws it all, `width` by `height`.
    pub fn render(scene: Scene, appearance: Appearance, accent: Accent, width: usize, height: usize) -> Scenery {
        let palette = Palette::new(appearance, accent);
        let mut wallpaper = Surface::new(width, height);
        let mut glass = Surface::new(width, height);
        let picture = paint(&mut wallpaper, scene, &palette);
        glass.blur_from(&wallpaper, palette.chrome, palette.mica_amount);
        // (Only Aurora's glows, drawn where there's no picture, show the
        // accent.)
        let accent = (!picture && matches!(scene, Scene::Aurora | Scene::Dunes | Scene::Lagoon)).then_some(accent);
        Scenery { look: Look { scene, appearance, accent }, wallpaper, glass }
    }
}

/// What's to be drawn in the background next (wallpaper, appearance,
/// accent, size), the scenery drawn last, and whether the thread drawing
/// them is running.
type Job = (Scene, Appearance, Accent, usize, usize);
static WANTED: Mutex<Option<Job>> = Mutex::new(None);
static MADE: Mutex<Option<Scenery>> = Mutex::new(None);
static WORKING: AtomicBool = AtomicBool::new(false);

/// Draws a scenery in the background, on a thread of its own (this asks
/// for it again, if one was asked for and not started yet).
pub fn prepare(scene: Scene, appearance: Appearance, accent: Accent, width: usize, height: usize) {
    *WANTED.lock() = Some((scene, appearance, accent, width, height));
    if !WORKING.swap(true, Ordering::AcqRel) {
        match scheduler::spawn("scenery", work, 0) {
            Some(thread) => scheduler::detach(thread),
            None => WORKING.store(false, Ordering::Release),
        }
    }
}

/// The scenery drawn in the background, once it's ready.
pub fn take_prepared() -> Option<Scenery> {
    MADE.lock().take()
}

fn work(_: usize) {
    loop {
        let job = WANTED.lock().take();
        match job {
            Some((scene, appearance, accent, width, height)) => {
                let scenery = Scenery::render(scene, appearance, accent, width, height);
                *MADE.lock() = Some(scenery);
            }
            None => {
                WORKING.store(false, Ordering::Release);
                // Asked for again just as it stopped: carry on.
                if WANTED.lock().is_some() && !WORKING.swap(true, Ordering::AcqRel) {
                    continue;
                }
                return;
            }
        }
    }
}

/// The other appearance.
pub fn opposite(appearance: Appearance) -> Appearance {
    match appearance {
        Appearance::Dark => Appearance::Light,
        Appearance::Light => Appearance::Dark,
    }
}

/// Paints the wallpaper. Returns whether it's a picture from the boot
/// drive.
fn paint(wallpaper: &mut Surface, scene: Scene, palette: &Palette) -> bool {
    let (width, height) = (wallpaper.width, wallpaper.height);
    let (base, line, index) = colors(palette);
    let mut put = |x: usize, y: usize, color: Color| wallpaper.put_pixel(x as i32, y as i32, color);
    match scene {
        // A painting of it on the boot drive, if there is one, or our own.
        Scene::Aurora | Scene::Dunes | Scene::Lagoon => {
            let name = match (scene, palette.dark) {
                (Scene::Dunes, true) => "wallpaper-dunes-dark.jpg",
                (Scene::Dunes, false) => "wallpaper-dunes-light.jpg",
                (Scene::Lagoon, true) => "wallpaper-lagoon-dark.jpg",
                (Scene::Lagoon, false) => "wallpaper-lagoon-light.jpg",
                (_, true) => "wallpaper-dark.jpg",
                (_, false) => "wallpaper-light.jpg",
            };
            return match super::assets::load(name) {
                Some(picture) => {
                    super::assets::cover(wallpaper, &picture);
                    true
                }
                None => {
                    aurora(wallpaper, palette);
                    false
                }
            };
        }
        Scene::Plain => {
            for y in 0..height {
                for x in 0..width {
                    put(x, y, base);
                }
            }
        }
        Scene::Dots => {
            // Dots 1.2 pixels across, every 24 pixels, centred on the screen.
            const STEP: i64 = 24;
            let (ox, oy) = ((width as i64 / 2) % STEP, (height as i64 / 2) % STEP);
            for y in 0..height {
                for x in 0..width {
                    let dx = ((x as i64 - ox).rem_euclid(STEP) - STEP / 2).abs() * SUB;
                    let dy = ((y as i64 - oy).rem_euclid(STEP) - STEP / 2).abs() * SUB;
                    let distance = (((dx * dx + dy * dy) as u64).isqrt()) as i64;
                    let amount = (SUB + 3 - distance).clamp(0, SUB) * 255 / SUB;
                    put(x, y, base.mix(index, amount as u8));
                }
            }
        }
        Scene::Contours => {
            let terrain = Terrain::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    let (h, steepness) = terrain.at(x, y);
                    // The nearest contour, and how far away it is, in
                    // sixteenths of a pixel.
                    let level = (h + UNIT / 2).div_euclid(UNIT);
                    let off = (h - level * UNIT).abs();
                    let distance = off * SUB / steepness.max(1);
                    let (half_width, color) = if level % 5 == 0 { (SUB * 9 / 10, index) } else { (SUB * 6 / 10, line) };
                    let amount = (half_width + SUB / 2 - distance).clamp(0, SUB) * 255 / SUB;
                    put(x, y, base.mix(color, amount as u8));
                }
            }
        }
    }
    false
}

/// Glows of colour over a background that darkens toward the bottom. They
/// mix as light does in the dark (adding up, getting brighter), and as
/// tinted washes in light mode. Their shapes are bent by soft noise, so
/// they flow rather than sit in circles.
fn aurora(surface: &mut Surface, palette: &Palette) {
    let (width, height) = (surface.width as i64, surface.height as i64);
    // It's all soft light with no detail to lose, so it's worked out on a
    // grid a quarter the size and stretched smoothly. Colours are in
    // sixteenths, so the stretching can be dithered and never bands.
    const STEP: i64 = 4;
    const FULL: i64 = 255 * 16;
    let (grid_w, grid_h) = ((width / STEP + 2) as usize, (height / STEP + 2) as usize);
    let dark = palette.dark;
    let (top, bottom) = if dark { (Color(18, 20, 44), Color(5, 5, 14)) } else { (Color(234, 237, 251), Color(212, 218, 240)) };
    // Each glow: its centre (in thousandths of the width and height), its
    // radius (thousandths of the width), colour and strength.
    let glows: [(i64, i64, i64, Color, i64); 5] = [
        (140, 880, 560, palette.accent, 220),
        (790, 230, 610, Color(124, 72, 240), 210),
        (1010, 940, 480, Color(14, 160, 226), 190),
        (400, 80, 400, Color(236, 62, 148), 150),
        (570, 610, 300, Color(34, 200, 172), 115),
    ];
    let mut grid = vec![[0i64; 3]; grid_w * grid_h];
    for gy in 0..grid_h {
        for gx in 0..grid_w {
            let (x, y) = (gx as i64 * STEP, gy as i64 * STEP);
            let wx = x + (noise(x, y, 560, 3) - UNIT / 2) * (width / 6) / UNIT;
            let wy = y + (noise(x + 977, y, 560, 11) - UNIT / 2) * (height / 5) / UNIT;
            let base = top.mix(bottom, (y.clamp(0, height) * 255 / height) as u8);
            let mut c = [base.0 as i64 * 16, base.1 as i64 * 16, base.2 as i64 * 16];
            for &(cx, cy, radius, color, strength) in &glows {
                let (dx, dy, r) = (wx - cx * width / 1000, wy - cy * height / 1000, radius * width / 1000);
                let (d2, r2) = (dx * dx + dy * dy, r * r);
                if d2 >= r2 {
                    continue;
                }
                // Fades smoothly to nothing at the radius: 0 to 1024.
                let f = (r2 - d2) * 1024 / r2;
                let w = f * f / 1024 * f / 1024 * strength / 255;
                let color = if dark { color } else { color.mix(WHITE, 110) };
                for (channel, value) in c.iter_mut().zip([color.0, color.1, color.2]) {
                    let light = value as i64 * 16 * w / 1024;
                    *channel = if dark {
                        // Light adding up: brighter where glows meet.
                        FULL - (FULL - *channel) * (FULL - light) / FULL
                    } else {
                        *channel + (value as i64 * 16 - *channel) * w * 3 / 4 / 1024
                    };
                }
            }
            grid[gy * grid_w + gx] = c;
        }
    }
    const DITHER: [[i64; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    for y in 0..height {
        let (gy, fy) = ((y / STEP) as usize, y % STEP);
        for x in 0..width {
            let (gx, fx) = ((x / STEP) as usize, x % STEP);
            let at = |dx: usize, dy: usize, channel: usize| grid[(gy + dy) * grid_w + gx + dx][channel];
            let mut rgb = [0u8; 3];
            for (channel, out) in rgb.iter_mut().enumerate() {
                let upper = at(0, 0, channel) * (STEP - fx) + at(1, 0, channel) * fx;
                let lower = at(0, 1, channel) * (STEP - fx) + at(1, 1, channel) * fx;
                let value = (upper * (STEP - fy) + lower * fy) / (STEP * STEP);
                *out = ((value + DITHER[(y % 4) as usize][(x % 4) as usize]) / 16).clamp(0, 255) as u8;
            }
            surface.put_pixel(x as i32, y as i32, Color(rgb[0], rgb[1], rgb[2]));
        }
    }
}

/// Smooth invented terrain over the screen: heights on a half-size grid,
/// and how steep it is at each point of that grid.
struct Terrain {
    width: usize,
    heights: Vec<i64>,
    steepness: Vec<i64>,
}

impl Terrain {
    fn new(screen_width: usize, screen_height: usize) -> Terrain {
        let (width, height) = (screen_width / 2 + 2, screen_height / 2 + 2);
        // Three layers of noise, each finer and fainter; sizes in half-size
        // pixels, heights in contour steps.
        let base = (screen_width as i64 / 2).max(200);
        let layers = [
            (base * 9 / 10, 20 * UNIT),
            (base * 4 / 10, 8 * UNIT),
            (base / 5, 3 * UNIT),
            (base / 10, UNIT + UNIT / 4),
        ];
        let mut heights = vec![0i64; width * height];
        for y in 0..height {
            for x in 0..width {
                heights[y * width + x] = layers
                    .iter()
                    .enumerate()
                    .map(|(i, &(size, amplitude))| noise(x as i64, y as i64, size, i as u64 + 7) * amplitude / UNIT)
                    .sum();
            }
        }
        // How much the height changes per screen pixel (half the change
        // per grid step, since a grid step is two pixels).
        let mut steepness = vec![0i64; width * height];
        for y in 1..height - 1 {
            for x in 1..width - 1 {
                let gx = (heights[y * width + x + 1] - heights[y * width + x - 1]) / 4;
                let gy = (heights[(y + 1) * width + x] - heights[(y - 1) * width + x]) / 4;
                steepness[y * width + x] = ((gx * gx + gy * gy) as u64).isqrt() as i64;
            }
        }
        for y in 0..height {
            steepness[y * width] = steepness[y * width + 1];
            steepness[y * width + width - 1] = steepness[y * width + width - 2];
        }
        let (first, last) = (width, (height - 2) * width);
        steepness.copy_within(first..first + width, 0);
        steepness.copy_within(last..last + width, last + width);
        Terrain { width, heights, steepness }
    }

    /// The height and steepness at screen pixel (x, y), smoothly between
    /// the grid's points.
    fn at(&self, x: usize, y: usize) -> (i64, i64) {
        let (gx, gy) = (x / 2, y / 2);
        let (fx, fy) = ((x % 2) as i64 * 2 + 1, (y % 2) as i64 * 2 + 1); // quarters of a step
        let mix = |grid: &[i64]| {
            let at = |dx: usize, dy: usize| grid[(gy + dy) * self.width + gx + dx];
            let top = at(0, 0) * (4 - fx) + at(1, 0) * fx;
            let bottom = at(0, 1) * (4 - fx) + at(1, 1) * fx;
            (top * (4 - fy) + bottom * fy) / 16
        };
        (mix(&self.heights), mix(&self.steepness))
    }
}

/// Smooth value noise in [0, UNIT): random heights at the corners of a grid
/// of `size`-pixel cells, blended smoothly in between.
fn noise(x: i64, y: i64, size: i64, seed: u64) -> i64 {
    let (cx, cy) = (x.div_euclid(size), y.div_euclid(size));
    let fade = |t: i64| t * t / UNIT * (3 * UNIT - 2 * t) / UNIT;
    let (tx, ty) = (fade(x.rem_euclid(size) * UNIT / size), fade(y.rem_euclid(size) * UNIT / size));
    let corner = |dx: i64, dy: i64| hash(cx + dx, cy + dy, seed);
    let top = corner(0, 0) + (corner(1, 0) - corner(0, 0)) * tx / UNIT;
    let bottom = corner(0, 1) + (corner(1, 1) - corner(0, 1)) * tx / UNIT;
    top + (bottom - top) * ty / UNIT
}

/// A random value in [0, UNIT) for a grid corner.
fn hash(x: i64, y: i64, seed: u64) -> i64 {
    let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ seed.wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= h >> 31;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 29;
    (h % UNIT as u64) as i64
}