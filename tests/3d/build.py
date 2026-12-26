"""Builds the 3D test programs into tests/3d/out (run on the build machine,
with Rust's own compiler and linker; nothing else needed):

- gltest: a Linux program (Alpine's musl, Mesa's libEGL, libwayland-client
  and libwayland-egl), linked dynamically. The real libraries are on the
  test disk, not here, so it's linked against stand-ins: tiny shared
  libraries with the same names (sonames) and symbols, made here. Only
  their names end up in gltest; the real ones are loaded when it runs.
- wgltest.exe and d3d9test.exe: Windows programs with no C runtime, for
  Wine (OpenGL through WGL, and Direct3D 9).

    python tests/3d/build.py
"""

import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "out")
LINUX = "x86_64-unknown-linux-gnu"

# The stand-ins: file name (for -l), soname, functions, data.
STUBS = [
    ("cmusl", "libc.musl-x86_64.so.1",
     ["__libc_start_main", "exit", "write", "clock_gettime", "sinf", "cosf", "strcmp", "getenv",
      "memcpy", "memset", "memmove", "memcmp", "bcmp"], []),
    ("wayland-client", "libwayland-client.so.0",
     ["wl_display_connect", "wl_display_disconnect", "wl_display_roundtrip", "wl_display_dispatch_pending",
      "wl_display_flush", "wl_proxy_marshal_flags", "wl_proxy_add_listener", "wl_proxy_get_version"],
     ["wl_registry_interface", "wl_compositor_interface", "wl_surface_interface"]),
    ("wayland-egl", "libwayland-egl.so.1", ["wl_egl_window_create", "wl_egl_window_destroy"], []),
    ("EGL", "libEGL.so.1",
     ["eglGetPlatformDisplay", "eglInitialize", "eglBindAPI", "eglChooseConfig", "eglCreateContext",
      "eglCreateWindowSurface", "eglCreatePbufferSurface", "eglMakeCurrent", "eglSwapBuffers", "eglSwapInterval",
      "eglQueryString", "eglGetError", "eglGetProcAddress", "eglTerminate"], []),
]

V = "core::ffi::c_void"
MEMORY = {
    "memcpy": f"(_: *mut {V}, _: *const {V}, _: usize) -> *mut {V} {{ core::ptr::null_mut() }}",
    "memmove": f"(_: *mut {V}, _: *const {V}, _: usize) -> *mut {V} {{ core::ptr::null_mut() }}",
    "memset": f"(_: *mut {V}, _: i32, _: usize) -> *mut {V} {{ core::ptr::null_mut() }}",
    "memcmp": f"(_: *const {V}, _: *const {V}, _: usize) -> i32 {{ 0 }}",
    "bcmp": f"(_: *const {V}, _: *const {V}, _: usize) -> i32 {{ 0 }}",
}

LINK = ["-C", "linker=rust-lld", "-C", "linker-flavor=ld.lld", "-C", "panic=abort"]


def run(args):
    print(" ".join(args))
    subprocess.run(args, check=True)


def stub(name, soname, functions, data):
    source = os.path.join(OUT, f"stub-{name}.rs")
    with open(source, "w", newline="") as f:
        f.write("#![no_std]\n#[panic_handler]\nfn panic(_: &core::panic::PanicInfo) -> ! { loop {} }\n")
        for function in functions:
            # (rustc checks the memory functions' signatures.)
            signature = MEMORY.get(function, "() {}")
            f.write(f"#[unsafe(no_mangle)]\npub unsafe extern \"C\" fn {function}{signature}\n")
        for symbol in data:
            f.write(f"#[unsafe(no_mangle)]\npub static {symbol}: [u8; 40] = [0; 40];\n")
    run(["rustc", "--edition", "2024", "--crate-type", "cdylib", "--target", LINUX, "-A", "non_upper_case_globals",
         *LINK, "-C", f"link-arg=-soname={soname}", "-o", os.path.join(OUT, f"lib{name}.so"), source])


def main():
    os.makedirs(OUT, exist_ok=True)
    for entry in STUBS:
        stub(*entry)
    run(["rustc", "--edition", "2024", "--crate-type", "bin", "--target", LINUX, "-C", "opt-level=2", "-C", "strip=debuginfo", *LINK,
         "-C", "link-arg=--dynamic-linker=/lib/ld-musl-x86_64.so.1", "-L", f"native={OUT}",
         *sum((["-l", f"dylib={name}"] for name, *_ in STUBS), []),
         "-o", os.path.join(OUT, "gltest"), os.path.join(HERE, "gltest.rs")])
    for program in ("wgltest", "d3d9test"):
        source = os.path.join(HERE, f"{program}.rs")
        if os.path.exists(source):
            run(["rustc", "--edition", "2024", "--crate-type", "bin", "-C", "opt-level=2", "-C", "panic=abort",
                 "-C", "link-arg=/SUBSYSTEM:CONSOLE", "-C", "link-arg=/ENTRY:mainCRTStartup", "-C", "link-arg=/NODEFAULTLIB",
                 "-o", os.path.join(OUT, f"{program}.exe"), source])


if __name__ == "__main__":
    sys.exit(main())
