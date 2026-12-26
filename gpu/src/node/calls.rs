//! The calls' numbers, names and the sizes of their arguments (Linux's
//! `include/uapi/drm/drm.h` and `i915_drm.h`).

use alloc::format;
use alloc::string::String;

pub const VERSION: u8 = 0x00;
pub const GET_UNIQUE: u8 = 0x01;
pub const GET_MAGIC: u8 = 0x02;
pub const GET_CLIENT: u8 = 0x05;
pub const GET_STATS: u8 = 0x06;
pub const SET_VERSION: u8 = 0x07;
pub const GEM_CLOSE: u8 = 0x09;
pub const GEM_FLINK: u8 = 0x0A;
pub const GEM_OPEN: u8 = 0x0B;
pub const GET_CAP: u8 = 0x0C;
pub const SET_CLIENT_CAP: u8 = 0x0D;
pub const AUTH_MAGIC: u8 = 0x11;
pub const PRIME_HANDLE_TO_FD: u8 = 0x2D;
pub const PRIME_FD_TO_HANDLE: u8 = 0x2E;
/// The driver's own calls are between these.
pub const DRIVER_FIRST: u8 = 0x40;
pub const DRIVER_END: u8 = 0xA0;
/// Those about screens.
pub const MODE_FIRST: u8 = 0xA0;
pub const MODE_LAST: u8 = 0xBE;
pub const SYNCOBJ_CREATE: u8 = 0xBF;
pub const SYNCOBJ_DESTROY: u8 = 0xC0;
pub const SYNCOBJ_HANDLE_TO_FD: u8 = 0xC1;
pub const SYNCOBJ_FD_TO_HANDLE: u8 = 0xC2;
pub const SYNCOBJ_WAIT: u8 = 0xC3;
pub const SYNCOBJ_RESET: u8 = 0xC4;
pub const SYNCOBJ_SIGNAL: u8 = 0xC5;
pub const SYNCOBJ_TIMELINE_WAIT: u8 = 0xCA;
pub const SYNCOBJ_QUERY: u8 = 0xCB;
pub const SYNCOBJ_TRANSFER: u8 = 0xCC;
pub const SYNCOBJ_TIMELINE_SIGNAL: u8 = 0xCD;
pub const SYNCOBJ_EVENTFD: u8 = 0xCF;
pub const SET_CLIENT_NAME: u8 = 0xD1;

// What GET_CAP asks about.
pub const CAP_PRIME: u64 = 0x5;
pub const CAP_TIMESTAMP_MONOTONIC: u64 = 0x6;
pub const CAP_SYNCOBJ: u64 = 0x13;
pub const CAP_SYNCOBJ_TIMELINE: u64 = 0x14;

// i915's, from DRIVER_FIRST.
pub const GETPARAM: u8 = 0x06;
pub const GEM_BUSY: u8 = 0x17;
pub const GEM_THROTTLE: u8 = 0x18;
pub const GEM_CREATE: u8 = 0x1B;
pub const GEM_PREAD: u8 = 0x1C;
pub const GEM_PWRITE: u8 = 0x1D;
pub const GEM_MMAP: u8 = 0x1E;
pub const GEM_SET_DOMAIN: u8 = 0x1F;
pub const GEM_SW_FINISH: u8 = 0x20;
pub const GEM_SET_TILING: u8 = 0x21;
pub const GEM_GET_TILING: u8 = 0x22;
pub const GEM_GET_APERTURE: u8 = 0x23;
/// GEM_MMAP_OFFSET, and GEM_MMAP_GTT before it, whose argument is shorter.
pub const GEM_MMAP_OFFSET: u8 = 0x24;
pub const GEM_MADVISE: u8 = 0x26;
pub const GEM_EXECBUFFER2: u8 = 0x29;
pub const GEM_WAIT: u8 = 0x2C;
pub const GEM_CONTEXT_CREATE: u8 = 0x2D;
pub const GEM_CONTEXT_DESTROY: u8 = 0x2E;
pub const GEM_SET_CACHING: u8 = 0x2F;
pub const GEM_GET_CACHING: u8 = 0x30;
pub const REG_READ: u8 = 0x31;
pub const GET_RESET_STATS: u8 = 0x32;
pub const GEM_USERPTR: u8 = 0x33;
pub const GEM_CONTEXT_GETPARAM: u8 = 0x34;
pub const GEM_CONTEXT_SETPARAM: u8 = 0x35;
pub const PERF_OPEN: u8 = 0x36;
pub const PERF_ADD_CONFIG: u8 = 0x37;
pub const PERF_REMOVE_CONFIG: u8 = 0x38;
pub const QUERY: u8 = 0x39;
pub const GEM_VM_CREATE: u8 = 0x3A;
pub const GEM_VM_DESTROY: u8 = 0x3B;
pub const GEM_CREATE_EXT: u8 = 0x3C;

/// Each call's name, and how many bytes its argument has.
const CALLS: &[(u8, &str, usize)] = &[
    (VERSION, "VERSION", 64),
    (GET_UNIQUE, "GET_UNIQUE", 16),
    (GET_MAGIC, "GET_MAGIC", 4),
    (GET_CLIENT, "GET_CLIENT", 40),
    (GET_STATS, "GET_STATS", 248),
    (SET_VERSION, "SET_VERSION", 16),
    (GEM_CLOSE, "GEM_CLOSE", 8),
    (GEM_FLINK, "GEM_FLINK", 8),
    (GEM_OPEN, "GEM_OPEN", 16),
    (GET_CAP, "GET_CAP", 16),
    (SET_CLIENT_CAP, "SET_CLIENT_CAP", 16),
    (AUTH_MAGIC, "AUTH_MAGIC", 4),
    (PRIME_HANDLE_TO_FD, "PRIME_HANDLE_TO_FD", 12),
    (PRIME_FD_TO_HANDLE, "PRIME_FD_TO_HANDLE", 12),
    (SYNCOBJ_CREATE, "SYNCOBJ_CREATE", 8),
    (SYNCOBJ_DESTROY, "SYNCOBJ_DESTROY", 8),
    (SYNCOBJ_HANDLE_TO_FD, "SYNCOBJ_HANDLE_TO_FD", 24),
    (SYNCOBJ_FD_TO_HANDLE, "SYNCOBJ_FD_TO_HANDLE", 24),
    (SYNCOBJ_WAIT, "SYNCOBJ_WAIT", 40),
    (SYNCOBJ_RESET, "SYNCOBJ_RESET", 16),
    (SYNCOBJ_SIGNAL, "SYNCOBJ_SIGNAL", 16),
    (SYNCOBJ_TIMELINE_WAIT, "SYNCOBJ_TIMELINE_WAIT", 48),
    (SYNCOBJ_QUERY, "SYNCOBJ_QUERY", 24),
    (SYNCOBJ_TRANSFER, "SYNCOBJ_TRANSFER", 32),
    (SYNCOBJ_TIMELINE_SIGNAL, "SYNCOBJ_TIMELINE_SIGNAL", 24),
    (SYNCOBJ_EVENTFD, "SYNCOBJ_EVENTFD", 24),
    (SET_CLIENT_NAME, "SET_CLIENT_NAME", 16),
    (DRIVER_FIRST + GETPARAM, "I915_GETPARAM", 16),
    (DRIVER_FIRST + GEM_BUSY, "I915_GEM_BUSY", 8),
    (DRIVER_FIRST + GEM_THROTTLE, "I915_GEM_THROTTLE", 0),
    (DRIVER_FIRST + GEM_CREATE, "I915_GEM_CREATE", 16),
    (DRIVER_FIRST + GEM_PREAD, "I915_GEM_PREAD", 32),
    (DRIVER_FIRST + GEM_PWRITE, "I915_GEM_PWRITE", 32),
    (DRIVER_FIRST + GEM_MMAP, "I915_GEM_MMAP", 40),
    (DRIVER_FIRST + GEM_SET_DOMAIN, "I915_GEM_SET_DOMAIN", 12),
    (DRIVER_FIRST + GEM_SW_FINISH, "I915_GEM_SW_FINISH", 4),
    (DRIVER_FIRST + GEM_SET_TILING, "I915_GEM_SET_TILING", 16),
    (DRIVER_FIRST + GEM_GET_TILING, "I915_GEM_GET_TILING", 16),
    (DRIVER_FIRST + GEM_GET_APERTURE, "I915_GEM_GET_APERTURE", 16),
    (DRIVER_FIRST + GEM_MMAP_OFFSET, "I915_GEM_MMAP_OFFSET", 32),
    (DRIVER_FIRST + GEM_MADVISE, "I915_GEM_MADVISE", 12),
    (DRIVER_FIRST + GEM_EXECBUFFER2, "I915_GEM_EXECBUFFER2", 64),
    (DRIVER_FIRST + GEM_WAIT, "I915_GEM_WAIT", 16),
    (DRIVER_FIRST + GEM_CONTEXT_CREATE, "I915_GEM_CONTEXT_CREATE", 16),
    (DRIVER_FIRST + GEM_CONTEXT_DESTROY, "I915_GEM_CONTEXT_DESTROY", 8),
    (DRIVER_FIRST + GEM_SET_CACHING, "I915_GEM_SET_CACHING", 8),
    (DRIVER_FIRST + GEM_GET_CACHING, "I915_GEM_GET_CACHING", 8),
    (DRIVER_FIRST + REG_READ, "I915_REG_READ", 16),
    (DRIVER_FIRST + GET_RESET_STATS, "I915_GET_RESET_STATS", 24),
    (DRIVER_FIRST + GEM_USERPTR, "I915_GEM_USERPTR", 24),
    (DRIVER_FIRST + GEM_CONTEXT_GETPARAM, "I915_GEM_CONTEXT_GETPARAM", 24),
    (DRIVER_FIRST + GEM_CONTEXT_SETPARAM, "I915_GEM_CONTEXT_SETPARAM", 24),
    (DRIVER_FIRST + PERF_OPEN, "I915_PERF_OPEN", 16),
    (DRIVER_FIRST + PERF_ADD_CONFIG, "I915_PERF_ADD_CONFIG", 72),
    (DRIVER_FIRST + PERF_REMOVE_CONFIG, "I915_PERF_REMOVE_CONFIG", 8),
    (DRIVER_FIRST + QUERY, "I915_QUERY", 16),
    (DRIVER_FIRST + GEM_VM_CREATE, "I915_GEM_VM_CREATE", 16),
    (DRIVER_FIRST + GEM_VM_DESTROY, "I915_GEM_VM_DESTROY", 16),
    (DRIVER_FIRST + GEM_CREATE_EXT, "I915_GEM_CREATE_EXT", 24),
];

/// A call's name, for the log.
pub fn name(number: u8) -> String {
    match CALLS.iter().find(|call| call.0 == number) {
        Some((_, name, _)) => String::from(*name),
        None => format!("call {number:#04x}"),
    }
}

/// How big a call's argument is, if there's such a call.
pub fn size(number: u8) -> Option<usize> {
    let known = CALLS.iter().find(|call| call.0 == number).map(|call| call.2);
    known.or((MODE_FIRST..=MODE_LAST).contains(&number).then_some(0))
}
