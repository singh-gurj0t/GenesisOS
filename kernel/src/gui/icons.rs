//! Icons, drawn from simple shapes so they look sharp at any size. Each is
//! laid out on a 100 by 100 grid and scaled to the size asked for.

use alloc::sync::Arc;
use alloc::vec::Vec;

use genesis_image::Image;

use crate::sync::Mutex;
use super::surface::{BLACK, BODY_STRONG, Color, SUBTITLE, Surface, TITLE, WHITE, shape};

/// Colourful pictures for apps and files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    /// Genesis itself, for the mark on the shelf and About.
    Logo,
    Terminal,
    Monitor,
    Files,
    Folder,
    Document,
    Program,
    Paint,
    Bounce,
    Notes,
    Settings,
    About,
    /// A picture file.
    Picture,
    /// The picture viewer.
    Photos,
    /// The video player.
    Video,
    /// The music player (and songs).
    Music,
    /// The PDF viewer (and PDFs).
    Pdf,
    /// The code editor (and source files).
    Code,
    Calculator,
    Browser,
    /// Any other app: its initial on a tile.
    Letter(char),
}

impl Icon {
    /// The icon for a program, by name.
    pub fn for_program(name: &str) -> Icon {
        match name {
            "paint" => Icon::Paint,
            "bounce" => Icon::Bounce,
            "notes" => Icon::Notes,
            "settings" => Icon::Settings,
            "photos" => Icon::Photos,
            "video" => Icon::Video,
            "music" => Icon::Music,
            "pdf" => Icon::Pdf,
            "code" => Icon::Code,
            "calculator" => Icon::Calculator,
            "browser" => Icon::Browser,
            _ => Icon::Letter(name.chars().next().unwrap_or('?').to_ascii_uppercase()),
        }
    }
}

/// Single-colour symbols, drawn in whatever colour the text around them is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Symbol {
    Search,
    Power,
    /// A circular arrow.
    Restart,
    Up,
    Chevron,
    /// Three linked boxes: a wired network.
    Network,
    /// A loudspeaker, with as many waves as `Symbol::Speaker(n)` says
    /// (none is muted).
    Speaker(u8),
    /// Two windows, one over the other.
    Windows,
    /// A plug-in drive.
    Drive,
    /// A crescent moon: dark mode.
    Moon,
    /// The sun with rays: brightness.
    Sun,
    /// A bell: notifications (crossed out for Do Not Disturb).
    Bell,
    /// A shield: the firewall.
    Shield,
    /// A padlock.
    Lock,
    /// Four squares: Task View.
    Grid,
    /// Rows with a square at the start of each: a list of apps.
    Rows,
    /// A pulse on a line: how hard something's working.
    Pulse,
    /// Bullets and lines: a detailed list.
    List,
    /// A chip with pins: the hardware.
    Chip,
    /// A dot with two arcs spreading up from it: Wi-Fi.
    Wifi,
    /// Bluetooth's rune: a B with a tail to its left at each end.
    Bluetooth,
    /// A keyboard, seen from above.
    Keyboard,
    /// A mouse, with its wheel.
    Mouse,
    /// A battery on its side, filled as far as it's charged: green with a
    /// bolt while charging, red when nearly empty.
    Battery { percent: u8, charging: bool },
}

/// A battery's charge while charging, and nearly empty.
const CHARGING: Color = Color(52, 199, 89);
const NEARLY_EMPTY: Color = Color(255, 69, 58);

/// The dark centre of a program's icon, and the off-white of glyphs.
const TILE: Color = Color(52, 52, 58);
const GLYPH: Color = Color(240, 240, 245);


fn accent() -> Color {
    super::theme::palette().accent
}

/// Converts the 100-unit grid to 1/16ths of a pixel for an icon `size`
/// pixels wide at (x, y).
#[derive(Clone, Copy)]
struct Grid {
    x: i32,
    y: i32,
    size: i32,
}

impl Grid {
    fn point(self, gx: i32, gy: i32) -> (i32, i32) {
        (self.x * shape::PX + gx * self.size * shape::PX / 100, self.y * shape::PX + gy * self.size * shape::PX / 100)
    }

    /// A length on the grid.
    fn len(self, units: i32) -> i32 {
        units * self.size * shape::PX / 100
    }

    /// A rectangle on the grid, in whole pixels.
    fn rect(self, gx: i32, gy: i32, gw: i32, gh: i32) -> (i32, i32, i32, i32) {
        let px = |units: i32| units * self.size / 100;
        (self.x + px(gx), self.y + px(gy), px(gw).max(1), px(gh).max(1))
    }

    fn circle(self, surface: &mut Surface, gx: i32, gy: i32, radius: i32, color: Color) {
        let (cx, cy) = self.point(gx, gy);
        surface.fill_circle(cx, cy, self.len(radius), color);
    }

    fn line(self, surface: &mut Surface, from: (i32, i32), to: (i32, i32), width: i32, color: Color) {
        surface.line(self.point(from.0, from.1), self.point(to.0, to.1), self.len(width).max(shape::PX), color);
    }

    fn polyline(self, surface: &mut Surface, points: &[(i32, i32)], width: i32, color: Color) {
        for pair in points.windows(2) {
            self.line(surface, pair[0], pair[1], width, color);
        }
    }

    /// The part of a circle inside a rounded rectangle (all on the grid):
    /// hills in a picture's frame, say.
    fn circle_within(self, surface: &mut Surface, frame: (i32, i32, i32, i32, i32), (gx, gy, radius): (i32, i32, i32), color: Color) {
        let (fx, fy) = self.point(frame.0, frame.1);
        let (fw, fh, fr) = (self.len(frame.2), self.len(frame.3), self.len(frame.4));
        let (cx, cy) = self.point(gx, gy);
        let r = self.len(radius);
        let bounds = (self.x - 1, self.y - 1, self.x + self.size + 1, self.y + self.size + 1);
        surface.draw_shape(bounds, color, 255, |px, py| {
            shape::round_rect(px, py, fx, fy, fw, fh, fr).max(shape::circle(px, py, cx, cy, r))
        });
    }

    /// A rounded square filling most of the icon, shading from `top` to
    /// `bottom`, with a faint bright rim along its top.
    fn gradient_tile(self, surface: &mut Surface, top: Color, bottom: Color) {
        let (x, y, w, h) = self.rect(6, 6, 88, 88);
        let r = (self.size * 22 / 100).max(2);
        let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
        surface.draw_shape_with((x, y, x + w, y + h), 255, |px, py| shape::round_rect(px, py, sx, sy, sw, sh, sr), |_, py| {
            top.mix(bottom, ((py - y).clamp(0, h) * 255 / h.max(1)) as u8)
        });
        surface.round_outline(x, y, w, h, r, WHITE, 34);
    }

    /// Text centred on the icon.
    fn label(self, surface: &mut Surface, text: &str, color: Color) {
        let font = match self.size {
            ..=26 => BODY_STRONG,
            ..=48 => SUBTITLE,
            _ => TITLE,
        };
        let x = self.x + (self.size - font.width(text) as i32) / 2;
        surface.draw_text(x, font.centered_top(self.y, self.size), text, font, color, None);
    }
}

/// The signed distance to a triangle (negative inside), as `shape`'s
/// functions measure: the farthest of its three edges' lines.
fn triangle(px: i32, py: i32, corners: [(i32, i32); 3]) -> i32 {
    let mut distance = i32::MIN;
    for i in 0..3 {
        let (a, b, other) = (corners[i], corners[(i + 1) % 3], corners[(i + 2) % 3]);
        let (ex, ey) = ((b.0 - a.0) as i64, (b.1 - a.1) as i64);
        let side = |x: i32, y: i32| (x - a.0) as i64 * ey - (y - a.1) as i64 * ex;
        // Positive away from the third corner, so negative inside.
        let sign = if side(other.0, other.1) > 0 { -1 } else { 1 };
        let length = shape::length(ex as i32, ey as i32).max(1) as i64;
        distance = distance.max((sign * side(px, py) / length) as i32);
    }
    distance
}

/// An icon drawn once: each pixel's colour (already scaled by its
/// opacity) and opacity.
type Picture = Arc<Vec<(Color, u8)>>;

/// Icons already drawn, by icon and size.
static CACHE: Mutex<Vec<(Icon, i32, Picture)>> = Mutex::new(Vec::new());

/// Forgets the icons drawn so far (after the accent changes, which the
/// logo is drawn in).
pub fn forget() {
    CACHE.lock().clear();
}

/// The apps' icons, and the sizes the desktop shows them at (title bars,
/// the island's notices, the launcher, the shelf).
const APPS: [Icon; 15] = [
    Icon::Files,
    Icon::Terminal,
    Icon::Browser,
    Icon::Notes,
    Icon::Photos,
    Icon::Video,
    Icon::Music,
    Icon::Pdf,
    Icon::Code,
    Icon::Calculator,
    Icon::Monitor,
    Icon::Paint,
    Icon::Bounce,
    Icon::Settings,
    Icon::About,
];
const SIZES: [i32; 4] = [16, 20, 46, 48];

/// Reads the apps' pictures and shrinks them to the sizes the desktop
/// shows, in a thread of its own (while the lock screen is up), so the
/// desktop never stops to do it the first time it shows one.
pub fn prepare() {
    fn work(_: usize) {
        for icon in APPS {
            for size in SIZES {
                let known = CACHE.lock().iter().any(|(i, s, _)| *i == icon && *s == size);
                if !known {
                    let picture = render(icon, size);
                    CACHE.lock().push((icon, size, picture));
                }
            }
        }
    }
    if let Some(id) = crate::scheduler::spawn("icons", work, 0) {
        crate::scheduler::detach(id);
    }
}

/// Draws `icon` in a `size` by `size` square at (x, y).
pub fn draw(surface: &mut Surface, icon: Icon, x: i32, y: i32, size: i32) {
    let cached = CACHE.lock().iter().find(|(i, s, _)| *i == icon && *s == size).map(|(_, _, p)| p.clone());
    let picture = match cached {
        Some(picture) => picture,
        None => {
            let picture = render(icon, size);
            CACHE.lock().push((icon, size, picture.clone()));
            picture
        }
    };
    surface.draw_picture(x, y, size, &picture);
}

/// The picture on the boot drive for an app's icon (see `assets`), if
/// there is one.
fn painting_name(icon: Icon) -> Option<&'static str> {
    Some(match icon {
        Icon::Files | Icon::Folder => "files",
        Icon::Terminal => "terminal",
        Icon::Browser => "browser",
        Icon::Notes => "notes",
        Icon::Photos => "photos",
        Icon::Calculator => "calculator",
        Icon::Monitor => "monitor",
        Icon::Paint => "paint",
        Icon::Bounce => "bounce",
        Icon::Settings => "settings",
        Icon::About => "about",
        _ => return None,
    })
}

/// Icon pictures read from the boot drive (or found missing), with each
/// pixel's colour already scaled by its opacity.
static PAINTINGS: Mutex<Vec<(&'static str, Option<Arc<Image>>)>> = Mutex::new(Vec::new());

fn painting(name: &'static str) -> Option<Arc<Image>> {
    if let Some((_, found)) = PAINTINGS.lock().iter().find(|(n, _)| *n == name) {
        return found.clone();
    }
    let found = super::assets::load(&alloc::format!("icons/{name}.png")).map(|mut image| {
        for pixel in &mut image.pixels {
            let alpha = *pixel >> 24;
            let scale = |shift: u32| ((*pixel >> shift & 0xFF) * alpha + 127) / 255;
            *pixel = alpha << 24 | scale(16) << 16 | scale(8) << 8 | scale(0);
        }
        Arc::new(image)
    });
    PAINTINGS.lock().push((name, found.clone()));
    found
}

/// Draws an icon: its picture from the boot drive shrunk smoothly to
/// `size`, or else drawn from shapes over black and over white (the
/// difference between the two gives each pixel's opacity).
fn render(icon: Icon, size: i32) -> Picture {
    if let Some(painting) = painting_name(icon).and_then(painting) {
        let shrunk = painting.resized(size as usize, size as usize);
        let pixels = shrunk.pixels.iter().map(|&p| (Color((p >> 16) as u8, (p >> 8) as u8, p as u8), (p >> 24) as u8));
        return Arc::new(pixels.collect());
    }
    let mut on_black = Surface::new(size as usize, size as usize);
    let mut on_white = Surface::new(size as usize, size as usize);
    on_white.fill(WHITE);
    paint(&mut on_black, icon, 0, 0, size);
    paint(&mut on_white, icon, 0, 0, size);
    let mut picture = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let black = on_black.get_pixel(x, y).unwrap_or(BLACK);
            let white = on_white.get_pixel(x, y).unwrap_or(WHITE);
            let opacity = 255 - (white.1 as i32 - black.1 as i32).clamp(0, 255) as u8;
            picture.push((black, opacity));
        }
    }
    Arc::new(picture)
}

fn paint(surface: &mut Surface, icon: Icon, x: i32, y: i32, size: i32) {
    let g = Grid { x, y, size };
    match icon {
        Icon::Logo => {
            // The Genesis mark: a disc of the accent colour, its lower part
            // cut off by a horizon. Something rising.
            let colors = super::theme::palette();
            g.circle(surface, 50, 50, 46, colors.accent);
            // Below the horizon, its reflection, dimmer; between them, a gap.
            g.circle_within(surface, (0, 60, 100, 42, 0), (50, 50, 47), colors.accent.mix(colors.chrome, 150));
            g.circle_within(surface, (0, 56, 100, 6, 0), (50, 50, 47), colors.chrome);
        }
        Icon::Terminal => {
            g.gradient_tile(surface, Color(66, 66, 74), Color(22, 22, 26));
            g.polyline(surface, &[(28, 36), (44, 50), (28, 64)], 7, GLYPH);
            g.line(surface, (52, 66), (72, 66), 7, Color(64, 216, 112));
        }
        Icon::Monitor => {
            g.gradient_tile(surface, Color(58, 62, 76), Color(20, 22, 30));
            g.polyline(surface, &[(20, 56), (34, 56), (43, 32), (56, 72), (65, 48), (80, 48)], 7, Color(255, 128, 92));
        }
        Icon::Files | Icon::Folder => {
            let (x, y, w, h) = g.rect(8, 18, 42, 22);
            surface.fill_round_rect(x, y, w, h, (size / 12).max(1), Color(214, 150, 40));
            let (x, y, w, h) = g.rect(8, 28, 84, 58);
            let r = (size / 10).max(1);
            let (top, bottom) = (Color(255, 212, 96), Color(244, 170, 46));
            let (sx, sy, sw, sh, sr) = (x * shape::PX, y * shape::PX, w * shape::PX, h * shape::PX, r * shape::PX);
            surface.draw_shape_with((x, y, x + w, y + h), 255, |px, py| shape::round_rect(px, py, sx, sy, sw, sh, sr), |_, py| {
                top.mix(bottom, ((py - y).clamp(0, h) * 255 / h.max(1)) as u8)
            });
            let (x, y, w, _) = g.rect(8, 28, 84, 4);
            surface.blend_rect(x + r, y, w - 2 * r, 1, WHITE, 90);
        }
        Icon::Document | Icon::Program => {
            let (x, y, w, h) = g.rect(20, 8, 60, 84);
            surface.fill_round_rect(x, y, w, h, (size / 12).max(1), Color(246, 246, 250));
            surface.round_outline(x, y, w, h, (size / 12).max(1), Color(150, 150, 160), 255);
            if icon == Icon::Program {
                g.circle(surface, 50, 50, 15, TILE);
                g.circle(surface, 50, 50, 6, accent());
            } else {
                for (row, end) in [(34, 68), (48, 68), (62, 58)] {
                    g.line(surface, (32, row), (end, row), 5, Color(150, 150, 160));
                }
            }
        }
        Icon::Picture => {
            // A photo of hills under the sun, in a pale frame.
            let (x, y, w, h) = g.rect(10, 18, 80, 66);
            surface.fill_round_rect(x, y, w, h, (size / 14).max(1), Color(246, 246, 250));
            surface.round_outline(x, y, w, h, (size / 14).max(1), Color(150, 150, 160), 255);
            let inner = (16, 24, 68, 54, 3);
            let (ix, iy, iw, ih) = g.rect(inner.0, inner.1, inner.2, inner.3);
            surface.fill_round_rect(ix, iy, iw, ih, 1, Color(150, 200, 244));
            g.circle(surface, 66, 38, 7, Color(255, 200, 40));
            g.circle_within(surface, inner, (34, 104, 38), Color(96, 176, 96));
            g.circle_within(surface, inner, (76, 110, 36), Color(56, 140, 72));
        }
        Icon::Photos => {
            // Hills under the sun, on a sky.
            let tile = (6, 6, 88, 88, 22);
            g.gradient_tile(surface, Color(120, 196, 255), Color(40, 120, 236));
            g.circle(surface, 64, 34, 11, Color(255, 214, 64));
            g.circle_within(surface, tile, (26, 116, 48), Color(110, 200, 110));
            g.circle_within(surface, tile, (82, 124, 46), Color(52, 156, 84));
        }
        Icon::Video => {
            // A play button: a white triangle on violet.
            g.gradient_tile(surface, Color(132, 108, 255), Color(62, 40, 180));
            let corners = [g.point(39, 30), g.point(39, 70), g.point(74, 50)];
            let bounds = (g.x - 1, g.y - 1, g.x + g.size + 1, g.y + g.size + 1);
            surface.draw_shape(bounds, GLYPH, 255, move |px, py| triangle(px, py, corners));
        }
        Icon::Pdf => {
            // A page with its corner folded, on red, and lines of text.
            g.gradient_tile(surface, Color(244, 84, 72), Color(196, 32, 36));
            let (x, y, w, h) = g.rect(30, 20, 42, 60);
            surface.fill_rect(x, y, w, h, WHITE);
            let (fx, fy, fw, fh) = g.rect(58, 20, 14, 14);
            surface.fill_rect(fx, fy, fw, fh, Color(220, 60, 56));
            for line in 0..4 {
                let (lx, ly, lw, lh) = g.rect(37, 42 + line * 9, if line == 3 { 18 } else { 28 }, 3);
                surface.fill_rect(lx, ly, lw, lh, Color(232, 120, 112));
            }
        }
        Icon::Code => {
            // </> in white and teal, on deep blue.
            g.gradient_tile(surface, Color(72, 88, 140), Color(26, 32, 64));
            g.polyline(surface, &[(36, 32), (20, 50), (36, 68)], 7, WHITE);
            g.polyline(surface, &[(64, 32), (80, 50), (64, 68)], 7, WHITE);
            g.line(surface, (57, 28), (43, 72), 7, Color(96, 220, 210));
        }
        Icon::Music => {
            // Two notes joined by a beam: white on pink.
            g.gradient_tile(surface, Color(255, 112, 140), Color(206, 34, 92));
            g.line(surface, (44, 30), (44, 68), 5, WHITE);
            g.line(surface, (72, 24), (72, 62), 5, WHITE);
            g.polyline(surface, &[(44, 31), (72, 25)], 10, WHITE);
            g.circle(surface, 36, 69, 9, WHITE);
            g.circle(surface, 64, 63, 9, WHITE);
        }
        Icon::Calculator => {
            g.gradient_tile(surface, Color(76, 76, 84), Color(30, 30, 34));
            let (x, y, w, h) = g.rect(20, 16, 60, 20);
            surface.fill_round_rect(x, y, w, h, (size / 20).max(1), Color(200, 214, 196));
            for row in 0..3 {
                for col in 0..3 {
                    let color = if col == 2 { Color(255, 149, 0) } else { Color(150, 150, 158) };
                    let (x, y, w, h) = g.rect(20 + col * 22, 44 + row * 14, 16, 10);
                    surface.fill_round_rect(x, y, w, h, (size / 30).max(1), color);
                }
            }
        }
        Icon::Browser => {
            // A globe: its outline, meridians and equator.
            g.gradient_tile(surface, Color(96, 186, 255), Color(12, 96, 230));
            let (cx, cy) = g.point(50, 50);
            surface.stroke_circle(cx, cy, g.len(28), g.len(6).max(shape::PX), WHITE);
            g.polyline(surface, &[(50, 22), (40, 31), (36, 50), (40, 69), (50, 78)], 4, WHITE);
            g.polyline(surface, &[(50, 22), (60, 31), (64, 50), (60, 69), (50, 78)], 4, WHITE);
            g.line(surface, (50, 23), (50, 77), 4, WHITE);
            g.line(surface, (24, 50), (76, 50), 5, WHITE);
        }
        Icon::Paint => {
            // A painter's palette.
            g.circle(surface, 50, 50, 42, Color(236, 222, 198));
            g.circle(surface, 34, 38, 9, Color(240, 84, 64));
            g.circle(surface, 55, 28, 9, Color(52, 128, 236));
            g.circle(surface, 72, 44, 9, Color(64, 184, 96));
            g.circle(surface, 66, 66, 9, Color(255, 196, 40));
            g.circle(surface, 36, 64, 10, Color(176, 150, 120));
        }
        Icon::Bounce => {
            g.circle(surface, 50, 50, 40, Color(240, 84, 64));
            g.circle(surface, 38, 36, 7, Color(255, 236, 226));
        }
        Icon::Notes => {
            // A notepad: a sheet of paper with lines of writing, under a
            // yellow strip.
            g.gradient_tile(surface, Color(255, 252, 242), Color(240, 232, 212));
            let (x, y, w, h) = g.rect(6, 6, 88, 20);
            surface.round_rect(x, y, w, h, (size * 22 / 100).max(2), Color(255, 196, 40), 255, super::surface::corners::TOP);
            for (row, end) in [(44, 74), (58, 74), (72, 60)] {
                g.line(surface, (26, row), (end, row), 6, Color(176, 168, 150));
            }
        }
        Icon::Settings => {
            g.gradient_tile(surface, Color(152, 152, 164), Color(82, 82, 94));
            let (cx, cy) = g.point(50, 50);
            surface.stroke_circle(cx, cy, g.len(19), g.len(12).max(shape::PX), GLYPH);
            for (dx, dy) in [(0, -100), (71, -71), (100, 0), (71, 71), (0, 100), (-71, 71), (-100, 0), (-71, -71)] {
                g.line(surface, (50 + dx * 24 / 100, 50 + dy * 24 / 100), (50 + dx * 33 / 100, 50 + dy * 33 / 100), 12, GLYPH);
            }
        }
        Icon::About => {
            g.gradient_tile(surface, Color(120, 176, 255), Color(36, 104, 236));
            g.circle(surface, 50, 30, 7, WHITE);
            g.line(surface, (50, 46), (50, 74), 11, WHITE);
        }
        Icon::Letter(letter) => {
            // A colour of its own, from the letter.
            const HUES: [(Color, Color); 6] = [
                (Color(255, 128, 110), Color(220, 52, 64)),
                (Color(255, 190, 90), Color(232, 120, 24)),
                (Color(120, 220, 140), Color(30, 150, 80)),
                (Color(110, 210, 240), Color(16, 120, 200)),
                (Color(176, 150, 255), Color(100, 64, 220)),
                (Color(255, 140, 200), Color(200, 48, 140)),
            ];
            let (top, bottom) = HUES[letter as usize % HUES.len()];
            g.gradient_tile(surface, top, bottom);
            let mut text = [0; 4];
            g.label(surface, letter.encode_utf8(&mut text), WHITE);
        }
    }
}
/// Draws a single-colour `symbol` in a `size` square at (x, y).
/// The Wi-Fi fan showing a signal's strength: a dot and three arcs, the
/// first `strength` of them (1 to 3) solid and the rest faint.
pub fn wifi_signal(surface: &mut Surface, x: i32, y: i32, size: i32, strength: usize, color: Color) {
    let g = Grid { x, y, size };
    let (cx, cy) = g.point(50, 84);
    let (dot, half) = (g.len(11), g.len(6));
    let bounds = (x - 1, y - 1, x + size + 1, y + size + 1);
    let radii = [g.len(32), g.len(56), g.len(80)];
    let arc = move |px: i32, py: i32, r: i32| {
        let (dx, dy) = (px - cx, py - cy);
        let wedge = ((dx.abs() + dy) * 181) >> 8;
        shape::circle(px, py, cx, cy, r + half).max(-shape::circle(px, py, cx, cy, r - half)).max(wedge)
    };
    for (i, &r) in radii.iter().enumerate() {
        let amount = if i < strength { 255 } else { 70 };
        surface.draw_shape(bounds, color, amount, |px, py| arc(px, py, r));
    }
    surface.draw_shape(bounds, color, 255, |px, py| shape::circle(px, py, cx, cy, dot));
}

pub fn symbol(surface: &mut Surface, symbol: Symbol, x: i32, y: i32, size: i32, color: Color) {
    let g = Grid { x, y, size };
    match symbol {
        Symbol::Search => {
            let (cx, cy) = g.point(42, 42);
            surface.stroke_circle(cx, cy, g.len(26), g.len(10).max(shape::PX), color);
            g.line(surface, (62, 62), (84, 84), 11, color);
        }
        Symbol::Power => {
            // A ring open at the top, with a bar through the gap.
            let (cx, cy) = g.point(50, 54);
            let (radius, width) = (g.len(32), g.len(9).max(shape::PX));
            let bounds = ((x - 1), (y - 1), x + size + 1, y + size + 1);
            surface.draw_shape(bounds, color, 255, |px, py| {
                let in_gap = py < cy && (px - cx).abs() * 10 < (cy - py) * 7;
                if in_gap { shape::PX * 4 } else { shape::circle(px, py, cx, cy, radius).abs() - width / 2 }
            });
            g.line(surface, (50, 12), (50, 48), 9, color);
        }
        Symbol::Restart => {
            // A ring open between twelve and half past one, with an arrowhead
            // at twelve pointing clockwise.
            let (cx, cy) = g.point(50, 54);
            let (radius, width) = (g.len(32), g.len(9).max(shape::PX));
            let bounds = ((x - 1), (y - 1), x + size + 1, y + size + 1);
            surface.draw_shape(bounds, color, 255, |px, py| {
                let in_gap = py < cy && px > cx && (px - cx) < (cy - py);
                if in_gap { shape::PX * 4 } else { shape::circle(px, py, cx, cy, radius).abs() - width / 2 }
            });
            g.polyline(surface, &[(42, 9), (56, 22), (42, 35)], 9, color);
        }
        Symbol::Up => {
            g.line(surface, (50, 22), (50, 80), 9, color);
            g.polyline(surface, &[(26, 46), (50, 22), (74, 46)], 9, color);
        }
        Symbol::Chevron => g.polyline(surface, &[(38, 22), (64, 50), (38, 78)], 9, color),
        Symbol::Network => {
            for (bx, by) in [(36, 10), (8, 62), (64, 62)] {
                let (x, y, w, h) = g.rect(bx, by, 28, 28);
                surface.fill_round_rect(x, y, w, h, (size / 14).max(1), color);
            }
            g.line(surface, (50, 38), (50, 52), 8, color);
            g.polyline(surface, &[(22, 62), (22, 52), (78, 52), (78, 62)], 8, color);
        }
        Symbol::Speaker(waves) => {
            let (x, y, w, h) = g.rect(8, 36, 18, 28);
            surface.fill_rect(x, y, w, h, color);
            let (ax, ay) = g.point(24, 37);
            let (bx, by) = g.point(48, 14);
            let (cx, cy) = g.point(48, 86);
            let (dx, dy) = g.point(24, 63);
            let bounds = (x, g.rect(0, 12, 1, 1).1, g.rect(50, 0, 1, 1).0 + 1, g.rect(0, 88, 1, 1).1 + 1);
            surface.draw_shape(bounds, color, 255, |px, py| {
                // The cone: how far outside the furthest of its four edges
                // the point is (they go round clockwise).
                let edges = [((ax, ay), (bx, by)), ((bx, by), (cx, cy)), ((cx, cy), (dx, dy)), ((dx, dy), (ax, ay))];
                edges
                    .iter()
                    .map(|&((x0, y0), (x1, y1))| {
                        let (ex, ey) = (x1 - x0, y1 - y0);
                        let length = shape::length(ex, ey).max(1) as i64;
                        (((px - x0) as i64 * ey as i64 - (py - y0) as i64 * ex as i64) / length) as i32
                    })
                    .max()
                    .unwrap_or(0)
            });
            let (cx, cy) = g.point(50, 50);
            for wave in 0..waves.min(3) as i32 {
                let radius = g.len(16 + wave * 15);
                let width = g.len(8).max(shape::PX);
                let bounds = (x - 1, y - size, x + size + 1, y + size);
                surface.draw_shape(bounds, color, 255, |px, py| {
                    let arc = shape::circle(px, py, cx, cy, radius).abs() - width / 2;
                    // Only the right-hand part, within 45 degrees of level.
                    if px - cx < (py - cy).abs() { arc.max(shape::PX * 2) } else { arc }
                });
            }
        }
        Symbol::Windows => {
            let (x, y, w, h) = g.rect(28, 12, 62, 50);
            surface.round_outline(x, y, w, h, (size / 10).max(1), color, 255);
            surface.round_outline(x + 1, y + 1, w - 2, h - 2, (size / 10).max(1), color, 140);
            let (x, y, w, h) = g.rect(10, 38, 62, 50);
            surface.fill_round_rect(x, y, w, h, (size / 10).max(1), color);
        }
        Symbol::Moon => {
            let (cx, cy) = g.point(46, 50);
            let (ox, oy) = g.point(66, 36);
            let (r, cut) = (g.len(34), g.len(30));
            let bounds = (x - 1, y - 1, x + size + 1, y + size + 1);
            surface.draw_shape(bounds, color, 255, |px, py| shape::circle(px, py, cx, cy, r).max(-shape::circle(px, py, ox, oy, cut)));
        }
        Symbol::Sun => {
            g.circle(surface, 50, 50, 18, color);
            for (dx, dy) in [(0, -100), (71, -71), (100, 0), (71, 71), (0, 100), (-71, 71), (-100, 0), (-71, -71)] {
                g.line(surface, (50 + dx * 30 / 100, 50 + dy * 30 / 100), (50 + dx * 42 / 100, 50 + dy * 42 / 100), 8, color);
            }
        }
        Symbol::Bell => {
            let (x0, y0, w, h) = g.rect(24, 22, 52, 48);
            surface.fill_round_rect(x0, y0, w, h, (size / 4).max(1), color);
            let (x1, y1, w1, h1) = g.rect(14, 62, 72, 12);
            surface.fill_round_rect(x1, y1, w1, h1, (size / 16).max(1), color);
            g.circle(surface, 50, 82, 8, color);
            g.circle(surface, 50, 18, 6, color);
        }
        Symbol::Shield => {
            let bounds = (x - 1, y - 1, x + size + 1, y + size + 1);
            let (top, bottom) = (g.point(50, 8).1, g.point(50, 92).1);
            let (left, right) = (g.point(16, 0).0, g.point(84, 0).0);
            let (cx, _) = g.point(50, 0);
            surface.draw_shape(bounds, color, 255, |px, py| {
                // A shield: straight sides that curve in to a point below.
                let t = ((py - top) * 1000 / (bottom - top).max(1)).clamp(0, 1000);
                let half = (right - left) / 2;
                let reach = if t < 500 { half } else { half * (1000 - t) * 2 / 1000 };
                let outside_sides = (px - cx).abs() - reach;
                outside_sides.max(top - py).max(py - bottom)
            });
        }
        Symbol::Lock => {
            let (x0, y0, w, h) = g.rect(20, 44, 60, 46);
            surface.fill_round_rect(x0, y0, w, h, (size / 10).max(1), color);
            let (cx, cy) = g.point(50, 44);
            let (r, width) = (g.len(20), g.len(10).max(shape::PX));
            let bounds = (x - 1, y - 1, x + size + 1, y0 + 1);
            surface.draw_shape(bounds, color, 255, |px, py| if py > cy { shape::PX * 4 } else { shape::circle(px, py, cx, cy, r).abs() - width / 2 });
        }
        Symbol::Grid => {
            for (gx, gy) in [(12, 12), (54, 12), (12, 54), (54, 54)] {
                let (x0, y0, w, h) = g.rect(gx, gy, 34, 34);
                surface.fill_round_rect(x0, y0, w, h, (size / 12).max(1), color);
            }
        }
        Symbol::Rows => {
            for row in [14, 42, 70] {
                let (x0, y0, w, h) = g.rect(8, row, 18, 18);
                surface.fill_round_rect(x0, y0, w, h, (size / 16).max(1), color);
                g.line(surface, (38, row + 9), (90, row + 9), 10, color);
            }
        }
        Symbol::Pulse => g.polyline(surface, &[(4, 56), (26, 56), (38, 24), (54, 80), (66, 44), (74, 56), (96, 56)], 9, color),
        Symbol::List => {
            for row in [20, 50, 80] {
                g.circle(surface, 14, row, 7, color);
                g.line(surface, (32, row), (90, row), 8, color);
            }
        }
        Symbol::Wifi => {
            // Rings round a point near the bottom, kept to the quarter of
            // them above it (within 45 degrees of straight up), and a dot.
            let (cx, cy) = g.point(50, 80);
            let (dot, half) = (g.len(10), g.len(5));
            let bounds = (x - 1, y - 1, x + size + 1, y + size + 1);
            let radii = [g.len(34), g.len(60)];
            surface.draw_shape(bounds, color, 255, |px, py| {
                let (dx, dy) = (px - cx, py - cy);
                // Above the point, between the two 45-degree lines.
                let wedge = ((dx.abs() + dy) * 181) >> 8;
                let arcs = radii
                    .iter()
                    .map(|&r| shape::circle(px, py, cx, cy, r + half).max(-shape::circle(px, py, cx, cy, r - half)).max(wedge))
                    .min()
                    .unwrap_or(i32::MAX);
                arcs.min(shape::circle(px, py, cx, cy, dot))
            });
        }
        Symbol::Bluetooth => g.polyline(surface, &[(24, 30), (74, 68), (50, 90), (50, 10), (74, 32), (24, 70)], 9, color),
        Symbol::Keyboard => {
            let (x0, y0, w, h) = g.rect(4, 22, 92, 56);
            surface.round_outline(x0, y0, w, h, (size / 7).max(2), color, 255);
            for gx in [24, 41, 59, 76] {
                g.circle(surface, gx, 42, 5, color);
            }
            g.line(surface, (32, 62), (68, 62), 8, color);
        }
        Symbol::Mouse => {
            let (x0, y0, w, h) = g.rect(24, 6, 52, 88);
            surface.round_outline(x0, y0, w, h, w / 2, color, 255);
            g.line(surface, (50, 26), (50, 42), 9, color);
        }
        Symbol::Battery { percent, charging } => {
            let (bx, by, bw, bh) = g.rect(2, 26, 84, 48);
            let radius = (size / 7).max(2);
            surface.round_outline(bx, by, bw, bh, radius, color, 255);
            surface.round_outline(bx + 1, by + 1, bw - 2, bh - 2, radius - 1, color, 110);
            let (nx, ny, nw, nh) = g.rect(89, 39, 8, 22);
            surface.fill_round_rect(nx, ny, nw, nh, (size / 24).max(1), color);
            // The charge, with a gap all round inside the outline.
            let inset = (size / 10).max(2);
            let (ix, iy, iw, ih) = (bx + inset, by + inset, bw - 2 * inset, bh - 2 * inset);
            let filled = (iw * percent.min(100) as i32 + 50) / 100;
            let fill = match () {
                _ if charging => CHARGING,
                _ if percent <= 10 => NEARLY_EMPTY,
                _ => color,
            };
            if filled > 0 {
                surface.fill_round_rect(ix, iy, filled.max(2), ih, (radius - inset / 2).max(1), fill);
            }
            if charging {
                // A bolt: white over the charge, else the outline's colour.
                let bolt = if percent >= 60 { GLYPH } else { color };
                g.polyline(surface, &[(54, 30), (38, 52), (54, 50), (40, 72)], 8, bolt);
            }
        }
        Symbol::Chip => {
            let (x0, y0, w, h) = g.rect(22, 22, 56, 56);
            surface.round_outline(x0, y0, w, h, (size / 12).max(1), color, 255);
            surface.round_outline(x0 + 1, y0 + 1, w - 2, h - 2, (size / 12).max(1), color, 140);
            let (x1, y1, w1, h1) = g.rect(38, 38, 24, 24);
            surface.fill_round_rect(x1, y1, w1, h1, (size / 24).max(1), color);
            for at in [36, 50, 64] {
                g.line(surface, (at, 6), (at, 20), 7, color);
                g.line(surface, (at, 80), (at, 94), 7, color);
                g.line(surface, (6, at), (20, at), 7, color);
                g.line(surface, (80, at), (94, at), 7, color);
            }
        }
        Symbol::Drive => {
            let (x, y, w, h) = g.rect(14, 30, 72, 44);
            surface.round_outline(x, y, w, h, (size / 8).max(1), color, 255);
            surface.round_outline(x + 1, y + 1, w - 2, h - 2, (size / 8).max(1), color, 140);
            g.circle(surface, 70, 52, 6, color);
            g.line(surface, (26, 52), (50, 52), 6, color);
        }
    }
}

