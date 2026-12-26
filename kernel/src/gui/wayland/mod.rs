//! The desktop's Wayland server: how Linux programs with windows (those
//! made for Wayland, as most now are) put them on Genesis's desktop.
//!
//! A program connects to /run/wayland-0 (WAYLAND_DISPLAY, in
//! XDG_RUNTIME_DIR), a socket the kernel listens on, and speaks Wayland's
//! protocol (see wire.rs): it asks for the objects it wants (a surface to
//! draw on; shared memory to draw into, which it passes by its descriptor),
//! draws its picture into a buffer in that memory, and commits it. Each
//! window (an xdg_toplevel, from xdg-shell) is a window on the desktop; a
//! picture committed is copied out of the program's memory there and then,
//! the buffer given straight back, and the desktop shows the copy. When it
//! does, the program hears it may draw its next (a frame callback).
//!
//! One kernel thread serves every program, a request at a time, never
//! waiting on any one of them: a program that stops reading what it's sent
//! is let go of.
//!
//! The keyboard and the mouse (wl_seat) go to the window in front: a key
//! as its Linux key code going down and coming up, and the modifier keys
//! held whenever they change, read with the keymap the program is given
//! (keymap.rs, in shared memory); the program repeats a key held itself,
//! as repeat_info says (Genesis's own rate). The mouse as it moves over the
//! window, its left button and its wheel.
//!
//! What's there so far: wl_display, wl_registry, wl_callback,
//! wl_compositor, wl_surface, wl_region, wl_shm (ARGB8888 and XRGB8888;
//! alpha is ignored), wl_shm_pool, wl_buffer, wl_output, wl_seat,
//! wl_keyboard, wl_pointer, xdg-shell's xdg_wm_base, xdg_surface,
//! xdg_toplevel (a title, a name, smallest and biggest sizes, the user
//! resizing and closing it, and the program moving, resizing, maximizing
//! and minimizing it) and xdg_positioner, and xdg-decoration and KDE's
//! older server-decoration, which GTK 3 knows (Genesis draws the title
//! bar; a program that asks for neither draws its own, as Wine does),
//! wl_subcompositor (a surface's subsurfaces are drawn onto
//! its window, blended by their alpha), and wl_data_device_manager's
//! clipboard: Genesis's own, text, which a program copying fills (read
//! from it through a pipe) and every program is offered (written into the
//! pipe each gives to paste), and xdg_popup: menus, placed by their
//! positioner within their window (the area the protocol lets the server
//! pick), drawn on it, given the mouse over them and the keyboard while
//! they grab it, and dismissed by a click elsewhere. Not yet: dragging,
//! scaling.

mod keymap;
mod window;
mod wire;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::sync::Mutex;
use self::window::{Happened, WaylandWindow, Window, state};
use self::wire::{Args, Bad, Event};
use super::apps::{NewWindow, Request};
use super::desktop;
use super::icons::Icon;
use crate::files::{OpenFile, Shared};
use crate::linux::unix::{self, UnixSocket};
use crate::linux::{Arrived, KernelPipe, SharedMemory};
use crate::{clipboard, console, interrupts, keyboard, scheduler};

/// Where the socket's file is, on Genesis's drives and as Linux programs
/// see it.
const PLACE: &str = "/data/linux/run/wayland-0";
const NAME: &str = "/run/wayland-0";
/// The most programs connected at once.
const MAX_CLIENTS: usize = 64;
/// The most objects one program may have.
const MAX_OBJECTS: usize = 65_536;
/// What a program may leave unread before it's let go of.
const MAX_UNSENT: usize = 4 << 20;
/// The biggest buffer side.
const MAX_SIDE: u32 = 4096;

/// What the server offers (wl_registry's globals): its number, interface
/// and highest version.
const GLOBALS: [(u32, &str, u32); 10] = [
    (1, "wl_compositor", 5),
    (2, "wl_shm", 1),
    (3, "xdg_wm_base", 5),
    (4, "wl_output", 3),
    (5, "wl_seat", 5),
    (6, "zxdg_decoration_manager_v1", 1),
    (7, "wl_data_device_manager", 3),
    (8, "wl_subcompositor", 1),
    (9, "org_kde_kwin_server_decoration_manager", 1),
    (10, "wp_viewporter", 1),
];

// wl_display's errors.
const INVALID_OBJECT: u32 = 0;
const INVALID_METHOD: u32 = 1;

// wl_shm's formats.
const ARGB8888: u32 = 0;
const XRGB8888: u32 = 1;

/// The left button (Linux's BTN_LEFT).
pub const BUTTON_LEFT: u32 = 0x110;
/// How far a notch of the wheel scrolls, in a surface's pixels.
const SCROLL_STEP: i32 = 15;
/// xdg-decoration's mode: Genesis draws the title bar.
const SERVER_SIDE: u32 = 2;
/// The mouse's buttons, as Linux numbers them.
pub const BUTTON_RIGHT: u32 = 0x111;
pub const BUTTON_MIDDLE: u32 = 0x112;
/// What the clipboard's text is offered as.
const TEXT_TYPES: [&str; 4] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT"];
/// Objects the server makes are numbered from here up.
const SERVER_IDS: u32 = 0xFF00_0000;
/// How deep subsurfaces may go.
const MAX_DEPTH: usize = 8;

/// The keymap, in shared memory (sealed: programs only read it), made the
/// first time a program asks.
static KEYMAP: Mutex<Option<Arc<SharedMemory>>> = Mutex::new(None);

fn keymap() -> Option<Arc<SharedMemory>> {
    let mut kept = KEYMAP.lock();
    if kept.is_none() {
        let memory = SharedMemory::new(true);
        let mut text = Vec::from(keymap::KEYMAP.as_bytes());
        text.push(0);
        memory.write_at(0, &text).ok()?;
        memory.add_seals(1 | 2 | 4 | 8);
        *kept = Some(memory);
    }
    kept.clone()
}

/// The server's thread, to wake when a window has news.
static SERVER: AtomicUsize = AtomicUsize::new(usize::MAX);

/// A window a program made that the desktop hasn't put on screen yet: the
/// window, its title, its size, and the program's name for itself.
type Waiting = (Arc<Window>, String, usize, usize, String);

static NEW_WINDOWS: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());

/// Starts the server's thread (with the desktop).
pub fn start() {
    if let Some(id) = scheduler::spawn("wayland", serve, 0) {
        scheduler::detach(id);
    }
}

/// Wakes the server: a window has news.
pub fn wake() {
    let id = SERVER.load(Ordering::SeqCst);
    if id != usize::MAX {
        scheduler::wake(id);
    }
}

/// The windows Wayland programs made since the last call, for the desktop.
pub fn take_new() -> Vec<NewWindow> {
    let windows = core::mem::take(&mut *NEW_WINDOWS.lock());
    windows
        .into_iter()
        .map(|(window, title, width, height, name)| {
            // (Its initial on a tile: "org.example.App" by "app".)
            let name = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            let icon = Icon::for_program(if name.is_empty() { &title } else { &name });
            NewWindow { title, width, height, kind: None, icon, app: Box::new(WaylandWindow::new(window)) }
        })
        .collect()
}

fn serve(_: usize) {
    SERVER.store(scheduler::current(), Ordering::SeqCst);
    // (Woken when the clipboard changes, to offer it.)
    clipboard::watch(scheduler::current());
    let mut listener: Option<Arc<UnixSocket>> = None;
    let mut retry_at = 0;
    let mut clients: Vec<Client> = Vec::new();
    loop {
        // (Its file goes in the Linux folder, once the data drive is open
        // and there is one.)
        if listener.is_none() && interrupts::ticks() >= retry_at {
            listener = unix::kernel_listener(PLACE, NAME).ok();
            retry_at = interrupts::ticks() + 5 * interrupts::TIMER_HZ;
        }
        if let Some(socket) = &listener {
            // Noted as waiting first, so nothing arriving meanwhile is missed.
            unix::watch(socket);
            while let Some(connection) = unix::kernel_accept(socket) {
                if clients.len() < MAX_CLIENTS {
                    clients.push(Client::new(connection));
                }
            }
        }
        for client in &mut clients {
            unix::watch(&client.socket);
            client.watch_transfers();
            client.read();
            client.handle_happened();
            client.transfer();
            client.offer_clipboard();
            client.flush();
        }
        clients.retain(|client| !client.gone);
        scheduler::block_for(listener.is_none().then_some(retry_at));
    }
}

/// A buffer: a part of a pool's memory holding a picture.
#[derive(Clone)]
struct Buffer {
    memory: Arc<SharedMemory>,
    offset: u64,
    width: u32,
    height: u32,
    stride: u32,
    format: u32,
}

/// What a surface's viewport (wp_viewport) asks for: the part of the
/// buffer shown (x, y, width, height, in 24.8 fixed point) and the size
/// it's shown at. Neither: the buffer as it is.
#[derive(Clone, Copy, Default, PartialEq)]
struct Crop {
    source: Option<[i32; 4]>,
    destination: Option<(i32, i32)>,
}

impl Crop {
    /// `picture` (`size` big) cut and scaled as asked (the nearest pixel),
    /// and its size: None if that's the picture as it is.
    fn apply(&self, picture: &[u32], size: (usize, usize)) -> Option<(Vec<u32>, (usize, usize))> {
        let (width, height) = size;
        if width == 0 || height == 0 {
            return None;
        }
        let whole = [0, 0, (width as i32) << 8, (height as i32) << 8];
        let [x, y, source_width, source_height] = self.source.unwrap_or(whole);
        let (to_width, to_height) = match self.destination {
            Some((w, h)) => (w as usize, h as usize),
            None => ((source_width >> 8).max(1) as usize, (source_height >> 8).max(1) as usize),
        };
        let (to_width, to_height) = (to_width.min(MAX_SIDE as usize), to_height.min(MAX_SIDE as usize));
        if [x, y, source_width, source_height] == whole && (to_width, to_height) == size {
            return None;
        }
        let mut out = alloc::vec![0; to_width * to_height];
        // Each pixel's middle, where it is in the buffer.
        let at = |start: i32, span: i32, i: usize, count: usize, most: usize| {
            let fixed = start as i64 + span as i64 * (2 * i as i64 + 1) / (2 * count as i64);
            ((fixed >> 8).max(0) as usize).min(most - 1)
        };
        for row in 0..to_height {
            let from = at(y, source_height, row, to_height, height) * width;
            for column in 0..to_width {
                out[row * to_width + column] = picture[from + at(x, source_width, column, to_width, width)];
            }
        }
        Some((out, (to_width, to_height)))
    }
}

struct Surface {
    /// A buffer attached since the last commit (`Some(None)`: none, which
    /// takes the window off the screen).
    attached: Option<Option<u32>>,
    /// Frame callbacks asked for since the last commit, and those
    /// committed, waiting for the picture to go on screen.
    frames: Vec<u32>,
    waiting: Vec<u32>,
    /// Its xdg_surface, if it has one.
    xdg: Option<u32>,
    window: Option<Arc<Window>>,
    /// What it shows: the picture last committed (copied then, 0xAARRGGBB,
    /// premultiplied), its size, and whether its alpha counts (ARGB8888).
    picture: Vec<u32>,
    size: (usize, usize),
    alpha: bool,
    /// As a subsurface: the surface it's on, and where. Its own
    /// subsurfaces, bottom to top.
    parent: Option<u32>,
    position: (i32, i32),
    children: Vec<u32>,
    /// Genesis draws its window's title bar: its program made a decoration
    /// object for it (xdg-decoration's, or KDE's).
    decorated: bool,
    /// Its viewport, if it has one: what that asks for, and what it's
    /// asked since the last commit. The last buffer's picture as it came,
    /// if the viewport changed it (so a new crop needn't wait for a new
    /// buffer).
    viewport: Option<u32>,
    crop: Crop,
    pending_crop: Option<Crop>,
    uncropped: Vec<u32>,
    uncropped_size: (usize, usize),
}

impl Surface {
    fn new() -> Surface {
        Surface {
            attached: None,
            frames: Vec::new(),
            waiting: Vec::new(),
            xdg: None,
            window: None,
            picture: Vec::new(),
            size: (0, 0),
            alpha: false,
            parent: None,
            position: (0, 0),
            children: Vec::new(),
            decorated: false,
            viewport: None,
            crop: Crop::default(),
            pending_crop: None,
            uncropped: Vec::new(),
            uncropped_size: (0, 0),
        }
    }

    /// Shows `picture` (`size` big, as a buffer came) as its viewport asks.
    fn show(&mut self, picture: Vec<u32>, size: (usize, usize)) {
        match self.crop.apply(&picture, size) {
            Some((cropped, cropped_size)) => {
                (self.picture, self.size) = (cropped, cropped_size);
                (self.uncropped, self.uncropped_size) = (picture, size);
            }
            None => {
                (self.picture, self.size) = (picture, size);
                (self.uncropped, self.uncropped_size) = (Vec::new(), (0, 0));
            }
        }
    }
}

enum Object {
    Display,
    Registry,
    Callback,
    Compositor,
    Shm,
    Pool { memory: Arc<SharedMemory>, size: u64 },
    Buffer(Buffer),
    Surface(Surface),
    Region,
    WmBase,
    XdgSurface(XdgSurface),
    /// A toplevel, and what it asked for before its window was on screen
    /// (its smallest and biggest sizes, and to be maximized).
    Toplevel { surface: u32, xdg_surface: u32, title: String, name: String, min_size: (usize, usize), max_size: (usize, usize), maximize: bool },
    Positioner(Placement),
    Popup(Popup),
    Output,
    /// A seat, and its keyboards and pointers: at the version the seat
    /// was bound at.
    Seat { version: u32 },
    Keyboard,
    Pointer { version: u32 },
    Touch,
    DecorationManager,
    /// A toplevel's xdg-decoration.
    Decoration { toplevel: u32 },
    /// KDE's server-decoration (org_kde_kwin_server_decoration_manager)
    /// and one surface's.
    KdeDecorationManager,
    KdeDecoration { surface: u32 },
    DataDeviceManager,
    /// A program's offer of what it copied: the kinds it has it as.
    DataSource { types: Vec<String> },
    DataDevice,
    /// The clipboard, offered to a program (the server's object).
    DataOffer,
    Subcompositor,
    Subsurface { surface: u32 },
    Viewporter,
    /// A surface's viewport (its surface 0 once that's gone).
    Viewport { surface: u32 },
}

/// A positioner's rules for placing a popup: its size; the rectangle on
/// its parent it's placed by (in the parent's window geometry), which
/// point of that it hangs from and which way it grows from there (xdg's
/// numbers: 0 the middle, 1 top, 2 bottom, 3 left, 4 right, 5 top left, 6
/// bottom left, 7 top right, 8 bottom right), how far off, and how it may
/// be moved to fit (bits: slide, flip, resize; x then y).
#[derive(Clone, Copy, Default)]
struct Placement {
    size: (i32, i32),
    anchor_rect: (i32, i32, i32, i32),
    anchor: u32,
    gravity: u32,
    adjust: u32,
    offset: (i32, i32),
}

/// A popup (a menu): its xdg_surface and surface, the xdg_surface it's on,
/// the rules it was placed by, where it is in the window's picture (its
/// window geometry's top left, and its size), and whether it holds the
/// keyboard and mouse (`grab`).
struct Popup {
    xdg_surface: u32,
    surface: u32,
    parent: u32,
    placement: Placement,
    rect: (i32, i32, i32, i32),
    grabbed: bool,
}

const FLIP_X: u32 = 4;
const FLIP_Y: u32 = 8;

/// The point of `rect` named `anchor`.
fn anchor_point((x, y, w, h): (i32, i32, i32, i32), anchor: u32) -> (i32, i32) {
    let px = match anchor {
        3 | 5 | 6 => x,
        4 | 7 | 8 => x + w,
        _ => x + w / 2,
    };
    let py = match anchor {
        1 | 5 | 7 => y,
        2 | 6 | 8 => y + h,
        _ => y + h / 2,
    };
    (px, py)
}

/// Where something `size` big goes from `point`, growing `gravity`-wards.
fn grow((px, py): (i32, i32), gravity: u32, (w, h): (i32, i32)) -> (i32, i32) {
    let x = match gravity {
        3 | 5 | 6 => px - w,
        4 | 7 | 8 => px,
        _ => px - w / 2,
    };
    let y = match gravity {
        1 | 5 | 7 => py - h,
        2 | 6 | 8 => py,
        _ => py - h / 2,
    };
    (x, y)
}

/// The same point or direction, left and right (or top and bottom)
/// swapped.
fn flip_x(edge: u32) -> u32 {
    match edge {
        3 => 4,
        4 => 3,
        5 => 7,
        7 => 5,
        6 => 8,
        8 => 6,
        other => other,
    }
}

fn flip_y(edge: u32) -> u32 {
    match edge {
        1 => 2,
        2 => 1,
        5 => 6,
        6 => 5,
        7 => 8,
        8 => 7,
        other => other,
    }
}

/// Where a popup goes (its top left and size, in the window's picture),
/// placed by `placement` on a parent whose window geometry's top left is
/// at `origin`, kept within `area`: flipped if that's allowed and fits
/// then, and slid (and if need be shrunk) to stay inside.
fn place(placement: &Placement, origin: (i32, i32), area: (i32, i32)) -> (i32, i32, i32, i32) {
    let (w, h) = (placement.size.0.clamp(1, area.0.max(1)), placement.size.1.clamp(1, area.1.max(1)));
    let at = |anchor: u32, gravity: u32| {
        let (x, y) = grow(anchor_point(placement.anchor_rect, anchor), gravity, (w, h));
        (origin.0 + x + placement.offset.0, origin.1 + y + placement.offset.1)
    };
    let (mut x, mut y) = at(placement.anchor, placement.gravity);
    let out_x = |x: i32| x < 0 || x + w > area.0;
    let out_y = |y: i32| y < 0 || y + h > area.1;
    if out_x(x) && placement.adjust & FLIP_X != 0 {
        let (flipped, _) = at(flip_x(placement.anchor), flip_x(placement.gravity));
        if !out_x(flipped) {
            x = flipped;
        }
    }
    if out_y(y) && placement.adjust & FLIP_Y != 0 {
        let (_, flipped) = at(flip_y(placement.anchor), flip_y(placement.gravity));
        if !out_y(flipped) {
            y = flipped;
        }
    }
    // Then slid inside, whatever it allows: a menu cut off can't be used.
    (x.clamp(0, (area.0 - w).max(0)), y.clamp(0, (area.1 - h).max(0)), w, h)
}

struct XdgSurface {
    surface: u32,
    toplevel: Option<u32>,
    /// Its popup role, if it's one.
    popup: Option<u32>,
    /// The first configure has been sent, and acknowledged.
    configured: bool,
    acked: bool,
    /// The last configure's serial, the last acknowledged, and what that
    /// configure said (a toplevel's size and states).
    sent: u32,
    heard: u32,
    last: (i32, i32, u32),
    /// A configure that said "resizing", for a size the desktop picked:
    /// once it's acknowledged, another says the resizing has ended.
    resizing: Option<u32>,
    /// The part of its buffers that's the window (without shadows a
    /// program draws around it), and one set for the next commit.
    geometry: Option<(i32, i32, i32, i32)>,
    pending_geometry: Option<(i32, i32, i32, i32)>,
}

/// A request that breaks the protocol: the object, the error, and why.
struct Fail(u32, u32, &'static str);

impl From<Bad> for Fail {
    fn from(_: Bad) -> Fail {
        Fail(1, INVALID_METHOD, "a request's arguments don't fit it")
    }
}

/// A connected program.
struct Client {
    socket: Arc<UnixSocket>,
    pid: u32,
    /// What it's sent that hasn't been handled yet, and the files with it.
    input: Vec<u8>,
    files: VecDeque<Shared>,
    /// What's for it that it hasn't taken yet, and the files to go with it.
    output: Vec<u8>,
    out_files: Vec<Shared>,
    objects: BTreeMap<u32, Object>,
    serial: u32,
    gone: bool,
    /// Its surface whose window is in front; the one its keyboards were
    /// last told they're on, and its pointers.
    focused: Option<u32>,
    keyboard_on: Option<u32>,
    pointer_on: Option<u32>,
    /// The modifier keys its keyboards were last told are held (Genesis's
    /// bits: `keyboard::MOD_SHIFT`...).
    modifiers_told: u32,
    /// The next number for an object the server makes.
    next_id: u32,
    /// The clipboard's change it was last offered.
    offered: Option<u64>,
    /// What it copied, being read from it: the pipe, what's come, and
    /// its source (told it's done with, after).
    fetching: Option<(KernelPipe, Vec<u8>, u32)>,
    /// Copies asked for before the last, read to their ends and let be
    /// (closing them early would leave the program writing into nothing).
    draining: Vec<KernelPipe>,
    /// The clipboard, being written to it to paste: each pipe it gave,
    /// the text, how far it's got.
    pastes: Vec<(Shared, Arc<Vec<u8>>, usize)>,
    /// Its popups, in the order they opened (the last on top).
    popups: Vec<u32>,
    /// The version of xdg_wm_base it bound (2 on knows "tiled").
    wm_version: u32,
    /// The serials of the last button press its pointers heard, while the
    /// button is held: moving or resizing a window needs one.
    pressed: Vec<u32>,
}

impl Drop for Client {
    /// Its windows go with it.
    fn drop(&mut self) {
        for object in self.objects.values() {
            if let Object::Surface(Surface { window: Some(window), .. }) = object {
                window.close();
            }
        }
    }
}

/// `over` (premultiplied 0xAARRGGBB, as Wayland's ARGB8888 is) drawn over
/// `under`.
fn over_pixel(over: u32, under: u32) -> u32 {
    let alpha = over >> 24;
    match alpha {
        255 => over,
        0 if over & 0x00FF_FFFF == 0 => under,
        _ => {
            let keep = 255 - alpha;
            let channel = |shift: u32| {
                let sum = (over >> shift & 0xFF) + ((under >> shift & 0xFF) * keep + 127) / 255;
                sum.min(255) << shift
            };
            channel(16) | channel(8) | channel(0)
        }
    }
}

/// Milliseconds since Genesis started (frame callbacks' time).
fn now_ms() -> u32 {
    (interrupts::ticks() * 1000 / interrupts::TIMER_HZ) as u32
}

impl Client {
    fn new(socket: Arc<UnixSocket>) -> Client {
        let pid = unix::peer_pid(&socket).unwrap_or(0);
        let mut objects = BTreeMap::new();
        objects.insert(1, Object::Display);
        Client {
            socket,
            pid,
            input: Vec::new(),
            files: VecDeque::new(),
            output: Vec::new(),
            out_files: Vec::new(),
            objects,
            serial: 0,
            gone: false,
            focused: None,
            keyboard_on: None,
            pointer_on: None,
            modifiers_told: 0,
            next_id: SERVER_IDS,
            offered: None,
            fetching: None,
            draining: Vec::new(),
            pastes: Vec::new(),
            popups: Vec::new(),
            wm_version: 1,
            pressed: Vec::new(),
        }
    }

    fn send(&mut self, event: Event) {
        let bytes = event.finish();
        if crate::linux::tracing("wayland") {
            let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
            crate::serial::write_fmt(format_args!("wayland {}: -> {}.{} ({} bytes)\n", self.pid, word(0), word(4) & 0xFFFF, bytes.len()));
        }
        self.output.extend_from_slice(&bytes);
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    /// The object `id` is gone: the program may use its number again (one
    /// the server made isn't the program's to use).
    fn delete(&mut self, id: u32) {
        self.objects.remove(&id);
        if id < SERVER_IDS {
            self.send(Event::new(1, 1).uint(id));
        }
    }

    /// A frame callback is done (and gone).
    fn done(&mut self, callback: u32) {
        self.send(Event::new(callback, 0).uint(now_ms()));
        self.delete(callback);
    }

    /// Takes what's arrived and handles each whole request in it.
    fn read(&mut self) {
        let mut buffer = vec![0u8; 16 * 1024];
        while !self.gone {
            match unix::kernel_receive(&self.socket, &mut buffer) {
                Ok(got) if got.count == 0 && got.files.is_empty() => self.gone = true,
                Ok(got) => {
                    self.input.extend_from_slice(&buffer[..got.count]);
                    self.files.extend(got.files);
                    if self.files.len() > 64 {
                        self.gone = true;
                    }
                }
                Err(_) => break,
            }
        }
        let mut at = 0;
        while !self.gone && self.input.len() - at >= 8 {
            let header = &self.input[at..at + 8];
            let id = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
            let word = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let (size, opcode) = ((word >> 16) as usize, (word & 0xFFFF) as u16);
            if size < 8 || !size.is_multiple_of(4) {
                self.fail(Fail(1, INVALID_METHOD, "a request's size is wrong"));
                break;
            }
            if self.input.len() - at < size {
                break;
            }
            let message = self.input[at + 8..at + size].to_vec();
            at += size;
            if let Err(fail) = self.handle(id, opcode, &message) {
                self.fail(fail);
            }
        }
        self.input.drain(..at);
    }

    /// Tells the program what it did wrong, and lets it go.
    fn fail(&mut self, Fail(object, code, why): Fail) {
        self.send(Event::new(1, 0).uint(object).uint(code).string(why));
        self.flush();
        self.gone = true;
    }

    /// Sends what it can of what's waiting.
    fn flush(&mut self) {
        if self.output.is_empty() {
            return;
        }
        let files = core::mem::take(&mut self.out_files);
        match unix::kernel_send(&self.socket, &self.output, files) {
            Ok(sent) => {
                self.output.drain(..sent as usize);
            }
            Err(11) => {}
            Err(_) => self.gone = true,
        }
        if self.output.len() > MAX_UNSENT {
            self.gone = true;
        }
    }

    /// Adds an object the program made, numbered `id`.
    fn add(&mut self, id: u32, object: Object) -> Result<(), Fail> {
        if id == 0 || self.objects.contains_key(&id) || self.objects.len() >= MAX_OBJECTS {
            return Err(Fail(1, INVALID_OBJECT, "that object's number is in use"));
        }
        self.objects.insert(id, object);
        Ok(())
    }

    fn handle(&mut self, id: u32, opcode: u16, message: &[u8]) -> Result<(), Fail> {
        if crate::linux::tracing("wayland") {
            let first = message.get(..4).map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
            crate::serial::write_fmt(format_args!("wayland {}: <- {id}.{opcode} ({} bytes, first {first:#x})\n", self.pid, message.len()));
        }
        let mut args = Args::new(message);
        let Some(object) = self.objects.get(&id) else {
            // (Requests to an object it's just destroyed are let be.)
            return Ok(());
        };
        let bad_opcode = Fail(id, INVALID_METHOD, "no such request");
        match (object, opcode) {
            // wl_display: sync, get_registry.
            (Object::Display, 0) => {
                let callback = args.object()?;
                self.add(callback, Object::Callback)?;
                let serial = self.next_serial();
                self.send(Event::new(callback, 0).uint(serial));
                self.delete(callback);
            }
            (Object::Display, 1) => {
                let registry = args.object()?;
                self.add(registry, Object::Registry)?;
                for (name, interface, version) in GLOBALS {
                    self.send(Event::new(registry, 0).uint(name).string(interface).uint(version));
                }
            }
            // wl_registry: bind.
            (Object::Registry, 0) => {
                let name = args.uint()?;
                let interface = args.string()?.unwrap_or("");
                let version = args.uint()?;
                let new = args.object()?;
                self.bind(name, interface, version, new)?;
            }
            // wl_compositor: create_surface, create_region.
            (Object::Compositor, 0) => self.add(args.object()?, Object::Surface(Surface::new()))?,
            (Object::Compositor, 1) => self.add(args.object()?, Object::Region)?,
            // wl_shm: create_pool.
            (Object::Shm, 0) => {
                let pool = args.object()?;
                let size = args.int()?;
                let file = self.files.pop_front().ok_or(Fail(id, 2, "a pool needs a file"))?;
                let memory = match &*file.lock() {
                    OpenFile::Memory { memory, .. } => memory.clone(),
                    _ => return Err(Fail(id, 2, "a pool's file must be shared memory (memfd_create)")),
                };
                if size <= 0 || size as u64 > memory.size() {
                    return Err(Fail(id, 1, "the pool is bigger than its memory"));
                }
                self.add(pool, Object::Pool { memory, size: size as u64 })?;
            }
            // wl_shm_pool: create_buffer, destroy, resize.
            (Object::Pool { memory, size }, 0) => {
                let (memory, size) = (memory.clone(), *size);
                let buffer = args.object()?;
                let (offset, width, height, stride, format) = (args.int()?, args.int()?, args.int()?, args.int()?, args.uint()?);
                if format != ARGB8888 && format != XRGB8888 {
                    return Err(Fail(id, 0, "only ARGB8888 and XRGB8888 pictures"));
                }
                let fits = offset >= 0
                    && (1..=MAX_SIDE as i32).contains(&width)
                    && (1..=MAX_SIDE as i32).contains(&height)
                    && stride >= width * 4
                    && offset as u64 + stride as u64 * height as u64 <= size;
                if !fits {
                    return Err(Fail(id, 1, "the buffer doesn't fit its pool"));
                }
                let buffer_object = Buffer { memory, offset: offset as u64, width: width as u32, height: height as u32, stride: stride as u32, format };
                self.add(buffer, Object::Buffer(buffer_object))?;
            }
            (Object::Pool { .. }, 1) => self.delete(id),
            (Object::Pool { memory, size }, 2) => {
                let new = args.int()?;
                if new < 0 || (new as u64) < *size || new as u64 > memory.size() {
                    return Err(Fail(id, 1, "a pool can only grow, as far as its memory"));
                }
                if let Some(Object::Pool { size, .. }) = self.objects.get_mut(&id) {
                    *size = new as u64;
                }
            }
            // wl_buffer, wl_region: destroy (and the rest, let be).
            (Object::Buffer(_) | Object::Region, 0) => self.delete(id),
            (Object::Region, _) => {}
            // xdg_positioner: destroy, and its rules.
            (Object::Positioner(_), 0) => self.delete(id),
            (Object::Positioner(_), _) => {
                let Some(Object::Positioner(placement)) = self.objects.get_mut(&id) else { return Ok(()) };
                match opcode {
                    1 => placement.size = (args.int()?, args.int()?),
                    2 => placement.anchor_rect = (args.int()?, args.int()?, args.int()?, args.int()?),
                    3 => placement.anchor = args.uint()?,
                    4 => placement.gravity = args.uint()?,
                    5 => placement.adjust = args.uint()?,
                    6 => placement.offset = (args.int()?, args.int()?),
                    // set_reactive, set_parent_size, set_parent_configure
                    7..=9 => {}
                    _ => return Err(bad_opcode),
                }
            }
            (Object::Popup(_), _) => self.popup(id, opcode, &mut args)?,
            // wl_surface.
            (Object::Surface(_), _) => self.surface(id, opcode, &mut args)?,
            // xdg_wm_base: destroy, create_positioner, get_xdg_surface, pong.
            (Object::WmBase, 0) => self.delete(id),
            (Object::WmBase, 1) => self.add(args.object()?, Object::Positioner(Placement::default()))?,
            (Object::WmBase, 2) => {
                let new = args.object()?;
                let surface = args.object()?;
                let Some(Object::Surface(found)) = self.objects.get_mut(&surface) else {
                    return Err(Fail(id, 0, "that isn't a surface"));
                };
                if found.xdg.is_some() {
                    return Err(Fail(id, 0, "that surface has a role already"));
                }
                found.xdg = Some(new);
                let xdg = XdgSurface {
                    surface,
                    toplevel: None,
                    popup: None,
                    configured: false,
                    acked: false,
                    sent: 0,
                    heard: 0,
                    last: (0, 0, 0),
                    resizing: None,
                    geometry: None,
                    pending_geometry: None,
                };
                self.add(new, Object::XdgSurface(xdg))?;
            }
            (Object::WmBase, 3) => {}
            (Object::XdgSurface(_), _) => self.xdg_surface(id, opcode, &mut args)?,
            (Object::Toplevel { .. }, _) => self.toplevel(id, opcode, &mut args)?,
            // wl_output: release.
            (Object::Output, 0) => self.delete(id),
            // wl_seat: get_pointer, get_keyboard, get_touch, release.
            (&Object::Seat { version }, 0) => self.add(args.object()?, Object::Pointer { version })?,
            (&Object::Seat { version }, 1) => {
                let keyboard = args.object()?;
                self.add(keyboard, Object::Keyboard)?;
                let memory = keymap().ok_or(Fail(1, 2, "out of memory"))?;
                let size = memory.size() as u32;
                self.out_files.push(crate::files::shared_with(OpenFile::Memory { memory, position: 0 }, 0));
                // XKB_V1, its descriptor (beside the message), its size.
                self.send(Event::new(keyboard, 0).uint(1).uint(size));
                // It repeats keys held itself, as Genesis does.
                if version >= 4 {
                    self.send(Event::new(keyboard, 5).int(keyboard::REPEAT_RATE as i32).int(keyboard::REPEAT_DELAY_MS as i32));
                }
                if let Some(surface) = self.focused {
                    self.keyboard_on = None;
                    self.keyboard_enter(surface);
                }
            }
            (Object::Seat { .. }, 2) => self.add(args.object()?, Object::Touch)?,
            (Object::Seat { .. }, 3) => self.delete(id),
            // wl_keyboard, wl_touch: release; wl_pointer: set_cursor (the
            // desktop draws its own), release.
            (Object::Keyboard | Object::Touch, 0) => self.delete(id),
            (Object::Pointer { .. }, 0) => {}
            (Object::Pointer { .. }, 1) => self.delete(id),
            // zxdg_decoration_manager_v1: destroy, get_toplevel_decoration:
            // Genesis draws the toplevel's title bar. (Asked for after its
            // window is on screen, which the protocol calls the program's
            // mistake, it still gets one.)
            (Object::DecorationManager, 0) => self.delete(id),
            (Object::DecorationManager, 1) => {
                let (decoration, toplevel) = (args.object()?, args.object()?);
                let Some(&Object::Toplevel { surface, .. }) = self.objects.get(&toplevel) else {
                    return Err(Fail(id, INVALID_OBJECT, "that isn't a toplevel"));
                };
                self.add(decoration, Object::Decoration { toplevel })?;
                self.set_decorated(surface, true);
                self.send(Event::new(decoration, 0).uint(SERVER_SIDE));
            }
            // org_kde_kwin_server_decoration_manager: create (one for a
            // surface): Genesis draws its title bar.
            (Object::KdeDecorationManager, 0) => {
                let (decoration, surface) = (args.object()?, args.object()?);
                if !matches!(self.objects.get(&surface), Some(Object::Surface(_))) {
                    return Err(Fail(id, INVALID_OBJECT, "that isn't a surface"));
                }
                self.add(decoration, Object::KdeDecoration { surface })?;
                self.set_decorated(surface, true);
                self.send(Event::new(decoration, 0).uint(SERVER_SIDE));
            }
            // org_kde_kwin_server_decoration: release (the program draws
            // its own title bar again); request_mode: it's Genesis's,
            // whatever's asked.
            (&Object::KdeDecoration { surface }, 0) => {
                self.set_decorated(surface, false);
                self.delete(id);
            }
            (Object::KdeDecoration { .. }, 1) => self.send(Event::new(id, 0).uint(SERVER_SIDE)),
            (Object::KdeDecorationManager | Object::KdeDecoration { .. }, _) => return Err(bad_opcode),
            // zxdg_toplevel_decoration_v1: destroy (the program draws its
            // own title bar again); set_mode, unset_mode: Genesis draws it,
            // whatever the program would like.
            (&Object::Decoration { toplevel }, 0) => {
                if let Some(&Object::Toplevel { surface, .. }) = self.objects.get(&toplevel) {
                    self.set_decorated(surface, false);
                }
                self.delete(id);
            }
            (Object::Decoration { .. }, 1 | 2) => self.send(Event::new(id, 0).uint(SERVER_SIDE)),
            // wl_data_device_manager: create_data_source, get_data_device
            // (offered the clipboard at once).
            (Object::DataDeviceManager, 0) => self.add(args.object()?, Object::DataSource { types: Vec::new() })?,
            (Object::DataDeviceManager, 1) => {
                let device = args.object()?;
                self.add(device, Object::DataDevice)?;
                self.offer_to(device);
            }
            // wl_data_source: offer, destroy, set_actions.
            (Object::DataSource { .. }, 0) => {
                let kind = args.string()?.unwrap_or("");
                if let Some(Object::DataSource { types }) = self.objects.get_mut(&id)
                    && types.len() < 32
                {
                    types.push(String::from(kind));
                }
            }
            (Object::DataSource { .. }, 1) => self.delete(id),
            (Object::DataSource { .. }, 2) => {}
            // wl_data_device: start_drag (cancelled at once: no dragging
            // yet), set_selection (copying), release.
            (Object::DataDevice, 0) => {
                let source = args.object()?;
                if matches!(self.objects.get(&source), Some(Object::DataSource { .. })) {
                    self.send(Event::new(source, 2));
                }
            }
            (Object::DataDevice, 1) => {
                let source = args.object()?;
                self.copy_from(source);
            }
            (Object::DataDevice, 2) => self.delete(id),
            // wl_data_offer: accept, receive (pasting), destroy, finish,
            // set_actions.
            (Object::DataOffer, 1) => {
                let _kind = args.string()?;
                let file = self.files.pop_front().ok_or(Fail(id, INVALID_METHOD, "receive needs a file"))?;
                let text = clipboard::with(|text| Arc::new(Vec::from(text)));
                self.pastes.push((file, text, 0));
            }
            (Object::DataOffer, 2) => self.delete(id),
            (Object::DataOffer, 0 | 3 | 4) => {}
            // wl_subcompositor: destroy, get_subsurface.
            (Object::Subcompositor, 0) => self.delete(id),
            (Object::Subcompositor, 1) => {
                let (new, child, parent) = (args.object()?, args.object()?, args.object()?);
                let is_surface = |id: &u32| matches!(self.objects.get(id), Some(Object::Surface(_)));
                if !is_surface(&child) || !is_surface(&parent) || child == parent || self.root_of(parent) == child {
                    return Err(Fail(id, 0, "that can't be a subsurface of that"));
                }
                self.add(new, Object::Subsurface { surface: child })?;
                self.detach(child);
                self.surface_mut(child).parent = Some(parent);
                self.surface_mut(parent).children.push(child);
            }
            // wl_subsurface: destroy, set_position, place_above,
            // place_below, set_sync, set_desync.
            (&Object::Subsurface { surface }, 0) => {
                let root = self.root_of(surface);
                self.detach(surface);
                self.delete(id);
                self.present(root);
            }
            (&Object::Subsurface { surface }, 1) => {
                let position = (args.int()?, args.int()?);
                if let Some(Object::Surface(child)) = self.objects.get_mut(&surface) {
                    child.position = position;
                }
            }
            (&Object::Subsurface { surface }, 2 | 3) => {
                let sibling = args.object()?;
                self.restack(surface, sibling, opcode == 2);
            }
            (Object::Subsurface { .. }, 4 | 5) => {}
            // wp_viewporter: destroy, get_viewport.
            (Object::Viewporter, 0) => self.delete(id),
            (Object::Viewporter, 1) => {
                let (new, surface) = (args.object()?, args.object()?);
                match self.objects.get(&surface) {
                    Some(Object::Surface(Surface { viewport: None, .. })) => {}
                    Some(Object::Surface(_)) => return Err(Fail(id, 0, "that surface has a viewport")),
                    _ => return Err(Fail(id, INVALID_OBJECT, "that isn't a surface")),
                }
                self.add(new, Object::Viewport { surface })?;
                self.surface_mut(surface).viewport = Some(new);
            }
            // wp_viewport: destroy (what it asked goes, at the next
            // commit), set_source, set_destination.
            (&Object::Viewport { surface }, 0) => {
                if surface != 0 {
                    let state = self.surface_mut(surface);
                    state.viewport = None;
                    state.pending_crop = Some(Crop::default());
                }
                self.delete(id);
            }
            (&Object::Viewport { surface }, 1 | 2) => {
                if surface == 0 {
                    return Err(Fail(id, 3, "its surface is gone"));
                }
                let state = self.surface_mut(surface);
                let mut crop = state.pending_crop.unwrap_or(state.crop);
                if opcode == 1 {
                    let source = [args.int()?, args.int()?, args.int()?, args.int()?];
                    // (All -1: none.)
                    crop.source = match source {
                        [-256, -256, -256, -256] => None,
                        [x, y, width, height] if x >= 0 && y >= 0 && width > 0 && height > 0 => Some(source),
                        _ => return Err(Fail(id, 0, "not a rectangle")),
                    };
                } else {
                    crop.destination = match (args.int()?, args.int()?) {
                        (-1, -1) => None,
                        (width, height) if width > 0 && height > 0 => Some((width, height)),
                        _ => return Err(Fail(id, 0, "not a size")),
                    };
                }
                self.surface_mut(surface).pending_crop = Some(crop);
            }
            _ => return Err(bad_opcode),
        }
        Ok(())
    }

    /// wl_registry.bind: one of the globals, as `new`.
    fn bind(&mut self, name: u32, interface: &str, version: u32, new: u32) -> Result<(), Fail> {
        let Some(&(_, ours, highest)) = GLOBALS.iter().find(|(number, _, _)| *number == name) else {
            return Err(Fail(1, INVALID_OBJECT, "no such global"));
        };
        if ours != interface || version == 0 || version > highest {
            return Err(Fail(1, INVALID_OBJECT, "that global isn't that interface or version"));
        }
        match name {
            1 => self.add(new, Object::Compositor)?,
            2 => {
                self.add(new, Object::Shm)?;
                self.send(Event::new(new, 0).uint(ARGB8888));
                self.send(Event::new(new, 0).uint(XRGB8888));
            }
            3 => {
                self.add(new, Object::WmBase)?;
                self.wm_version = self.wm_version.max(version);
            }
            5 => {
                self.add(new, Object::Seat { version })?;
                // A pointer and a keyboard; its name.
                self.send(Event::new(new, 0).uint(3));
                if version >= 2 {
                    self.send(Event::new(new, 1).string("seat0"));
                }
            }
            6 => self.add(new, Object::DecorationManager)?,
            7 => self.add(new, Object::DataDeviceManager)?,
            8 => self.add(new, Object::Subcompositor)?,
            9 => {
                // Its default: Genesis draws title bars (KDE's numbers
                // are xdg-decoration's).
                self.add(new, Object::KdeDecorationManager)?;
                self.send(Event::new(new, 0).uint(SERVER_SIDE));
            }
            10 => self.add(new, Object::Viewporter)?,
            _ => {
                self.add(new, Object::Output)?;
                let screen = console::screen_surface();
                let (width, height) = (screen.width as i32, screen.height as i32);
                // (Its size in millimetres, as if 96 dots to the inch.)
                self.send(Event::new(new, 0).int(0).int(0).int(width * 254 / 960).int(height * 254 / 960).int(0).string("Genesis").string("Screen").int(0));
                self.send(Event::new(new, 1).uint(3).int(width).int(height).int(60_000));
                if version >= 2 {
                    self.send(Event::new(new, 3).int(1));
                    self.send(Event::new(new, 2));
                }
            }
        }
        Ok(())
    }

    fn surface_mut(&mut self, id: u32) -> &mut Surface {
        match self.objects.get_mut(&id) {
            Some(Object::Surface(surface)) => surface,
            _ => unreachable!("not a surface"),
        }
    }

    /// wl_surface's requests.
    fn surface(&mut self, id: u32, opcode: u16, args: &mut Args) -> Result<(), Fail> {
        match opcode {
            // destroy
            0 => {
                if let Some(window) = self.surface_mut(id).window.take() {
                    window.close();
                }
                let root = self.root_of(id);
                self.detach(id);
                for child in core::mem::take(&mut self.surface_mut(id).children) {
                    if let Some(Object::Surface(child)) = self.objects.get_mut(&child) {
                        child.parent = None;
                    }
                }
                if root != id {
                    self.present(root);
                }
                for on in [&mut self.focused, &mut self.keyboard_on, &mut self.pointer_on] {
                    if *on == Some(id) {
                        *on = None;
                    }
                }
                for callback in core::mem::take(&mut self.surface_mut(id).waiting) {
                    self.done(callback);
                }
                if let Some(viewport) = self.surface_mut(id).viewport
                    && let Some(Object::Viewport { surface }) = self.objects.get_mut(&viewport)
                {
                    *surface = 0;
                }
                self.delete(id);
            }
            // attach
            1 => {
                let buffer = args.object()?;
                self.surface_mut(id).attached = Some((buffer != 0).then_some(buffer));
            }
            // frame
            3 => {
                let callback = args.object()?;
                self.add(callback, Object::Callback)?;
                self.surface_mut(id).frames.push(callback);
            }
            // commit
            6 => self.commit(id)?,
            // damage, set_opaque_region, set_input_region,
            // set_buffer_transform, set_buffer_scale, damage_buffer, offset
            2 | 4 | 5 | 7..=10 => {}
            _ => return Err(Fail(id, INVALID_METHOD, "no such request")),
        }
        Ok(())
    }

    /// wl_surface.commit: what was attached and asked for takes effect.
    fn commit(&mut self, id: u32) -> Result<(), Fail> {
        let surface = self.surface_mut(id);
        let (attached, frames, xdg) = (surface.attached.take(), core::mem::take(&mut surface.frames), surface.xdg);
        // Its viewport's asks take effect too.
        let recrop = match surface.pending_crop.take() {
            Some(crop) if crop != surface.crop => {
                surface.crop = crop;
                true
            }
            _ => false,
        };
        // Its role's side: the geometry set for this commit; the first
        // configure, after the first commit (which has no buffer).
        let mut first_configure = false;
        if let Some(xdg) = xdg
            && let Some(Object::XdgSurface(state)) = self.objects.get_mut(&xdg)
        {
            if let Some(pending) = state.pending_geometry.take() {
                state.geometry = Some(pending);
            }
            if state.toplevel.is_some() || state.popup.is_some() {
                first_configure = !state.configured;
                state.configured = true;
            }
        }
        if first_configure && let Some(xdg) = xdg {
            self.configure(xdg, 0, 0, state::ACTIVATED);
        }
        match attached {
            Some(Some(buffer_id)) => {
                let Some(Object::Buffer(buffer)) = self.objects.get(&buffer_id) else {
                    return Err(Fail(id, INVALID_OBJECT, "that isn't a buffer"));
                };
                let buffer = buffer.clone();
                let (width, height) = (buffer.width as usize, buffer.height as usize);
                let surface = self.surface_mut(id);
                let mut picture = core::mem::take(&mut surface.picture);
                picture.resize(width * height, 0);
                for row in 0..height {
                    let line = &mut picture[row * width..][..width];
                    let bytes = unsafe { core::slice::from_raw_parts_mut(line.as_mut_ptr().cast::<u8>(), width * 4) };
                    buffer.memory.read_at(buffer.offset + row as u64 * buffer.stride as u64, bytes);
                }
                surface.show(picture, (width, height));
                surface.alpha = buffer.format == ARGB8888;
                // Copied: the program may have it back.
                self.send(Event::new(buffer_id, 0));
            }
            Some(None) => {
                let surface = self.surface_mut(id);
                (surface.picture, surface.size) = (Vec::new(), (0, 0));
                (surface.uncropped, surface.uncropped_size) = (Vec::new(), (0, 0));
                if let Some(window) = surface.window.take() {
                    window.close();
                }
            }
            // The same picture, cut or scaled anew.
            None if recrop && self.surface_mut(id).size != (0, 0) => {
                let surface = self.surface_mut(id);
                let (picture, size) = if surface.uncropped.is_empty() {
                    (core::mem::take(&mut surface.picture), surface.size)
                } else {
                    (core::mem::take(&mut surface.uncropped), surface.uncropped_size)
                };
                surface.show(picture, size);
            }
            None => {}
        }
        // The window it's part of shows it as it is now.
        let root = self.root_of(id);
        if self.present(root) {
            self.surface_mut(root).waiting.extend(frames);
        } else {
            for callback in frames {
                self.done(callback);
            }
        }
        Ok(())
    }

    /// The surface at the bottom of `id`'s subsurfaces: the window's.
    fn root_of(&self, mut id: u32) -> u32 {
        for _ in 0..MAX_DEPTH * 2 {
            match self.objects.get(&id) {
                Some(Object::Surface(Surface { parent: Some(parent), .. })) => id = *parent,
                // A popup's: its parent's.
                Some(Object::Surface(Surface { xdg: Some(xdg), .. })) => match self.popup_of_xdg(*xdg) {
                    Some(popup) => match self.objects.get(&popup.parent) {
                        Some(Object::XdgSurface(parent)) => id = parent.surface,
                        _ => break,
                    },
                    None => break,
                },
                _ => break,
            }
        }
        id
    }

    /// The popup xdg_surface `xdg` is, if it's one.
    fn popup_of_xdg(&self, xdg: u32) -> Option<&Popup> {
        let Some(Object::XdgSurface(state)) = self.objects.get(&xdg) else { return None };
        match self.objects.get(&state.popup?) {
            Some(Object::Popup(popup)) => Some(popup),
            _ => None,
        }
    }

    /// Where xdg_surface `xdg`'s window geometry's top left is in its
    /// window's picture: a toplevel's is the picture's; a popup's, where
    /// it's placed.
    fn origin_of(&self, xdg: u32) -> (i32, i32) {
        self.popup_of_xdg(xdg).map_or((0, 0), |popup| (popup.rect.0, popup.rect.1))
    }

    /// The size of the picture of the window surface `root` is: its
    /// window geometry's (or its picture's).
    fn window_size(&self, root: u32) -> Option<(i32, i32)> {
        let Some(Object::Surface(surface)) = self.objects.get(&root) else { return None };
        let (bw, bh) = (surface.size.0 as i32, surface.size.1 as i32);
        if bw == 0 || bh == 0 {
            return None;
        }
        let geometry = match surface.xdg.and_then(|xdg| self.objects.get(&xdg)) {
            Some(Object::XdgSurface(state)) => state.geometry,
            _ => None,
        };
        Some(match geometry {
            Some((x, y, w, h)) if w > 0 && h > 0 && x >= 0 && y >= 0 && x < bw && y < bh => (w.min(bw - x), h.min(bh - y)),
            _ => (bw, bh),
        })
    }

    /// Places popup `id` by its rules, within its window.
    fn place_popup(&mut self, id: u32) {
        let Some(Object::Popup(popup)) = self.objects.get(&id) else { return };
        let (parent, placement) = (popup.parent, popup.placement);
        let origin = self.origin_of(parent);
        let parent_surface = match self.objects.get(&parent) {
            Some(Object::XdgSurface(state)) => state.surface,
            _ => return,
        };
        let area = self.window_size(self.root_of(parent_surface)).unwrap_or((i32::MAX / 2, i32::MAX / 2));
        let rect = place(&placement, origin, area);
        if let Some(Object::Popup(popup)) = self.objects.get_mut(&id) {
            popup.rect = rect;
        }
    }

    /// The popups shown on the window of surface `root`, bottom to top.
    fn popups_of(&self, root: u32) -> Vec<u32> {
        self.popups
            .iter()
            .copied()
            .filter(|popup| match self.objects.get(popup) {
                Some(Object::Popup(found)) => self.root_of(found.surface) == root,
                _ => false,
            })
            .collect()
    }

    /// The surface under (x, y) in the window of surface `root` (a popup's
    /// over the window's), and the point on it (fixed-point).
    fn surface_at(&self, root: u32, x: i32, y: i32) -> (u32, i32, i32) {
        for popup in self.popups_of(root).into_iter().rev() {
            let Some(Object::Popup(found)) = self.objects.get(&popup) else { continue };
            let (px, py, pw, ph) = found.rect;
            if x >= px && y >= py && x < px + pw && y < py + ph {
                let (gx, gy) = match self.objects.get(&found.xdg_surface) {
                    Some(Object::XdgSurface(XdgSurface { geometry: Some((gx, gy, _, _)), .. })) => (*gx, *gy),
                    _ => (0, 0),
                };
                return (found.surface, (x - px + gx) * 256, (y - py + gy) * 256);
            }
        }
        let (sx, sy) = self.on_surface(root, x, y);
        (root, sx, sy)
    }

    /// The topmost popup of surface `root`'s window that holds the
    /// keyboard: its surface.
    fn grabbing(&self, root: u32) -> Option<u32> {
        self.popups_of(root).into_iter().rev().find_map(|popup| match self.objects.get(&popup) {
            Some(Object::Popup(found)) if found.grabbed => Some(found.surface),
            _ => None,
        })
    }

    /// Closes the popups of surface `root`'s window (a click elsewhere):
    /// each is told (the topmost first), and the window shown without.
    fn dismiss(&mut self, root: u32) {
        for popup in self.popups_of(root).into_iter().rev() {
            self.send(Event::new(popup, 1));
            self.forget_popup(popup);
        }
        if self.focused == Some(root) {
            self.keyboard_enter(root);
        }
        self.present(root);
    }

    /// Popup `id` is gone (or dismissed): it's drawn and given input no
    /// more.
    fn forget_popup(&mut self, id: u32) {
        self.popups.retain(|&popup| popup != id);
        let surface = match self.objects.get(&id) {
            Some(Object::Popup(found)) => found.surface,
            _ => return,
        };
        // (Without a word: its surface may be going too.)
        for on in [&mut self.keyboard_on, &mut self.pointer_on] {
            if *on == Some(surface) {
                *on = None;
            }
        }
    }

    /// xdg_popup's requests.
    fn popup(&mut self, id: u32, opcode: u16, args: &mut Args) -> Result<(), Fail> {
        let Some(Object::Popup(found)) = self.objects.get(&id) else { return Ok(()) };
        let (surface, xdg) = (found.surface, found.xdg_surface);
        let root = self.root_of(surface);
        match opcode {
            // destroy: the window shown without it, the keyboard back.
            0 => {
                self.forget_popup(id);
                if let Some(Object::XdgSurface(state)) = self.objects.get_mut(&xdg) {
                    state.popup = None;
                }
                self.delete(id);
                if self.focused == Some(root) {
                    let to = self.grabbing(root).unwrap_or(root);
                    self.keyboard_enter(to);
                }
                self.present(root);
            }
            // grab: it takes the keyboard (and a click elsewhere closes it).
            1 => {
                if let Some(Object::Popup(found)) = self.objects.get_mut(&id) {
                    found.grabbed = true;
                }
                if self.focused == Some(root) {
                    self.keyboard_enter(surface);
                }
            }
            // reposition: placed again by another positioner's rules.
            2 => {
                let (positioner, token) = (args.object()?, args.uint()?);
                let Some(Object::Positioner(placement)) = self.objects.get(&positioner) else {
                    return Err(Fail(id, 0, "that isn't a positioner"));
                };
                let placement = *placement;
                if let Some(Object::Popup(found)) = self.objects.get_mut(&id) {
                    found.placement = placement;
                }
                self.place_popup(id);
                self.send(Event::new(id, 2).uint(token));
                self.configure(xdg, 0, 0, 0);
            }
            _ => return Err(Fail(id, INVALID_METHOD, "no such request")),
        }
        Ok(())
    }

    /// Takes surface `id` off the surface it's a subsurface of.
    fn detach(&mut self, id: u32) {
        let Some(Object::Surface(surface)) = self.objects.get_mut(&id) else { return };
        let Some(parent) = surface.parent.take() else { return };
        if let Some(Object::Surface(parent)) = self.objects.get_mut(&parent) {
            parent.children.retain(|&child| child != id);
        }
    }

    /// Puts subsurface `id` just above (or below) `sibling` among its
    /// parent's subsurfaces (the parent itself: at the bottom).
    fn restack(&mut self, id: u32, sibling: u32, above: bool) {
        let Some(Object::Surface(Surface { parent: Some(parent), .. })) = self.objects.get(&id) else { return };
        let parent = *parent;
        let children = &mut self.surface_mut(parent).children;
        children.retain(|&child| child != id);
        let at = match children.iter().position(|&child| child == sibling) {
            Some(at) => if above { at + 1 } else { at },
            None => 0,
        };
        children.insert(at, id);
    }

    /// Shows surface `root` (with its subsurfaces) in its window, making
    /// the window if it hasn't one yet: once it's an acknowledged toplevel
    /// with a picture. Returns whether it's shown.
    fn present(&mut self, root: u32) -> bool {
        let Some(Object::Surface(surface)) = self.objects.get(&root) else { return false };
        let Some(Object::XdgSurface(state)) = surface.xdg.and_then(|xdg| self.objects.get(&xdg)) else { return false };
        let Some(toplevel) = state.toplevel.filter(|_| state.acked) else { return false };
        let (bw, bh) = (surface.size.0 as i32, surface.size.1 as i32);
        if bw == 0 || bh == 0 {
            return false;
        }
        // The window is the part its geometry says (without shadows).
        let (gx, gy, width, height) = match state.geometry {
            Some((x, y, w, h)) if w > 0 && h > 0 && x >= 0 && y >= 0 && x < bw && y < bh => (x, y, w.min(bw - x), h.min(bh - y)),
            _ => (0, 0, bw, bh),
        };
        let (width, height) = (width as usize, height as usize);
        // (Drawn after hearing the last configure.)
        let current = state.heard == state.sent;
        let decorated = surface.decorated;
        let (window, new) = match &surface.window {
            Some(window) => (window.clone(), false),
            None => (Window::new(self.pid), true),
        };
        let popups: Vec<(u32, (i32, i32))> = self
            .popups_of(root)
            .into_iter()
            .filter_map(|popup| match self.objects.get(&popup) {
                Some(Object::Popup(found)) => {
                    let (px, py) = (found.rect.0, found.rect.1);
                    let (gx, gy) = match self.objects.get(&found.xdg_surface) {
                        Some(Object::XdgSurface(XdgSurface { geometry: Some((gx, gy, _, _)), acked: true, .. })) => (*gx, *gy),
                        Some(Object::XdgSurface(XdgSurface { acked: true, .. })) => (0, 0),
                        _ => return None,
                    };
                    Some((found.surface, (px - gx, py - gy)))
                }
                _ => None,
            })
            .collect();
        let this = &*self;
        window.present(width, height, current, |picture| {
            this.draw(root, (-gx, -gy), picture, (width, height), 0);
            // Its popups over it, each as their alpha says.
            for &(surface, at) in &popups {
                this.draw(surface, at, picture, (width, height), 1);
            }
        });
        if new {
            self.surface_mut(root).window = Some(window.clone());
            window.set_decorated(decorated);
            let (title, name) = match self.objects.get(&toplevel) {
                Some(Object::Toplevel { title, name, min_size, max_size, maximize, .. }) => {
                    // What it asked for before it was on screen.
                    window.set_min_size(min_size.0, min_size.1);
                    window.set_max_size(max_size.0, max_size.1);
                    if *maximize {
                        window.request(Request::Maximize(true));
                    }
                    (title.clone(), name.clone())
                }
                _ => (String::new(), String::new()),
            };
            let title = match (title.is_empty(), name.is_empty()) {
                (false, _) => title,
                (true, false) => name.clone(),
                (true, true) => String::from("Linux program"),
            };
            NEW_WINDOWS.lock().push((window, title, width, height, name));
            desktop::stir();
        }
        true
    }

    /// Draws surface `id`'s picture with its top left at `at` in `out`
    /// (`size` big), and its subsurfaces over it: the window's own picture
    /// as it is, the rest blended by their alpha.
    fn draw(&self, id: u32, at: (i32, i32), out: &mut [u32], size: (usize, usize), depth: usize) {
        let Some(Object::Surface(surface)) = self.objects.get(&id) else { return };
        let (w, h) = surface.size;
        let blend = depth > 0 && surface.alpha;
        for row in 0..h as i32 {
            let y = at.1 + row;
            if y < 0 || y >= size.1 as i32 {
                continue;
            }
            let (from, to) = (at.0.max(0), (at.0 + w as i32).min(size.0 as i32));
            if from >= to {
                continue;
            }
            let source = &surface.picture[row as usize * w + (from - at.0) as usize..][..(to - from) as usize];
            let target = &mut out[y as usize * size.0 + from as usize..][..(to - from) as usize];
            if blend {
                for (pixel, &over) in target.iter_mut().zip(source) {
                    *pixel = over_pixel(over, *pixel);
                }
            } else {
                target.copy_from_slice(source);
            }
        }
        if depth < MAX_DEPTH {
            for &child in &surface.children {
                if let Some(Object::Surface(sub)) = self.objects.get(&child) {
                    self.draw(child, (at.0 + sub.position.0, at.1 + sub.position.1), out, size, depth + 1);
                }
            }
        }
    }

    /// Sends xdg_surface `xdg` a configure: its toplevel's size (0 by 0:
    /// the program picks) and states (`state`'s bits), then the serial to
    /// acknowledge.
    fn configure(&mut self, xdg: u32, width: i32, height: i32, states: u32) {
        let Some(Object::XdgSurface(found)) = self.objects.get(&xdg) else { return };
        let (toplevel, popup) = (found.toplevel, found.popup);
        if let Some(toplevel) = toplevel {
            // As a list of the states' numbers ("tiled" only from version 2).
            let highest = if self.wm_version >= 2 { 8 } else { 4 };
            let list: Vec<u8> = (1..=highest).filter(|n| states & 1 << n != 0).flat_map(|n: u32| n.to_le_bytes()).collect();
            self.send(Event::new(toplevel, 0).int(width).int(height).array(&list));
        }
        // A popup: where it is on its parent, and its size.
        if let Some(popup) = popup
            && let Some(Object::Popup(found)) = self.objects.get(&popup)
        {
            let (x, y, w, h) = found.rect;
            let (px, py) = self.origin_of(found.parent);
            self.send(Event::new(popup, 0).int(x - px).int(y - py).int(w).int(h));
        }
        let serial = self.next_serial();
        self.send(Event::new(xdg, 0).uint(serial));
        if let Some(Object::XdgSurface(found)) = self.objects.get_mut(&xdg) {
            found.sent = serial;
            if toplevel.is_some() {
                found.last = (width, height, states);
                found.resizing = (states & state::RESIZING != 0).then_some(serial);
            }
        }
    }

    /// Genesis draws surface `id`'s title bar, or its program does.
    fn set_decorated(&mut self, id: u32, decorated: bool) {
        if let Some(Object::Surface(surface)) = self.objects.get_mut(&id) {
            surface.decorated = decorated;
            if let Some(window) = &surface.window {
                window.set_decorated(decorated);
            }
        }
    }

    /// xdg_surface's requests.
    fn xdg_surface(&mut self, id: u32, opcode: u16, args: &mut Args) -> Result<(), Fail> {
        let Some(Object::XdgSurface(state)) = self.objects.get_mut(&id) else { return Ok(()) };
        match opcode {
            // destroy
            0 => {
                let surface = state.surface;
                if let Some(Object::Surface(surface)) = self.objects.get_mut(&surface) {
                    surface.xdg = None;
                }
                self.delete(id);
            }
            // get_toplevel
            1 => {
                let new = args.object()?;
                let surface = state.surface;
                if state.toplevel.is_some() {
                    return Err(Fail(id, 0, "it's a toplevel already"));
                }
                state.toplevel = Some(new);
                let toplevel = Object::Toplevel {
                    surface,
                    xdg_surface: id,
                    title: String::new(),
                    name: String::new(),
                    min_size: (1, 1),
                    max_size: (0, 0),
                    maximize: false,
                };
                self.add(new, toplevel)?;
            }
            // get_popup: placed now, shown once it's committed a picture.
            2 => {
                let (new, parent, positioner) = (args.object()?, args.object()?, args.object()?);
                let surface = state.surface;
                if state.toplevel.is_some() || state.popup.is_some() {
                    return Err(Fail(id, 0, "it has a role already"));
                }
                let Some(Object::Positioner(placement)) = self.objects.get(&positioner) else {
                    return Err(Fail(id, 0, "that isn't a positioner"));
                };
                let placement = *placement;
                if !matches!(self.objects.get(&parent), Some(Object::XdgSurface(_))) {
                    // (No parent: nowhere for it to be.)
                    return Err(Fail(id, 0, "a popup needs a parent"));
                }
                if let Some(Object::XdgSurface(state)) = self.objects.get_mut(&id) {
                    state.popup = Some(new);
                }
                let popup = Popup { xdg_surface: id, surface, parent, placement, rect: (0, 0, 0, 0), grabbed: false };
                self.add(new, Object::Popup(popup))?;
                self.popups.push(new);
                self.place_popup(new);
            }
            // set_window_geometry
            3 => state.pending_geometry = Some((args.int()?, args.int()?, args.int()?, args.int()?)),
            // ack_configure. A resize the desktop gave (to a program with its
            // own title bar: see `WaylandWindow::states`) is over once heard.
            4 => {
                let serial = args.uint()?;
                (state.acked, state.heard) = (true, serial);
                if let Some(resizing) = state.resizing
                    && serial.wrapping_sub(resizing) < 1 << 31
                {
                    state.resizing = None;
                    let (width, height, states) = state.last;
                    self.configure(id, width, height, states & !state::RESIZING);
                }
            }
            _ => return Err(Fail(id, INVALID_METHOD, "no such request")),
        }
        Ok(())
    }

    /// Where toplevel `id`'s window geometry starts on its surface.
    fn geometry_origin(&self, id: u32) -> (i32, i32) {
        let Some(Object::Toplevel { xdg_surface, .. }) = self.objects.get(&id) else { return (0, 0) };
        match self.objects.get(xdg_surface) {
            Some(Object::XdgSurface(XdgSurface { geometry: Some((x, y, _, _)), .. })) => (*x, *y),
            _ => (0, 0),
        }
    }

    /// The window of toplevel `id`, if it has one yet.
    fn window_of(&self, id: u32) -> Option<Arc<Window>> {
        let Some(Object::Toplevel { surface, .. }) = self.objects.get(&id) else { return None };
        match self.objects.get(surface) {
            Some(Object::Surface(surface)) => surface.window.clone(),
            _ => None,
        }
    }

    /// xdg_toplevel's requests.
    fn toplevel(&mut self, id: u32, opcode: u16, args: &mut Args) -> Result<(), Fail> {
        match opcode {
            // destroy: its window goes (and the keyboard and mouse with it).
            0 => {
                let Some(Object::Toplevel { surface, xdg_surface, .. }) = self.objects.get(&id) else { return Ok(()) };
                let (surface, xdg_surface) = (*surface, *xdg_surface);
                // The keyboard and mouse leave it without a word: a program
                // destroys its surface right after (in the same breath), so
                // by the time it read a `leave` naming it, the surface would
                // be gone at its end.
                for on in [&mut self.focused, &mut self.keyboard_on, &mut self.pointer_on] {
                    if *on == Some(surface) {
                        *on = None;
                    }
                }
                if let Some(Object::Surface(surface)) = self.objects.get_mut(&surface)
                    && let Some(window) = surface.window.take()
                {
                    window.close();
                }
                if let Some(Object::XdgSurface(state)) = self.objects.get_mut(&xdg_surface) {
                    state.toplevel = None;
                }
                self.delete(id);
            }
            // set_title
            2 => {
                let title: String = args.string()?.unwrap_or("").chars().take(64).collect();
                if let Some(window) = self.window_of(id) {
                    window.set_title(&title);
                }
                if let Some(Object::Toplevel { title: kept, .. }) = self.objects.get_mut(&id) {
                    *kept = title;
                }
            }
            // set_app_id
            3 => {
                let name: String = args.string()?.unwrap_or("").chars().take(64).collect();
                if let Some(Object::Toplevel { name: kept, .. }) = self.objects.get_mut(&id) {
                    *kept = name;
                }
            }
            // show_window_menu: the desktop's menu for the window, at a
            // point on its surface (after a press there).
            4 => {
                let (_seat, serial, x, y) = (args.object()?, args.uint()?, args.int()?, args.int()?);
                if self.pressed.contains(&serial)
                    && let Some(window) = self.window_of(id)
                {
                    let (gx, gy) = self.geometry_origin(id);
                    window.request(Request::Menu(x - gx, y - gy));
                }
            }
            // move, resize: the desktop moves or resizes the window with the
            // mouse, for as long as the button pressed (`serial`) is held.
            5 | 6 => {
                let (_seat, serial) = (args.object()?, args.uint()?);
                let edges = if opcode == 6 { args.uint()? } else { 0 };
                if edges > 10 || edges & 3 == 3 || edges & 12 == 12 {
                    return Err(Fail(id, 0, "not a window's edge"));
                }
                if (opcode == 5 || edges != 0)
                    && self.pressed.contains(&serial)
                    && let Some(window) = self.window_of(id)
                {
                    window.request(if opcode == 5 { Request::Move } else { Request::Resize(edges) });
                }
            }
            // set_max_size, set_min_size (0: no limit).
            7 | 8 => {
                let (width, height) = (args.int()?, args.int()?);
                if width < 0 || height < 0 {
                    return Err(Fail(id, 2, "a size can't be less than nothing"));
                }
                let size = (width as usize, height as usize);
                if let Some(window) = self.window_of(id) {
                    if opcode == 7 {
                        window.set_max_size(size.0, size.1);
                    } else {
                        window.set_min_size(size.0, size.1);
                    }
                }
                if let Some(Object::Toplevel { min_size, max_size, .. }) = self.objects.get_mut(&id) {
                    *(if opcode == 7 { max_size } else { min_size }) = size;
                }
            }
            // set_maximized, unset_maximized: the desktop answers with a
            // configure.
            9 | 10 => match self.window_of(id) {
                Some(window) => window.request(Request::Maximize(opcode == 9)),
                None => {
                    if let Some(Object::Toplevel { maximize, .. }) = self.objects.get_mut(&id) {
                        *maximize = opcode == 9;
                    }
                }
            },
            // set_minimized: into the dock.
            13 => {
                if let Some(window) = self.window_of(id) {
                    window.request(Request::Minimize);
                }
            }
            // set_parent, (un)set_fullscreen: not yet.
            1 | 11 | 12 => {}
            _ => return Err(Fail(id, INVALID_METHOD, "no such request")),
        }
        Ok(())
    }

    /// Offers the clipboard to its data device `device`: a new offer of it
    /// as text (none if it's empty), as its selection.
    fn offer_to(&mut self, device: u32) {
        if clipboard::with(|text| text.is_empty()) {
            self.send(Event::new(device, 5).uint(0));
            return;
        }
        let offer = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(SERVER_IDS);
        self.objects.insert(offer, Object::DataOffer);
        self.send(Event::new(device, 0).uint(offer));
        for kind in TEXT_TYPES {
            self.send(Event::new(offer, 0).string(kind));
        }
        self.send(Event::new(device, 5).uint(offer));
    }

    /// The clipboard has changed since it was last offered to it: offered
    /// again, to each of its data devices.
    fn offer_clipboard(&mut self) {
        let changes = clipboard::changes();
        if self.offered == Some(changes) {
            return;
        }
        self.offered = Some(changes);
        let devices: Vec<u32> = self.objects.iter().filter(|(_, object)| matches!(object, Object::DataDevice)).map(|(&id, _)| id).collect();
        for device in devices {
            self.offer_to(device);
        }
    }

    /// It copied (set_selection with `source`): what it has as text is read
    /// from it, into Genesis's clipboard.
    fn copy_from(&mut self, source: u32) {
        let Some(Object::DataSource { types }) = self.objects.get(&source) else { return };
        let Some(kind) = TEXT_TYPES.iter().find(|kind| types.iter().any(|t| t == *kind)) else { return };
        // (Asked again by the source it's reading: that's under way.)
        if self.fetching.as_ref().is_some_and(|(_, _, fetching)| *fetching == source) {
            return;
        }
        let (end, pipe) = crate::linux::kernel_pipe();
        self.out_files.push(end);
        self.send(Event::new(source, 1).string(kind));
        if let Some((older, _, _)) = self.fetching.replace((pipe, Vec::new(), source)) {
            self.draining.push(older);
        }
    }

    /// Notes the server's thread as waiting on what it's reading from it
    /// and writing to it.
    fn watch_transfers(&self) {
        if let Some((pipe, _, _)) = &self.fetching {
            pipe.watch();
        }
        for pipe in &self.draining {
            pipe.watch();
        }
        for (file, _, _) in &self.pastes {
            crate::linux::kernel_watch(file);
        }
    }

    /// Goes on reading what it copied, and writing what it pastes, as far
    /// as each goes now.
    fn transfer(&mut self) {
        self.draining.retain(|pipe| {
            let mut buffer = [0u8; 4096];
            loop {
                match pipe.read(&mut buffer) {
                    Arrived::Bytes(_) => {}
                    Arrived::Nothing => return true,
                    Arrived::End => return false,
                }
            }
        });
        if let Some((pipe, text, source)) = &mut self.fetching {
            let mut buffer = [0u8; 4096];
            loop {
                match pipe.read(&mut buffer) {
                    Arrived::Bytes(count) if text.len() + count <= clipboard::MAX => text.extend_from_slice(&buffer[..count]),
                    Arrived::Nothing => break,
                    // The end (or more than the clipboard holds): it's
                    // Genesis's clipboard now, and its own copy is done with.
                    _ => {
                        let source = *source;
                        clipboard::set(text);
                        self.fetching = None;
                        if matches!(self.objects.get(&source), Some(Object::DataSource { .. })) {
                            self.send(Event::new(source, 2));
                        }
                        break;
                    }
                }
            }
        }
        self.pastes.retain_mut(|(file, text, at)| match crate::linux::kernel_write(file, &text[*at..]) {
            Some(count) => {
                *at += count;
                *at < text.len()
            }
            None => false,
        });
    }

    fn keyboards(&self) -> Vec<u32> {
        self.objects.iter().filter(|(_, object)| matches!(object, Object::Keyboard)).map(|(&id, _)| id).collect()
    }

    /// Its pointers, and their versions.
    fn pointers(&self) -> Vec<(u32, u32)> {
        self.objects
            .iter()
            .filter_map(|(&id, object)| match object {
                Object::Pointer { version } => Some((id, *version)),
                _ => None,
            })
            .collect()
    }

    /// Its keyboards are on `surface` from now on (and no longer on
    /// another), with no keys held (as far as it knows: the desktop tells
    /// it only of keys that go down while it has the keyboard).
    fn keyboard_enter(&mut self, surface: u32) {
        if self.keyboard_on == Some(surface) {
            return;
        }
        self.keyboard_leave();
        let modifiers = if keyboard::caps_lock() { keyboard::MOD_CAPS } else { 0 };
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 1).uint(serial).uint(surface).array(&[]));
        }
        self.keyboard_on = Some(surface);
        self.modifiers_told = u32::MAX;
        self.tell_modifiers(modifiers);
    }

    /// Tells its keyboards the modifier keys held (Genesis's bits), if
    /// that's changed: as the keymap has them, Caps Lock locked.
    fn tell_modifiers(&mut self, modifiers: u32) {
        if modifiers == self.modifiers_told {
            return;
        }
        self.modifiers_told = modifiers;
        let bit = |genesis: u32, xkb: u32| if modifiers & genesis != 0 { xkb } else { 0 };
        let held = bit(keyboard::MOD_SHIFT, keymap::SHIFT) | bit(keyboard::MOD_CTRL, keymap::CONTROL) | bit(keyboard::MOD_ALT, keymap::ALT);
        let locked = bit(keyboard::MOD_CAPS, keymap::LOCK);
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 4).uint(serial).uint(held).uint(0).uint(locked).uint(0));
        }
    }

    fn keyboard_leave(&mut self) {
        let Some(surface) = self.keyboard_on.take() else { return };
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 2).uint(serial).uint(surface));
        }
    }

    /// Key `code` went down (or came up) on `surface` at `time`, with
    /// `modifiers` (Genesis's bits) held after. The modifier keys come
    /// after a modifier key or a key coming up, before any other key.
    fn key(&mut self, surface: u32, code: u32, pressed: bool, modifiers: u32, time: u32) {
        self.keyboard_enter(surface);
        if crate::linux::tracing("keys") {
            let change = if pressed { "down" } else { "up" };
            crate::serial::write_fmt(format_args!("keys: wayland {}: key {code} {change} at {time} ms, modifiers {modifiers:#x}\n", self.pid));
        }
        let modifier_key = matches!(code, 29 | 42 | 54 | 56 | 58 | 97 | 100);
        if pressed && !modifier_key {
            self.tell_modifiers(modifiers);
        }
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 3).uint(serial).uint(time).uint(code).uint(pressed as u32));
        }
        self.tell_modifiers(modifiers);
    }

    /// Where a point in a window's picture is on its surface (fixed-point):
    /// the picture is the part its geometry says.
    fn on_surface(&self, surface: u32, x: i32, y: i32) -> (i32, i32) {
        let xdg = match self.objects.get(&surface) {
            Some(Object::Surface(state)) => state.xdg,
            _ => None,
        };
        let (dx, dy) = match xdg.and_then(|xdg| self.objects.get(&xdg)) {
            Some(Object::XdgSurface(XdgSurface { geometry: Some((gx, gy, _, _)), .. })) => (*gx, *gy),
            _ => (0, 0),
        };
        ((x + dx) * 256, (y + dy) * 256)
    }

    fn pointer_frame(&mut self, pointer: u32, version: u32) {
        if version >= 5 {
            self.send(Event::new(pointer, 5));
        }
    }

    /// The mouse over `surface` at (sx, sy) (fixed-point, on it): its
    /// pointers enter it, or move there.
    fn pointer_motion(&mut self, surface: u32, sx: i32, sy: i32) {
        let entering = self.pointer_on != Some(surface);
        if entering {
            self.pointer_leave();
            self.pointer_on = Some(surface);
        }
        let time = now_ms();
        for (pointer, version) in self.pointers() {
            if entering {
                let serial = self.next_serial();
                self.send(Event::new(pointer, 0).uint(serial).uint(surface).int(sx).int(sy));
            } else {
                self.send(Event::new(pointer, 2).uint(time).int(sx).int(sy));
            }
            self.pointer_frame(pointer, version);
        }
    }

    fn pointer_leave(&mut self) {
        let Some(surface) = self.pointer_on.take() else { return };
        for (pointer, version) in self.pointers() {
            let serial = self.next_serial();
            self.send(Event::new(pointer, 1).uint(serial).uint(surface));
            self.pointer_frame(pointer, version);
        }
    }

    /// Passes on what the user did to its windows.
    fn handle_happened(&mut self) {
        let windows: Vec<(u32, Arc<Window>)> = self
            .objects
            .iter()
            .filter_map(|(&id, object)| match object {
                Object::Surface(Surface { window: Some(window), .. }) => Some((id, window.clone())),
                _ => None,
            })
            .collect();
        for (surface, window) in windows {
            for happened in window.take_happened() {
                let xdg = match self.objects.get(&surface) {
                    Some(Object::Surface(state)) => state.xdg,
                    _ => None,
                };
                let toplevel = xdg.and_then(|xdg| match self.objects.get(&xdg) {
                    Some(Object::XdgSurface(state)) => state.toplevel,
                    _ => None,
                });
                match happened {
                    Happened::Configure(width, height, states) => {
                        // (Its menus are closed: they'd be in the wrong place.)
                        if !self.popups_of(surface).is_empty() {
                            self.dismiss(surface);
                        }
                        if let Some(xdg) = xdg {
                            self.configure(xdg, width as i32, height as i32, states);
                        }
                    }
                    Happened::Close => {
                        if let Some(toplevel) = toplevel {
                            self.send(Event::new(toplevel, 1));
                        }
                    }
                    Happened::Shown => {
                        for callback in core::mem::take(&mut self.surface_mut(surface).waiting) {
                            self.done(callback);
                        }
                    }
                    Happened::Focus(true) => {
                        self.focused = Some(surface);
                        let to = self.grabbing(surface).unwrap_or(surface);
                        self.keyboard_enter(to);
                    }
                    Happened::Focus(false) => {
                        if self.focused == Some(surface) {
                            self.focused = None;
                        }
                        if self.keyboard_on.is_some_and(|on| self.root_of(on) == surface) {
                            self.keyboard_leave();
                        }
                        // Another window clicked: its menus close.
                        if self.grabbing(surface).is_some() {
                            self.dismiss(surface);
                        }
                    }
                    // (To a popup that holds the keyboard, if there is one.)
                    Happened::Key(code, pressed, modifiers, time) => {
                        let to = self.grabbing(surface).unwrap_or(surface);
                        self.key(to, code, pressed, modifiers, time);
                    }
                    Happened::Modifiers(modifiers) => {
                        if self.keyboard_on.is_some_and(|on| self.root_of(on) == surface) {
                            self.tell_modifiers(modifiers);
                        }
                    }
                    Happened::Motion(x, y) => {
                        let (to, sx, sy) = self.surface_at(surface, x, y);
                        self.pointer_motion(to, sx, sy);
                    }
                    Happened::Button(x, y, button, pressed) => {
                        let (to, sx, sy) = self.surface_at(surface, x, y);
                        // A click off the menus closes them (and is theirs).
                        if pressed && to == surface && self.grabbing(surface).is_some() {
                            self.dismiss(surface);
                            continue;
                        }
                        self.pointer_motion(to, sx, sy);
                        let time = now_ms();
                        self.pressed.clear();
                        for (pointer, version) in self.pointers() {
                            let serial = self.next_serial();
                            self.send(Event::new(pointer, 3).uint(serial).uint(time).uint(button).uint(pressed as u32));
                            self.pointer_frame(pointer, version);
                            if pressed {
                                self.pressed.push(serial);
                            }
                        }
                    }
                    Happened::Scroll(rows) => {
                        if self.pointer_on.is_some_and(|on| self.root_of(on) == surface) {
                            let time = now_ms();
                            // (The desktop scrolls by rows, a few a notch.)
                            let notches = (rows / crate::mouse::NOTCH_ROWS).clamp(-8, 8);
                            let notches = if notches == 0 { rows.signum() } else { notches };
                            for (pointer, version) in self.pointers() {
                                if version >= 5 {
                                    // A wheel; how many notches.
                                    self.send(Event::new(pointer, 6).uint(0));
                                    self.send(Event::new(pointer, 8).uint(0).int(notches));
                                }
                                self.send(Event::new(pointer, 4).uint(time).uint(0).int(notches * SCROLL_STEP * 256));
                                self.pointer_frame(pointer, version);
                            }
                        }
                    }
                    Happened::Left => {
                        if self.pointer_on.is_some_and(|on| self.root_of(on) == surface) {
                            self.pointer_leave();
                        }
                    }
                }
            }
        }
    }
}
