//! gltest: 3D drawn with OpenGL through Mesa, as a Linux program (Alpine's
//! musl, libEGL, libwayland-client and libwayland-egl). It draws a spinning
//! cube with shaders and depth, checks a pixel, and says how many frames a
//! second it drew.
//!
//!   gltest [window|offscreen] [seconds] [width] [height] [interval] [cubes]
//!
//! `window` (the default) opens a Wayland window (xdg-shell) and draws
//! into it through EGL's Wayland platform; `offscreen` draws into a pbuffer
//! on EGL's surfaceless platform, with no Wayland at all, to tell Mesa's
//! own needs from the window's. `interval` is the swap interval (0: don't
//! wait for the compositor); `cubes` draws that many, in a grid, each its own
//! draw call (1 by default). Time is the processor's cycle counter's, at
//! the rate CPUID gives (in QEMU the guest's own clock runs slow). Every
//! GL function comes from
//! eglGetProcAddress, so only libEGL is linked (Alpine's mesa-gles, with
//! libGLESv2, isn't needed). Built by tests/3d/build.py.

#![no_std]
#![no_main]

use core::arch::naked_asm;
use core::ffi::{c_char, c_void};
use core::ptr::{null, null_mut};

// ---- libc (musl) ----

#[repr(C)]
struct Timespec {
    seconds: i64,
    nanoseconds: i64,
}

unsafe extern "C" {
    fn __libc_start_main(main: extern "C" fn(i32, *const *const u8, *const *const u8) -> i32, argc: isize, argv: *const *const u8, init: usize, fini: usize, ldso: usize) -> i32;
    fn exit(code: i32) -> !;
    fn write(fd: i32, data: *const u8, len: usize) -> isize;
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    fn sinf(x: f32) -> f32;
    fn cosf(x: f32) -> f32;
    fn strcmp(a: *const c_char, b: *const c_char) -> i32;
    fn getenv(name: *const c_char) -> *const u8;
}

/// The program starts here, as musl's crt1 would: hand libc its stack.
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        "xor ebp, ebp",
        "mov rsi, [rsp]",
        "lea rdx, [rsp + 8]",
        "lea rdi, [rip + {main}]",
        "xor ecx, ecx",
        "xor r8d, r8d",
        "xor r9d, r9d",
        "and rsp, -16",
        "call {start}",
        "ud2",
        main = sym gltest_main,
        start = sym __libc_start_main,
    )
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    say(b"gltest: panic\n");
    unsafe { exit(101) }
}

// The prebuilt core library refers to these, though nothing here unwinds.
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    unsafe { exit(101) }
}

fn say(text: &[u8]) {
    unsafe { write(1, text.as_ptr(), text.len()) };
}

/// A small line of text with numbers, without an allocator.
struct Line {
    bytes: [u8; 256],
    len: usize,
}

impl Line {
    fn new() -> Line {
        Line { bytes: [0; 256], len: 0 }
    }
    fn s(mut self, text: &[u8]) -> Line {
        for &b in text {
            if self.len < self.bytes.len() {
                self.bytes[self.len] = b;
                self.len += 1;
            }
        }
        self
    }
    fn cstr(self, text: *const u8) -> Line {
        if text.is_null() {
            return self.s(b"(none)");
        }
        let mut n = 0;
        while unsafe { *text.add(n) } != 0 && n < 200 {
            n += 1;
        }
        self.s(unsafe { core::slice::from_raw_parts(text, n) })
    }
    fn n(self, value: i64) -> Line {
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
    fn hex(self, value: u32) -> Line {
        let mut digits = [0u8; 10];
        digits[0] = b'0';
        digits[1] = b'x';
        for i in 0..8 {
            let nibble = (value >> (28 - 4 * i)) & 0xF;
            digits[2 + i] = b"0123456789abcdef"[nibble as usize];
        }
        self.s(&digits)
    }
    fn say(self) {
        let line = self.s(b"\n");
        say(&line.bytes[..line.len]);
    }
}

/// The cycle counter's rate in MHz: CYCLE_MHZ if set (QEMU hides the
/// CPUID leaves that say it), else from CPUID (leaf 0x15: the crystal times
/// a ratio; else 0x16: the base speed).
fn cycle_mhz() -> Option<f64> {
    use core::arch::x86_64::__cpuid;
    if let Some(mhz) = number(unsafe { getenv(c"CYCLE_MHZ".as_ptr()) }).filter(|&mhz| mhz > 0) {
        return Some(mhz as f64);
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

/// Milliseconds, by the cycle counter if its rate is known, else by the
/// system's clock.
fn now_ms() -> f64 {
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
    let mut t = Timespec { seconds: 0, nanoseconds: 0 };
    unsafe { clock_gettime(1, &mut t) };
    t.seconds as f64 * 1000.0 + t.nanoseconds as f64 / 1e6
}

fn number(text: *const u8) -> Option<i64> {
    if text.is_null() {
        return None;
    }
    let (mut value, mut i) = (0i64, 0);
    loop {
        let c = unsafe { *text.add(i) };
        match c {
            b'0'..=b'9' => value = value * 10 + (c - b'0') as i64,
            0 if i > 0 => return Some(value),
            _ => return None,
        }
        i += 1;
    }
}

// ---- Wayland (libwayland-client, libwayland-egl) ----

#[repr(C)]
pub struct Message {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const Interface,
}

#[repr(C)]
pub struct Interface {
    name: *const c_char,
    version: i32,
    method_count: i32,
    methods: *const Message,
    event_count: i32,
    events: *const Message,
}

unsafe impl Sync for Message {}
unsafe impl Sync for Interface {}

#[repr(transparent)]
struct Types([*const Interface; 8]);
unsafe impl Sync for Types {}
static NO_TYPES: Types = Types([null(); 8]);

macro_rules! message {
    ($name:literal, $signature:literal) => {
        Message { name: concat!($name, "\0").as_ptr() as _, signature: concat!($signature, "\0").as_ptr() as _, types: NO_TYPES.0.as_ptr() }
    };
}

// xdg-shell, version 1 (the requests and events in the order the protocol
// gives them, so their indexes are their opcodes).
static XDG_WM_BASE_REQUESTS: [Message; 4] = [message!("destroy", ""), message!("create_positioner", "n"), message!("get_xdg_surface", "no"), message!("pong", "u")];
static XDG_WM_BASE_EVENTS: [Message; 1] = [message!("ping", "u")];
static XDG_SURFACE_REQUESTS: [Message; 5] =
    [message!("destroy", ""), message!("get_toplevel", "n"), message!("get_popup", "n?oo"), message!("set_window_geometry", "iiii"), message!("ack_configure", "u")];
static XDG_SURFACE_EVENTS: [Message; 1] = [message!("configure", "u")];
static XDG_TOPLEVEL_REQUESTS: [Message; 14] = [
    message!("destroy", ""),
    message!("set_parent", "?o"),
    message!("set_title", "s"),
    message!("set_app_id", "s"),
    message!("show_window_menu", "ouii"),
    message!("move", "ou"),
    message!("resize", "ouu"),
    message!("set_max_size", "ii"),
    message!("set_min_size", "ii"),
    message!("set_maximized", ""),
    message!("unset_maximized", ""),
    message!("set_fullscreen", "?o"),
    message!("unset_fullscreen", ""),
    message!("set_minimized", ""),
];
static XDG_TOPLEVEL_EVENTS: [Message; 2] = [message!("configure", "iia"), message!("close", "")];

static XDG_WM_BASE: Interface = Interface {
    name: c"xdg_wm_base".as_ptr(),
    version: 1,
    method_count: 4,
    methods: XDG_WM_BASE_REQUESTS.as_ptr(),
    event_count: 1,
    events: XDG_WM_BASE_EVENTS.as_ptr(),
};
static XDG_SURFACE: Interface = Interface {
    name: c"xdg_surface".as_ptr(),
    version: 1,
    method_count: 5,
    methods: XDG_SURFACE_REQUESTS.as_ptr(),
    event_count: 1,
    events: XDG_SURFACE_EVENTS.as_ptr(),
};
static XDG_TOPLEVEL: Interface = Interface {
    name: c"xdg_toplevel".as_ptr(),
    version: 1,
    method_count: 14,
    methods: XDG_TOPLEVEL_REQUESTS.as_ptr(),
    event_count: 2,
    events: XDG_TOPLEVEL_EVENTS.as_ptr(),
};

type Proxy = c_void;

unsafe extern "C" {
    static wl_registry_interface: Interface;
    static wl_compositor_interface: Interface;
    static wl_surface_interface: Interface;
    fn wl_display_connect(name: *const c_char) -> *mut Proxy;
    fn wl_display_disconnect(display: *mut Proxy);
    fn wl_display_roundtrip(display: *mut Proxy) -> i32;
    fn wl_display_dispatch_pending(display: *mut Proxy) -> i32;
    fn wl_display_flush(display: *mut Proxy) -> i32;
    fn wl_proxy_marshal_flags(proxy: *mut Proxy, opcode: u32, interface: *const Interface, version: u32, flags: u32, ...) -> *mut Proxy;
    fn wl_proxy_add_listener(proxy: *mut Proxy, functions: *const c_void, data: *mut c_void) -> i32;
    fn wl_proxy_get_version(proxy: *mut Proxy) -> u32;
    fn wl_egl_window_create(surface: *mut Proxy, width: i32, height: i32) -> *mut c_void;
    fn wl_egl_window_destroy(window: *mut c_void);
}

struct Window {
    compositor: *mut Proxy,
    wm_base: *mut Proxy,
    configured: bool,
    closed: bool,
    width: i32,
    height: i32,
}

extern "C" fn registry_global(data: *mut c_void, registry: *mut Proxy, name: u32, interface: *const c_char, version: u32) {
    let window = unsafe { &mut *(data as *mut Window) };
    let bind = |iface: *const Interface, v: u32| unsafe {
        wl_proxy_marshal_flags(registry, 0, iface, v, 0, name, (*iface).name, v, null_mut::<c_void>())
    };
    unsafe {
        if strcmp(interface, c"wl_compositor".as_ptr()) == 0 {
            window.compositor = bind(&wl_compositor_interface, version.min(4));
        } else if strcmp(interface, c"xdg_wm_base".as_ptr()) == 0 {
            window.wm_base = bind(&XDG_WM_BASE, 1);
        }
    }
}

extern "C" fn registry_global_remove(_: *mut c_void, _: *mut Proxy, _: u32) {}

extern "C" fn wm_base_ping(_: *mut c_void, wm_base: *mut Proxy, serial: u32) {
    unsafe { wl_proxy_marshal_flags(wm_base, 3, null(), wl_proxy_get_version(wm_base), 0, serial) };
}

extern "C" fn xdg_surface_configure(data: *mut c_void, xdg_surface: *mut Proxy, serial: u32) {
    let window = unsafe { &mut *(data as *mut Window) };
    unsafe { wl_proxy_marshal_flags(xdg_surface, 4, null(), wl_proxy_get_version(xdg_surface), 0, serial) };
    window.configured = true;
}

extern "C" fn toplevel_configure(data: *mut c_void, _: *mut Proxy, width: i32, height: i32, _: *mut c_void) {
    let window = unsafe { &mut *(data as *mut Window) };
    if width > 0 && height > 0 {
        window.width = width;
        window.height = height;
    }
}

extern "C" fn toplevel_close(data: *mut c_void, _: *mut Proxy) {
    unsafe { (*(data as *mut Window)).closed = true };
}

// ---- EGL ----

const EGL_NONE: i32 = 0x3038;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_WINDOW_BIT: i32 = 0x4;
const EGL_PBUFFER_BIT: i32 = 0x1;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_DEPTH_SIZE: i32 = 0x3025;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_BIT: i32 = 0x8;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_PLATFORM_WAYLAND_KHR: u32 = 0x31D8;
const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;
const EGL_VENDOR: i32 = 0x3053;
const EGL_VERSION: i32 = 0x3054;

unsafe extern "C" {
    fn eglGetPlatformDisplay(platform: u32, native: *mut c_void, attributes: *const isize) -> *mut c_void;
    fn eglInitialize(display: *mut c_void, major: *mut i32, minor: *mut i32) -> u32;
    fn eglBindAPI(api: u32) -> u32;
    fn eglChooseConfig(display: *mut c_void, attributes: *const i32, configs: *mut *mut c_void, size: i32, count: *mut i32) -> u32;
    fn eglCreateContext(display: *mut c_void, config: *mut c_void, share: *mut c_void, attributes: *const i32) -> *mut c_void;
    fn eglCreateWindowSurface(display: *mut c_void, config: *mut c_void, window: *mut c_void, attributes: *const i32) -> *mut c_void;
    fn eglCreatePbufferSurface(display: *mut c_void, config: *mut c_void, attributes: *const i32) -> *mut c_void;
    fn eglMakeCurrent(display: *mut c_void, draw: *mut c_void, read: *mut c_void, context: *mut c_void) -> u32;
    fn eglSwapBuffers(display: *mut c_void, surface: *mut c_void) -> u32;
    fn eglSwapInterval(display: *mut c_void, interval: i32) -> u32;
    fn eglQueryString(display: *mut c_void, name: i32) -> *const u8;
    fn eglGetError() -> i32;
    fn eglGetProcAddress(name: *const c_char) -> *const c_void;
    fn eglTerminate(display: *mut c_void) -> u32;
}

fn fail(what: &[u8]) -> ! {
    Line::new().s(b"gltest: FAIL: ").s(what).s(b" (EGL error ").hex(unsafe { eglGetError() } as u32).s(b")").say();
    unsafe { exit(1) }
}

// ---- OpenGL, through eglGetProcAddress ----

struct Gl {
    get_string: extern "C" fn(u32) -> *const u8,
    viewport: extern "C" fn(i32, i32, i32, i32),
    clear_color: extern "C" fn(f32, f32, f32, f32),
    clear: extern "C" fn(u32),
    enable: extern "C" fn(u32),
    create_shader: extern "C" fn(u32) -> u32,
    shader_source: extern "C" fn(u32, i32, *const *const c_char, *const i32),
    compile_shader: extern "C" fn(u32),
    get_shader_iv: extern "C" fn(u32, u32, *mut i32),
    create_program: extern "C" fn() -> u32,
    attach_shader: extern "C" fn(u32, u32),
    bind_attrib_location: extern "C" fn(u32, u32, *const c_char),
    link_program: extern "C" fn(u32),
    get_program_iv: extern "C" fn(u32, u32, *mut i32),
    use_program: extern "C" fn(u32),
    get_uniform_location: extern "C" fn(u32, *const c_char) -> i32,
    uniform_matrix4fv: extern "C" fn(i32, i32, u8, *const f32),
    vertex_attrib_pointer: extern "C" fn(u32, i32, u32, u8, i32, *const c_void),
    enable_vertex_attrib_array: extern "C" fn(u32),
    draw_arrays: extern "C" fn(u32, i32, i32),
    read_pixels: extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
    finish: extern "C" fn(),
}

fn proc(name: &core::ffi::CStr) -> *const c_void {
    let address = unsafe { eglGetProcAddress(name.as_ptr()) };
    if address.is_null() {
        Line::new().s(b"gltest: FAIL: no ").cstr(name.as_ptr() as *const u8).say();
        unsafe { exit(1) }
    }
    address
}

macro_rules! gl {
    ($name:literal) => {
        unsafe { core::mem::transmute(proc($name)) }
    };
}

impl Gl {
    fn load() -> Gl {
        Gl {
            get_string: gl!(c"glGetString"),
            viewport: gl!(c"glViewport"),
            clear_color: gl!(c"glClearColor"),
            clear: gl!(c"glClear"),
            enable: gl!(c"glEnable"),
            create_shader: gl!(c"glCreateShader"),
            shader_source: gl!(c"glShaderSource"),
            compile_shader: gl!(c"glCompileShader"),
            get_shader_iv: gl!(c"glGetShaderiv"),
            create_program: gl!(c"glCreateProgram"),
            attach_shader: gl!(c"glAttachShader"),
            bind_attrib_location: gl!(c"glBindAttribLocation"),
            link_program: gl!(c"glLinkProgram"),
            get_program_iv: gl!(c"glGetProgramiv"),
            use_program: gl!(c"glUseProgram"),
            get_uniform_location: gl!(c"glGetUniformLocation"),
            uniform_matrix4fv: gl!(c"glUniformMatrix4fv"),
            vertex_attrib_pointer: gl!(c"glVertexAttribPointer"),
            enable_vertex_attrib_array: gl!(c"glEnableVertexAttribArray"),
            draw_arrays: gl!(c"glDrawArrays"),
            read_pixels: gl!(c"glReadPixels"),
            finish: gl!(c"glFinish"),
        }
    }
}

const GL_VENDOR: u32 = 0x1F00;
const GL_RENDERER: u32 = 0x1F01;
const GL_VERSION: u32 = 0x1F02;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_DEPTH_BUFFER_BIT: u32 = 0x100;
const GL_DEPTH_TEST: u32 = 0x0B71;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;
const GL_FLOAT: u32 = 0x1406;
const GL_TRIANGLES: u32 = 0x0004;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;

const VERTEX_SHADER: &core::ffi::CStr = c"#version 120
attribute vec3 position;
attribute vec3 color;
uniform mat4 transform;
varying vec3 shade;
void main() {
    gl_Position = transform * vec4(position, 1.0);
    shade = color;
}
";

const FRAGMENT_SHADER: &core::ffi::CStr = c"#version 120
varying vec3 shade;
void main() {
    gl_FragColor = vec4(shade, 1.0);
}
";

fn shader(gl: &Gl, kind: u32, source: &core::ffi::CStr) -> u32 {
    let shader = (gl.create_shader)(kind);
    let text = source.as_ptr();
    (gl.shader_source)(shader, 1, &text, null());
    (gl.compile_shader)(shader);
    let mut ok = 0;
    (gl.get_shader_iv)(shader, GL_COMPILE_STATUS, &mut ok);
    if ok == 0 {
        fail(b"a shader didn't compile");
    }
    shader
}

/// The share of a picture (in %) that isn't the background, read by
/// `read` (RGBA, at most 1920 x 1080).
fn drawn_share(width: i32, height: i32, read: impl Fn(*mut c_void)) -> u32 {
    static mut PIXELS: [u8; 1920 * 1080 * 4] = [0; 1920 * 1080 * 4];
    let count = (width.min(1920) * height.min(1080)) as usize;
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(PIXELS) };
    read(pixels.as_mut_ptr() as *mut c_void);
    let drawn = pixels[..count * 4].chunks(4).filter(|p| p[0] as i32 - 20 + p[1] as i32 - 20 + (p[2] as i32 - 31).abs() > 30).count();
    (drawn * 100 / count.max(1)) as u32
}

/// A cube's 36 vertices: position and colour, each face its own colour,
/// lighter at one corner so the faces show their shape.
fn cube() -> [[f32; 6]; 36] {
    const FACES: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 0.3, 0.3]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.3, 0.8, 0.4]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [0.3, 0.5, 0.95]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.95, 0.8, 0.3]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.8, 0.4, 0.9]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.3, 0.85, 0.85]),
    ];
    let mut out = [[0.0; 6]; 36];
    for (f, (normal, u, v, color)) in FACES.iter().enumerate() {
        let corner = |a: f32, b: f32| -> [f32; 6] {
            let p = |i: usize| (normal[i] + a * u[i] + b * v[i]) * 0.5;
            let light = 0.75 + 0.25 * (a + b) / 2.0;
            [p(0), p(1), p(2), color[0] * light, color[1] * light, color[2] * light]
        };
        let quad = [corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)];
        out[f * 6..f * 6 + 6].copy_from_slice(&quad);
    }
    out
}

/// Perspective times (rotation, then `scale`, then a move to `(x, y)` and 3
/// units away), column by column as GL wants it.
fn transform(angle: f32, aspect: f32, x: f32, y: f32, scale: f32) -> [f32; 16] {
    let (s1, c1) = unsafe { (sinf(angle), cosf(angle)) };
    let (s2, c2) = unsafe { (sinf(angle * 0.7), cosf(angle * 0.7)) };
    // Rotation about y, then x.
    let r = [[c1, 0.0, -s1], [s1 * s2, c2, c1 * s2], [s1 * c2, -s2, c1 * c2]];
    let (near, far, f) = (0.5f32, 10.0f32, 1.0 / 0.5773503f32);
    let mut m = [0.0f32; 16];
    for col in 0..3 {
        // Rotated, then pushed 3 units away.
        let (x, y, z) = (r[0][col] * scale, r[1][col] * scale, r[2][col] * scale);
        m[col * 4] = x * f / aspect;
        m[col * 4 + 1] = y * f;
        m[col * 4 + 2] = z * (far + near) / (near - far);
        m[col * 4 + 3] = -z;
    }
    let z = -3.0f32;
    m[12] = x * f / aspect;
    m[13] = y * f;
    m[14] = z * (far + near) / (near - far) + 2.0 * far * near / (near - far);
    m[15] = -z;
    m
}

extern "C" fn gltest_main(argc: i32, argv: *const *const u8, _: *const *const u8) -> i32 {
    let arg = |i: i32| if i < argc { unsafe { *argv.add(i as usize) } } else { null() };
    let offscreen = !arg(1).is_null() && unsafe { strcmp(arg(1) as _, c"offscreen".as_ptr()) } == 0;
    let seconds = number(arg(2)).unwrap_or(10).max(1);
    let mut width = number(arg(3)).unwrap_or(640) as i32;
    let mut height = number(arg(4)).unwrap_or(480) as i32;
    let interval = number(arg(5)).unwrap_or(0) as i32;
    let cubes = number(arg(6)).unwrap_or(1).max(1);
    // A grid of `side` x `side` cells, the cubes filling it row by row.
    let side = (1..).find(|s: &i64| s * s >= cubes).unwrap_or(1);

    let mut window = Window { compositor: null_mut(), wm_base: null_mut(), configured: false, closed: false, width, height };
    // The listeners (tables of functions) live as long as the connection.
    let registry_listener: [usize; 2] = [registry_global as *const () as usize, registry_global_remove as *const () as usize];
    let wm_base_listener: [usize; 1] = [wm_base_ping as *const () as usize];
    let xdg_surface_listener: [usize; 1] = [xdg_surface_configure as *const () as usize];
    let toplevel_listener: [usize; 2] = [toplevel_configure as *const () as usize, toplevel_close as *const () as usize];
    let (mut wl, mut egl_window, mut surface) = (null_mut(), null_mut(), null_mut());
    let display;
    let started = now_ms();
    if offscreen {
        display = unsafe { eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, null_mut(), null()) };
    } else {
        wl = unsafe { wl_display_connect(null()) };
        if wl.is_null() {
            fail(b"no Wayland display (is WAYLAND_DISPLAY set?)");
        }
        let data = &mut window as *mut Window as *mut c_void;
        unsafe {
            let registry = wl_proxy_marshal_flags(wl, 1, &wl_registry_interface, wl_proxy_get_version(wl), 0, null_mut::<c_void>());
            wl_proxy_add_listener(registry, registry_listener.as_ptr() as _, data);
            wl_display_roundtrip(wl);
            if window.compositor.is_null() || window.wm_base.is_null() {
                fail(b"the compositor has no wl_compositor or xdg_wm_base");
            }
            wl_proxy_add_listener(window.wm_base, wm_base_listener.as_ptr() as _, data);
            surface = wl_proxy_marshal_flags(window.compositor, 0, &wl_surface_interface, wl_proxy_get_version(window.compositor), 0, null_mut::<c_void>());
            let xdg_surface = wl_proxy_marshal_flags(window.wm_base, 2, &XDG_SURFACE, 1, 0, null_mut::<c_void>(), surface);
            wl_proxy_add_listener(xdg_surface, xdg_surface_listener.as_ptr() as _, data);
            let toplevel = wl_proxy_marshal_flags(xdg_surface, 1, &XDG_TOPLEVEL, 1, 0, null_mut::<c_void>());
            wl_proxy_add_listener(toplevel, toplevel_listener.as_ptr() as _, data);
            wl_proxy_marshal_flags(toplevel, 2, null(), 1, 0, c"GL test (Mesa, EGL, Wayland)".as_ptr());
            wl_proxy_marshal_flags(surface, 6, null(), wl_proxy_get_version(surface), 0);
            while !window.configured {
                if wl_display_roundtrip(wl) < 0 {
                    fail(b"the Wayland connection broke");
                }
            }
            width = window.width;
            height = window.height;
            egl_window = wl_egl_window_create(surface, width, height);
            display = eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, wl, null());
        }
    }
    if display.is_null() {
        fail(b"eglGetPlatformDisplay");
    }
    let (mut major, mut minor) = (0, 0);
    if unsafe { eglInitialize(display, &mut major, &mut minor) } == 0 {
        fail(b"eglInitialize");
    }
    Line::new()
        .s(b"gltest: EGL ")
        .cstr(unsafe { eglQueryString(display, EGL_VERSION) })
        .s(b" from ")
        .cstr(unsafe { eglQueryString(display, EGL_VENDOR) })
        .s(b", up in ")
        .n((now_ms() - started) as i64)
        .s(b" ms")
        .say();
    unsafe { eglBindAPI(EGL_OPENGL_API) };
    let config_attributes = [
        EGL_SURFACE_TYPE,
        if offscreen { EGL_PBUFFER_BIT } else { EGL_WINDOW_BIT },
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_DEPTH_SIZE,
        16,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_BIT,
        EGL_NONE,
    ];
    let (mut config, mut count) = (null_mut(), 0);
    if unsafe { eglChooseConfig(display, config_attributes.as_ptr(), &mut config, 1, &mut count) } == 0 || count == 0 {
        fail(b"eglChooseConfig found no configuration");
    }
    let context = unsafe { eglCreateContext(display, config, null_mut(), [EGL_NONE].as_ptr()) };
    if context.is_null() {
        fail(b"eglCreateContext");
    }
    let target = if offscreen {
        unsafe { eglCreatePbufferSurface(display, config, [EGL_WIDTH, width, EGL_HEIGHT, height, EGL_NONE].as_ptr()) }
    } else {
        unsafe { eglCreateWindowSurface(display, config, egl_window, null()) }
    };
    if target.is_null() {
        fail(b"creating the EGL surface");
    }
    if unsafe { eglMakeCurrent(display, target, target, context) } == 0 {
        fail(b"eglMakeCurrent");
    }
    unsafe { eglSwapInterval(display, interval) };
    let gl = Gl::load();
    Line::new()
        .s(b"gltest: ")
        .cstr((gl.get_string)(GL_RENDERER))
        .s(b", OpenGL ")
        .cstr((gl.get_string)(GL_VERSION))
        .s(b" (")
        .cstr((gl.get_string)(GL_VENDOR))
        .s(b")")
        .say();

    let program = (gl.create_program)();
    (gl.attach_shader)(program, shader(&gl, GL_VERTEX_SHADER, VERTEX_SHADER));
    (gl.attach_shader)(program, shader(&gl, GL_FRAGMENT_SHADER, FRAGMENT_SHADER));
    (gl.bind_attrib_location)(program, 0, c"position".as_ptr());
    (gl.bind_attrib_location)(program, 1, c"color".as_ptr());
    (gl.link_program)(program);
    let mut linked = 0;
    (gl.get_program_iv)(program, GL_LINK_STATUS, &mut linked);
    if linked == 0 {
        fail(b"the shaders didn't link");
    }
    (gl.use_program)(program);
    let transform_at = (gl.get_uniform_location)(program, c"transform".as_ptr());
    let vertices = cube();
    (gl.vertex_attrib_pointer)(0, 3, GL_FLOAT, 0, 24, vertices.as_ptr() as *const c_void);
    (gl.vertex_attrib_pointer)(1, 3, GL_FLOAT, 0, 24, unsafe { (vertices.as_ptr() as *const f32).add(3) } as *const c_void);
    (gl.enable_vertex_attrib_array)(0);
    (gl.enable_vertex_attrib_array)(1);
    (gl.enable)(GL_DEPTH_TEST);

    match cycle_mhz() {
        Some(mhz) => Line::new().s(b"gltest: timed by the cycle counter, ").n(mhz as i64).s(b" MHz").say(),
        None => Line::new().s(b"gltest: timed by the system's clock").say(),
    }
    let first = now_ms();
    let (mut last, mut last_drawn) = (first, 0);
    let mut drawn = 0;
    let mut frame = 0;
    while now_ms() - first < seconds as f64 * 1000.0 {
        frame += 1;
        if !wl.is_null() {
            unsafe { wl_display_dispatch_pending(wl) };
            if window.closed {
                break;
            }
        }
        (gl.viewport)(0, 0, width, height);
        (gl.clear_color)(0.08, 0.08, 0.12, 1.0);
        (gl.clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        for cube in 0..cubes {
            let cell = 2.2 / side as f32;
            let (x, y) = if cubes == 1 {
                (0.0, 0.0)
            } else {
                ((cube % side) as f32 * cell - 1.1 + cell / 2.0, (cube / side) as f32 * cell - 1.1 + cell / 2.0)
            };
            let scale = if cubes == 1 { 1.0 } else { cell * 0.7 };
            let m = transform(now_ms() as f32 * 0.0015 + cube as f32 * 0.4, width as f32 / height as f32, x, y, scale);
            (gl.uniform_matrix4fv)(transform_at, 1, 0, m.as_ptr());
            (gl.draw_arrays)(GL_TRIANGLES, 0, 36);
        }
        if frame == 1 {
            // Some of the picture should be cubes, not the background.
            let share = drawn_share(width, height, |pixels| (gl.read_pixels)(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, pixels));
            Line::new().s(b"gltest: the first frame is ").n(share as i64).s(b"% cubes").say();
            if share < 1 {
                fail(b"nothing was drawn");
            }
        }
        if offscreen {
            (gl.finish)();
        } else if unsafe { eglSwapBuffers(display, target) } == 0 {
            fail(b"eglSwapBuffers");
        }
        drawn += 1;
        let now = now_ms();
        if now - last >= 2000.0 {
            Line::new().s(b"gltest: ").n(drawn).s(b" frames, the last 2 s at ").n(((drawn - last_drawn) as f64 * 1000.0 / (now - last)) as i64).s(b" a second").say();
            last = now;
            last_drawn = drawn;
        }
    }
    let took = now_ms() - first;
    Line::new()
        .s(b"gltest: PASS: ")
        .n(drawn)
        .s(b" frames of ")
        .n(cubes)
        .s(if cubes == 1 { b" cube at " } else { b" cubes at " })
        .n(width as i64)
        .s(b" x ")
        .n(height as i64)
        .s(if offscreen { b" (offscreen)" } else if interval == 0 { b" (window, not waiting)" } else { b" (window, swap interval 1)" })
        .s(b" in ")
        .n(took as i64)
        .s(b" ms: ")
        .n((drawn as f64 * 10_000.0 / took) as i64 / 10)
        .s(b".")
        .n((drawn as f64 * 10_000.0 / took) as i64 % 10)
        .s(b" frames a second")
        .say();
    unsafe {
        eglMakeCurrent(display, null_mut(), null_mut(), null_mut());
        eglTerminate(display);
        if !wl.is_null() {
            wl_egl_window_destroy(egl_window);
            let _ = surface;
            wl_display_flush(wl);
            wl_display_disconnect(wl);
        }
    }
    0
}
