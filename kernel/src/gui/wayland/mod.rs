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
//! as its Linux key code pressed and let go, with the modifiers held, read
//! with the keymap the program is given (keymap.rs, in shared memory); the
//! mouse as it moves over the window, its left button and its wheel.
//!
//! What's there so far: wl_display, wl_registry, wl_callback,
//! wl_compositor, wl_surface, wl_region, wl_shm (ARGB8888 and XRGB8888;
//! alpha is ignored), wl_shm_pool, wl_buffer, wl_output, wl_seat,
//! wl_keyboard, wl_pointer, xdg-shell's xdg_wm_base, xdg_surface,
//! xdg_toplevel (a title, a name, a smallest size, and the user resizing
//! and closing it) and xdg_positioner, and xdg-decoration (Genesis draws
//! the title bar). Taken, but doing nothing yet (programs need them
//! there): wl_data_device_manager (the clipboard and dragging) and
//! wl_subcompositor (subsurfaces, which aren't drawn). Not yet: popups (one
//! is dismissed at once), scaling, the right and middle buttons.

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

use spin::Mutex;

use self::window::{Happened, WaylandWindow, Window};
use self::wire::{Args, Bad, Event};
use super::apps::NewWindow;
use super::icons::Icon;
use crate::files::{OpenFile, Shared};
use crate::linux::SharedMemory;
use crate::linux::unix::{self, UnixSocket};
use crate::{console, interrupts, scheduler};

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
const GLOBALS: [(u32, &str, u32); 8] = [
    (1, "wl_compositor", 5),
    (2, "wl_shm", 1),
    (3, "xdg_wm_base", 5),
    (4, "wl_output", 3),
    (5, "wl_seat", 5),
    (6, "zxdg_decoration_manager_v1", 1),
    (7, "wl_data_device_manager", 3),
    (8, "wl_subcompositor", 1),
];

// wl_display's errors.
const INVALID_OBJECT: u32 = 0;
const INVALID_METHOD: u32 = 1;

// wl_shm's formats.
const ARGB8888: u32 = 0;
const XRGB8888: u32 = 1;

/// xdg_toplevel's state "activated" (shown as in front).
const ACTIVATED: u32 = 4;
/// The left button (Linux's BTN_LEFT).
const BUTTON_LEFT: u32 = 0x110;
/// How far a notch of the wheel scrolls, in a surface's pixels.
const SCROLL_STEP: i32 = 15;
/// xdg-decoration's mode: Genesis draws the title bar.
const SERVER_SIDE: u32 = 2;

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
            client.read();
            client.handle_happened();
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
    Toplevel { surface: u32, xdg_surface: u32, title: String, name: String },
    Positioner,
    Popup,
    Output,
    /// A seat, and its keyboards and pointers: at the version the seat
    /// was bound at.
    Seat { version: u32 },
    Keyboard,
    Pointer { version: u32 },
    Touch,
    DecorationManager,
    Decoration,
    DataDeviceManager,
    DataSource,
    DataDevice,
    Subcompositor,
    Subsurface,
}

struct XdgSurface {
    surface: u32,
    toplevel: Option<u32>,
    /// The first configure has been sent, and acknowledged.
    configured: bool,
    acked: bool,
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
        }
    }

    fn send(&mut self, event: Event) {
        self.output.extend_from_slice(&event.finish());
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    /// The object `id` is gone: the program may use its number again.
    fn delete(&mut self, id: u32) {
        self.objects.remove(&id);
        self.send(Event::new(1, 1).uint(id));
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
            (Object::Compositor, 0) => {
                let surface = Surface { attached: None, frames: Vec::new(), waiting: Vec::new(), xdg: None, window: None };
                self.add(args.object()?, Object::Surface(surface))?;
            }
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
                let buffer_object = Buffer { memory, offset: offset as u64, width: width as u32, height: height as u32, stride: stride as u32 };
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
            // wl_buffer, wl_region, xdg_positioner, xdg_popup: destroy
            // (and the rest, let be).
            (Object::Buffer(_) | Object::Region | Object::Positioner | Object::Popup, 0) => self.delete(id),
            (Object::Region | Object::Positioner | Object::Popup, _) => {}
            // wl_surface.
            (Object::Surface(_), _) => self.surface(id, opcode, &mut args)?,
            // xdg_wm_base: destroy, create_positioner, get_xdg_surface, pong.
            (Object::WmBase, 0) => self.delete(id),
            (Object::WmBase, 1) => self.add(args.object()?, Object::Positioner)?,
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
                let xdg = XdgSurface { surface, toplevel: None, configured: false, acked: false, geometry: None, pending_geometry: None };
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
                // Keys are pressed and let go at once: no repeating of its own.
                if version >= 4 {
                    self.send(Event::new(keyboard, 5).int(0).int(600));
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
            // zxdg_decoration_manager_v1: destroy, get_toplevel_decoration.
            (Object::DecorationManager, 0) | (Object::Decoration, 0) => self.delete(id),
            (Object::DecorationManager, 1) => {
                let decoration = args.object()?;
                self.add(decoration, Object::Decoration)?;
                self.send(Event::new(decoration, 0).uint(SERVER_SIDE));
            }
            // zxdg_toplevel_decoration_v1: set_mode, unset_mode: Genesis
            // draws it, whatever the program would like.
            (Object::Decoration, 1 | 2) => self.send(Event::new(id, 0).uint(SERVER_SIDE)),
            // wl_data_device_manager: create_data_source, get_data_device.
            // The clipboard and dragging aren't there yet: what's offered
            // goes nowhere.
            (Object::DataDeviceManager, 0) => self.add(args.object()?, Object::DataSource)?,
            (Object::DataDeviceManager, 1) => self.add(args.object()?, Object::DataDevice)?,
            // wl_data_source: offer, destroy, set_actions.
            (Object::DataSource, 1) => self.delete(id),
            (Object::DataSource, 0 | 2) => {}
            // wl_data_device: start_drag (cancelled at once), set_selection,
            // release.
            (Object::DataDevice, 0) => {
                let source = args.object()?;
                if matches!(self.objects.get(&source), Some(Object::DataSource)) {
                    self.send(Event::new(source, 2));
                }
            }
            (Object::DataDevice, 1) => {}
            (Object::DataDevice, 2) => self.delete(id),
            // wl_subcompositor: destroy, get_subsurface. A subsurface's
            // pictures aren't drawn yet (it's let be, as a surface with no
            // role).
            (Object::Subcompositor, 0) => self.delete(id),
            (Object::Subcompositor, 1) => self.add(args.object()?, Object::Subsurface)?,
            // wl_subsurface: destroy, and its place and syncing.
            (Object::Subsurface, 0) => self.delete(id),
            (Object::Subsurface, 1..=5) => {}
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
            3 => self.add(new, Object::WmBase)?,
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
                for on in [&mut self.focused, &mut self.keyboard_on, &mut self.pointer_on] {
                    if *on == Some(id) {
                        *on = None;
                    }
                }
                for callback in core::mem::take(&mut self.surface_mut(id).waiting) {
                    self.done(callback);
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
        // Its role's side: the geometry set for this commit; the first
        // configure, after the first commit (which has no buffer).
        let mut toplevel = None;
        let mut geometry = None;
        let mut first_configure = false;
        if let Some(xdg) = xdg
            && let Some(Object::XdgSurface(state)) = self.objects.get_mut(&xdg)
        {
            if let Some(pending) = state.pending_geometry.take() {
                state.geometry = Some(pending);
            }
            geometry = state.geometry;
            if state.toplevel.is_some() {
                first_configure = !state.configured;
                state.configured = true;
                if state.acked {
                    toplevel = state.toplevel;
                }
            }
        }
        if first_configure && let Some(xdg) = xdg {
            self.configure(xdg, 0, 0);
        }
        let mut shown = false;
        match attached {
            Some(Some(buffer_id)) => {
                let Some(Object::Buffer(buffer)) = self.objects.get(&buffer_id) else {
                    return Err(Fail(id, INVALID_OBJECT, "that isn't a buffer"));
                };
                let buffer = buffer.clone();
                if let Some(toplevel) = toplevel {
                    self.show(id, toplevel, &buffer, geometry);
                    shown = true;
                }
                // Copied (or not shown at all): the program may have it back.
                self.send(Event::new(buffer_id, 0));
            }
            Some(None) => {
                if let Some(window) = self.surface_mut(id).window.take() {
                    window.close();
                }
            }
            None => {}
        }
        if shown {
            self.surface_mut(id).waiting.extend(frames);
        } else {
            for callback in frames {
                self.done(callback);
            }
        }
        Ok(())
    }

    /// Puts a buffer's picture (the window's part of it) in the window of
    /// surface `id`, making the window if it hasn't one yet.
    fn show(&mut self, id: u32, toplevel: u32, buffer: &Buffer, geometry: Option<(i32, i32, i32, i32)>) {
        let (bw, bh) = (buffer.width as i32, buffer.height as i32);
        let (x, y, width, height) = match geometry {
            Some((x, y, w, h)) if w > 0 && h > 0 && x >= 0 && y >= 0 && x < bw && y < bh => (x, y, w.min(bw - x), h.min(bh - y)),
            _ => (0, 0, bw, bh),
        };
        let (width, height) = (width as usize, height as usize);
        let pid = self.pid;
        let (title, name) = match self.objects.get(&toplevel) {
            Some(Object::Toplevel { title, name, .. }) => (title.clone(), name.clone()),
            _ => (String::new(), String::new()),
        };
        let surface = self.surface_mut(id);
        let (window, new) = match &surface.window {
            Some(window) => (window.clone(), false),
            None => {
                let window = Window::new(pid);
                surface.window = Some(window.clone());
                (window, true)
            }
        };
        window.present(width, height, |picture| {
            for row in 0..height {
                let at = buffer.offset + (y as u64 + row as u64) * buffer.stride as u64 + x as u64 * 4;
                let line = &mut picture[row * width..][..width];
                let bytes = unsafe { core::slice::from_raw_parts_mut(line.as_mut_ptr().cast::<u8>(), width * 4) };
                buffer.memory.read_at(at, bytes);
            }
        });
        if new {
            let title = match (title.is_empty(), name.is_empty()) {
                (false, _) => title,
                (true, false) => name.clone(),
                (true, true) => String::from("Linux program"),
            };
            NEW_WINDOWS.lock().push((window, title, width, height, name));
        }
    }

    /// Sends xdg_surface `xdg` a configure: its toplevel's size (0 by 0:
    /// the program picks) and state, then the serial to acknowledge.
    fn configure(&mut self, xdg: u32, width: i32, height: i32) {
        let Some(Object::XdgSurface(state)) = self.objects.get(&xdg) else { return };
        if let Some(toplevel) = state.toplevel {
            self.send(Event::new(toplevel, 0).int(width).int(height).array(&ACTIVATED.to_le_bytes()));
        }
        let serial = self.next_serial();
        self.send(Event::new(xdg, 0).uint(serial));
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
                self.add(new, Object::Toplevel { surface, xdg_surface: id, title: String::new(), name: String::new() })?;
            }
            // get_popup: not yet; it's dismissed at once.
            2 => {
                let new = args.object()?;
                self.add(new, Object::Popup)?;
                self.send(Event::new(new, 1));
            }
            // set_window_geometry
            3 => state.pending_geometry = Some((args.int()?, args.int()?, args.int()?, args.int()?)),
            // ack_configure
            4 => state.acked = true,
            _ => return Err(Fail(id, INVALID_METHOD, "no such request")),
        }
        Ok(())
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
            // set_min_size
            8 => {
                let (width, height) = (args.int()?, args.int()?);
                if let Some(window) = self.window_of(id) {
                    window.set_min_size(width.max(1) as usize, height.max(1) as usize);
                }
            }
            // set_parent, set_app_id, show_window_menu, move, resize,
            // set_max_size, (un)set_maximized, (un)set_fullscreen,
            // set_minimized: not yet.
            1 | 4..=7 | 9..=13 => {}
            _ => return Err(Fail(id, INVALID_METHOD, "no such request")),
        }
        Ok(())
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

    /// Its keyboards are on `surface` from now on (and no longer on another).
    fn keyboard_enter(&mut self, surface: u32) {
        if self.keyboard_on == Some(surface) {
            return;
        }
        self.keyboard_leave();
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 1).uint(serial).uint(surface).array(&[]));
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 4).uint(serial).uint(0).uint(0).uint(0).uint(0));
        }
        self.keyboard_on = Some(surface);
    }

    fn keyboard_leave(&mut self) {
        let Some(surface) = self.keyboard_on.take() else { return };
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 2).uint(serial).uint(surface));
        }
    }

    /// Key `code` pressed and let go on `surface`, with `modifiers` held.
    fn key(&mut self, surface: u32, code: u32, modifiers: u32) {
        self.keyboard_enter(surface);
        let time = now_ms();
        for keyboard in self.keyboards() {
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 4).uint(serial).uint(modifiers).uint(0).uint(0).uint(0));
            for pressed in [1, 0] {
                let serial = self.next_serial();
                self.send(Event::new(keyboard, 3).uint(serial).uint(time).uint(code).uint(pressed));
            }
            let serial = self.next_serial();
            self.send(Event::new(keyboard, 4).uint(serial).uint(0).uint(0).uint(0).uint(0));
        }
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

    /// The mouse at (x, y) in `surface`'s window: its pointers enter it,
    /// or move there.
    fn pointer_motion(&mut self, surface: u32, x: i32, y: i32) {
        let (sx, sy) = self.on_surface(surface, x, y);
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
                    Happened::Resized(width, height) => {
                        if let Some(xdg) = xdg {
                            self.configure(xdg, width as i32, height as i32);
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
                        self.keyboard_enter(surface);
                    }
                    Happened::Focus(false) => {
                        if self.focused == Some(surface) {
                            self.focused = None;
                        }
                        if self.keyboard_on == Some(surface) {
                            self.keyboard_leave();
                        }
                    }
                    Happened::Key(code, modifiers) => self.key(surface, code, modifiers),
                    Happened::Motion(x, y) => self.pointer_motion(surface, x, y),
                    Happened::Button(x, y, pressed) => {
                        self.pointer_motion(surface, x, y);
                        let time = now_ms();
                        for (pointer, version) in self.pointers() {
                            let serial = self.next_serial();
                            self.send(Event::new(pointer, 3).uint(serial).uint(time).uint(BUTTON_LEFT).uint(pressed as u32));
                            self.pointer_frame(pointer, version);
                        }
                    }
                    Happened::Scroll(rows) => {
                        if self.pointer_on == Some(surface) {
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
                        if self.pointer_on == Some(surface) {
                            self.pointer_leave();
                        }
                    }
                }
            }
        }
    }
}
