//! A Linux program that checks Genesis runs Linux programs as Linux would:
//! no Genesis library, only Linux's system calls, made directly. It checks
//! what it finds on its stack at the start (arguments, environment, the
//! auxiliary vector), that system calls keep its registers, thread-local
//! storage through the FS register, memory (brk, mmap, mremap, munmap),
//! files and folders (open, read, write, lseek, pread, stat, getdents64,
//! mmap of a file, unlink), the current folder, the clock, sleeping,
//! random numbers, the terminal (ioctl), futexes, and a call Genesis
//! doesn't have yet. It ends with `linuxtest: PASS` or `linuxtest: FAIL`.
//!
//! `linuxtest [words...]` prints its arguments too.

#![no_std]
#![no_main]

use core::arch::{asm, naked_asm};
use core::fmt::{self, Write};

// memcpy, memset and the rest, which a C library would give (the same
// file Genesis's library and kernel use).
#[path = "../../../user/src/mem.rs"]
mod mem;

// Linux's system call numbers (x86-64).
const READ: u64 = 0;
const WRITE: u64 = 1;
const OPEN: u64 = 2;
const CLOSE: u64 = 3;
const STAT: u64 = 4;
const FSTAT: u64 = 5;
const LSEEK: u64 = 8;
const MMAP: u64 = 9;
const MUNMAP: u64 = 11;
const BRK: u64 = 12;
const IOCTL: u64 = 16;
const PREAD64: u64 = 17;
const SCHED_YIELD: u64 = 24;
const MREMAP: u64 = 25;
const NANOSLEEP: u64 = 35;
const GETPID: u64 = 39;
const FORK: u64 = 57;
const UNAME: u64 = 63;
const GETCWD: u64 = 79;
const CHDIR: u64 = 80;
const UNLINK: u64 = 87;
const ARCH_PRCTL: u64 = 158;
const FUTEX: u64 = 202;
const GETDENTS64: u64 = 217;
const CLOCK_GETTIME: u64 = 228;
const EXIT_GROUP: u64 = 231;
const GETRANDOM: u64 = 318;

const ENOENT: i64 = 2;
const EAGAIN: i64 = 11;
const ENOSYS: i64 = 38;
const ETIMEDOUT: i64 = 110;

/// A Linux system call: only RAX (the result), RCX and R11 may change.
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
    say!("linuxtest: {} {what}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        unsafe { FAILED = true };
    }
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

extern "C" fn start(stack: *const u64) -> ! {
    let word = |i: usize| unsafe { *stack.add(i) };
    let argc = word(0) as usize;
    let mut args = [""; 16];
    for (i, arg) in args.iter_mut().enumerate().take(argc) {
        *arg = unsafe { text(word(1 + i)) };
    }
    let mut at = argc + 2;
    let mut env = 0;
    let mut home = "";
    while word(at) != 0 {
        let variable = unsafe { text(word(at)) };
        if let Some(value) = variable.strip_prefix("HOME=") {
            home = value;
        }
        env += 1;
        at += 1;
    }
    at += 1;
    let (mut page, mut random, mut phdr, mut entry, mut execfn) = (0, 0, 0, 0, 0);
    while word(at) != 0 {
        let (kind, value) = (word(at), word(at + 1));
        match kind {
            6 => page = value,
            25 => random = value,
            3 => phdr = value,
            9 => entry = value,
            31 => execfn = value,
            _ => {}
        }
        at += 2;
    }
    say!("linuxtest: arguments {:?}", &args[..argc.min(16)]);
    check(argc >= 1 && !args[0].is_empty(), format_args!("argc {argc}, argv[0] {:?}", args[0]));
    check(env >= 1 && !home.is_empty(), format_args!("{env} environment variables, HOME={home}"));
    check(page == 4096, format_args!("AT_PAGESZ {page}"));
    check(random != 0 && unsafe { *(random as *const [u8; 16]) } != [0; 16], format_args!("AT_RANDOM has 16 random bytes"));
    check(phdr != 0 && unsafe { *(phdr as *const u32) } == 6 || unsafe { *(phdr as *const u32) } == 1, format_args!("AT_PHDR points at the program headers"));
    check(entry == _start as *const () as u64, format_args!("AT_ENTRY is _start"));
    check(execfn != 0, format_args!("AT_EXECFN {:?}", if execfn != 0 { unsafe { text(execfn) } } else { "" }));

    registers();
    thread_local();
    memory();
    files();
    folders();
    the_rest();

    let failed = unsafe { FAILED };
    say!("linuxtest: {}", if failed { "FAIL" } else { "PASS" });
    sys(EXIT_GROUP, &[failed as u64]);
    unreachable!()
}

/// System calls leave the argument registers as they were.
fn registers() {
    let (mut rdi, mut rsi, mut rdx, mut r10, mut r8, mut r9) = (0x1111u64, 0x2222u64, 0x3333u64, 0x4444u64, 0x5555u64, 0x6666u64);
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") GETPID => _,
            inout("rdi") rdi, inout("rsi") rsi, inout("rdx") rdx, inout("r10") r10, inout("r8") r8, inout("r9") r9,
            lateout("rcx") _, lateout("r11") _,
            options(nostack),
        );
    }
    check([rdi, rsi, rdx, r10, r8, r9] == [0x1111, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666], format_args!("system calls keep RDI, RSI, RDX, R10, R8 and R9"));
}

/// Thread-local storage: the FS register's base, kept across switches.
fn thread_local() {
    static mut BLOCK: [u64; 4] = [0; 4];
    let block = &raw mut BLOCK as u64;
    unsafe { BLOCK[0] = block };
    unsafe { BLOCK[1] = 0xC0FFEE };
    let set = sys(ARCH_PRCTL, &[0x1002, block]);
    let mut base = 0u64;
    let got = sys(ARCH_PRCTL, &[0x1003, &raw mut base as u64]);
    let mut seen_before = 0u64;
    unsafe { asm!("mov {}, fs:[8]", out(reg) seen_before) };
    for _ in 0..20 {
        sys(SCHED_YIELD, &[]);
    }
    sys(NANOSLEEP, &[[0u64, 30_000_000].as_ptr() as u64, 0]);
    let mut seen_after = 0u64;
    unsafe { asm!("mov {}, fs:[8]", out(reg) seen_after) };
    check(set == 0 && got == 0 && base == block, format_args!("arch_prctl sets and gets the FS base"));
    check(seen_before == 0xC0FFEE && seen_after == 0xC0FFEE, format_args!("fs:[8] reads the block, before and after switches ({seen_before:#x}, {seen_after:#x})"));
}

fn memory() {
    // The break.
    let start = sys(BRK, &[0]) as u64;
    let grown = sys(BRK, &[start + (1 << 20)]) as u64;
    let ok = grown == start + (1 << 20) && {
        let area = unsafe { core::slice::from_raw_parts_mut(start as *mut u8, 1 << 20) };
        area.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
        area.iter().enumerate().all(|(i, &b)| b == i as u8)
    };
    check(ok, format_args!("brk grows the break by 1 MiB from {start:#x}"));

    // Memory of its own, made bigger, then given back.
    let block = sys(MMAP, &[0, 4 << 20, 3, 0x22, u64::MAX, 0]);
    let ok = block > 0 && {
        let area = unsafe { core::slice::from_raw_parts_mut(block as *mut u32, 1 << 20) };
        let zero = area.iter().all(|&w| w == 0);
        area.iter_mut().enumerate().for_each(|(i, w)| *w = i as u32);
        zero
    };
    check(ok, format_args!("mmap gives 4 MiB, zero-filled, at {block:#x}"));
    let moved = sys(MREMAP, &[block as u64, 4 << 20, 8 << 20, 1]);
    let ok = moved > 0 && {
        let area = unsafe { core::slice::from_raw_parts(moved as *const u32, 1 << 20) };
        area.iter().enumerate().all(|(i, &w)| w == i as u32)
    };
    check(ok, format_args!("mremap makes it 8 MiB, keeping what's in it ({})", if moved == block { "where it was" } else { "moved" }));
    check(sys(MUNMAP, &[moved as u64, 8 << 20]) == 0, format_args!("munmap gives it back"));
}

const PATH: &[u8] = b"/data/linuxtest.txt\0";
const LINE: &[u8] = b"Hello from a Linux program on Genesis.\n";

fn files() {
    let fd = sys(OPEN, &[PATH.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    let mut wrote = 0;
    for _ in 0..1000 {
        wrote += sys(WRITE, &[fd as u64, LINE.as_ptr() as u64, LINE.len() as u64]);
    }
    let closed = sys(CLOSE, &[fd as u64]);
    let size = LINE.len() as i64 * 1000;
    check(fd >= 3 && wrote == size && closed == 0, format_args!("open, write {wrote} bytes, close (descriptor {fd})"));

    let mut stat = [0u64; 18];
    let stated = sys(STAT, &[PATH.as_ptr() as u64, stat.as_mut_ptr() as u64]);
    check(stated == 0 && stat[6] == size as u64 && stat[3] as u32 & 0o170000 == 0o100000, format_args!("stat: a file of {} bytes", stat[6]));

    let fd = sys(OPEN, &[PATH.as_ptr() as u64, 0, 0]);
    let end = sys(LSEEK, &[fd as u64, 0, 2]);
    sys(LSEEK, &[fd as u64, LINE.len() as u64 * 7, 0]);
    let mut buffer = [0u8; 64];
    let got = sys(READ, &[fd as u64, buffer.as_mut_ptr() as u64, LINE.len() as u64]);
    let mut at_three = [0u8; 64];
    let pread = sys(PREAD64, &[fd as u64, at_three.as_mut_ptr() as u64, LINE.len() as u64, LINE.len() as u64 * 3]);
    let mut fstat = [0u64; 18];
    let fstated = sys(FSTAT, &[fd as u64, fstat.as_mut_ptr() as u64]);
    check(end == size && got == LINE.len() as i64 && &buffer[..LINE.len()] == LINE, format_args!("lseek to the end ({end}) and back, read a line"));
    check(pread == LINE.len() as i64 && &at_three[..LINE.len()] == LINE && fstated == 0 && fstat[6] == size as u64, format_args!("pread64 and fstat"));

    // A file mapped into memory (a private copy).
    let mapped = sys(MMAP, &[0, size as u64, 1, 0x02, fd as u64, 0]);
    let ok = mapped > 0 && {
        let data = unsafe { core::slice::from_raw_parts(mapped as *const u8, size as usize) };
        data.chunks(LINE.len()).all(|line| line == LINE)
    };
    check(ok, format_args!("mmap of the file holds its lines"));
    sys(MUNMAP, &[mapped as u64, size as u64]);
    sys(CLOSE, &[fd as u64]);

    check(sys(UNLINK, &[PATH.as_ptr() as u64]) == 0 && sys(STAT, &[PATH.as_ptr() as u64, stat.as_mut_ptr() as u64]) == -ENOENT, format_args!("unlink, and it's gone (ENOENT)"));
}

fn folders() {
    let fd = sys(OPEN, &[c"/data".as_ptr() as u64, 0o200000, 0]);
    let mut buffer = [0u8; 4096];
    let (mut entries, mut dot) = (0, false);
    loop {
        let got = sys(GETDENTS64, &[fd as u64, buffer.as_mut_ptr() as u64, buffer.len() as u64]);
        if got <= 0 {
            break;
        }
        let mut at = 0;
        while at < got as usize {
            let length = u16::from_le_bytes([buffer[at + 16], buffer[at + 17]]) as usize;
            let name = &buffer[at + 19..at + length];
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            dot |= name == b"." && buffer[at + 18] == 4;
            entries += 1;
            at += length;
        }
    }
    sys(CLOSE, &[fd as u64]);
    check(entries > 2 && dot, format_args!("getdents64 lists /data: {entries} entries, \".\" a folder"));

    let mut cwd = [0u8; 256];
    let before_len = sys(GETCWD, &[cwd.as_mut_ptr() as u64, 256]);
    let before = core::str::from_utf8(&cwd[..(before_len.max(1) - 1) as usize]).unwrap_or("?");
    let mut saved = [0u8; 256];
    saved[..before.len()].copy_from_slice(before.as_bytes());
    let changed = sys(CHDIR, &[c"/boot".as_ptr() as u64]);
    let mut now = [0u8; 256];
    let len = sys(GETCWD, &[now.as_mut_ptr() as u64, 256]);
    check(changed == 0 && &now[..(len.max(1) - 1) as usize] == b"/boot", format_args!("chdir /boot and getcwd (it was {before})"));
    saved[before.len()] = 0;
    sys(CHDIR, &[saved.as_ptr() as u64]);
}

fn the_rest() {
    let mut name = [0u8; 65 * 6];
    sys(UNAME, &[name.as_mut_ptr() as u64]);
    check(name.starts_with(b"Linux\0"), format_args!("uname says Linux, on {}", core::str::from_utf8(&name[65 * 3..65 * 3 + 20]).unwrap_or("?").trim_end_matches('\0')));

    let mut before = [0u64; 2];
    let mut after = [0u64; 2];
    sys(CLOCK_GETTIME, &[1, before.as_mut_ptr() as u64]);
    sys(NANOSLEEP, &[[0u64, 50_000_000].as_ptr() as u64, 0]);
    sys(CLOCK_GETTIME, &[1, after.as_mut_ptr() as u64]);
    let slept = (after[0] * 1000 + after[1] / 1_000_000) as i64 - (before[0] * 1000 + before[1] / 1_000_000) as i64;
    check((40..2000).contains(&slept), format_args!("nanosleep 50 ms took {slept} ms by CLOCK_MONOTONIC"));

    let mut bytes = [0u8; 32];
    check(sys(GETRANDOM, &[bytes.as_mut_ptr() as u64, 32, 0]) == 32 && bytes != [0; 32], format_args!("getrandom"));

    let mut termios = [0u8; 36];
    let mut size = [0u16; 4];
    let tty = sys(IOCTL, &[1, 0x5401, termios.as_mut_ptr() as u64]);
    let winsize = sys(IOCTL, &[1, 0x5413, size.as_mut_ptr() as u64]);
    check(tty == 0 && winsize == 0 && size[1] > 0, format_args!("the terminal: {} columns, {} rows", size[1], size[0]));

    let mut word = 5u32;
    let woke = sys(FUTEX, &[&raw mut word as u64, 1 | 128, 1]);
    let changed = sys(FUTEX, &[&raw mut word as u64, 128, 4, 0]);
    let timeout = [0u64, 20_000_000];
    let timed_out = sys(FUTEX, &[&raw mut word as u64, 128, 5, timeout.as_ptr() as u64]);
    word = 6;
    check(woke == 0 && changed == -EAGAIN && timed_out == -ETIMEDOUT, format_args!("futex: wake, EAGAIN, ETIMEDOUT ({word})"));

    check(sys(FORK, &[]) == -ENOSYS, format_args!("fork isn't there yet (ENOSYS)"));
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    say!("linuxtest: panic: {info}");
    sys(EXIT_GROUP, &[101]);
    loop {}
}
