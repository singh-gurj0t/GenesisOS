//! Photos: shows pictures (PNG, JPEG, GIF, BMP, WebP and SVG files), fitted to
//! the window.
//!
//! The arrow keys (or the ← → buttons) go to the previous or next picture
//! in the folder. The mouse wheel, or + and -, zoom; 0 fits the picture to
//! the window again and 1 shows it at its real size. A picture bigger than
//! the window can be dragged around.
//!
//!   photos                 the first picture in the current folder
//!   photos painting.bmp    that picture

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis::gui::{ellipsize, fonts, keys};
use genesis::ui::{Rect, Style, Ui};
use genesis::{Color, Event, Window};

genesis::entry!(main);

const TOOLBAR: i32 = 52;
/// Zoom levels, in percent.
const ZOOMS: [u32; 12] = [5, 10, 25, 33, 50, 67, 100, 150, 200, 300, 400, 800];


const PREVIOUS: u32 = 1;
const NEXT: u32 = 2;
const FIT: u32 = 3;
const ACTUAL: u32 = 4;

/// A decoded picture: 0x00RRGGBB pixels, row after row.
struct Image {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
}

struct Photos {
    ui: Ui,
    /// The folder, and the pictures in it (sorted), and which one is shown.
    folder: String,
    pictures: Vec<String>,
    current: usize,
    image: Option<Image>,
    /// Why the picture couldn't be shown.
    problem: Option<String>,
    /// File size in bytes, for the toolbar.
    bytes: usize,
    /// Zoom in percent; `None` fits the picture to the window.
    zoom: Option<u32>,
    /// How far the picture has been dragged from the centre.
    pan: (i32, i32),
    /// Where a drag started: the mouse, and `pan` then.
    dragging: Option<((i32, i32), (i32, i32))>,
    /// The picture shrunk to fit: its size and pixels.
    shrunk: Option<(usize, usize, Vec<u32>)>,
}

fn main() {
    let argument = genesis::args().trim().to_string();
    let (folder, name) = match argument.rsplit_once('/') {
        Some(("", name)) => (String::from("/"), name.to_string()),
        Some((folder, name)) => (folder.to_string(), name.to_string()),
        None => (String::from("."), argument.clone()),
    };
    let window = match Window::new("Photos", 900, 640) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("photos: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(420, 300);
    window.take_files();
    let mut photos = Photos {
        ui: Ui::new(window),
        folder,
        pictures: Vec::new(),
        current: 0,
        image: None,
        problem: None,
        bytes: 0,
        zoom: None,
        pan: (0, 0),
        dragging: None,
        shrunk: None,
    };
    photos.find_pictures(&name);
    photos.load();
    photos.draw();
    loop {
        let event = photos.ui.next_event();
        match event {
            Event::Close => break,
            Event::Key(key) => photos.key(key.code),
            Event::Scroll(rows) => photos.zoom_by(-rows.signum()),
            Event::MouseDown { x, y } if y >= TOOLBAR => photos.dragging = Some(((x, y), photos.pan)),
            Event::MouseMove { x, y } => {
                if let Some(((from_x, from_y), (pan_x, pan_y))) = photos.dragging {
                    photos.pan = (pan_x + x - from_x, pan_y + y - from_y);
                }
            }
            Event::MouseUp { .. } => photos.dragging = None,
            Event::Resize { .. } => photos.shrunk = None,
            Event::Drop { .. } => {
                if let Some(path) = photos.ui.window().dropped() {
                    photos.show_dropped(&path);
                }
            }
            _ => {}
        }
        photos.draw();
    }
}

fn is_picture(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".bmp", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg"].iter().any(|extension| name.ends_with(extension))
}

impl Photos {
    /// Shows a picture dropped on the window, among the others in its
    /// folder.
    fn show_dropped(&mut self, path: &str) {
        let (folder, name) = match path.rsplit_once('/') {
            Some(("", name)) => ("/", name),
            Some((folder, name)) => (folder, name),
            None => (".", path),
        };
        if !is_picture(name) {
            self.problem = Some(format!("Photos shows pictures; {name} isn't one."));
            (self.image, self.shrunk) = (None, None);
            return;
        }
        self.folder = folder.to_string();
        self.find_pictures(name);
        self.load();
    }

    /// Lists the pictures in the folder, and picks `name` (or the first).
    fn find_pictures(&mut self, name: &str) {
        let mut buffer = vec![0u8; 64 * 1024];
        if let Ok(entries) = genesis::list(&self.folder, &mut buffer) {
            self.pictures = entries.filter(|e| !e.is_dir && is_picture(e.name)).map(|e| e.name.to_string()).collect();
        }
        self.pictures.sort_by_key(|name| name.to_ascii_lowercase());
        if !name.is_empty() && !self.pictures.iter().any(|p| p.eq_ignore_ascii_case(name)) {
            self.pictures.push(name.to_string());
        }
        self.current = self.pictures.iter().position(|p| p.eq_ignore_ascii_case(name)).unwrap_or(0);
    }

    fn path(&self, name: &str) -> String {
        match self.folder.as_str() {
            "/" => format!("/{name}"),
            folder => format!("{folder}/{name}"),
        }
    }

    /// Opens the current picture.
    fn load(&mut self) {
        (self.image, self.problem, self.shrunk, self.zoom, self.pan) = (None, None, None, None, (0, 0));
        let Some(name) = self.pictures.get(self.current).cloned() else {
            self.ui.window().set_title("Photos");
            return;
        };
        self.ui.window().set_title(&format!("{name} – Photos"));
        match genesis::read_file(&self.path(&name)) {
            Ok(data) => {
                self.bytes = data.len();
                match genesis_image::decode_with(&data, &genesis::thread::parallel) {
                    Ok(image) => {
                        // See-through parts show over the backdrop.
                        let pixels = image.over(self.ui.palette().layer.mix(Color::BLACK, 90).pixel());
                        self.image = Some(Image { width: image.width, height: image.height, pixels });
                    }
                    Err(problem) => self.problem = Some(format!("Can't show {name}: {problem}.")),
                }
            }
            Err(problem) => self.problem = Some(format!("Can't open {name}: {problem}.")),
        }
    }

    fn go(&mut self, step: isize) {
        let count = self.pictures.len();
        if count > 1 {
            self.current = (self.current as isize + step).rem_euclid(count as isize) as usize;
            self.load();
        }
    }

    fn key(&mut self, code: u8) {
        match code {
            keys::LEFT | keys::UP | keys::PAGE_UP => self.go(-1),
            keys::RIGHT | keys::DOWN | keys::PAGE_DOWN | b' ' => self.go(1),
            b'+' | b'=' => self.zoom_by(1),
            b'-' | b'_' => self.zoom_by(-1),
            b'0' => (self.zoom, self.pan) = (None, (0, 0)),
            b'1' => self.zoom = Some(100),
            _ => {}
        }
    }

    /// Where the picture goes: everything below the toolbar.
    fn area(&self) -> Rect {
        Rect::new(0, TOOLBAR, self.ui.width(), self.ui.height() - TOOLBAR)
    }

    /// The zoom in effect, in percent (fitting: whatever fits, up to 100).
    fn percent(&self) -> u32 {
        if let Some(zoom) = self.zoom {
            return zoom;
        }
        let Some(image) = &self.image else { return 100 };
        let area = self.area();
        let fit_w = (area.w - 32).max(1) as usize * 100 / image.width;
        let fit_h = (area.h - 32).max(1) as usize * 100 / image.height;
        (fit_w.min(fit_h).clamp(1, 100)) as u32
    }

    /// One zoom level in (`steps` > 0) or out.
    fn zoom_by(&mut self, steps: i32) {
        if self.image.is_none() || steps == 0 {
            return;
        }
        let now = self.percent();
        let next = if steps > 0 { ZOOMS.iter().find(|&&z| z > now) } else { ZOOMS.iter().rev().find(|&&z| z < now) };
        if let Some(&zoom) = next {
            self.zoom = Some(zoom);
            self.shrunk = None;
        }
    }

    fn draw(&mut self) {
        let p = self.ui.palette();
        let backdrop = p.layer.mix(Color::BLACK, 90);
        self.ui.clear(backdrop);
        let area = self.area();
        self.draw_picture(area);

        // The toolbar.
        let width = self.ui.width();
        self.ui.window().fill_rect(0, 0, width, TOOLBAR, p.chrome);
        self.ui.window().fill_rect(0, TOOLBAR - 1, width, 1, p.stroke);
        let count = self.pictures.len();
        self.ui.set_enabled(count > 1);
        if self.ui.button(PREVIOUS, Rect::new(12, 10, 36, 32), "←", Style::Normal) {
            self.go(-1);
        }
        if self.ui.button(NEXT, Rect::new(52, 10, 36, 32), "→", Style::Normal) {
            self.go(1);
        }
        self.ui.set_enabled(self.image.is_some());
        let right = width - 12;
        if self.ui.button(ACTUAL, Rect::new(right - 64, 10, 64, 32), "100%", Style::Normal) {
            self.zoom = Some(100);
        }
        if self.ui.button(FIT, Rect::new(right - 64 - 6 - 56, 10, 56, 32), "Fit", Style::Normal) {
            (self.zoom, self.pan) = (None, (0, 0));
        }
        self.ui.set_enabled(true);
        let zoom = format!("{}%", self.percent());
        let zoom_x = right - 64 - 6 - 56 - 14 - fonts::UI.width(&zoom) as i32;
        if self.image.is_some() {
            self.ui.label(zoom_x, fonts::UI.centered_top(10, 32), &zoom, p.text_secondary);
        }
        let name = self.pictures.get(self.current).map_or("No picture", String::as_str);
        let name = ellipsize(&fonts::BODY_STRONG, name, (zoom_x - 120).max(40) as usize);
        self.ui.text(104, 8, &name, &fonts::BODY_STRONG, p.text);
        let details = match &self.image {
            Some(image) => format!("{} × {} · {}{}", image.width, image.height, size_text(self.bytes), position(self.current, count)),
            None => String::new(),
        };
        self.ui.text(104, 28, &details, &fonts::CAPTION, p.text_secondary);
        self.ui.present();
    }

    fn draw_picture(&mut self, area: Rect) {
        let p = self.ui.palette();
        let message = match (&self.image, &self.problem) {
            (_, Some(problem)) => Some(problem.clone()),
            (None, None) => Some(String::from("No pictures here. Open a picture (PNG, JPEG, GIF, BMP, WebP or SVG) from Files.")),
            _ => None,
        };
        if let Some(message) = message {
            let x = area.x + (area.w - fonts::BODY.width(&message) as i32) / 2;
            self.ui.text(x, area.y + area.h / 2 - 10, &message, &fonts::BODY, p.text_secondary);
            return;
        }
        let percent = self.percent() as usize;
        let Some(image) = &self.image else { return };
        let (shown_w, shown_h) = ((image.width * percent / 100).max(1), (image.height * percent / 100).max(1));
        // Dragging can't take the picture further than its edges.
        let slack_x = (shown_w as i32 - area.w).max(0) / 2;
        let slack_y = (shown_h as i32 - area.h).max(0) / 2;
        self.pan = (self.pan.0.clamp(-slack_x, slack_x), self.pan.1.clamp(-slack_y, slack_y));
        let left = area.x + (area.w - shown_w as i32) / 2 + self.pan.0;
        let top = area.y + (area.h - shown_h as i32) / 2 + self.pan.1;

        // Shrinking averages the pixels each shown pixel covers, once;
        // enlarging repeats them as it draws.
        if percent < 100 && self.shrunk.as_ref().is_none_or(|(w, h, _)| (*w, *h) != (shown_w, shown_h)) {
            self.shrunk = Some((shown_w, shown_h, shrink(image, shown_w, shown_h)));
        }
        let (stride, height) = (self.ui.width() as usize, self.ui.height());
        let clip_top = top.max(area.y);
        let clip_bottom = (top + shown_h as i32).min(area.y + area.h).min(height);
        let clip_left = left.max(0);
        let clip_right = (left + shown_w as i32).min(stride as i32);
        if clip_left >= clip_right || clip_top >= clip_bottom {
            return;
        }
        // A thin frame around the picture.
        let frame = p.stroke;
        let window = self.ui.window();
        window.fill_rect(left - 1, top - 1, shown_w as i32 + 2, shown_h as i32 + 2, frame);
        let shrunk = self.shrunk.as_ref().filter(|_| percent < 100);
        let pixels = window.pixels();
        for y in clip_top..clip_bottom {
            let sy = (y - top) as usize;
            let row = &mut pixels[y as usize * stride..][clip_left as usize..clip_right as usize];
            match shrunk {
                Some((w, _, small)) => {
                    let from = sy * w + (clip_left - left) as usize;
                    row.copy_from_slice(&small[from..from + row.len()]);
                }
                None => {
                    let source_row = &image.pixels[(sy * image.height / shown_h).min(image.height - 1) * image.width..];
                    for (i, pixel) in row.iter_mut().enumerate() {
                        let sx = (clip_left - left) as usize + i;
                        *pixel = source_row[(sx * image.width / shown_w).min(image.width - 1)];
                    }
                }
            }
        }
    }
}

/// "  ·  3 of 7", when there's more than one picture.
fn position(current: usize, count: usize) -> String {
    if count > 1 { format!(" · {} of {count}", current + 1) } else { String::new() }
}

fn size_text(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{} KB", bytes.div_ceil(1024)),
        _ => format!("{}.{} MB", bytes / 1_048_576, bytes * 10 / 1_048_576 % 10),
    }
}

/// The picture shrunk to `width` by `height`, each pixel the average of
/// those it covers.
fn shrink(image: &Image, width: usize, height: usize) -> Vec<u32> {
    let mut out = vec![0u32; width * height];
    for y in 0..height {
        let (y0, y1) = (y * image.height / height, ((y + 1) * image.height / height).max(y * image.height / height + 1));
        for x in 0..width {
            let (x0, x1) = (x * image.width / width, ((x + 1) * image.width / width).max(x * image.width / width + 1));
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for sy in y0..y1.min(image.height) {
                for &pixel in &image.pixels[sy * image.width + x0..sy * image.width + x1.min(image.width)] {
                    r += pixel >> 16 & 0xFF;
                    g += pixel >> 8 & 0xFF;
                    b += pixel & 0xFF;
                }
            }
            let count = ((y1.min(image.height) - y0) * (x1.min(image.width) - x0)).max(1) as u32;
            out[y * width + x] = (r / count) << 16 | (g / count) << 8 | b / count;
        }
    }
    out
}
