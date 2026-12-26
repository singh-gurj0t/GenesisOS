//! Windows on the desktop. A program draws into its window's pixels, then
//! calls `present` to show the result; mouse and keyboard events arrive
//! through `next_event` (which waits) or `poll_event` (which doesn't).
//!
//! ```ignore
//! let mut window = Window::new("Hello", 320, 200)?;
//! window.clear(Color(24, 28, 42));
//! window.draw_text(16, 16, "Hello, desktop!", Color::WHITE);
//! window.present();
//! while window.next_event() != Event::Close {}
//! ```

pub use genesis_fonts as fonts;
use genesis_fonts::Face;

use crate::{Error, FAILED, Result, call, check, syscall, syscall5};

/// A colour, as red, green and blue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    pub const BLACK: Color = Color(0, 0, 0);
    pub const WHITE: Color = Color(255, 255, 255);

    /// Blends toward `other`; `amount` 0 keeps `self`, 255 gives `other`.
    pub fn mix(self, other: Color, amount: u8) -> Color {
        let mix = |a: u8, b: u8| ((a as u16 * (255 - amount as u16) + b as u16 * amount as u16) / 255) as u8;
        Color(mix(self.0, other.0), mix(self.1, other.1), mix(self.2, other.2))
    }

    /// The colour as a pixel: 0x00RRGGBB.
    pub fn pixel(self) -> u32 {
        (self.0 as u32) << 16 | (self.1 as u32) << 8 | self.2 as u32
    }

    pub fn from_pixel(pixel: u32) -> Color {
        Color((pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8)
    }
}

/// Keys that aren't characters, as `Event::Key` reports them.
pub mod keys {
    pub const BACKSPACE: u8 = 0x08;
    pub const UP: u8 = 0x80;
    pub const DOWN: u8 = 0x81;
    pub const LEFT: u8 = 0x82;
    pub const RIGHT: u8 = 0x83;
    pub const PAGE_UP: u8 = 0x84;
    pub const PAGE_DOWN: u8 = 0x85;
    pub const HOME: u8 = 0x86;
    pub const END: u8 = 0x87;
    pub const DELETE: u8 = 0x88;
    pub const ESCAPE: u8 = 0x1B;
    pub const TAB: u8 = b'\t';
    pub const ENTER: u8 = b'\n';
}

/// Some keys' `Key::scancode`s (Linux's key codes): which key it is,
/// whatever it types.
pub mod scancodes {
    pub const ESCAPE: u16 = 1;
    pub const TAB: u16 = 15;
    pub const W: u16 = 17;
    pub const ENTER: u16 = 28;
    pub const LEFT_CTRL: u16 = 29;
    pub const A: u16 = 30;
    pub const S: u16 = 31;
    pub const D: u16 = 32;
    pub const LEFT_SHIFT: u16 = 42;
    pub const RIGHT_SHIFT: u16 = 54;
    pub const LEFT_ALT: u16 = 56;
    pub const SPACE: u16 = 57;
    pub const RIGHT_CTRL: u16 = 97;
    pub const RIGHT_ALT: u16 = 100;
    pub const UP: u16 = 103;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const DOWN: u16 = 108;
}

/// A key press, with the modifier keys held at the time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    /// The character typed, or one of `keys`. With Ctrl held, letters
    /// arrive as control codes (Ctrl+A is 1); `ctrl_letter` undoes that.
    /// 0 for a key that types nothing (Shift, F5), which only a window
    /// that follows keys hears of (`Window::track_keys`).
    pub code: u8,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// Which key it is, whatever it types: Linux's number for it (see
    /// `scancodes`), the same going down and coming up.
    pub scancode: u16,
    /// The key is held, and this is Genesis repeating it.
    pub repeat: bool,
}

impl Key {
    /// For Ctrl+letter, the letter (lowercase).
    pub fn ctrl_letter(self) -> Option<u8> {
        if !self.ctrl {
            return None;
        }
        match self.code {
            // Backspace, Tab and Enter have codes of their own in that range.
            8 | 9 | 10 | 13 => None,
            1..=26 => Some(b'a' + self.code - 1),
            c if c.is_ascii_alphabetic() => Some(c.to_ascii_lowercase()),
            _ => None,
        }
    }

    /// A character to insert as text, if the key is one.
    pub fn character(self) -> Option<char> {
        (!self.ctrl && (b' '..=b'~').contains(&self.code)).then_some(self.code as char)
    }
}

/// The modifier keys held at a click.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// The modifier keys at the last `MouseDown` (bits as for keys).
static CLICK_MODIFIERS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The modifier keys that were held for the last `MouseDown`: Ctrl+click
/// opens a link in a new tab, say.
pub fn click_modifiers() -> Modifiers {
    let bits = CLICK_MODIFIERS.load(core::sync::atomic::Ordering::Relaxed);
    Modifiers { shift: bits & 1 != 0, ctrl: bits & 2 != 0, alt: bits & 4 != 0 }
}

/// Something that happened to a window. Positions are in the window's
/// pixels, and can be outside it while the mouse button is held.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// The left mouse button went down over the window.
    MouseDown { x: i32, y: i32 },
    /// The mouse moved over the window, or anywhere while the button is
    /// held after a `MouseDown`.
    MouseMove { x: i32, y: i32 },
    /// The button came back up after a `MouseDown`.
    MouseUp { x: i32, y: i32 },
    /// A key was pressed while the window was in front (or, held, it
    /// repeats).
    Key(Key),
    /// A key came up: only for a window that follows keys
    /// (`Window::track_keys`). `code` is what it typed going down.
    KeyUp(Key),
    /// The mouse wheel turned: positive rows scroll down.
    Scroll(i32),
    /// The user clicked the close button. Unless the program asked to
    /// decide (`guard_close`), the window is already gone from the screen.
    Close,
    /// The user's settings changed: the colours, say (see `settings`).
    SettingsChanged,
    /// The user resized the window (see `Window::set_resizable`). The
    /// window's pixels already have the new size, and hold nothing yet:
    /// draw everything and `present`.
    Resize { width: usize, height: usize },
    /// A file was dropped on the window at (x, y) (see
    /// `Window::take_files`): `Window::dropped` says which.
    Drop { x: i32, y: i32 },
    /// A character typed in a layout like Hindi's or Punjabi's (Win+Space
    /// switches): insert it as it is. Keys typing English letters come as
    /// `Key`.
    Text(char),
}

/// An event as the kernel hands it over; it must match kernel/src/gui/client.rs.
#[repr(C)]
#[derive(Default)]
struct RawEvent {
    kind: u32,
    key: u32,
    x: i32,
    y: i32,
}

impl RawEvent {
    fn decode(&self) -> Option<Event> {
        let (x, y) = (self.x, self.y);
        Some(match self.kind {
            1 => {
                CLICK_MODIFIERS.store(self.key, core::sync::atomic::Ordering::Relaxed);
                Event::MouseDown { x, y }
            }
            2 => Event::MouseUp { x, y },
            3 => Event::MouseMove { x, y },
            4 | 11 => {
                let key = Key {
                    code: self.key as u8,
                    shift: x & 1 != 0,
                    ctrl: x & 2 != 0,
                    alt: x & 4 != 0,
                    scancode: y as u16,
                    repeat: y & 1 << 16 != 0,
                };
                if self.kind == 4 { Event::Key(key) } else { Event::KeyUp(key) }
            }
            5 => Event::Scroll(y),
            6 => Event::Close,
            7 => Event::SettingsChanged,
            8 => Event::Resize { width: x.max(1) as usize, height: y.max(1) as usize },
            9 => Event::Drop { x, y },
            10 => Event::Text(char::from_u32(self.key)?),
            _ => return None,
        })
    }
}

/// How wide `text` is in `draw_text`'s font, in pixels.
pub fn text_width(text: &str) -> usize {
    fonts::UI.width(text)
}

/// `text`, cut short with "…" if it's wider than `max_width` in `face`.
pub fn ellipsize(face: &Face, text: &str, max_width: usize) -> alloc::string::String {
    let mut cut = alloc::string::String::from(text);
    if face.width(text) <= max_width {
        return cut;
    }
    while !cut.is_empty() && face.width(&cut) + face.width("…") > max_width {
        cut.pop();
    }
    cut.push('…');
    cut
}

/// A window on the desktop, closed when dropped.
pub struct Window {
    handle: u64,
    pixels: *mut u32,
    width: usize,
    height: usize,
    /// Drawing only touches pixels inside this: left, top, right, bottom.
    clip: (i32, i32, i32, i32),
}

impl Window {
    /// Opens a window whose picture is `width` by `height` pixels (up to
    /// 2048 each way), filled with black until the first `present`.
    pub fn new(title: &str, width: usize, height: usize) -> Result<Window> {
        let mut pixels = 0u64;
        let handle = check(unsafe {
            syscall5(
                call::WINDOW_CREATE,
                title.as_ptr() as u64,
                title.len() as u64,
                width as u64,
                height as u64,
                &raw mut pixels as u64,
            )
        })?;
        if pixels == 0 {
            return Err(Error::new("the kernel gave the window no pixels"));
        }
        Ok(Window { handle, pixels: pixels as *mut u32, width, height, clip: (0, 0, width as i32, height as i32) })
    }

    /// Changes the title on the window's title bar, the menu bar and the dock.
    pub fn set_title(&self, title: &str) {
        unsafe { syscall(call::WINDOW_SET_TITLE, self.handle, title.as_ptr() as u64, title.len() as u64, 0) };
    }

    /// When on, the close button doesn't close the window: it only sends
    /// `Event::Close`, and the program closes the window itself (with
    /// `close`, or by ending) once it's ready, after asking whether to save,
    /// say.
    pub fn guard_close(&self, on: bool) {
        unsafe { syscall(call::WINDOW_GUARD_CLOSE, self.handle, on as u64, 0, 0) };
    }

    /// Lets the user resize the window, down to `min_width` by
    /// `min_height`. The program then gets `Event::Resize` whenever they do.
    pub fn set_resizable(&self, min_width: usize, min_height: usize) {
        let (min_width, min_height) = (min_width.max(1), min_height.max(1));
        unsafe { syscall(call::WINDOW_SET_RESIZABLE, self.handle, min_width as u64, min_height as u64, 0) };
    }

    /// Asks for files dropped on the window (dragged from Files or the
    /// desktop): each comes as `Event::Drop`, and `dropped` says which.
    pub fn take_files(&self) {
        unsafe { syscall(call::WINDOW_TAKE_FILES, self.handle, 0, 0, 0) };
    }

    /// Follows keys held, as games do: then `Event::KeyUp` says when a key
    /// comes up, and keys that type nothing (Shift, Ctrl, F5) come as
    /// `Event::Key` with `code` 0 too. A key held when the window loses the
    /// keyboard comes up then, for it.
    pub fn track_keys(&self) {
        unsafe { syscall(call::WINDOW_TRACK_KEYS, self.handle, 0, 0, 0) };
    }

    /// The path of the file dropped on the window, after `Event::Drop`
    /// (the first of those not read yet).
    pub fn dropped(&self) -> Option<alloc::string::String> {
        let length = unsafe { syscall(call::WINDOW_DROPPED, self.handle, 0, 0, 0) };
        if length == FAILED || length == 0 {
            return None;
        }
        let mut buffer = alloc::vec![0u8; length as usize];
        let copied = unsafe { syscall(call::WINDOW_DROPPED, self.handle, buffer.as_mut_ptr() as u64, length, 0) };
        (copied == length).then(|| alloc::string::String::from_utf8_lossy(&buffer).into_owned())
    }

    /// Closes the window.
    pub fn close(self) {}

    /// Keeps drawing inside the `w` by `h` rectangle at (x, y) until
    /// `reset_clip`.
    pub fn set_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let (width, height) = (self.width as i32, self.height as i32);
        self.clip = (x.clamp(0, width), y.clamp(0, height), (x + w).clamp(0, width), (y + h).clamp(0, height));
    }

    pub fn reset_clip(&mut self) {
        self.clip = (0, 0, self.width as i32, self.height as i32);
    }

    fn visible(&self, x: i32, y: i32) -> bool {
        let (left, top, right, bottom) = self.clip;
        (left..right).contains(&x) && (top..bottom).contains(&y)
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// The pixels, row after row, each 0x00RRGGBB (see `Color::pixel`).
    pub fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the kernel mapped this much memory for the window, and it
        // stays mapped until the program ends.
        unsafe { core::slice::from_raw_parts_mut(self.pixels, self.width * self.height) }
    }

    /// Shows what's been drawn so far.
    pub fn present(&self) {
        unsafe { syscall(call::WINDOW_PRESENT, self.handle, 0, 0, 0) };
    }

    /// Waits for the next event. Once the window is closed, returns
    /// `Event::Close` right away.
    pub fn next_event(&mut self) -> Event {
        loop {
            match self.event(true, 0) {
                Some(Some(event)) => return event,
                Some(None) => {} // a kind this library doesn't know
                None => return Event::Close,
            }
        }
    }

    /// The next event, if there is one already.
    pub fn poll_event(&mut self) -> Option<Event> {
        loop {
            match self.event(false, 0) {
                Some(Some(event)) => return Some(event),
                Some(None) => {}
                None => return None,
            }
        }
    }

    /// The next event, waiting for `milliseconds` at most for one: how a
    /// program with something to do then waits till it's time.
    pub fn wait_event(&mut self, milliseconds: u64) -> Option<Event> {
        self.event(true, milliseconds.max(1)).flatten()
    }

    /// `None` if there was no event; `Some(None)` for one we can't decode.
    /// Waits for `limit` milliseconds at most, if that isn't 0.
    fn event(&mut self, wait: bool, limit: u64) -> Option<Option<Event>> {
        let mut raw = RawEvent::default();
        let got = unsafe { syscall(call::WINDOW_EVENT, self.handle, &raw mut raw as u64, wait as u64, limit) };
        if got != 1 {
            return None;
        }
        let event = raw.decode();
        if let Some(Event::Resize { width, height }) = event {
            // The pixels change size before the program hears about it.
            let done = unsafe { syscall(call::WINDOW_RESIZE, self.handle, width as u64, height as u64, 0) };
            if done == FAILED {
                return Some(None); // out of memory: keep the old size
            }
            (self.width, self.height) = (width, height);
            self.reset_clip();
        }
        Some(event)
    }

    pub fn clear(&mut self, color: Color) {
        self.pixels().fill(color.pixel());
    }

    pub fn put_pixel(&mut self, x: i32, y: i32, color: Color) {
        if self.visible(x, y) {
            let width = self.width;
            self.pixels()[y as usize * width + x as usize] = color.pixel();
        }
    }

    pub fn pixel(&mut self, x: i32, y: i32) -> Option<Color> {
        if (0..self.width as i32).contains(&x) && (0..self.height as i32).contains(&y) {
            let width = self.width;
            return Some(Color::from_pixel(self.pixels()[y as usize * width + x as usize]));
        }
        None
    }

    /// Copies a `width` by `height` block of 0x00RRGGBB pixels (a picture)
    /// to (x, y): the part inside the window and the clip.
    pub fn draw_pixels(&mut self, x: i32, y: i32, width: usize, height: usize, pixels: &[u32]) {
        let (clip_left, clip_top, clip_right, clip_bottom) = self.clip;
        let (left, right) = (x.max(clip_left), x.saturating_add(width as i32).min(clip_right));
        let (top, bottom) = (y.max(clip_top), y.saturating_add(height as i32).min(clip_bottom));
        if left >= right || top >= bottom || pixels.len() < width * height {
            return;
        }
        let stride = self.width;
        let count = (right - left) as usize;
        let target = self.pixels();
        for row in top..bottom {
            let from = (row - y) as usize * width + (left - x) as usize;
            let to = row as usize * stride + left as usize;
            target[to..to + count].copy_from_slice(&pixels[from..from + count]);
        }
    }

    /// Fills the part of the `w` by `h` rectangle at (x, y) that's inside
    /// the window (and the clip).
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let (clip_left, clip_top, clip_right, clip_bottom) = self.clip;
        let (left, right) = (x.clamp(clip_left, clip_right) as usize, x.saturating_add(w).clamp(clip_left, clip_right) as usize);
        let (top, bottom) = (y.clamp(clip_top, clip_bottom) as usize, y.saturating_add(h).clamp(clip_top, clip_bottom) as usize);
        if left >= right {
            return;
        }
        let (width, pixel) = (self.width, color.pixel());
        let pixels = self.pixels();
        for row in top..bottom {
            pixels[row * width + left..row * width + right].fill(pixel);
        }
    }

    /// A one-pixel outline.
    pub fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        self.fill_rect(x, y, w, 1, color);
        self.fill_rect(x, y + h - 1, w, 1, color);
        self.fill_rect(x, y, 1, h, color);
        self.fill_rect(x + w - 1, y, 1, h, color);
    }

    /// A disc with smooth edges, centred on pixel (cx, cy).
    pub fn fill_circle(&mut self, cx: i32, cy: i32, radius: i32, color: Color) {
        // Distances are in 1/16ths of a pixel, from pixel centres.
        let r = radius * 16 + 8;
        for y in cy - radius - 1..=cy + radius + 1 {
            for x in cx - radius - 1..=cx + radius + 1 {
                let (dx, dy) = ((x - cx) as i64 * 16, (y - cy) as i64 * 16);
                let distance = ((dx * dx + dy * dy) as u64).isqrt() as i32 - r;
                let coverage = (8 - distance).clamp(0, 16);
                if coverage > 0 {
                    self.blend_pixel(x, y, color, (coverage * 255 / 16) as u8);
                }
            }
        }
    }

    /// Mixes `color` over a rectangle; `amount` 255 covers it completely.
    pub fn blend_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color, amount: u8) {
        for py in y..y + h {
            for px in x..x + w {
                self.blend_pixel(px, py, color, amount);
            }
        }
    }

    /// A rectangle with corners rounded by `radius`, its colour from
    /// `color` for each column (for gradients), with smooth corners.
    pub fn fill_round_rect_with(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: impl Fn(i32) -> Color) {
        let r = radius.min(w / 2).min(h / 2).max(0);
        for py in y..y + h {
            // Rows and columns within r of an edge are in a rounded corner.
            let dy = if py < y + r { y + r - py } else if py >= y + h - r { py - (y + h - r) + 1 } else { 0 };
            for px in x..x + w {
                let dx = if px < x + r { x + r - px } else if px >= x + w - r { px - (x + w - r) + 1 } else { 0 };
                let coverage = if dx == 0 || dy == 0 {
                    16
                } else {
                    // How far the pixel's centre is from the corner's circle,
                    // in 1/16ths of a pixel.
                    let (fx, fy) = (dx as i64 * 16 - 8, dy as i64 * 16 - 8);
                    let distance = ((fx * fx + fy * fy) as u64).isqrt() as i32 - r * 16;
                    (8 - distance).clamp(0, 16)
                };
                match coverage {
                    0 => {}
                    16 => self.put_pixel(px, py, color(px)),
                    _ => self.blend_pixel(px, py, color(px), (coverage * 255 / 16) as u8),
                }
            }
        }
    }

    /// A rectangle with corners rounded by `radius`, in one colour.
    pub fn fill_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: Color) {
        let r = radius.min(w / 2).min(h / 2).max(0);
        self.fill_rect(x, y + r, w, h - 2 * r, color);
        self.fill_rect(x + r, y, w - 2 * r, r, color);
        self.fill_rect(x + r, y + h - r, w - 2 * r, r, color);
        // Each corner is a quarter of a circle centred r pixels in.
        let centres = [(x + r, y + r, x, y), (x + w - r - 1, y + r, x + w - r, y), (x + r, y + h - r - 1, x, y + h - r), (x + w - r - 1, y + h - r - 1, x + w - r, y + h - r)];
        for (cx, cy, left, top) in centres {
            for py in top..top + r {
                for px in left..left + r {
                    let (dx, dy) = ((px - cx) as i64 * 16, (py - cy) as i64 * 16);
                    let distance = ((dx * dx + dy * dy) as u64).isqrt() as i32 - (r * 16 - 8);
                    let coverage = (8 - distance).clamp(0, 16);
                    if coverage > 0 {
                        self.blend_pixel(px, py, color, (coverage * 255 / 16) as u8);
                    }
                }
            }
        }
    }

    /// Mixes `color` over the pixel at (x, y) by `amount` (255 replaces it).
    pub fn blend_pixel(&mut self, x: i32, y: i32, color: Color, amount: u8) {
        if let Some(under) = self.pixel(x, y) {
            self.put_pixel(x, y, under.mix(color, amount));
        }
    }
    /// A line from (x0, y0) to (x1, y1) drawn with a round brush of
    /// `radius` (0 for a one-pixel line).
    pub fn draw_line(&mut self, (x0, y0): (i32, i32), (x1, y1): (i32, i32), radius: i32, color: Color) {
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (step_x, step_y) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let (mut x, mut y, mut error) = (x0, y0, dx + dy);
        loop {
            if radius == 0 {
                self.put_pixel(x, y, color);
            } else {
                self.fill_circle(x, y, radius, color);
            }
            if x == x1 && y == y1 {
                break;
            }
            let twice = 2 * error;
            if twice >= dy {
                error += dy;
                x += step_x;
            }
            if twice <= dx {
                error += dx;
                y += step_y;
            }
        }
    }

    /// Draws `text` in Noto Sans, 14 pixels, with its line's top-left
    /// corner at (x, y), and returns the x just past it.
    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, color: Color) -> i32 {
        self.draw_text_in(x, y, text, &fonts::UI, color)
    }

    /// Draws `text` in another size or weight, such as `fonts::BODY_STRONG`.
    pub fn draw_text_in(&mut self, x: i32, y: i32, text: &str, face: &Face, color: Color) -> i32 {
        let baseline = y + face.ascent as i32;
        x + face.layout(text, |offset, glyph, _| {
            let (left, top) = (x + offset + glyph.left as i32, baseline - glyph.top as i32);
            let width = (glyph.width as usize).max(1);
            for (row, coverage) in face.bitmap(glyph).chunks(width).enumerate() {
                for (column, &amount) in coverage.iter().enumerate() {
                    if amount > 0 {
                        self.blend_pixel(left + column as i32, top + row as i32, color, amount);
                    }
                }
            }
        })
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe { syscall(call::WINDOW_CLOSE, self.handle, 0, 0, 0) };
    }
}
