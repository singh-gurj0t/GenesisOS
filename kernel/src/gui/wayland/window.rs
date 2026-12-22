//! A Wayland program's window, as the desktop sees it: the picture the
//! program committed last (copied from its buffer then, so the program may
//! draw its next one at once), and what the user does to it, which the
//! Wayland server passes on.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use spin::Mutex;

use super::super::apps::{Action, App, Button};
use super::super::surface::{self, Surface};
use super::super::theme::palette;
use super::keymap;
use crate::{interrupts, keyboard};

/// What happened to a window, for the server to tell its program.
pub enum Happened {
    /// The user made it this big.
    Resized(usize, usize),
    /// The user clicked its close button.
    Close,
    /// The picture committed last is going on screen: the program may
    /// draw the next (its frame callbacks are done).
    Shown,
    /// It came to the front (and gets the keyboard), or stopped being there.
    Focus(bool),
    /// A key was pressed (and let go): its Linux key code, and the
    /// modifiers held (the keymap's bits).
    Key(u32, u32),
    /// The mouse, at a point in the window's picture.
    Motion(i32, i32),
    /// A button (Linux's number for it) went down (true) or up there.
    Button(i32, i32, u32, bool),
    /// The wheel turned: rows, positive down.
    Scroll(i32),
    /// The mouse left it.
    Left,
}

/// What the server and the desktop share about a window.
pub struct Window {
    inner: Mutex<Inner>,
    /// The process whose window it is (ended if it stops answering).
    pub pid: u32,
}

struct Inner {
    /// The picture, row after row, 0x00RRGGBB each, and its size.
    shown: Vec<u32>,
    size: (usize, usize),
    /// The picture before, kept to fill with the next.
    spare: Vec<u32>,
    /// A picture committed that the desktop hasn't shown yet.
    presented: bool,
    /// Closed by its program, or the program has gone.
    closed: bool,
    /// When the user asked it to close (in timer ticks), until it does.
    close_asked: Option<u64>,
    new_title: Option<String>,
    min_size: (usize, usize),
    happened: VecDeque<Happened>,
}

impl Window {
    pub fn new(pid: u32) -> Arc<Window> {
        let inner = Inner { shown: Vec::new(), size: (0, 0), spare: Vec::new(), presented: false, closed: false, close_asked: None, new_title: None, min_size: (1, 1), happened: VecDeque::new() };
        Arc::new(Window { inner: Mutex::new(inner), pid })
    }

    /// A new picture, `width` by `height`: `fill` puts it into the buffer
    /// given (already that big), while the desktop may go on showing the
    /// last.
    pub fn present(&self, width: usize, height: usize, fill: impl FnOnce(&mut [u32])) {
        let mut picture = core::mem::take(&mut self.inner.lock().spare);
        picture.resize(width * height, 0);
        fill(&mut picture);
        let mut inner = self.inner.lock();
        let last = core::mem::replace(&mut inner.shown, picture);
        (inner.spare, inner.size, inner.presented) = (last, (width, height), true);
    }

    pub fn set_title(&self, title: &str) {
        self.inner.lock().new_title = Some(title.chars().take(64).collect());
    }

    pub fn set_min_size(&self, width: usize, height: usize) {
        self.inner.lock().min_size = (width.max(1), height.max(1));
    }

    /// The program closed it (or has gone).
    pub fn close(&self) {
        self.inner.lock().closed = true;
    }

    /// What's happened to it since the server last asked.
    pub fn take_happened(&self) -> VecDeque<Happened> {
        core::mem::take(&mut self.inner.lock().happened)
    }

    fn tell(&self, happened: Happened) {
        {
            let mut inner = self.inner.lock();
            // For a moving mouse, only the latest matters.
            if let (Happened::Motion(..), Some(Happened::Motion(..))) = (&happened, inner.happened.back()) {
                inner.happened.pop_back();
            }
            if inner.happened.len() < 1024 {
                inner.happened.push_back(happened);
            }
        }
        super::wake();
    }
}

/// A Wayland window on the desktop.
pub struct WaylandWindow {
    pub window: Arc<Window>,
    /// The desktop's picture of it is new and empty (just resized).
    blank: bool,
}

impl WaylandWindow {
    pub fn new(window: Arc<Window>) -> WaylandWindow {
        WaylandWindow { window, blank: true }
    }
}

impl App for WaylandWindow {
    /// The picture its program committed last; where it's smaller than the
    /// window (being resized), the rest is plain.
    fn paint(&mut self, surface: &mut Surface) {
        let inner = self.window.inner.lock();
        let blank = core::mem::take(&mut self.blank);
        let (shown_width, shown_height) = inner.size;
        if shown_width == 0 {
            if blank {
                surface.fill(palette().layer);
            }
            return;
        }
        let (width, height) = (shown_width.min(surface.width), shown_height.min(surface.height));
        for y in 0..height {
            let row = &mut surface.row_mut(y)[..width];
            row.copy_from_slice(&inner.shown[y * shown_width..][..width]);
            surface::from_xrgb(row);
        }
        let (sw, sh) = (surface.width as i32, surface.height as i32);
        surface.fill_rect(width as i32, 0, sw - width as i32, sh, palette().layer);
        surface.fill_rect(0, height as i32, width as i32, sh - height as i32, palette().layer);
    }

    fn refresh(&mut self, _second: bool) -> bool {
        let presented = core::mem::take(&mut self.window.inner.lock().presented);
        if presented {
            self.window.tell(Happened::Shown);
        }
        presented
    }

    fn resized(&mut self, width: usize, height: usize) {
        self.blank = true;
        self.window.tell(Happened::Resized(width, height));
    }

    fn resizable(&self) -> bool {
        true
    }

    fn min_size(&self) -> (usize, usize) {
        self.window.inner.lock().min_size
    }

    fn closed(&self) -> bool {
        self.window.inner.lock().closed
    }

    fn title(&mut self) -> Option<String> {
        self.window.inner.lock().new_title.take()
    }

    fn is_program(&self) -> bool {
        true
    }

    /// The program decides when its window closes: it's told. Clicking
    /// again when it still hasn't 3 seconds later ends it: it's hung.
    fn close(&mut self) -> bool {
        let now = interrupts::ticks();
        let hung = {
            let mut inner = self.window.inner.lock();
            let hung = inner.close_asked.is_some_and(|at| now - at > 3 * interrupts::TIMER_HZ);
            inner.close_asked.get_or_insert(now);
            inner.closed |= hung;
            hung
        };
        if hung {
            crate::linux::kill_process(self.window.pid);
            return true;
        }
        self.window.tell(Happened::Close);
        false
    }

    fn focus_changed(&mut self, focused: bool) {
        self.window.tell(Happened::Focus(focused));
    }

    /// A key, as the key a Linux program knows it by, pressed with the
    /// modifiers held then (and Shift, if that's what made it).
    fn key(&mut self, key: u8) -> Action {
        if let Some((code, shifted)) = keyboard::linux_key(key) {
            let held = keyboard::key_modifiers();
            let mut modifiers = if shifted || held & keyboard::MOD_SHIFT != 0 { keymap::SHIFT } else { 0 };
            if held & keyboard::MOD_CTRL != 0 {
                modifiers |= keymap::CONTROL;
            }
            if held & keyboard::MOD_ALT != 0 {
                modifiers |= keymap::ALT;
            }
            self.window.tell(Happened::Key(code, modifiers));
        }
        Action::Nothing
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        self.window.tell(Happened::Button(x, y, super::BUTTON_LEFT, true));
        Action::Nothing
    }

    fn mouse_up(&mut self, x: i32, y: i32) -> Action {
        self.window.tell(Happened::Button(x, y, super::BUTTON_LEFT, false));
        Action::Nothing
    }

    fn other_button(&mut self, x: i32, y: i32, button: Button, pressed: bool) -> Action {
        let code = match button {
            Button::Right => super::BUTTON_RIGHT,
            Button::Middle => super::BUTTON_MIDDLE,
        };
        self.window.tell(Happened::Button(x, y, code, pressed));
        Action::Nothing
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> Action {
        self.window.tell(Happened::Motion(x, y));
        Action::Nothing
    }

    fn mouse_left(&mut self) {
        self.window.tell(Happened::Left);
    }

    fn scroll(&mut self, rows: i32) -> Action {
        self.window.tell(Happened::Scroll(rows));
        Action::Nothing
    }
}
