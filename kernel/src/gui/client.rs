//! Windows that belong to programs. A program draws into pixel memory it
//! shares with the desktop, then "presents" it; the desktop copies that
//! picture into the window, and passes the program the mouse and keyboard
//! events meant for it.
//!
//! The pixels are frames mapped into the program's memory. The desktop
//! reads them through the direct map, so the kernel's own page tables never
//! change (and no other core can be left with stale translations).
//!
//! The desktop never reads the shared pixels while the program might be
//! drawing: when the program presents, the picture is copied there and
//! then (the program is busy presenting, so it isn't drawing), and the
//! desktop shows that copy. Reading the shared pixels at any other moment
//! could catch a picture half drawn, just cleared say, which flickers.
//!
//! A program can let the user resize its window. When the user does, the
//! program is told the new size; its library asks the kernel to grow or
//! shrink the pixels to match, and the program draws itself anew. Until it
//! presents that new picture, the desktop shows the old one.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::apps::{Action, App, NewWindow};
use super::desktop;
use super::icons::Icon;
use super::surface::{self, Surface};
use super::theme::palette;
use crate::memory::{self, PAGE_SIZE};
use crate::process::Process;
use crate::scheduler::{self, ThreadId};
use crate::{interrupts, keyboard};

// Event kinds; they must match user/src/gui.rs.
const MOUSE_DOWN: u32 = 1;
const MOUSE_UP: u32 = 2;
const MOUSE_MOVE: u32 = 3;
const KEY: u32 = 4;
const SCROLL: u32 = 5;
const CLOSE: u32 = 6;
const SETTINGS_CHANGED: u32 = 7;
/// The user resized the window: `x` and `y` hold its new width and height.
const RESIZE: u32 = 8;
/// A file was dropped on the window at (`x`, `y`); its path is read with
/// `take_dropped`.
const DROP: u32 = 9;
/// A character typed in a layout like Hindi's: `key` holds it.
const TEXT: u32 = 10;
/// A key came up (for a program that follows keys: `track_keys`): `key`
/// holds what it typed going down (0 if nothing), `x` the modifier keys
/// held, `y` which key it is (its Linux key code).
const KEY_UP: u32 = 11;
/// In a KEY event's `y`, beside the key's Linux code: it's held, and this
/// is Genesis repeating it.
const REPEATED: i32 = 1 << 16;
/// Dropped files' paths waiting for a program that isn't reading them.
const MAX_DROPPED: usize = 16;

/// Something that happened to a window, as the program receives it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Event {
    pub kind: u32,
    /// The key, for KEY events.
    pub key: u32,
    /// Where the mouse is, in the window's pixels; for SCROLL, `y` holds
    /// the rows to scroll (positive is down). For KEY, `x` holds the
    /// modifier keys held (see `keyboard::modifiers`) and `y` which key it
    /// is (its Linux key code), and `REPEATED` if it's held.
    pub x: i32,
    pub y: i32,
}

impl Event {
    fn new(kind: u32, key: u32, x: i32, y: i32) -> Event {
        Event { kind, key, x, y }
    }
}

const MAX_SIDE: u64 = 2048;
const MAX_TITLE: usize = 64;
/// Events waiting for a program that has stopped reading them: the oldest
/// go first.
const MAX_EVENTS: usize = 256;
const PIXELS_PER_PAGE: usize = PAGE_SIZE as usize / 4;

pub struct AppWindow {
    title: String,
    /// The thread of the program it belongs to, to end it if it hangs.
    owner: ThreadId,
    /// The name of the program it belongs to.
    program: String,
    buffer: Mutex<Buffer>,
    state: Mutex<State>,
}

/// A window's pixels.
struct Buffer {
    width: usize,
    height: usize,
    /// The pixels, row after row, 0x00RRGGBB each, a page per frame.
    frames: Vec<u64>,
    /// The picture fits the size: false from a resize until the program
    /// presents what it drew at the new size.
    fresh: bool,
    /// The picture the program presented last, copied as it did, and its
    /// size: what the desktop shows.
    shown: Vec<u32>,
    shown_size: (usize, usize),
}

/// How many pages a `width` by `height` window's pixels take, if that's a
/// size a window may be.
pub fn pages_for(width: u64, height: u64) -> Result<usize, &'static str> {
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err("a window must be 1 to 2048 pixels each way");
    }
    Ok(((width * height) as usize).div_ceil(PIXELS_PER_PAGE))
}

#[derive(Default)]
struct State {
    events: VecDeque<Event>,
    /// The program's thread, while it waits for an event.
    waiter: Option<ThreadId>,
    /// The program has a new picture the desktop hasn't copied yet.
    presented: bool,
    /// Closed by the program or the user, or the program ended.
    closed: bool,
    /// The program asked to decide for itself when the window closes: the
    /// close button only tells it.
    guard_close: bool,
    /// The smallest size the user may resize the window to, if the program
    /// lets them resize it at all.
    min_size: Option<(usize, usize)>,
    /// A title the program set that the desktop hasn't shown yet.
    new_title: Option<String>,
    /// When the user clicked the close button of a guarded window (in timer
    /// ticks), until the program picks up the request: one that hasn't
    /// after a few seconds is hung.
    close_asked: Option<u64>,
    /// The program opens files dropped on its window.
    takes_files: bool,
    /// The paths of files dropped on it that it hasn't read yet.
    dropped: VecDeque<String>,
    /// The program follows keys held (a game): it hears of keys coming up,
    /// and of those that type nothing going down.
    tracks_keys: bool,
}

/// Windows programs created that the desktop hasn't put on screen yet.
static NEW_WINDOWS: Mutex<Vec<Arc<AppWindow>>> = Mutex::new(Vec::new());

/// Creates a `width` by `height` window for `process`. Returns its handle
/// and where the program finds its pixels.
pub fn create(process: &Process, title: &str, width: u64, height: u64) -> Result<(u64, u64), &'static str> {
    let pages = pages_for(width, height)?;
    let (width, height) = (width as usize, height as usize);
    let window = AppWindow {
        title: title.chars().take(MAX_TITLE).collect(),
        owner: scheduler::current(),
        program: process.name.clone(),
        buffer: Mutex::new(Buffer { width, height, frames: Vec::with_capacity(pages), fresh: true, shown: Vec::new(), shown_size: (0, 0) }),
        state: Mutex::new(State::default()),
    };
    // On failure, dropping `window` frees whatever frames it got.
    for _ in 0..pages {
        let frame = memory::allocate_zeroed_frame().ok_or("out of memory")?;
        window.buffer.lock().frames.push(frame);
    }
    let window = Arc::new(window);
    let (handle, pixels) = process.add_window(window.clone())?;
    NEW_WINDOWS.lock().push(window);
    desktop::stir();
    Ok((handle, pixels))
}

/// The windows programs created since the last call (Wayland programs' too),
/// ready for the desktop.
pub fn take_new() -> Vec<NewWindow> {
    let windows = core::mem::take(&mut *NEW_WINDOWS.lock());
    let mut new: Vec<NewWindow> = windows
        .into_iter()
        .map(|window| {
            let (width, height) = window.size();
            NewWindow {
                title: window.title.clone(),
                width,
                height,
                kind: None,
                icon: Icon::for_program(&window.program),
                app: Box::new(ProcessWindow { window, blank: true }),
            }
        })
        .collect();
    new.extend(super::wayland::take_new());
    new
}

impl AppWindow {
    /// The frames holding the pixels.
    pub fn frames(&self) -> Vec<u64> {
        self.buffer.lock().frames.clone()
    }

    pub fn size(&self) -> (usize, usize) {
        let buffer = self.buffer.lock();
        (buffer.width, buffer.height)
    }

    /// Makes the window `width` by `height`, with `added` frames on the end
    /// of its pixels (already zeroed and mapped for the program) or
    /// `remove` frames fewer. Returns the frames taken off, which the
    /// caller frees once the program can no longer reach them.
    pub fn set_size(&self, width: usize, height: usize, added: Vec<u64>, remove: usize) -> Vec<u64> {
        let mut buffer = self.buffer.lock();
        (buffer.width, buffer.height, buffer.fresh) = (width, height, false);
        buffer.frames.extend(added);
        let keep = buffer.frames.len() - remove.min(buffer.frames.len());
        buffer.frames.split_off(keep)
    }

    /// Lets the user resize the window, down to `min_width` by
    /// `min_height`; or not, when both are 0.
    pub fn set_resizable(&self, min_width: usize, min_height: usize) {
        self.state.lock().min_size = (min_width > 0 || min_height > 0).then_some((min_width.max(1), min_height.max(1)));
    }

    /// The program has drawn a new picture: it's copied now, whole, for
    /// the desktop to show.
    pub fn present(&self) {
        {
            let mut buffer = self.buffer.lock();
            let (width, height) = (buffer.width, buffer.height);
            let mut shown = core::mem::take(&mut buffer.shown);
            shown.resize(width * height, 0);
            buffer.read(0, &mut shown);
            (buffer.shown, buffer.shown_size, buffer.fresh) = (shown, (width, height), true);
        }
        self.state.lock().presented = true;
        desktop::look();
    }

    pub fn set_title(&self, title: &str) {
        self.state.lock().new_title = Some(title.chars().take(MAX_TITLE).collect());
        desktop::look();
    }

    /// When on, the close button doesn't close the window: the program
    /// hears about it and closes the window itself (after asking whether
    /// to save, say).
    pub fn guard_close(&self, on: bool) {
        self.state.lock().guard_close = on;
    }

    /// The program opens files dropped on the window.
    pub fn take_files(&self) {
        self.state.lock().takes_files = true;
    }

    /// The program follows keys held: see `State::tracks_keys`.
    pub fn track_keys(&self) {
        self.state.lock().tracks_keys = true;
    }

    /// Runs `f` on the path of the file dropped on the window first, of
    /// those not read yet; it's forgotten if `f` says so.
    pub fn with_dropped<T>(&self, f: impl FnOnce(Option<&str>) -> (T, bool)) -> T {
        let mut state = self.state.lock();
        let (result, done) = f(state.dropped.front().map(String::as_str));
        if done {
            state.dropped.pop_front();
        }
        result
    }

    /// Closes the window from the program's side.
    pub fn close(&self) {
        let waiter = {
            let mut state = self.state.lock();
            state.closed = true;
            state.waiter.take()
        };
        desktop::stir();
        if let Some(id) = waiter {
            scheduler::wake(id);
        }
    }

    /// The next event, waiting for one if `wait`. Returns `None` if there
    /// is none (and, when waiting, only once the window is closed).
    /// With `limit`, it waits for as many milliseconds at most.
    pub fn next_event(&self, wait: bool, limit: Option<u64>) -> Option<Event> {
        let until = limit.map(|limit| interrupts::ticks().saturating_add(limit.saturating_mul(interrupts::TIMER_HZ) / 1000));
        loop {
            {
                let mut state = self.state.lock();
                if let Some(event) = state.events.pop_front() {
                    if event.kind == CLOSE {
                        // It's listening, so it isn't hung.
                        state.close_asked = None;
                    }
                    return Some(event);
                }
                if !wait || state.closed || until.is_some_and(|until| interrupts::ticks() >= until) {
                    return None;
                }
                state.waiter = Some(scheduler::current());
            }
            // An event that arrives before this blocks makes it return at
            // once, and the loop finds it.
            scheduler::block_for(until);
        }
    }

    fn push(&self, event: Event) {
        let waiter = {
            let mut state = self.state.lock();
            if state.closed && event.kind != CLOSE {
                return;
            }
            // For a moving mouse, or a window being resized, only the
            // latest matters.
            if matches!(event.kind, MOUSE_MOVE | RESIZE)
                && let Some(last) = state.events.back_mut()
                && last.kind == event.kind
            {
                *last = event;
            } else {
                if state.events.len() == MAX_EVENTS {
                    state.events.pop_front();
                }
                state.events.push_back(event);
            }
            state.waiter.take()
        };
        if let Some(id) = waiter {
            scheduler::wake(id);
        }
    }

}

impl Buffer {
    /// Copies pixels from `first` on (counting row after row) into `out`.
    fn read(&self, first: usize, out: &mut [u32]) {
        let mut done = 0;
        while done < out.len() {
            let pixel = first + done;
            let within = pixel % PIXELS_PER_PAGE;
            let count = (PIXELS_PER_PAGE - within).min(out.len() - done);
            let page = memory::phys_to_virt(self.frames[pixel / PIXELS_PER_PAGE]) as *const u32;
            // (Only while the program presents: it isn't drawing then.)
            unsafe { core::ptr::copy_nonoverlapping(page.add(within), out[done..].as_mut_ptr(), count) };
            done += count;
        }
    }
}

impl Drop for AppWindow {
    fn drop(&mut self) {
        for &frame in &self.buffer.get_mut().frames {
            memory::free_frame(frame);
        }
    }
}

/// A program's window, as the desktop sees it.
struct ProcessWindow {
    window: Arc<AppWindow>,
    /// The desktop's picture of the window is new and empty (it was just
    /// resized), so it needs something drawn in it.
    blank: bool,
}

impl App for ProcessWindow {
    /// Copies the picture the program presented last. While the program
    /// is still drawing itself at a new size, the old picture stays.
    fn paint(&mut self, surface: &mut Surface) {
        let buffer = self.window.buffer.lock();
        let blank = core::mem::take(&mut self.blank);
        if !buffer.fresh {
            if blank {
                surface.fill(palette().layer);
            }
            return;
        }
        let (shown_width, shown_height) = buffer.shown_size;
        let (width, height) = (shown_width.min(surface.width), shown_height.min(surface.height));
        for y in 0..height {
            let row = &mut surface.row_mut(y)[..width];
            row.copy_from_slice(&buffer.shown[y * shown_width..][..width]);
            surface::from_xrgb(row);
        }
        // The picture is smaller than the window until the program catches up.
        let (sw, sh) = (surface.width as i32, surface.height as i32);
        surface.fill_rect(width as i32, 0, sw - width as i32, sh, palette().layer);
        surface.fill_rect(0, height as i32, width as i32, sh - height as i32, palette().layer);
    }

    fn refresh(&mut self, _second: bool) -> bool {
        core::mem::take(&mut self.window.state.lock().presented)
    }

    fn resized(&mut self, width: usize, height: usize) {
        self.blank = true;
        self.window.push(Event::new(RESIZE, 0, width as i32, height as i32));
    }

    fn min_size(&self) -> (usize, usize) {
        self.window.state.lock().min_size.unwrap_or((1, 1))
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        // With the modifier keys held, for Ctrl+click and the like.
        self.window.push(Event::new(MOUSE_DOWN, keyboard::modifiers(), x, y));
        Action::Nothing
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> Action {
        self.window.push(Event::new(MOUSE_MOVE, 0, x, y));
        Action::Nothing
    }

    fn mouse_up(&mut self, x: i32, y: i32) -> Action {
        self.window.push(Event::new(MOUSE_UP, 0, x, y));
        Action::Nothing
    }

    fn key(&mut self, key: u8) -> Action {
        let stroke = keyboard::taken();
        let repeated = if stroke.change == keyboard::Change::Repeat { REPEATED } else { 0 };
        self.window.push(Event::new(KEY, key as u32, keyboard::key_modifiers() as i32, stroke.code as i32 | repeated));
        Action::Nothing
    }

    /// For a program that follows keys: a key coming up, or one that types
    /// nothing going down (as a KEY event with key 0).
    fn stroke(&mut self, stroke: keyboard::Stroke) {
        if !self.window.state.lock().tracks_keys {
            return;
        }
        let modifiers = (stroke.modifiers & (keyboard::MOD_SHIFT | keyboard::MOD_CTRL | keyboard::MOD_ALT)) as i32;
        match (stroke.change, stroke.key) {
            (keyboard::Change::Release, key) => self.window.push(Event::new(KEY_UP, key.unwrap_or(0) as u32, modifiers, stroke.code as i32)),
            (keyboard::Change::Press, None) => self.window.push(Event::new(KEY, 0, modifiers, stroke.code as i32)),
            _ => {}
        }
    }

    fn scroll(&mut self, rows: i32) -> Action {
        self.window.push(Event::new(SCROLL, 0, 0, rows));
        Action::Nothing
    }

    fn resizable(&self) -> bool {
        self.window.state.lock().min_size.is_some()
    }

    fn closed(&self) -> bool {
        self.window.state.lock().closed
    }

    fn title(&mut self) -> Option<String> {
        self.window.state.lock().new_title.take()
    }

    fn settings_changed(&mut self) {
        self.window.push(Event::new(SETTINGS_CHANGED, 0, 0, 0));
    }

    fn is_program(&self) -> bool {
        true
    }

    fn takes_files(&self) -> bool {
        self.window.state.lock().takes_files
    }

    fn text(&mut self, c: char) -> Action {
        self.window.push(Event::new(TEXT, c as u32, 0, 0));
        Action::Nothing
    }

    fn dropped(&mut self, path: &str, x: i32, y: i32) {
        {
            let mut state = self.window.state.lock();
            if state.dropped.len() == MAX_DROPPED {
                state.dropped.pop_front();
            }
            state.dropped.push_back(String::from(path));
        }
        self.window.push(Event::new(DROP, 0, x, y));
    }

    /// The user clicked the close button: the window goes at once, unless
    /// the program asked to decide. Either way, the program hears about it.
    /// Clicking again when the program still hasn't picked up the request
    /// 3 seconds later ends it: it's hung.
    fn close(&mut self) -> bool {
        let now = interrupts::ticks();
        let hung = {
            let mut state = self.window.state.lock();
            let hung = state.guard_close && state.close_asked.is_some_and(|at| now - at > 3 * interrupts::TIMER_HZ);
            state.close_asked.get_or_insert(now);
            state.closed |= !state.guard_close || hung;
            hung
        };
        if hung {
            let _ = scheduler::kill(self.window.owner);
            return true;
        }
        self.window.push(Event::new(CLOSE, 0, 0, 0));
        self.window.state.lock().closed
    }
}
