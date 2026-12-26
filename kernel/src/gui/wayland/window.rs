//! A Wayland program's window, as the desktop sees it: the picture the
//! program committed last (copied from its buffer then, so the program may
//! draw its next one at once), and what the user does to it, which the
//! Wayland server passes on.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::super::apps::{Action, App, Button, Placed, Request, edge};
use super::super::desktop;
use super::super::surface::{self, Surface};
use super::super::theme::palette;
use crate::{interrupts, keyboard};

/// xdg_toplevel's states, as bits (1 shifted by the state's number).
pub mod state {
    pub const MAXIMIZED: u32 = 1 << 1;
    pub const RESIZING: u32 = 1 << 3;
    pub const ACTIVATED: u32 = 1 << 4;
    pub const TILED_LEFT: u32 = 1 << 5;
    pub const TILED_RIGHT: u32 = 1 << 6;
    pub const TILED_TOP: u32 = 1 << 7;
    pub const TILED_BOTTOM: u32 = 1 << 8;
}

/// What happened to a window, for the server to tell its program.
pub enum Happened {
    /// It's this big now, and in these states (`state`'s bits): a configure.
    Configure(usize, usize, u32),
    /// The user clicked its close button.
    Close,
    /// The picture committed last is going on screen: the program may
    /// draw the next (its frame callbacks are done).
    Shown,
    /// It came to the front (and gets the keyboard), or stopped being there.
    Focus(bool),
    /// A key went down (true) or came up: its Linux key code, the
    /// modifier keys held after (Genesis's bits: `keyboard::MOD_SHIFT`...),
    /// and when (in milliseconds).
    Key(u32, bool, u32, u32),
    /// The modifier keys held changed, by a key the window wasn't told of.
    Modifiers(u32),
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
    /// A picture committed that the desktop hasn't shown yet, and whether
    /// its program had heard the last size it was given when it drew it.
    presented: bool,
    current: bool,
    /// It's shown a picture (said once, on the serial port).
    seen: bool,
    /// Closed by its program, or the program has gone.
    closed: bool,
    /// When the user asked it to close (in timer ticks), until it does.
    close_asked: Option<u64>,
    new_title: Option<String>,
    min_size: (usize, usize),
    /// The biggest it may be (0 for no limit).
    max_size: (usize, usize),
    /// Genesis draws its title bar: its program asked (xdg-decoration, or
    /// KDE's server-decoration). Otherwise the program draws its own.
    decorated: bool,
    happened: VecDeque<Happened>,
    /// What its program asked of the desktop, not yet taken.
    requests: VecDeque<Request>,
}

impl Window {
    pub fn new(pid: u32) -> Arc<Window> {
        let inner = Inner {
            shown: Vec::new(),
            size: (0, 0),
            spare: Vec::new(),
            presented: false,
            current: true,
            seen: false,
            closed: false,
            close_asked: None,
            new_title: None,
            min_size: (1, 1),
            max_size: (0, 0),
            decorated: false,
            happened: VecDeque::new(),
            requests: VecDeque::new(),
        };
        Arc::new(Window { inner: Mutex::new(inner), pid })
    }

    /// A new picture, `width` by `height`: `fill` puts it into the buffer
    /// given (already that big), while the desktop may go on showing the
    /// last. `current`: drawn after its program heard the last size it
    /// was given.
    pub fn present(&self, width: usize, height: usize, current: bool, fill: impl FnOnce(&mut [u32])) {
        let mut picture = core::mem::take(&mut self.inner.lock().spare);
        picture.resize(width * height, 0);
        fill(&mut picture);
        let mut inner = self.inner.lock();
        let first = !core::mem::replace(&mut inner.seen, true);
        let last = core::mem::replace(&mut inner.shown, picture);
        (inner.spare, inner.size, inner.presented, inner.current) = (last, (width, height), true, current);
        drop(inner);
        desktop::look();
        // (When a program's window first shows: how long programs take to
        // start is timed by it, see docs/testing.md.)
        if first {
            crate::serial::write_fmt(format_args!("wayland: shown {} {width}x{height}\n", self.pid));
        }
    }

    pub fn set_title(&self, title: &str) {
        self.inner.lock().new_title = Some(title.chars().take(64).collect());
        desktop::look();
    }

    pub fn set_min_size(&self, width: usize, height: usize) {
        self.inner.lock().min_size = (width.max(1), height.max(1));
    }

    pub fn set_max_size(&self, width: usize, height: usize) {
        self.inner.lock().max_size = (width, height);
    }

    pub fn set_decorated(&self, decorated: bool) {
        self.inner.lock().decorated = decorated;
        desktop::stir();
    }

    /// Its program asks the desktop for something.
    pub fn request(&self, request: Request) {
        let mut inner = self.inner.lock();
        if inner.requests.len() < 64 {
            inner.requests.push_back(request);
        }
        drop(inner);
        desktop::stir();
    }

    /// The program closed it (or has gone).
    pub fn close(&self) {
        self.inner.lock().closed = true;
        desktop::stir();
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
    /// The size it was last given (or, drawing its own title bar, took),
    /// and where the desktop has it.
    size: (usize, usize),
    placed: Placed,
}

impl WaylandWindow {
    pub fn new(window: Arc<Window>) -> WaylandWindow {
        let size = window.inner.lock().size;
        WaylandWindow { window, blank: true, size, placed: Placed::default() }
    }

    /// Its states, for a configure.
    fn states(&self) -> u32 {
        let mut states = state::ACTIVATED;
        if self.placed.maximized {
            states |= state::MAXIMIZED;
        }
        let tiled = [(edge::LEFT, state::TILED_LEFT), (edge::RIGHT, state::TILED_RIGHT), (edge::TOP, state::TILED_TOP), (edge::BOTTOM, state::TILED_BOTTOM)];
        for (edge, bit) in tiled {
            if self.placed.tiled & edge != 0 {
                states |= bit;
            }
        }
        // A program with its own title bar may only take a size it's given
        // while maximized, snapped or being resized (Wine's windows do): a
        // size the desktop picked is given as a resize, which ends once
        // it's been heard (see the server's `ack_configure`).
        if self.frameless() && !self.placed.maximized && self.placed.tiled == 0 {
            states |= state::RESIZING;
        }
        states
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
        let (presented, current, size) = {
            let mut inner = self.window.inner.lock();
            (core::mem::take(&mut inner.presented), inner.current, inner.size)
        };
        if presented {
            self.window.tell(Happened::Shown);
            // A program with its own title bar picks its size (Wine's
            // windows go back to theirs when un-maximized): once it's heard
            // the last size it was given, the window takes the one it drew.
            if current && size != self.size && size.0 > 0 && self.frameless() {
                self.size = size;
                self.window.request(Request::Size(size.0, size.1));
            }
        }
        presented
    }

    fn resized(&mut self, width: usize, height: usize) {
        self.blank = true;
        self.size = (width, height);
        self.window.tell(Happened::Configure(width, height, self.states()));
    }

    fn placed(&mut self, placed: Placed) {
        self.placed = placed;
    }

    /// Back from the dock: its program hears so (Wine's windows restore
    /// themselves then).
    fn restored(&mut self) {
        self.window.tell(Happened::Configure(self.size.0, self.size.1, self.states()));
    }

    fn resizable(&self) -> bool {
        true
    }

    fn min_size(&self) -> (usize, usize) {
        self.window.inner.lock().min_size
    }

    fn max_size(&self) -> (usize, usize) {
        self.window.inner.lock().max_size
    }

    fn frameless(&self) -> bool {
        !self.window.inner.lock().decorated
    }

    fn requests(&mut self) -> Vec<Request> {
        core::mem::take(&mut self.window.inner.lock().requests).into()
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

    /// Keys going down and coming up, by the key a Linux program knows
    /// each by. (Genesis's repeating isn't passed on: the program repeats
    /// keys itself, as wl_keyboard's repeat_info says.)
    fn stroke(&mut self, stroke: keyboard::Stroke) {
        let pressed = match stroke.change {
            keyboard::Change::Press => true,
            keyboard::Change::Release => false,
            keyboard::Change::Repeat => return,
        };
        self.window.tell(Happened::Key(stroke.code as u32, pressed, stroke.modifiers, stroke.time));
    }

    fn modifiers(&mut self, modifiers: u32) {
        self.window.tell(Happened::Modifiers(modifiers));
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
