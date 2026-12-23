//! wgltest: OpenGL in a Windows program (WGL and OpenGL 1.1's fixed
//! functions), for Wine: winewayland draws it through EGL and Mesa. Spins a
//! cube, checks a pixel, and says how many frames a second it drew.
//!
//!   wine wgltest.exe [seconds] [width] [height] [interval] [cubes]
//!
//! `interval` is the swap interval (wglSwapIntervalEXT; left as Wine has
//! it if not given), `cubes` how many to draw, in a grid.
//!
//! Time is the processor's cycle counter's (see win::now_ms).
//!
//! No C runtime; built by tests/3d/build.py.

#![no_std]
#![no_main]

use core::ffi::c_void;
use core::ptr::null_mut;

#[path = "win.rs"]
mod win;
use win::{ExitProcess, Line, now_ms, open_window, pump};

#[link(name = "gdi32")]
unsafe extern "system" {
    fn ChoosePixelFormat(dc: *mut c_void, descriptor: *const [u8; 40]) -> i32;
    fn SetPixelFormat(dc: *mut c_void, format: i32, descriptor: *const [u8; 40]) -> i32;
    fn SwapBuffers(dc: *mut c_void) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDC(hwnd: win::Hwnd) -> *mut c_void;
}

#[link(name = "opengl32")]
unsafe extern "system" {
    fn wglCreateContext(dc: *mut c_void) -> *mut c_void;
    fn wglMakeCurrent(dc: *mut c_void, context: *mut c_void) -> i32;
    fn wglDeleteContext(context: *mut c_void) -> i32;
    fn wglGetProcAddress(name: *const u8) -> *const c_void;
    fn glPushMatrix();
    fn glPopMatrix();
    fn glScalef(x: f32, y: f32, z: f32);
    fn glGetString(name: u32) -> *const u8;
    fn glViewport(x: i32, y: i32, w: i32, h: i32);
    fn glClearColor(r: f32, g: f32, b: f32, a: f32);
    fn glClear(mask: u32);
    fn glEnable(what: u32);
    fn glMatrixMode(mode: u32);
    fn glLoadIdentity();
    fn glFrustum(left: f64, right: f64, bottom: f64, top: f64, near: f64, far: f64);
    fn glTranslatef(x: f32, y: f32, z: f32);
    fn glRotatef(angle: f32, x: f32, y: f32, z: f32);
    fn glBegin(mode: u32);
    fn glEnd();
    fn glColor3f(r: f32, g: f32, b: f32);
    fn glVertex3f(x: f32, y: f32, z: f32);
    fn glReadPixels(x: i32, y: i32, w: i32, h: i32, format: u32, kind: u32, pixels: *mut c_void);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    win::say(b"wgltest: panic\r\n");
    unsafe { ExitProcess(3) }
}

fn fail(what: &[u8]) -> ! {
    Line::new().s(b"wgltest: FAIL: ").s(what).say();
    unsafe { ExitProcess(1) }
}

/// The cube: six faces, each a colour, lighter at one corner.
fn draw_cube() {
    const FACES: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 0.3, 0.3]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.3, 0.8, 0.4]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [0.3, 0.5, 0.95]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.95, 0.8, 0.3]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.8, 0.4, 0.9]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.3, 0.85, 0.85]),
    ];
    unsafe { glBegin(0x0007) }; // GL_QUADS
    for (n, u, v, c) in FACES {
        for (a, b) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let light = 0.75 + 0.25 * (a + b) / 2.0;
            let p = |i: usize| (n[i] + a * u[i] + b * v[i]) * 0.5;
            unsafe {
                glColor3f(c[0] * light, c[1] * light, c[2] * light);
                glVertex3f(p(0), p(1), p(2));
            }
        }
    }
    unsafe { glEnd() };
}

#[unsafe(no_mangle)]
pub extern "system" fn mainCRTStartup() -> ! {
    let [seconds, width, height, interval, cubes] = win::numbers();
    let cubes = cubes.unwrap_or(1).max(1);
    let side = (1..).find(|s: &i64| s * s >= cubes).unwrap_or(1);
    let seconds = seconds.unwrap_or(10).max(1);
    let started = now_ms();
    let (hwnd, width, height) = open_window(b"GL test (WGL, Wine)", width.unwrap_or(656) as i32, height.unwrap_or(519) as i32);
    let dc = unsafe { GetDC(hwnd) };
    // PIXELFORMATDESCRIPTOR: drawn to a window, OpenGL, double-buffered,
    // 32-bit colour, 24-bit depth.
    let mut descriptor = [0u8; 40];
    descriptor[0] = 40;
    descriptor[2] = 1;
    descriptor[4] = 0x04 | 0x20 | 0x01;
    descriptor[9] = 32;
    descriptor[23] = 24;
    let format = unsafe { ChoosePixelFormat(dc, &descriptor) };
    if format == 0 || unsafe { SetPixelFormat(dc, format, &descriptor) } == 0 {
        fail(b"no pixel format for OpenGL");
    }
    let context = unsafe { wglCreateContext(dc) };
    if context.is_null() || unsafe { wglMakeCurrent(dc, context) } == 0 {
        fail(b"wglCreateContext or wglMakeCurrent");
    }
    Line::new()
        .s(b"wgltest: ")
        .cstr(unsafe { glGetString(0x1F01) })
        .s(b", OpenGL ")
        .cstr(unsafe { glGetString(0x1F02) })
        .s(b", up in ")
        .n((now_ms() - started) as i64)
        .s(b" ms")
        .say();
    if let Some(interval) = interval {
        let set = unsafe { wglGetProcAddress(c"wglSwapIntervalEXT".as_ptr() as *const u8) };
        if set.is_null() {
            fail(b"no wglSwapIntervalEXT");
        }
        let set: extern "system" fn(i32) -> i32 = unsafe { core::mem::transmute(set) };
        set(interval as i32);
        Line::new().s(b"wgltest: swap interval ").n(interval).say();
    }
    unsafe {
        glEnable(0x0B71); // GL_DEPTH_TEST
        glMatrixMode(0x1701); // GL_PROJECTION
        glLoadIdentity();
        let aspect = width as f64 / height as f64;
        glFrustum(-0.2887 * aspect, 0.2887 * aspect, -0.2887, 0.2887, 0.5, 10.0);
        glMatrixMode(0x1700); // GL_MODELVIEW
    }
    match win::cycle_mhz() {
        Some(mhz) => Line::new().s(b"wgltest: timed by the cycle counter, ").n(mhz as i64).s(b" MHz").say(),
        None => Line::new().s(b"wgltest: timed by QueryPerformanceCounter").say(),
    }
    let first = now_ms();
    let (mut last, mut last_frames) = (first, 0);
    let mut frames = 0;
    while now_ms() - first < seconds as f64 * 1000.0 {
        let frame = frames;
        frames += 1;
        pump();
        unsafe {
            glViewport(0, 0, width, height);
            glClearColor(0.08, 0.08, 0.12, 1.0);
            glClear(0x4000 | 0x100);
            glLoadIdentity();
            glTranslatef(0.0, 0.0, -3.0);
        }
        let t = (now_ms() - first) as f32;
        for cube in 0..cubes {
            let cell = 2.2 / side as f32;
            unsafe {
                glPushMatrix();
                if cubes > 1 {
                    glTranslatef((cube % side) as f32 * cell - 1.1 + cell / 2.0, (cube / side) as f32 * cell - 1.1 + cell / 2.0, 0.0);
                    glScalef(cell * 0.7, cell * 0.7, cell * 0.7);
                }
                glRotatef(t * 0.05 + cube as f32 * 23.0, 0.0, 1.0, 0.0);
                glRotatef(t * 0.035, 1.0, 0.0, 0.0);
            }
            draw_cube();
            unsafe { glPopMatrix() };
        }
        if frame == 0 {
            // Some of the picture should be cubes, not the background.
            static mut PIXELS: [u8; 1920 * 1080 * 4] = [0; 1920 * 1080 * 4];
            let (w, h) = (width.min(1920), height.min(1080));
            let pixels = unsafe { &mut *core::ptr::addr_of_mut!(PIXELS) };
            unsafe { glReadPixels(0, 0, w, h, 0x1908, 0x1401, pixels.as_mut_ptr() as *mut c_void) };
            let count = (w * h) as usize;
            let drawn = pixels[..count * 4].chunks(4).filter(|p| p[0] as i32 - 20 + p[1] as i32 - 20 + (p[2] as i32 - 31).abs() > 30).count();
            let share = drawn * 100 / count.max(1);
            Line::new().s(b"wgltest: the first frame is ").n(share as i64).s(b"% cubes").say();
            if share < 1 {
                fail(b"nothing was drawn");
            }
        }
        unsafe { SwapBuffers(dc) };
        let now = now_ms();
        if now - last >= 2000.0 {
            Line::new().s(b"wgltest: ").n(frames).s(b" frames, the last 2 s at ").rate(frames - last_frames, now - last).s(b" a second").say();
            last = now;
            last_frames = frames;
        }
    }
    let took = now_ms() - first;
    Line::new()
        .s(b"wgltest: PASS: ")
        .n(frames)
        .s(b" frames of ")
        .n(cubes)
        .s(if cubes == 1 { b" cube at " } else { b" cubes at " })
        .n(width as i64)
        .s(b" x ")
        .n(height as i64)
        .s(b" in ")
        .n(took as i64)
        .s(b" ms: ")
        .rate(frames, took)
        .s(b" frames a second")
        .say();
    unsafe {
        wglMakeCurrent(null_mut(), null_mut());
        wglDeleteContext(context);
        ExitProcess(0)
    }
}
