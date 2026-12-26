//! d3d9test: Direct3D 9 in a Windows program, for Wine, whose wined3d draws
//! it with OpenGL (Mesa, through winewayland and EGL). Spins a cube with
//! the fixed-function pipeline, and says how many frames a second it drew.
//!
//!   wine d3d9test.exe [seconds] [width] [height] [interval] [cubes]
//!
//! `interval` 1 waits for each frame to be shown (D3DPRESENT_INTERVAL_ONE),
//! 0 (the default) doesn't; `cubes` is how many to draw, in a grid.
//!
//! Time is the processor's cycle counter's (see win::now_ms).
//!
//! No C runtime; the COM interfaces are called through their tables of
//! methods, in the order Wine's d3d9.h gives. Built by tests/3d/build.py.

#![no_std]
#![no_main]

use core::ffi::c_void;
use core::ptr::{null, null_mut};

#[path = "win.rs"]
mod win;
use win::{ExitProcess, Line, cos, now_ms, open_window, pump, sin};

#[link(name = "d3d9")]
unsafe extern "system" {
    fn Direct3DCreate9(version: u32) -> *mut *const usize;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    win::say(b"d3d9test: panic\r\n");
    unsafe { ExitProcess(3) }
}

fn fail(what: &[u8], result: i32) -> ! {
    Line::new().s(b"d3d9test: FAIL: ").s(what).s(b" (").hex(result as u32).s(b")").say();
    unsafe { ExitProcess(1) }
}

/// Method `index` of COM object `object`.
unsafe fn method<T>(object: *mut *const usize, index: usize) -> T {
    unsafe { core::mem::transmute_copy(&*(*object).add(index)) }
}

#[repr(C)]
struct PresentParameters {
    back_buffer_width: u32,
    back_buffer_height: u32,
    back_buffer_format: u32,
    back_buffer_count: u32,
    multi_sample_type: u32,
    multi_sample_quality: u32,
    swap_effect: u32,
    device_window: win::Hwnd,
    windowed: i32,
    enable_auto_depth_stencil: i32,
    auto_depth_stencil_format: u32,
    flags: u32,
    full_screen_refresh_rate: u32,
    presentation_interval: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex {
    x: f32,
    y: f32,
    z: f32,
    color: u32,
}

/// The cube's 36 vertices (two triangles a face), each face a colour,
/// lighter at one corner.
fn cube() -> [Vertex; 36] {
    const FACES: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 0.3, 0.3]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.3, 0.8, 0.4]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [0.3, 0.5, 0.95]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.95, 0.8, 0.3]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.8, 0.4, 0.9]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.3, 0.85, 0.85]),
    ];
    let mut out = [Vertex { x: 0.0, y: 0.0, z: 0.0, color: 0 }; 36];
    for (f, (n, u, v, c)) in FACES.iter().enumerate() {
        let corner = |a: f32, b: f32| {
            let light = 0.75 + 0.25 * (a + b) / 2.0;
            let p = |i: usize| (n[i] + a * u[i] + b * v[i]) * 0.5;
            let channel = |x: f32| ((x * light * 255.0) as u32).min(255);
            Vertex { x: p(0), y: p(1), z: p(2), color: 0xFF00_0000 | channel(c[0]) << 16 | channel(c[1]) << 8 | channel(c[2]) }
        };
        let quad = [corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)];
        out[f * 6..f * 6 + 6].copy_from_slice(&quad);
    }
    out
}

/// Direct3D's matrices are rows, multiplying row vectors.
fn world(angle: f32, x: f32, y: f32, scale: f32) -> [f32; 16] {
    let (s1, c1) = (sin(angle), cos(angle));
    let (s2, c2) = (sin(angle * 0.7), cos(angle * 0.7));
    // Rotate about y, then about x, then move 3 away.
    let k = scale;
    [c1 * k, s1 * s2 * k, -s1 * c2 * k, 0.0, 0.0, c2 * k, s2 * k, 0.0, s1 * k, -c1 * s2 * k, c1 * c2 * k, 0.0, x, y, 3.0, 1.0]
}

fn projection(aspect: f32) -> [f32; 16] {
    let (near, far) = (0.5f32, 10.0f32);
    let y = 1.0 / 0.5773503f32;
    let q = far / (far - near);
    [y / aspect, 0.0, 0.0, 0.0, 0.0, y, 0.0, 0.0, 0.0, 0.0, q, 1.0, 0.0, 0.0, -q * near, 0.0]
}

#[unsafe(no_mangle)]
pub extern "system" fn mainCRTStartup() -> ! {
    let [seconds, width, height, interval, cubes] = win::numbers();
    let cubes = cubes.unwrap_or(1).max(1);
    let side = (1..).find(|s: &i64| s * s >= cubes).unwrap_or(1);
    let seconds = seconds.unwrap_or(10).max(1);
    let started = now_ms();
    let (hwnd, width, height) = open_window(b"Direct3D 9 test (Wine)", width.unwrap_or(656) as i32, height.unwrap_or(519) as i32);
    let d3d = unsafe { Direct3DCreate9(32) };
    if d3d.is_null() {
        fail(b"Direct3DCreate9", 0);
    }
    unsafe {
        // IDirect3D9::GetAdapterIdentifier (5): its Description, after 512
        // bytes of Driver.
        let mut identifier = [0u8; 1200];
        let get_identifier: extern "system" fn(*mut *const usize, u32, u32, *mut u8) -> i32 = method(d3d, 5);
        if get_identifier(d3d, 0, 0, identifier.as_mut_ptr()) == 0 {
            Line::new().s(b"d3d9test: adapter: ").cstr(identifier.as_ptr().add(512)).say();
        }
    }
    let mut parameters = PresentParameters {
        back_buffer_width: width as u32,
        back_buffer_height: height as u32,
        back_buffer_format: 0,
        back_buffer_count: 1,
        multi_sample_type: 0,
        multi_sample_quality: 0,
        swap_effect: 1, // D3DSWAPEFFECT_DISCARD
        device_window: hwnd,
        windowed: 1,
        enable_auto_depth_stencil: 1,
        auto_depth_stencil_format: 80, // D3DFMT_D16
        flags: 0,
        full_screen_refresh_rate: 0,
        // D3DPRESENT_INTERVAL_ONE or _IMMEDIATE.
        presentation_interval: if interval == Some(1) { 1 } else { 0x8000_0000 },
    };
    let mut device: *mut *const usize = null_mut();
    unsafe {
        // IDirect3D9::CreateDevice (16): the HAL device, vertices processed
        // by "hardware" (by Mesa here), then by software if that fails.
        let create: extern "system" fn(*mut *const usize, u32, u32, win::Hwnd, u32, *mut PresentParameters, *mut *mut *const usize) -> i32 = method(d3d, 16);
        let mut result = create(d3d, 0, 1, hwnd, 0x40, &mut parameters, &mut device);
        if result != 0 {
            result = create(d3d, 0, 1, hwnd, 0x20, &mut parameters, &mut device);
        }
        if result != 0 || device.is_null() {
            fail(b"CreateDevice", result);
        }
    }
    Line::new().s(b"d3d9test: device made, up in ").n((now_ms() - started) as i64).s(b" ms").say();
    type SetRenderState = extern "system" fn(*mut *const usize, u32, u32) -> i32;
    type SetTransform = extern "system" fn(*mut *const usize, u32, *const [f32; 16]) -> i32;
    let (set_render_state, set_transform): (SetRenderState, SetTransform) = unsafe { (method(device, 57), method(device, 44)) };
    let set_fvf: extern "system" fn(*mut *const usize, u32) -> i32 = unsafe { method(device, 89) };
    let clear: extern "system" fn(*mut *const usize, u32, *const c_void, u32, u32, f32, u32) -> i32 = unsafe { method(device, 43) };
    let begin_scene: extern "system" fn(*mut *const usize) -> i32 = unsafe { method(device, 41) };
    let end_scene: extern "system" fn(*mut *const usize) -> i32 = unsafe { method(device, 42) };
    let draw: extern "system" fn(*mut *const usize, u32, u32, *const c_void, u32) -> i32 = unsafe { method(device, 83) };
    let present: extern "system" fn(*mut *const usize, *const c_void, *const c_void, win::Hwnd, *const c_void) -> i32 = unsafe { method(device, 17) };
    set_render_state(device, 137, 0); // D3DRS_LIGHTING off
    set_render_state(device, 22, 1); // D3DRS_CULLMODE none
    set_render_state(device, 7, 1); // D3DRS_ZENABLE
    set_transform(device, 3, &projection(width as f32 / height as f32)); // D3DTS_PROJECTION
    set_fvf(device, 0x002 | 0x040); // D3DFVF_XYZ | D3DFVF_DIFFUSE
    let vertices = cube();
    match win::cycle_mhz() {
        Some(mhz) => Line::new().s(b"d3d9test: timed by the cycle counter, ").n(mhz as i64).s(b" MHz").say(),
        None => Line::new().s(b"d3d9test: timed by QueryPerformanceCounter").say(),
    }
    let first = now_ms();
    let (mut last, mut last_frames) = (first, 0);
    let mut frames = 0;
    while now_ms() - first < seconds as f64 * 1000.0 {
        frames += 1;
        pump();
        clear(device, 0, null(), 1 | 2, 0xFF14_1420, 1.0, 0);
        begin_scene(device);
        let t = (now_ms() - first) as f32;
        for cube in 0..cubes {
            let cell = 2.2 / side as f32;
            let (x, y, scale) = if cubes == 1 {
                (0.0, 0.0, 1.0)
            } else {
                ((cube % side) as f32 * cell - 1.1 + cell / 2.0, (cube / side) as f32 * cell - 1.1 + cell / 2.0, cell * 0.7)
            };
            set_transform(device, 256, &world(t * 0.0015 + cube as f32 * 0.4, x, y, scale)); // D3DTS_WORLD
            let result = draw(device, 4, 12, vertices.as_ptr() as *const c_void, 16); // D3DPT_TRIANGLELIST
            if result != 0 {
                fail(b"DrawPrimitiveUP", result);
            }
        }
        end_scene(device);
        let result = present(device, null(), null(), null_mut(), null());
        if result != 0 {
            fail(b"Present", result);
        }
        let now = now_ms();
        if now - last >= 2000.0 {
            Line::new().s(b"d3d9test: ").n(frames).s(b" frames, the last 2 s at ").rate(frames - last_frames, now - last).s(b" a second").say();
            last = now;
            last_frames = frames;
        }
    }
    let took = now_ms() - first;
    Line::new()
        .s(b"d3d9test: PASS: ")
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
        let release: extern "system" fn(*mut *const usize) -> u32 = method(device, 2);
        release(device);
        let release: extern "system" fn(*mut *const usize) -> u32 = method(d3d, 2);
        release(d3d);
        ExitProcess(0)
    }
}
