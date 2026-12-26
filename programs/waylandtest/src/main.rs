//! A Wayland program of Genesis's own, to check the desktop's Wayland
//! server as a Linux program would use it: no library, only Linux's system
//! calls, and Wayland's messages written and read by hand. It connects to
//! the socket WAYLAND_DISPLAY names (in XDG_RUNTIME_DIR), finds what the
//! server offers, makes shared memory (memfd_create) and buffers in it,
//! opens a window (xdg-shell) and draws an animated picture in it, a frame
//! each time the last one is shown. It ends with `waylandtest: PASS` or
//! `waylandtest: FAIL`.
//!
//! `waylandtest N` then keeps its window open N seconds (or until it's
//! closed), redrawing it at whatever size the user makes it.
//!
//! It makes no decoration object, so its window has no title bar of
//! Genesis's: its picture is all of it, as Wine's windows are. It asks to
//! be maximized and back, as a program's own maximize button would.
//!
//! It also puts a half-clear square over its picture (a subsurface),
//! copies text and pastes it back (the clipboard, which is Genesis's: what
//! it copied is left there, `echo pasted from the clipboard`), and opens a
//! menu (an xdg_popup) at its bottom right, where it doesn't fit: the
//! server must flip it up and left.
//!
//! `waylandtest keys TEXT` checks the keyboard and the mouse instead: the
//! keymap it's given, that typing TEXT (and Enter) in its window gives
//! TEXT, each key going down and then coming up, that it's told to repeat
//! keys held itself (repeat_info), that the mouse moving onto it, clicking
//! and turning the wheel
//! is heard; that Genesis draws its title bar (xdg-decoration); and that a
//! menu opened at the mouse takes the keyboard, and a click outside it
//! closes it.

#![no_std]
#![no_main]

use core::arch::{asm, naked_asm};
use core::fmt::{self, Write};

// memcpy, memset and the rest, which a C library would give.
#[path = "../../../user/src/mem.rs"]
mod mem;

const READ: u64 = 0;
const WRITE: u64 = 1;
const POLL: u64 = 7;
const MMAP: u64 = 9;
const MUNMAP: u64 = 11;
const SOCKET: u64 = 41;
const CONNECT: u64 = 42;
const SENDMSG: u64 = 46;
const CLOSE: u64 = 3;
const PIPE: u64 = 22;
const RECVMSG: u64 = 47;
const FTRUNCATE: u64 = 77;
const CLOCK_GETTIME: u64 = 228;
const EXIT_GROUP: u64 = 231;
const MEMFD_CREATE: u64 = 319;

/// A Linux system call.
unsafe fn syscall(number: u64, a: [u64; 6]) -> i64 {
    let result: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number as i64 => result,
            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2], in("r10") a[3], in("r8") a[4], in("r9") a[5],
            lateout("rcx") _, lateout("r11") _,
            options(nostack),
        );
    }
    result
}

fn sys(number: u64, a: &[u64]) -> i64 {
    let mut args = [0u64; 6];
    args[..a.len()].copy_from_slice(a);
    unsafe { syscall(number, args) }
}

struct Out;

impl Write for Out {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        sys(WRITE, &[1, text.as_ptr() as u64, text.len() as u64]);
        Ok(())
    }
}

macro_rules! say {
    ($($arg:tt)*) => { let _ = writeln!(Out, $($arg)*); };
}

static mut FAILED: bool = false;

fn check(ok: bool, what: fmt::Arguments) {
    say!("waylandtest: {} {what}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        unsafe { FAILED = true };
    }
}

fn finish() -> ! {
    let failed = unsafe { FAILED };
    say!("waylandtest: {}", if failed { "FAIL" } else { "PASS" });
    sys(EXIT_GROUP, &[failed as u64]);
    unreachable!()
}

/// Linux starts the program with RSP at the number of arguments.
#[unsafe(naked)]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    naked_asm!("mov rdi, rsp", "and rsp, -16", "call {start}", "ud2", start = sym start);
}

/// A C string as text.
unsafe fn text(at: u64) -> &'static str {
    let mut len = 0;
    while unsafe { *((at + len) as *const u8) } != 0 {
        len += 1;
    }
    core::str::from_utf8(unsafe { core::slice::from_raw_parts(at as *const u8, len as usize) }).unwrap_or("?")
}

/// Milliseconds, by the monotonic clock.
fn now_ms() -> u64 {
    let mut time = [0u64; 2];
    sys(CLOCK_GETTIME, &[1, time.as_mut_ptr() as u64]);
    time[0] * 1000 + time[1] / 1_000_000
}

// The objects' numbers (the client picks them).
const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const COMPOSITOR: u32 = 4;
const SHM: u32 = 5;
const WM_BASE: u32 = 6;
const OUTPUT: u32 = 7;
const POOL: u32 = 8;
const BUFFERS: [u32; 2] = [9, 10];
const SURFACE: u32 = 11;
const XDG_SURFACE: u32 = 12;
const TOPLEVEL: u32 = 13;
const SEAT: u32 = 14;
const DECORATIONS: u32 = 15;
const DECORATION: u32 = 16;
const KEYBOARD: u32 = 17;
const POINTER: u32 = 18;
// (Numbered above the frame callbacks', which count up from 20.)
const DATA_MANAGER: u32 = 100_000;
const DATA_DEVICE: u32 = 100_001;
const DATA_SOURCE: u32 = 100_002;
const SUBCOMPOSITOR: u32 = 100_003;
const SQUARE_SURFACE: u32 = 100_004;
const SQUARE: u32 = 100_005;
const SQUARE_BUFFER: u32 = 100_006;
const POSITIONER: u32 = 100_007;
const MENU_XDG: u32 = 100_008;
const MENU_SURFACE: u32 = 100_009;
const MENU: u32 = 100_010;
const MENU_BUFFER: u32 = 100_011;
const VIEWPORTER: u32 = 100_012;
const VIEWPORT: u32 = 100_013;
const MENU_WIDTH: usize = 120;
const MENU_HEIGHT: usize = 80;
/// What it copies (and leaves on the clipboard), and the square's side.
const COPIED: &[u8] = b"echo pasted from the clipboard";
const SQUARE_SIDE: usize = 96;

/// The US layout by Linux key code (as Genesis's keyboard has it).
const NORMAL: &[u8; 58] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8; 58] = b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";
/// Frame callbacks are numbered from here up, a new one each frame.
const FIRST_CALLBACK: u32 = 20;

/// The window's size, at first; the most it may become.
const WIDTH: usize = 480;
const HEIGHT: usize = 320;
const MAX_WIDTH: usize = 1920;
const MAX_HEIGHT: usize = 1080;

/// A request being put together.
struct Message {
    bytes: [u8; 256],
    len: usize,
}

impl Message {
    fn new(object: u32, opcode: u16) -> Message {
        let mut message = Message { bytes: [0; 256], len: 8 };
        message.bytes[0..4].copy_from_slice(&object.to_le_bytes());
        message.bytes[4..8].copy_from_slice(&(opcode as u32).to_le_bytes());
        message
    }

    fn uint(mut self, value: u32) -> Message {
        self.bytes[self.len..self.len + 4].copy_from_slice(&value.to_le_bytes());
        self.len += 4;
        self
    }

    fn int(self, value: i32) -> Message {
        self.uint(value as u32)
    }

    fn string(mut self, text: &str) -> Message {
        let len = text.len() + 1;
        self = self.uint(len as u32);
        self.bytes[self.len..self.len + text.len()].copy_from_slice(text.as_bytes());
        self.len += len.next_multiple_of(4);
        self
    }

    /// The message, its size put in.
    fn done(mut self) -> Message {
        let word = u32::from_le_bytes([self.bytes[4], self.bytes[5], self.bytes[6], self.bytes[7]]) | (self.len as u32) << 16;
        self.bytes[4..8].copy_from_slice(&word.to_le_bytes());
        self
    }
}

/// What it knows of the connection and its window.
struct Client {
    socket: i64,
    /// What's arrived and not handled yet.
    input: [u8; 8192],
    filled: usize,
    /// What the server offers: wl_compositor, wl_shm, xdg_wm_base,
    /// wl_output, wl_seat, zxdg_decoration_manager_v1 (their numbers, 0
    /// until seen).
    globals: [u32; 9],
    /// The clipboard: asked for what it copied; its copy done with; the
    /// offer it's been given last, and whether it's text.
    copy_asked: bool,
    copy_done: bool,
    offer: u32,
    offer_text: bool,
    /// Files that came with what's arrived, not taken yet.
    fds: [i64; 8],
    fd_count: usize,
    /// The keymap: whether it was good, and its size.
    keymap: Option<bool>,
    keymap_size: u32,
    decoration_mode: u32,
    keyboard_in: bool,
    /// The surface the keyboard's on.
    keyboard_on: u32,
    /// The menu: where its configure put it, that configure's serial, and
    /// whether it's been closed (popup_done).
    menu_at: Option<(i32, i32, i32, i32)>,
    menu_configure: u32,
    menu_done: bool,
    shift: bool,
    typed: [u8; 64],
    typed_len: usize,
    enter_pressed: bool,
    /// The keys down, by Linux key code; whether one went down when it
    /// was down already, or came up when it wasn't; and repeat_info's rate
    /// and delay.
    keys_down: [u64; 4],
    keys_muddled: bool,
    repeat: (i32, i32),
    pointer_in: Option<(i32, i32)>,
    pointer_moves: u32,
    /// Where the mouse is now (on the surface it's on).
    pointer_at: (i32, i32),
    buttons: [bool; 2],
    scrolled: i32,
    synced: bool,
    xrgb: bool,
    screen: (i32, i32),
    /// The last configure's serial (0: none waiting to be acknowledged),
    /// the size it asked for (0: ours to pick), and whether it said the
    /// window is maximized.
    configure: u32,
    asked: (i32, i32),
    maximized: bool,
    /// The callback that's done once the last picture is shown.
    callback: u32,
    callback_done: bool,
    released: [bool; 2],
    closed: bool,
    error: bool,
}

impl Client {
    fn send(&self, message: Message) {
        let message = message.done();
        sys(WRITE, &[self.socket as u64, message.bytes.as_ptr() as u64, message.len as u64]);
    }

    /// Sends a request with a file (SCM_RIGHTS).
    fn send_with_file(&self, message: Message, fd: i64) {
        let message = message.done();
        let mut piece = [message.bytes.as_ptr() as u64, message.len as u64];
        let control = [20u64, 1 | 1 << 32, fd as u32 as u64];
        let header = [0u64, 0, piece.as_mut_ptr() as u64, 1, control.as_ptr() as u64, 24, 0];
        sys(SENDMSG, &[self.socket as u64, header.as_ptr() as u64, 0]);
    }

    /// Waits up to `ms` for events, and handles them. False if the
    /// connection ended.
    fn pump(&mut self, ms: i64) -> bool {
        let mut asked = [self.socket as u32 as u64 | 1 << 32];
        if sys(POLL, &[asked.as_mut_ptr() as u64, 1, ms as u64]) <= 0 {
            return true;
        }
        // (recvmsg: files come only with it.)
        let mut piece = [self.input[self.filled..].as_mut_ptr() as u64, (self.input.len() - self.filled) as u64];
        let mut control = [0u64; 8];
        let mut header = [0u64, 0, piece.as_mut_ptr() as u64, 1, control.as_mut_ptr() as u64, 64, 0];
        let got = sys(RECVMSG, &[self.socket as u64, header.as_mut_ptr() as u64, 0x4000_0000]);
        if got <= 0 {
            return false;
        }
        if header[5] >= 20 && control[1] == 1 | 1 << 32 {
            let count = ((control[0] - 16) / 4) as usize;
            for i in 0..count {
                let word = control[2 + i / 2];
                let fd = if i % 2 == 0 { word as u32 } else { (word >> 32) as u32 };
                if self.fd_count < self.fds.len() {
                    self.fds[self.fd_count] = fd as i32 as i64;
                    self.fd_count += 1;
                }
            }
        }
        self.filled += got as usize;
        let mut at = 0;
        while self.filled - at >= 8 {
            let word = |i: usize| u32::from_le_bytes([self.input[i], self.input[i + 1], self.input[i + 2], self.input[i + 3]]);
            let (object, header) = (word(at), word(at + 4));
            let (size, opcode) = ((header >> 16) as usize, header & 0xFFFF);
            if size < 8 || self.filled - at < size {
                break;
            }
            let args: [u32; 8] = core::array::from_fn(|i| if at + 8 + i * 4 + 4 <= at + size { word(at + 8 + i * 4) } else { 0 });
            self.event(object, opcode, &args, at + 8, size - 8);
            at += size;
        }
        self.input.copy_within(at..self.filled, 0);
        self.filled -= at;
        true
    }

    fn event(&mut self, object: u32, opcode: u32, args: &[u32; 8], at: usize, len: usize) {
        match (object, opcode) {
            (DISPLAY, 0) => {
                let why = core::str::from_utf8(&self.input[at + 12..at + len]).unwrap_or("?").trim_end_matches('\0');
                say!("waylandtest: the server says object {} broke the protocol ({}): {why}", args[0], args[1]);
                self.error = true;
            }
            (REGISTRY, 0) => {
                // global: name, interface (a string), version.
                let length = args[1] as usize;
                let interface = core::str::from_utf8(&self.input[at + 8..at + 8 + length - 1]).unwrap_or("");
                let slot = match interface {
                    "wl_compositor" => 0,
                    "wl_shm" => 1,
                    "xdg_wm_base" => 2,
                    "wl_output" => 3,
                    "wl_seat" => 4,
                    "zxdg_decoration_manager_v1" => 5,
                    "wl_data_device_manager" => 6,
                    "wl_subcompositor" => 7,
                    "wp_viewporter" => 8,
                    _ => return,
                };
                self.globals[slot] = args[0];
            }
            (SYNC, 0) => self.synced = true,
            (SHM, 0) => self.xrgb |= args[0] == 1,
            (WM_BASE, 0) => self.send(Message::new(WM_BASE, 3).uint(args[0])),
            (OUTPUT, 1) => self.screen = (args[1] as i32, args[2] as i32),
            (XDG_SURFACE, 0) => self.configure = args[0],
            (TOPLEVEL, 0) => {
                // configure: a size, and an array of states (1: maximized).
                self.asked = (args[0] as i32, args[1] as i32);
                let count = (args[2] as usize / 4).min(5);
                self.maximized = args[3..3 + count].contains(&1);
            }
            (TOPLEVEL, 1) => self.closed = true,
            (9 | 10, 0) => self.released[(object - 9) as usize] = true,
            (DATA_SOURCE, 1) => {
                // send: what it copied, written into the file beside it.
                if self.fd_count > 0 {
                    self.fd_count -= 1;
                    let fd = self.fds[0];
                    self.fds.copy_within(1.., 0);
                    sys(WRITE, &[fd as u64, COPIED.as_ptr() as u64, COPIED.len() as u64]);
                    sys(CLOSE, &[fd as u64]);
                    self.copy_asked = true;
                }
            }
            (DATA_SOURCE, 2) => self.copy_done = true,
            (MENU, 0) => self.menu_at = Some((args[0] as i32, args[1] as i32, args[2] as i32, args[3] as i32)),
            (MENU, 1) => self.menu_done = true,
            (MENU_XDG, 0) => self.menu_configure = args[0],
            (DATA_DEVICE, 0) => {
                self.offer = args[0];
                self.offer_text = false;
            }
            (DATA_DEVICE, 5) => self.offer = args[0],
            (offer, 0) if offer == self.offer && offer != 0 => {
                let length = args[0] as usize;
                self.offer_text |= &self.input[at + 4..at + 4 + length.saturating_sub(1)] == b"text/plain;charset=utf-8";
            }
            (DECORATION, 0) => self.decoration_mode = args[0],
            (KEYBOARD, 0) => {
                // keymap: its format, its file (beside the message), its size.
                self.keymap_size = args[1];
                let fd = if self.fd_count > 0 {
                    self.fd_count -= 1;
                    let fd = self.fds[0];
                    self.fds.copy_within(1.., 0);
                    fd
                } else {
                    -1
                };
                let mapped = if fd >= 0 { sys(MMAP, &[0, args[1] as u64, 1, 2, fd as u64, 0]) } else { -1 };
                let good = args[0] == 1 && mapped > 0 && {
                    let text = unsafe { core::slice::from_raw_parts(mapped as *const u8, args[1] as usize) };
                    text.starts_with(b"xkb_keymap {") && text.last() == Some(&0) && text.windows(12).any(|w| w == b"<AC01> = 38;")
                };
                if mapped > 0 {
                    sys(MUNMAP, &[mapped as u64, args[1] as u64]);
                }
                self.keymap = Some(good);
            }
            (KEYBOARD, 1) => {
                self.keyboard_in = true;
                self.keyboard_on = args[1];
            }
            // (Leaving, every key counts as up.)
            (KEYBOARD, 2) => {
                self.keyboard_in = false;
                self.keys_down = [0; 4];
            }
            (KEYBOARD, 3) => {
                let code = args[2] as usize % 256;
                let (word, bit) = (code / 64, 1u64 << (code % 64));
                let pressed = args[3] == 1;
                self.keys_muddled |= (self.keys_down[word] & bit != 0) == pressed;
                self.keys_down[word] ^= bit;
                let table = if self.shift { SHIFTED } else { NORMAL };
                match table.get(code) {
                    _ if !pressed => {}
                    Some(b'\n') => self.enter_pressed = true,
                    Some(&c) if c >= b' ' && self.typed_len < self.typed.len() => {
                        self.typed[self.typed_len] = c;
                        self.typed_len += 1;
                    }
                    _ => {}
                }
            }
            (KEYBOARD, 5) => self.repeat = (args[0] as i32, args[1] as i32),
            (KEYBOARD, 4) => self.shift = args[1] & 1 != 0,
            (POINTER, 0) => {
                self.pointer_in = Some((args[2] as i32 / 256, args[3] as i32 / 256));
                self.pointer_at = (args[2] as i32 / 256, args[3] as i32 / 256);
            }
            (POINTER, 1) => self.pointer_in = None,
            (POINTER, 2) => {
                self.pointer_moves += 1;
                self.pointer_at = (args[1] as i32 / 256, args[2] as i32 / 256);
            }
            (POINTER, 3) if args[2] == 0x110 => self.buttons[(args[3] == 0) as usize] = true,
            (POINTER, 4) => self.scrolled += args[2] as i32 / 256,
            (callback, 0) if callback == self.callback => self.callback_done = true,
            _ => {}
        }
    }

    /// Handles events until `ready` says so, or `ms` pass.
    fn until(&mut self, ms: u64, ready: impl Fn(&Client) -> bool) -> bool {
        let end = now_ms() + ms;
        while !ready(self) && !self.error {
            let left = end.saturating_sub(now_ms());
            if left == 0 || !self.pump(left as i64) {
                return false;
            }
        }
        ready(self)
    }
}

/// Opens a menu on the window, `MENU_WIDTH` by `MENU_HEIGHT`: below and
/// right of `anchor` (a rectangle on the window), flipped or slid if it
/// doesn't fit there, and holding the keyboard and mouse if `grab`; then
/// draws it (from `offset` in the pool, `pixels`). Where it was put.
fn open_menu(client: &mut Client, pixels: &mut [u32], offset: usize, anchor: (i32, i32, i32, i32), grab: bool) -> Option<(i32, i32, i32, i32)> {
    let (w, h) = (MENU_WIDTH as i32, MENU_HEIGHT as i32);
    client.send(Message::new(WM_BASE, 1).uint(POSITIONER));
    client.send(Message::new(POSITIONER, 1).int(w).int(h));
    client.send(Message::new(POSITIONER, 2).int(anchor.0).int(anchor.1).int(anchor.2).int(anchor.3));
    // Hanging from the bottom right, growing down and right; it may slide
    // and flip (both ways) to fit.
    client.send(Message::new(POSITIONER, 3).uint(8));
    client.send(Message::new(POSITIONER, 4).uint(8));
    client.send(Message::new(POSITIONER, 5).uint(1 | 2 | 4 | 8));
    client.send(Message::new(COMPOSITOR, 0).uint(MENU_SURFACE));
    client.send(Message::new(WM_BASE, 2).uint(MENU_XDG).uint(MENU_SURFACE));
    client.send(Message::new(MENU_XDG, 2).uint(MENU).uint(XDG_SURFACE).uint(POSITIONER));
    client.send(Message::new(POSITIONER, 0));
    if grab {
        client.send(Message::new(MENU, 1).uint(SEAT).uint(0));
    }
    client.send(Message::new(MENU_SURFACE, 6));
    if !client.until(5000, |c| c.menu_configure != 0 && c.menu_at.is_some()) {
        return None;
    }
    client.send(Message::new(MENU_XDG, 4).uint(client.menu_configure));
    // A pale menu with a border, its first item lit.
    for y in 0..MENU_HEIGHT {
        for x in 0..MENU_WIDTH {
            let edge = x == 0 || y == 0 || x == MENU_WIDTH - 1 || y == MENU_HEIGHT - 1;
            pixels[y * MENU_WIDTH + x] = if edge {
                0xFF80_70A0
            } else if (6..30).contains(&y) && (4..MENU_WIDTH - 4).contains(&x) {
                0xFFD8_D0EC
            } else {
                0xFFF4_F1F8
            };
        }
    }
    client.send(Message::new(POOL, 0).uint(MENU_BUFFER).int(offset as i32).int(w).int(h).int(w * 4).uint(1));
    client.send(Message::new(MENU_SURFACE, 1).uint(MENU_BUFFER).int(0).int(0));
    client.send(Message::new(MENU_SURFACE, 6));
    client.synced = false;
    client.send(Message::new(DISPLAY, 0).uint(SYNC));
    client.until(5000, |c| c.synced);
    client.menu_at
}

/// Closes the menu (it's done with, its surface and buffer too).
fn close_menu(client: &mut Client) {
    client.send(Message::new(MENU, 0));
    client.send(Message::new(MENU_XDG, 0));
    client.send(Message::new(MENU_SURFACE, 0));
    client.send(Message::new(MENU_BUFFER, 0));
    client.synced = false;
    client.send(Message::new(DISPLAY, 0).uint(SYNC));
    client.until(5000, |c| c.synced);
}

/// Draws frame `frame` into `pixels` (`width` by `height`): a quiet
/// gradient, and a bar that sweeps across it.
fn draw(pixels: &mut [u32], width: usize, height: usize, frame: u32) {
    let bar = (frame as usize * 8) % width.max(1);
    for y in 0..height {
        let row = &mut pixels[y * width..][..width];
        let shade = (y * 96 / height.max(1)) as u32;
        for (x, pixel) in row.iter_mut().enumerate() {
            let (r, g, b) = (40 + shade / 2, 48 + shade / 3, 72 + shade);
            *pixel = if x >= bar && x < bar + 24 { 0x00E8_E4F0 } else { r << 16 | g << 8 | b };
        }
    }
}

extern "C" fn start(stack: *const u64) -> ! {
    let word = |i: usize| unsafe { *stack.add(i) };
    let argc = word(0) as usize;
    let first = if argc > 1 { unsafe { text(word(2)) } } else { "" };
    let keys = first == "keys";
    let expected = if keys && argc > 2 { unsafe { text(word(3)) } } else { "" };
    let hold: u64 = first.parse().unwrap_or(0);
    let (mut runtime, mut display) = ("", "");
    let mut at = argc + 2;
    while word(at) != 0 {
        let variable = unsafe { text(word(at)) };
        if let Some(value) = variable.strip_prefix("XDG_RUNTIME_DIR=") {
            runtime = value;
        } else if let Some(value) = variable.strip_prefix("WAYLAND_DISPLAY=") {
            display = value;
        }
        at += 1;
    }

    // Connect: XDG_RUNTIME_DIR/WAYLAND_DISPLAY.
    let mut address = [0u8; 110];
    address[0] = 1;
    let mut len = 2;
    for part in [runtime.as_bytes(), b"/", display.as_bytes()] {
        let end = (len + part.len()).min(108);
        address[len..end].copy_from_slice(&part[..end - len]);
        len = end;
    }
    let socket = sys(SOCKET, &[1, 1 | 0o2000000, 0]);
    let connected = sys(CONNECT, &[socket as u64, address.as_ptr() as u64, len as u64 + 1]);
    let path = core::str::from_utf8(&address[2..len]).unwrap_or("?");
    check(connected == 0, format_args!("connects to {path} (XDG_RUNTIME_DIR and WAYLAND_DISPLAY): {connected}"));
    if connected != 0 {
        finish();
    }
    let mut client = Client {
        socket,
        input: [0; 8192],
        filled: 0,
        globals: [0; 9],
        copy_asked: false,
        copy_done: false,
        offer: 0,
        offer_text: false,
        fds: [-1; 8],
        fd_count: 0,
        keymap: None,
        keymap_size: 0,
        decoration_mode: 0,
        keyboard_in: false,
        keyboard_on: 0,
        menu_at: None,
        menu_configure: 0,
        menu_done: false,
        shift: false,
        typed: [0; 64],
        typed_len: 0,
        enter_pressed: false,
        keys_down: [0; 4],
        keys_muddled: false,
        repeat: (-1, -1),
        pointer_in: None,
        pointer_moves: 0,
        pointer_at: (0, 0),
        buttons: [false; 2],
        scrolled: 0,
        synced: false,
        xrgb: false,
        screen: (0, 0),
        configure: 0,
        asked: (0, 0),
        maximized: false,
        callback: 0,
        callback_done: false,
        released: [false; 2],
        closed: false,
        error: false,
    };

    // What the server offers.
    client.send(Message::new(DISPLAY, 1).uint(REGISTRY));
    client.send(Message::new(DISPLAY, 0).uint(SYNC));
    let synced = client.until(5000, |c| c.synced);
    let found = client.globals.iter().all(|&name| name != 0);
    check(synced && found, format_args!("the registry offers wl_compositor, wl_shm, xdg_wm_base, wl_output, wl_seat, xdg-decoration, the clipboard, subsurfaces and viewports ({:?}); sync is answered", client.globals));
    if !found {
        finish();
    }
    let [compositor, shm, wm_base, output, seat, decorations, data, subcompositor, viewporter] = client.globals;
    client.send(Message::new(REGISTRY, 0).uint(compositor).string("wl_compositor").uint(4).uint(COMPOSITOR));
    client.send(Message::new(REGISTRY, 0).uint(shm).string("wl_shm").uint(1).uint(SHM));
    client.send(Message::new(REGISTRY, 0).uint(wm_base).string("xdg_wm_base").uint(2).uint(WM_BASE));
    client.send(Message::new(REGISTRY, 0).uint(output).string("wl_output").uint(2).uint(OUTPUT));
    client.synced = false;
    client.send(Message::new(DISPLAY, 0).uint(SYNC));
    client.until(5000, |c| c.synced);
    check(client.xrgb && client.screen.0 > 0, format_args!("wl_shm offers XRGB8888; wl_output's mode is {}x{}", client.screen.0, client.screen.1));

    // Shared memory for two buffers, as big as the window may become.
    let buffer_bytes = MAX_WIDTH * MAX_HEIGHT * 4;
    // (Two buffers, then the square's, then the menu's.)
    let menu_offset = buffer_bytes * 2 + SQUARE_SIDE * SQUARE_SIDE * 4;
    let pool_bytes = menu_offset + MENU_WIDTH * MENU_HEIGHT * 4;
    let memory = sys(MEMFD_CREATE, &[c"waylandtest".as_ptr() as u64, 1]);
    let sized = sys(FTRUNCATE, &[memory as u64, pool_bytes as u64]);
    let mapped = sys(MMAP, &[0, pool_bytes as u64, 3, 1, memory as u64, 0]);
    let ok = memory >= 0 && sized == 0 && mapped > 0;
    check(ok, format_args!("shared memory: memfd_create ({memory}), ftruncate, mmap MAP_SHARED"));
    if !ok {
        finish();
    }
    let pixels = |i: usize| unsafe { core::slice::from_raw_parts_mut((mapped as usize + i * buffer_bytes) as *mut u32, MAX_WIDTH * MAX_HEIGHT) };
    let menu_pixels = || unsafe { core::slice::from_raw_parts_mut((mapped as usize + menu_offset) as *mut u32, MENU_WIDTH * MENU_HEIGHT) };
    // (The file goes beside the message, not in it.)
    client.send_with_file(Message::new(SHM, 0).uint(POOL).int(pool_bytes as i32), memory);
    let make_buffers = |client: &Client, width: usize, height: usize| {
        for (i, &id) in BUFFERS.iter().enumerate() {
            client.send(Message::new(POOL, 0).uint(id).int((i * buffer_bytes) as i32).int(width as i32).int(height as i32).int(width as i32 * 4).uint(1));
        }
    };

    // A window.
    client.send(Message::new(COMPOSITOR, 0).uint(SURFACE));
    client.send(Message::new(WM_BASE, 2).uint(XDG_SURFACE).uint(SURFACE));
    client.send(Message::new(XDG_SURFACE, 1).uint(TOPLEVEL));
    client.send(Message::new(TOPLEVEL, 2).string("Wayland test"));
    client.send(Message::new(TOPLEVEL, 3).string("org.genesis.waylandtest"));
    if keys {
        client.send(Message::new(REGISTRY, 0).uint(seat).string("wl_seat").uint(5).uint(SEAT));
        client.send(Message::new(REGISTRY, 0).uint(decorations).string("zxdg_decoration_manager_v1").uint(1).uint(DECORATIONS));
        client.send(Message::new(DECORATIONS, 1).uint(DECORATION).uint(TOPLEVEL));
        client.send(Message::new(SEAT, 1).uint(KEYBOARD));
        client.send(Message::new(SEAT, 0).uint(POINTER));
    }
    client.send(Message::new(TOPLEVEL, 8).int(160).int(120));
    client.send(Message::new(SURFACE, 6));
    let configured = client.until(5000, |c| c.configure != 0);
    let serial = client.configure;
    check(configured, format_args!("the window is configured (serial {serial}, size {}x{}: ours to pick)", client.asked.0, client.asked.1));
    client.send(Message::new(XDG_SURFACE, 4).uint(serial));
    client.configure = 0;
    let (mut width, mut height) = (WIDTH, HEIGHT);
    make_buffers(&client, width, height);

    // Frames: each drawn when the last is shown.
    let mut next_callback = FIRST_CALLBACK;
    let mut frame = 0u32;
    let mut current = 0;
    let mut show = |client: &mut Client, width: usize, height: usize, frame: u32, current: usize| {
        draw(pixels(current), width, height, frame);
        client.callback = next_callback;
        client.callback_done = false;
        client.released[current] = false;
        next_callback += 1;
        client.send(Message::new(SURFACE, 1).uint(BUFFERS[current]).int(0).int(0));
        client.send(Message::new(SURFACE, 2).int(0).int(0).int(width as i32).int(height as i32));
        client.send(Message::new(SURFACE, 3).uint(client.callback));
        client.send(Message::new(SURFACE, 6));
    };
    show(&mut client, width, height, frame, current);
    let shown = client.until(10_000, |c| c.callback_done && c.released[0]);
    check(shown, format_args!("the first picture is shown: its frame callback done, its buffer given back"));
    let started = now_ms();
    let mut frames = 0;
    while frames < 60 && !client.error {
        frame += 1;
        current = 1 - current;
        show(&mut client, width, height, frame, current);
        if !client.until(5000, |c| c.callback_done) {
            break;
        }
        frames += 1;
    }
    let took = now_ms() - started;
    check(frames == 60, format_args!("{frames} more frames, each drawn when the last was shown: {took} ms"));
    if !keys {
        // Maximized, as its own maximize button would ask: the desktop
        // answers with the work area's size; then back to its own.
        let mut resize = |client: &mut Client, frame: u32, current: &mut usize| -> (usize, usize) {
            client.send(Message::new(XDG_SURFACE, 4).uint(client.configure));
            client.configure = 0;
            let (w, h) = ((client.asked.0.max(1) as usize).min(MAX_WIDTH), (client.asked.1.max(1) as usize).min(MAX_HEIGHT));
            for id in BUFFERS {
                client.send(Message::new(id, 0));
            }
            make_buffers(client, w, h);
            *current = 1 - *current;
            show(client, w, h, frame, *current);
            client.until(5000, |c| c.callback_done);
            (w, h)
        };
        client.send(Message::new(TOPLEVEL, 9));
        let maximized = client.until(5000, |c| c.configure != 0 && c.maximized);
        let (mw, mh) = client.asked;
        let fits = mw > WIDTH as i32 && mh > HEIGHT as i32 && mw <= client.screen.0 && mh <= client.screen.1;
        check(maximized && fits, format_args!("set_maximized: a configure saying it's maximized, at the work area's size ({mw}x{mh})"));
        if maximized {
            frame += 1;
            resize(&mut client, frame, &mut current);
        }
        client.send(Message::new(TOPLEVEL, 10));
        let back = client.until(5000, |c| c.configure != 0 && !c.maximized);
        let (bw, bh) = client.asked;
        check(back && (bw, bh) == (WIDTH as i32, HEIGHT as i32), format_args!("unset_maximized: a configure without it, back to {bw}x{bh}"));
        if back {
            frame += 1;
            (width, height) = resize(&mut client, frame, &mut current);
        }
    }
    if keys {
        check(client.decoration_mode == 2, format_args!("xdg-decoration: Genesis draws the title bar (mode {})", client.decoration_mode));
        let good = client.keymap == Some(true);
        check(good, format_args!("the keymap: XKB, {} bytes in shared memory, mapped privately", client.keymap_size));
        say!("waylandtest: type {expected} and Enter in its window, then click in it and turn the wheel");
        client.until(120_000, |c| c.enter_pressed);
        let typed = core::str::from_utf8(&client.typed[..client.typed_len]).unwrap_or("?");
        check(client.enter_pressed && typed == expected, format_args!("typed in its window, with Shift for capitals: \"{typed}\", then Enter"));
        let all_up = client.until(5000, |c| c.keys_down == [0; 4]);
        check(all_up && !client.keys_muddled, format_args!("each key went down, then came up"));
        let (rate, delay) = client.repeat;
        check(rate > 0 && delay > 0, format_args!("it repeats keys held itself: {rate} a second, after {delay} ms (repeat_info)"));
        let clicked = client.until(120_000, |c| c.buttons[0] && c.buttons[1]);
        let at = client.pointer_in.unwrap_or((-1, -1));
        check(clicked, format_args!("the mouse came onto it at ({}, {}) and the left button went down and up", at.0, at.1));
        let scrolled = client.until(30_000, |c| c.scrolled != 0);
        check(scrolled, format_args!("the wheel scrolled it {} pixels", client.scrolled));

        // A menu at the mouse, holding the keyboard; a click outside it
        // closes it.
        let (x, y) = client.pointer_at;
        let placed = open_menu(&mut client, menu_pixels(), menu_offset, (x, y, 1, 1), true);
        let (mx, my, _, _) = placed.unwrap_or((-1, -1, 0, 0));
        let held = client.until(3000, |c| c.keyboard_on == MENU_SURFACE);
        check(placed.is_some() && held, format_args!("a menu (xdg_popup) at the mouse ({x}, {y}): put at ({mx}, {my}), the keyboard its while it grabs"));
        say!("waylandtest: click in its window, outside the menu");
        let closed = client.until(60_000, |c| c.menu_done);
        let back = client.until(3000, |c| c.keyboard_on == SURFACE);
        check(closed && back, format_args!("a click outside it closed it (popup_done), and the keyboard came back to the window"));
        close_menu(&mut client);
    }
    if !keys {
        // A subsurface: a square, half clear, over the window's top left.
        client.send(Message::new(REGISTRY, 0).uint(subcompositor).string("wl_subcompositor").uint(1).uint(SUBCOMPOSITOR));
        client.send(Message::new(COMPOSITOR, 0).uint(SQUARE_SURFACE));
        client.send(Message::new(SUBCOMPOSITOR, 1).uint(SQUARE).uint(SQUARE_SURFACE).uint(SURFACE));
        client.send(Message::new(SQUARE, 1).int(24).int(24));
        let square = unsafe { core::slice::from_raw_parts_mut((mapped as usize + 2 * buffer_bytes) as *mut u32, SQUARE_SIDE * SQUARE_SIDE) };
        // Premultiplied: half clear, a warm orange.
        square.fill(0x8070_3810);
        client.send(Message::new(POOL, 0).uint(SQUARE_BUFFER).int((2 * buffer_bytes) as i32).int(SQUARE_SIDE as i32).int(SQUARE_SIDE as i32).int(SQUARE_SIDE as i32 * 4).uint(0));
        client.send(Message::new(SQUARE_SURFACE, 1).uint(SQUARE_BUFFER).int(0).int(0));
        client.send(Message::new(SQUARE_SURFACE, 6));
        client.send(Message::new(SURFACE, 6));
        client.synced = false;
        client.send(Message::new(DISPLAY, 0).uint(SYNC));
        client.until(5000, |c| c.synced);
        check(!client.error, format_args!("a subsurface: a half-clear square over the window's picture"));

        // A viewport (wp_viewporter, which Wine's windows need): the
        // square's top left quarter, shown twice its size (as big as the
        // whole square was).
        client.send(Message::new(REGISTRY, 0).uint(viewporter).string("wp_viewporter").uint(1).uint(VIEWPORTER));
        client.send(Message::new(VIEWPORTER, 1).uint(VIEWPORT).uint(SQUARE_SURFACE));
        let half = (SQUARE_SIDE as i32 / 2) << 8;
        client.send(Message::new(VIEWPORT, 1).int(0).int(0).int(half).int(half));
        client.send(Message::new(VIEWPORT, 2).int(SQUARE_SIDE as i32 * 2).int(SQUARE_SIDE as i32 * 2));
        client.send(Message::new(SQUARE_SURFACE, 6));
        client.send(Message::new(SURFACE, 6));
        client.synced = false;
        client.send(Message::new(DISPLAY, 0).uint(SYNC));
        client.until(5000, |c| c.synced);
        check(!client.error, format_args!("a viewport: the square's top left quarter, shown at twice the square's size"));

        // The clipboard: copied, read into Genesis's, offered back, pasted.
        client.send(Message::new(REGISTRY, 0).uint(seat).string("wl_seat").uint(5).uint(SEAT));
        client.send(Message::new(REGISTRY, 0).uint(data).string("wl_data_device_manager").uint(3).uint(DATA_MANAGER));
        client.send(Message::new(DATA_MANAGER, 1).uint(DATA_DEVICE).uint(SEAT));
        client.send(Message::new(DATA_MANAGER, 0).uint(DATA_SOURCE));
        client.send(Message::new(DATA_SOURCE, 0).string("text/plain;charset=utf-8"));
        client.send(Message::new(DATA_DEVICE, 1).uint(DATA_SOURCE).uint(0));
        let copied = client.until(5000, |c| c.copy_asked && c.copy_done && c.offer != 0 && c.offer_text);
        let mut ends = [0i32; 2];
        sys(PIPE, &[ends.as_mut_ptr() as u64]);
        client.send_with_file(Message::new(client.offer, 1).string("text/plain;charset=utf-8"), ends[1] as i64);
        sys(CLOSE, &[ends[1] as u64]);
        let mut pasted = [0u8; 64];
        let mut got = 0;
        loop {
            let read = sys(READ, &[ends[0] as u64, pasted[got..].as_mut_ptr() as u64, (64 - got) as u64]);
            if read <= 0 {
                break;
            }
            got += read as usize;
        }
        sys(CLOSE, &[ends[0] as u64]);
        let text = core::str::from_utf8(&pasted[..got]).unwrap_or("?");
        check(copied && &pasted[..got] == COPIED, format_args!("the clipboard: copied, taken into Genesis's, offered back and pasted: \"{text}\""));

        // A menu at the bottom right, where it doesn't fit below and right
        // of its anchor: it must be flipped up and left, into the window.
        let anchor = (WIDTH as i32 - 20, HEIGHT as i32 - 20, 10, 10);
        let placed = open_menu(&mut client, menu_pixels(), menu_offset, anchor, false);
        let want = (WIDTH as i32 - 20 - MENU_WIDTH as i32, HEIGHT as i32 - 20 - MENU_HEIGHT as i32, MENU_WIDTH as i32, MENU_HEIGHT as i32);
        let (mx, my, mw, mh) = placed.unwrap_or((-1, -1, 0, 0));
        check(placed == Some(want), format_args!("a menu (xdg_popup), where it doesn't fit: flipped up and left to ({mx}, {my}), {mw}x{mh}"));
    }
    check(!client.error, format_args!("no protocol errors"));
    let failed = unsafe { FAILED };
    say!("waylandtest: {}", if failed { "FAIL" } else { "PASS" });

    // Kept open: redrawn at whatever size it's made, until it's closed.
    let end = now_ms() + hold * 1000;
    while now_ms() < end && !client.closed && !client.error {
        if !client.pump(100) {
            break;
        }
        if client.configure != 0 {
            let (asked_width, asked_height) = client.asked;
            if asked_width > 0 && asked_height > 0 {
                (width, height) = ((asked_width as usize).min(MAX_WIDTH), (asked_height as usize).min(MAX_HEIGHT));
                for id in BUFFERS {
                    client.send(Message::new(id, 0));
                }
                make_buffers(&client, width, height);
            }
            client.send(Message::new(XDG_SURFACE, 4).uint(client.configure));
            client.configure = 0;
        }
        if client.callback_done {
            frame += 1;
            current = 1 - current;
            show(&mut client, width, height, frame, current);
        }
    }
    if client.closed {
        say!("waylandtest: its window was closed");
    }
    if !keys {
        close_menu(&mut client);
    }
    client.send(Message::new(TOPLEVEL, 0));
    client.send(Message::new(XDG_SURFACE, 0));
    client.send(Message::new(SURFACE, 0));
    sys(MUNMAP, &[mapped as u64, pool_bytes as u64]);
    sys(EXIT_GROUP, &[failed as u64]);
    unreachable!()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    say!("waylandtest: panic: {info}");
    sys(EXIT_GROUP, &[101]);
    loop {}
}
