//! What the Windows test programs share, with no C runtime: a window, its
//! messages, a clock, printing, sine and cosine, and the memory functions
//! the compiler may call.

#![allow(dead_code)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};

pub type Hwnd = *mut c_void;

#[repr(C)]
struct WndClassW {
    style: u32,
    wnd_proc: extern "system" fn(Hwnd, u32, usize, isize) -> isize,
    cls_extra: i32,
    wnd_extra: i32,
    instance: *mut c_void,
    icon: *mut c_void,
    cursor: *mut c_void,
    background: *mut c_void,
    menu_name: *const u16,
    class_name: *const u16,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: [i32; 2],
    private: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const WndClassW) -> u16;
    fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: *mut c_void, instance: *mut c_void, param: *mut c_void) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
    fn PeekMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn GetClientRect(hwnd: Hwnd, rect: *mut [i32; 4]) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn ExitProcess(code: u32) -> !;
    fn GetStdHandle(which: u32) -> *mut c_void;
    fn WriteFile(file: *mut c_void, data: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetEnvironmentVariableA(name: *const u8, buffer: *mut u8, size: u32) -> u32;
    fn Sleep(ms: u32);
}

#[unsafe(no_mangle)]
pub static _fltused: i32 = 0;

/// The prebuilt core library refers to this, though nothing here unwinds.
#[unsafe(no_mangle)]
pub extern "C" fn __CxxFrameHandler3() {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(to: *mut c_void, value: i32, n: usize) -> *mut c_void {
    for i in 0..n {
        unsafe { (to as *mut u8).add(i).write_volatile(value as u8) };
    }
    to
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, n: usize) -> *mut c_void {
    for i in 0..n {
        unsafe { (to as *mut u8).add(i).write_volatile((from as *const u8).add(i).read_volatile()) };
    }
    to
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, n: usize) -> *mut c_void {
    if (to as usize) < from as usize {
        unsafe { memcpy(to, from, n) }
    } else {
        for i in (0..n).rev() {
            unsafe { (to as *mut u8).add(i).write_volatile((from as *const u8).add(i).read_volatile()) };
        }
        to
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = unsafe { ((a as *const u8).add(i).read_volatile(), (b as *const u8).add(i).read_volatile()) };
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}

pub fn say(text: &[u8]) {
    let mut written = 0;
    unsafe { WriteFile(GetStdHandle(-11i32 as u32), text.as_ptr(), text.len() as u32, &mut written, null_mut()) };
}

/// A small line of text with numbers.
pub struct Line {
    bytes: [u8; 200],
    len: usize,
}

impl Line {
    pub fn new() -> Line {
        Line { bytes: [0; 200], len: 0 }
    }
    pub fn s(mut self, text: &[u8]) -> Line {
        for &b in text {
            if self.len < self.bytes.len() {
                self.bytes[self.len] = b;
                self.len += 1;
            }
        }
        self
    }
    pub fn cstr(self, text: *const u8) -> Line {
        if text.is_null() {
            return self.s(b"(none)");
        }
        let mut n = 0;
        while unsafe { *text.add(n) } != 0 && n < 150 {
            n += 1;
        }
        self.s(unsafe { core::slice::from_raw_parts(text, n) })
    }
    pub fn n(self, value: i64) -> Line {
        let mut digits = [0u8; 20];
        let (mut v, mut i) = (value.unsigned_abs(), 20);
        loop {
            i -= 1;
            digits[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        let line = if value < 0 { self.s(b"-") } else { self };
        line.s(&digits[i..])
    }
    pub fn hex(self, value: u32) -> Line {
        let mut digits = [b'0'; 10];
        digits[1] = b'x';
        for i in 0..8 {
            digits[2 + i] = b"0123456789abcdef"[((value >> (28 - 4 * i)) & 0xF) as usize];
        }
        self.s(&digits)
    }
    /// Frames a second, with one decimal.
    pub fn rate(self, frames: i64, ms: f64) -> Line {
        let tenths = (frames as f64 * 10_000.0 / ms) as i64;
        self.n(tenths / 10).s(b".").n(tenths % 10)
    }
    pub fn say(self) {
        let line = self.s(b"\r\n");
        say(&line.bytes[..line.len]);
    }
}

/// The cycle counter's rate in MHz, from CPUID (leaf 0x15: the crystal
/// times a ratio; else 0x16: the base speed).
pub fn cycle_mhz() -> Option<f64> {
    use core::arch::x86_64::__cpuid;
    // CYCLE_MHZ if set: QEMU hides the CPUID leaves that say it.
    let mut text = [0u8; 16];
    let len = unsafe { GetEnvironmentVariableA(c"CYCLE_MHZ".as_ptr() as *const u8, text.as_mut_ptr(), 16) } as usize;
    if len > 0 && len < 16 && text[..len].iter().all(|c| c.is_ascii_digit()) {
        let mhz = text[..len].iter().fold(0u64, |v, &c| v * 10 + (c - b'0') as u64);
        if mhz > 0 {
            return Some(mhz as f64);
        }
    }
    let top = __cpuid(0).eax;
    if top >= 0x15 {
        let leaf = __cpuid(0x15);
        if leaf.eax != 0 && leaf.ebx != 0 && leaf.ecx != 0 {
            return Some(leaf.ecx as f64 * leaf.ebx as f64 / leaf.eax as f64 / 1e6);
        }
    }
    if top >= 0x16 {
        let mhz = __cpuid(0x16).eax & 0xFFFF;
        if mhz != 0 {
            return Some(mhz as f64);
        }
    }
    None
}

/// Milliseconds, by the cycle counter if its rate is known (in QEMU the
/// guest's own clock, and so QueryPerformanceCounter, runs slow), else by
/// QueryPerformanceCounter.
pub fn now_ms() -> f64 {
    static mut MHZ: f64 = -1.0;
    let mhz = unsafe {
        if MHZ < 0.0 {
            MHZ = cycle_mhz().unwrap_or(0.0);
        }
        MHZ
    };
    if mhz > 0.0 {
        return unsafe { core::arch::x86_64::_rdtsc() } as f64 / (mhz * 1000.0);
    }
    let (mut count, mut frequency) = (0, 1);
    unsafe {
        QueryPerformanceCounter(&mut count);
        QueryPerformanceFrequency(&mut frequency);
    }
    count as f64 * 1000.0 / frequency as f64
}

/// Sine, near enough for spinning a cube: folded into [-pi/2, pi/2], then a
/// Taylor series.
pub fn sin(x: f32) -> f32 {
    const PI: f32 = core::f32::consts::PI;
    // (No fmodf without a C runtime: take whole turns off by hand.)
    let mut a = x - (x / (2.0 * PI)) as i64 as f32 * (2.0 * PI);
    if a > PI {
        a -= 2.0 * PI;
    } else if a < -PI {
        a += 2.0 * PI;
    }
    if a > PI / 2.0 {
        a = PI - a;
    } else if a < -PI / 2.0 {
        a = -PI - a;
    }
    let a2 = a * a;
    a * (1.0 - a2 / 6.0 * (1.0 - a2 / 20.0 * (1.0 - a2 / 42.0 * (1.0 - a2 / 72.0))))
}

pub fn cos(x: f32) -> f32 {
    sin(x + core::f32::consts::PI / 2.0)
}

extern "system" fn window_proc(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// "text" as UTF-16, ending with 0, in `buffer`.
pub fn wide<'a>(text: &[u8], buffer: &'a mut [u16; 64]) -> *const u16 {
    for (i, &b) in text.iter().enumerate().take(63) {
        buffer[i] = b as u16;
    }
    buffer[text.len().min(63)] = 0;
    buffer.as_ptr()
}

/// Opens a window of `width` x `height` (its outside), with `title`, using a
/// class of its own (CS_OWNDC, as OpenGL wants). Returns it and its inside's
/// size.
pub fn open_window(title: &[u8], width: i32, height: i32) -> (Hwnd, i32, i32) {
    let (mut class_name, mut title_text) = ([0u16; 64], [0u16; 64]);
    let class_name = wide(b"Genesis3DTest", &mut class_name);
    let instance = unsafe { GetModuleHandleW(null()) };
    let class = WndClassW {
        style: 0x20,
        wnd_proc: window_proc,
        cls_extra: 0,
        wnd_extra: 0,
        instance,
        icon: null_mut(),
        cursor: null_mut(),
        background: null_mut(),
        menu_name: null(),
        class_name,
    };
    unsafe { RegisterClassW(&class) };
    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    // Wine's first window can fail while its desktop is still starting on a
    // busy computer: try again a few times.
    let mut hwnd = null_mut();
    for _ in 0..5 {
        hwnd = unsafe {
            CreateWindowExW(0, class_name, wide(title, &mut title_text), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 40, 40, width, height, null_mut(), null_mut(), instance, null_mut())
        };
        if !hwnd.is_null() {
            break;
        }
        say(b"CreateWindowExW failed; trying again in 3 s\r\n");
        unsafe { Sleep(3000) };
    }
    if hwnd.is_null() {
        say(b"FAIL: CreateWindowExW\r\n");
        unsafe { ExitProcess(1) }
    }
    pump();
    let mut rect = [0i32; 4];
    unsafe { GetClientRect(hwnd, &mut rect) };
    (hwnd, (rect[2] - rect[0]).max(1), (rect[3] - rect[1]).max(1))
}

/// Handles the messages waiting.
pub fn pump() {
    let mut msg = Msg { hwnd: null_mut(), message: 0, wparam: 0, lparam: 0, time: 0, point: [0; 2], private: 0 };
    while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, 1) } != 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The program's arguments after its name, as numbers (up to five).
pub fn numbers() -> [Option<i64>; 5] {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCommandLineA() -> *const u8;
    }
    let mut out = [None; 5];
    let line = unsafe { GetCommandLineA() };
    let (mut i, mut word, mut quoted) = (0, 0, false);
    let mut value: Option<i64> = None;
    loop {
        let c = unsafe { *line.add(i) };
        let end = c == 0 || (c == b' ' && !quoted);
        if c == b'"' {
            quoted = !quoted;
        } else if end {
            if word > 0 && word <= 5 {
                out[word - 1] = value;
            }
            if c == 0 {
                return out;
            }
            // Skip runs of spaces.
            if i > 0 && unsafe { *line.add(i - 1) } != b' ' {
                word += 1;
            }
            value = None;
        } else if word > 0 {
            value = match (value, c) {
                (v, b'0'..=b'9') => Some(v.unwrap_or(0) * 10 + (c - b'0') as i64),
                _ => None,
            };
        }
        i += 1;
    }
}
