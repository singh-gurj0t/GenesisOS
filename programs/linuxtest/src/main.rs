//! A Linux program that checks Genesis runs Linux programs as Linux would:
//! no Genesis library, only Linux's system calls, made directly. It checks
//! what it finds on its stack at the start (arguments, environment, the
//! auxiliary vector), that system calls keep its registers, thread-local
//! storage through the FS register, memory (brk, mmap, mremap, munmap;
//! MAP_FIXED, mprotect, madvise, mincore, memory given as it's touched),
//! files and folders (open, read, write, lseek, pread, stat, getdents64,
//! mmap of a file, unlink), files and folders renamed while open, extended
//! attributes, symbolic links, the Linux folder (/data/linux, seen at
//! the top), the current folder, the clock, sleeping,
//! random numbers, the terminal (ioctl), futexes, and processes: fork
//! (its copy's memory its own), wait4, pipes between them, execve, signals
//! (handlers, blocking, ending a process, SIGCHLD, a wait cut short),
//! process groups, vfork and poll; and sockets: TCP between two processes
//! over the loopback, a refused connection, UDP both ways, a socket pair,
//! a connection made without waiting, and /etc/resolv.conf; and threads:
//! two sharing memory, each its own number, joined as a C library joins
//! them; a futex between them; a signal to one thread, to one that only
//! calculates too; exit_group from a
//! thread; a process going on after its first thread has ended; fork from
//! a thread; exec while other threads run; files several programs have
//! open at once, renaming them, and locks on them (see sharing.rs);
//! sound, as alsa-lib plays it (see sound.rs); the clock and sleeps (see
//! time.rs); what's saved on the drive (see saving.rs); inotify (see
//! watching.rs); processor time, and locks left behind (see usage.rs);
//! equal pages of several programs, kept once (see merging.rs); and memory
//! running out (see oom.rs).
//! It ends with `linuxtest: PASS` or `linuxtest: FAIL`.
//!
//! `linuxtest [words...]` prints its arguments too; `linuxtest child N`
//! (what its exec check runs) just ends with code N.

#![no_std]
#![no_main]

use core::arch::{asm, naked_asm};
use core::fmt::{self, Write};

// memcpy, memset and the rest, which a C library would give (the same
// file Genesis's library and kernel use).
#[path = "../../../user/src/mem.rs"]
mod mem;
mod merging;
mod oom;
mod saving;
mod segments;
mod sharing;
mod sound;
mod time;
mod usage;
mod wakeups;
mod watching;

// Linux's system call numbers (x86-64).
const READ: u64 = 0;
const WRITE: u64 = 1;
const OPEN: u64 = 2;
const CLOSE: u64 = 3;
const STAT: u64 = 4;
const FSTAT: u64 = 5;
const LSTAT: u64 = 6;
const LSEEK: u64 = 8;
const MMAP: u64 = 9;
const MPROTECT: u64 = 10;
const MUNMAP: u64 = 11;
const BRK: u64 = 12;
const IOCTL: u64 = 16;
const POLL: u64 = 7;
const RT_SIGACTION: u64 = 13;
const RT_SIGPROCMASK: u64 = 14;
const PIPE: u64 = 22;
const PAUSE: u64 = 34;
const VFORK: u64 = 58;
const EXECVE: u64 = 59;
const WAIT4: u64 = 61;
const KILL: u64 = 62;
const SETPGID: u64 = 109;
const GETPPID: u64 = 110;
const GETPGRP: u64 = 111;
const RT_SIGPENDING: u64 = 127;
const SETITIMER: u64 = 38;
const CLONE: u64 = 56;
const EXIT: u64 = 60;
const GETTID: u64 = 186;
const TGKILL: u64 = 234;
const SCHED_GETAFFINITY: u64 = 204;
const FLOCK: u64 = 73;
const STATFS: u64 = 137;
const SOCKET: u64 = 41;
const CONNECT: u64 = 42;
const ACCEPT: u64 = 43;
const SENDTO: u64 = 44;
const RECVFROM: u64 = 45;
const BIND: u64 = 49;
const LISTEN: u64 = 50;
const GETSOCKNAME: u64 = 51;
const SOCKETPAIR: u64 = 53;
const GETSOCKOPT: u64 = 55;
const SENDMSG: u64 = 46;
const RECVMSG: u64 = 47;
const GETPEERNAME: u64 = 52;
const ACCEPT4: u64 = 288;
const PREAD64: u64 = 17;
const PWRITE64: u64 = 18;
const RENAME: u64 = 82;
const OPENAT: u64 = 257;
const SETXATTR: u64 = 188;
const LSETXATTR: u64 = 189;
const FSETXATTR: u64 = 190;
const GETXATTR: u64 = 191;
const LGETXATTR: u64 = 192;
const FGETXATTR: u64 = 193;
const LISTXATTR: u64 = 194;
const REMOVEXATTR: u64 = 197;
const PRCTL: u64 = 157;
const CLOSE_RANGE: u64 = 436;
const DUP: u64 = 32;
const GETRLIMIT: u64 = 97;
const SCHED_YIELD: u64 = 24;
const GETCPU: u64 = 309;
const MREMAP: u64 = 25;
const MINCORE: u64 = 27;
const MADVISE: u64 = 28;
const NANOSLEEP: u64 = 35;
const GETPID: u64 = 39;
const FORK: u64 = 57;
const UNAME: u64 = 63;
const GETCWD: u64 = 79;
const CHDIR: u64 = 80;
const MKDIR: u64 = 83;
const RMDIR: u64 = 84;
const UNLINK: u64 = 87;
const SYMLINK: u64 = 88;
const READLINK: u64 = 89;
const SYSINFO: u64 = 99;
const ARCH_PRCTL: u64 = 158;
const SIGALTSTACK: u64 = 131;
const FUTEX: u64 = 202;
const GETDENTS64: u64 = 217;
const CLOCK_GETTIME: u64 = 228;
const CLOCK_NANOSLEEP: u64 = 230;
const EXIT_GROUP: u64 = 231;
const PROCESS_VM_READV: u64 = 310;
const PROCESS_VM_WRITEV: u64 = 311;
const GETRANDOM: u64 = 318;
const MEMFD_CREATE: u64 = 319;
const FTRUNCATE: u64 = 77;
const FCNTL: u64 = 72;
const EPOLL_CREATE1: u64 = 291;
const EPOLL_CTL: u64 = 233;
const EPOLL_WAIT: u64 = 232;
const EPOLL_PWAIT: u64 = 281;
const EVENTFD2: u64 = 290;
const TIMERFD_CREATE: u64 = 283;
const TIMERFD_SETTIME: u64 = 286;
const SETSID: u64 = 112;
const SIGINT: u64 = 2;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const EACCES: i64 = 13;
const EXDEV: i64 = 18;
const EINVAL: i64 = 22;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const ERANGE: i64 = 34;
const ENODATA: i64 = 61;
const EOPNOTSUPP: i64 = 95;
const ESRCH: i64 = 3;
const EINTR: i64 = 4;
const ECHILD: i64 = 10;
const ECONNREFUSED: i64 = 111;
const EADDRINUSE: i64 = 98;
const EINPROGRESS: i64 = 115;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EEXIST: i64 = 17;
const ELOOP: i64 = 40;
const ETIMEDOUT: i64 = 110;
const EFAULT: i64 = 14;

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

/// A line being put together, written whole (processes writing at once
/// don't mix their lines' letters).
struct Out {
    line: [u8; 512],
    len: usize,
}

impl Write for Out {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let room = self.line.len() - self.len;
        let count = text.len().min(room);
        self.line[self.len..self.len + count].copy_from_slice(&text.as_bytes()[..count]);
        self.len += count;
        Ok(())
    }
}

impl Out {
    fn new() -> Out {
        Out { line: [0; 512], len: 0 }
    }

    fn flush(&self) {
        sys(WRITE, &[1, self.line.as_ptr() as u64, self.len as u64]);
    }
}

macro_rules! say {
    ($($arg:tt)*) => {{
        let mut out = Out::new();
        let _ = writeln!(out, $($arg)*);
        out.flush();
    }};
}
// (For the modules above, too.)
pub(crate) use say;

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
    // What the exec check runs: just an ending, with the code asked for.
    if argc >= 3 && args[1] == "child" {
        sys(EXIT_GROUP, &[args[2].parse::<u64>().unwrap_or(1)]);
    }
    say!("linuxtest: arguments {:?}", &args[..argc.min(16)]);
    // `linuxtest wakeups N C`: only threads and processes waking each
    // other, N times each, in C copies at once (a stress test).
    if argc >= 2 && args[1] == "wakeups" {
        let rounds = args.get(2).and_then(|n| n.parse().ok()).unwrap_or(2000);
        let copies = args.get(3).and_then(|n| n.parse().ok()).unwrap_or(4);
        wakeups::run(rounds, copies);
        finish();
    }
    // `linuxtest tone RATE FORMAT CHANNELS MS`: only a tone, through ALSA.
    if argc >= 2 && args[1] == "tone" {
        let number = |i: usize, default: u32| args.get(i).and_then(|n| n.parse().ok()).unwrap_or(default);
        sound::tone(number(2, 44_100), args.get(3).copied().unwrap_or("s16"), number(4, 2), number(5, 1000));
        finish();
    }
    // `linuxtest saves &`, copies made in the shell, then `linuxtest copies
    // N`; `linuxtest races N`; `linuxtest killed N`; `linuxtest crowd N`; and
    // `linuxtest full` (see sharing.rs). `linuxtest merge SECONDS` (see
    // merging.rs); `linuxtest oom N` (see oom.rs); `linuxtest shared`
    // (`shared_memory`).
    if argc >= 2 && ["saves", "copies", "races", "killed", "crowd", "full", "merge", "oom", "shared"].contains(&args[1]) {
        let times = args.get(2).and_then(|n| n.parse().ok()).unwrap_or(1);
        match args[1] {
            "saves" => sharing::saves(),
            "copies" => sharing::copies(times),
            "races" => sharing::at_once(times),
            "killed" => sharing::killed_waiting(times),
            "crowd" => (0..times).for_each(|_| sharing::crowd()),
            "shared" => shared_memory(),
            "oom" => (0..times).for_each(|_| oom::run()),
            "merge" => {
                merging::equal_pages();
                merging::under_threads(times as u64);
            }
            _ => sharing::full_drive(),
        }
        finish();
    }
    // `linuxtest clock SECONDS` (see time.rs) and `linuxtest saving N` (see
    // saving.rs): only measured.
    if argc >= 2 && ["clock", "saving"].contains(&args[1]) {
        let number = args.get(2).and_then(|n| n.parse().ok());
        if args[1] == "clock" { time::measure(number.unwrap_or(60)) } else { saving::measure(number.unwrap_or(200)) }
        finish();
    }
    // `linuxtest watch &`, then files changed in the shell (see watching.rs).
    if argc >= 2 && args[1] == "watch" {
        watching::others();
        finish();
    }
    // `linuxtest saved make`, the computer stopped as if the power went, and
    // `linuxtest saved check` once it's started again (see saving.rs).
    if argc >= 3 && args[1] == "saved" {
        if args[2] == "make" {
            saving::make();
        }
        saving::look();
        finish();
    }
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
    more_memory();
    files();
    editing();
    sharing::shared_files();
    sharing::renames();
    sharing::mapped_files();
    sharing::at_once(1);
    sharing::locks();
    sharing::waiting_for_locks();
    moved_while_open();
    attributes();
    sharing::clock();
    time::run();
    saving::run();
    watching::run();
    usage::run();
    descriptors_and_parents();
    folders();
    the_rest();
    processes();
    signals();
    faults();
    segments::run();
    sockets();
    unix_sockets();
    shared_memory();
    page_cache();
    waiting_and_terminals();
    threads();
    busy_signals();
    sharing::many_threads();
    sharing::crowd();
    sharing::another_programs_memory();
    memory_taken_away();
    merging::equal_pages();
    merging::under_threads(4);
    oom::run();
    sound::run();
    wakeups::run(300, 2);
    finish();
}

fn finish() -> ! {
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

/// Free RAM, by sysinfo.
fn free_ram() -> u64 {
    let mut info = [0u64; 14];
    sys(SYSINFO, &[info.as_mut_ptr() as u64]);
    info[5]
}

/// What a loader (ld.so) does with memory, and memory given as it's
/// touched.
fn more_memory() {
    const MIB: u64 = 1 << 20;
    // A block, part of it replaced where it is (MAP_FIXED).
    let block = sys(MMAP, &[0, 4 * MIB, 3, 0x22, u64::MAX, 0]) as u64;
    unsafe { core::slice::from_raw_parts_mut(block as *mut u8, 4 * MIB as usize).fill(7) };
    let fixed = sys(MMAP, &[block + MIB, MIB, 3, 0x32, u64::MAX, 0]) as u64;
    let ok = fixed == block + MIB && unsafe {
        let all = core::slice::from_raw_parts(block as *const u8, 4 * MIB as usize);
        all[..MIB as usize].iter().all(|&b| b == 7) && all[MIB as usize..2 * MIB as usize].iter().all(|&b| b == 0) && all[2 * MIB as usize..].iter().all(|&b| b == 7)
    };
    check(ok, format_args!("MAP_FIXED replaces 1 MiB in the middle of a block with zeros"));
    let taken = sys(MMAP, &[block, 4096, 3, 0x10_0022, u64::MAX, 0]);
    check(taken == -EEXIST, format_args!("MAP_FIXED_NOREPLACE where there's memory: EEXIST ({taken})"));

    // A hole in the middle, then filled again.
    let hole = sys(MUNMAP, &[block + 2 * MIB, MIB]);
    let refill = sys(MMAP, &[block + 2 * MIB, MIB, 3, 0x10_0022, u64::MAX, 0]) as u64;
    let ok = hole == 0 && refill == block + 2 * MIB && unsafe { *((block + 3 * MIB) as *const u8) == 7 && *(refill as *const u8) == 0 };
    check(ok, format_args!("munmap makes a hole in a block, and MAP_FIXED_NOREPLACE fills it"));

    // Out of reach, and back, keeping what's there.
    let none = sys(MPROTECT, &[block, MIB, 0]);
    let back = sys(MPROTECT, &[block, MIB, 1]);
    let ok = none == 0 && back == 0 && unsafe { *(block as *const u8) == 7 };
    check(ok, format_args!("mprotect to PROT_NONE and back to reading keeps the memory"));
    let missing = sys(MPROTECT, &[0x7000_0000, 4096, 3]);
    check(missing == -ENOMEM, format_args!("mprotect where there's nothing: ENOMEM ({missing})"));
    sys(MUNMAP, &[block, 4 * MIB]);

    // A big reservation (as loaders and allocators make), a part of it
    // opened up and used.
    let reserved = sys(MMAP, &[0, 1 << 30, 0, 0x22, u64::MAX, 0]) as u64;
    let opened = sys(MPROTECT, &[reserved + 512 * MIB, MIB, 3]);
    let ok = reserved as i64 > 0 && opened == 0 && unsafe {
        let part = core::slice::from_raw_parts_mut((reserved + 512 * MIB) as *mut u64, (MIB / 8) as usize);
        part.iter_mut().enumerate().for_each(|(i, w)| *w = i as u64);
        part.iter().enumerate().all(|(i, &w)| w == i as u64)
    };
    check(ok, format_args!("1 GiB reserved with PROT_NONE, 1 MiB of it opened with mprotect and used"));
    sys(MUNMAP, &[reserved, 1 << 30]);

    // Memory comes as it's touched: 512 MiB asked for, little used.
    let before = free_ram();
    let big = sys(MMAP, &[0, 512 * MIB, 3, 0x22, u64::MAX, 0]) as u64;
    let after = free_ram();
    let mut touched = 0u64;
    for page in (0..512 * MIB).step_by(64 << 10) {
        touched += unsafe { *((big + page) as *const u8) } as u64;
        unsafe { *((big + page) as *mut u8) = 1 };
    }
    let used = free_ram();
    let ok = big as i64 > 0 && touched == 0 && before.saturating_sub(after) < 4 * MIB && after.saturating_sub(used) >= 8192 * 4096 / 2;
    check(ok, format_args!("512 MiB mapped takes {} KiB until touched; 8192 pages touched take {} KiB", before.saturating_sub(after) / 1024, after.saturating_sub(used) / 1024));
    let advised = sys(MADVISE, &[big, 512 * MIB, 4]);
    let ok = advised == 0 && unsafe { *(big as *const u8) } == 0 && free_ram() > used;
    check(ok, format_args!("madvise(MADV_DONTNEED) gives it back, and it reads as zeros"));
    sys(MUNMAP, &[big, 512 * MIB]);

    // Which pages are in memory: only the one touched.
    let three = sys(MMAP, &[0, 3 * 4096, 3, 0x22, u64::MAX, 0]) as u64;
    unsafe { *((three + 4096) as *mut u8) = 1 };
    let mut pages = [9u8; 3];
    let said = sys(MINCORE, &[three, 3 * 4096, pages.as_mut_ptr() as u64]);
    let crooked = sys(MINCORE, &[three + 1, 4096, pages.as_mut_ptr() as u64]);
    sys(MUNMAP, &[three, 3 * 4096]);
    let gone = sys(MINCORE, &[three, 4096, pages.as_mut_ptr() as u64]);
    let ok = said == 0 && pages == [0, 1, 0] && crooked == -22 && gone == -12;
    check(ok, format_args!("mincore says only the touched page is in memory ({pages:?}); EINVAL off a page boundary ({crooked}), ENOMEM once unmapped ({gone})"));

    // A system call writing into memory not touched yet.
    let fresh = sys(MMAP, &[0, 64 << 10, 3, 0x22, u64::MAX, 0]) as u64;
    let got = sys(GETRANDOM, &[fresh + 40000, 64, 0]);
    check(got == 64, format_args!("a system call writes into memory the program hasn't touched yet"));
    sys(MUNMAP, &[fresh, 64 << 10]);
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
    // fstat's time is the file's, as stat's is: fontconfig threw away its
    // caches when an open one's was 0 (and Wine's programs, each of them,
    // looked at every font again).
    check(stat[11] != 0 && fstat[11] == stat[11], format_args!("fstat says when the file was changed, as stat does ({}, {})", fstat[11], stat[11]));

    // More than 1 MiB in one call, whole, as Linux reads and writes a
    // file: Wine reads each section of a Windows DLL with one pread (the
    // code of 7-Zip's 7z.dll, 1.3 MB from 0x400 on, ran into zeros past
    // the first 1 MiB).
    const BIG: u64 = 3 << 20;
    let big = sys(MMAP, &[0, 2 * BIG, 3, 0x22, u64::MAX, 0]) as u64;
    let (out, back) = (big as *mut u8, (big + BIG) as *mut u8);
    for i in 0..BIG as usize {
        unsafe { *out.add(i) = (i * 7 + i / 4096) as u8 };
    }
    let big_path = c"/data/linuxtest-big.bin";
    let big_fd = sys(OPEN, &[big_path.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    let wrote = sys(WRITE, &[big_fd as u64, big, BIG]);
    sys(CLOSE, &[big_fd as u64]);
    let big_fd = sys(OPEN, &[big_path.as_ptr() as u64, 0, 0]);
    let read = sys(READ, &[big_fd as u64, back as u64, BIG]);
    let whole = unsafe { core::slice::from_raw_parts(out, BIG as usize) == core::slice::from_raw_parts(back, BIG as usize) };
    let at = 0x400;
    let pread = sys(PREAD64, &[big_fd as u64, back as u64, BIG, at]);
    let from_at = unsafe { core::slice::from_raw_parts(out.add(at as usize), (BIG - at) as usize) == core::slice::from_raw_parts(back, (BIG - at) as usize) };
    sys(CLOSE, &[big_fd as u64]);
    sys(UNLINK, &[big_path.as_ptr() as u64]);
    sys(MUNMAP, &[big, 2 * BIG]);
    check(wrote == BIG as i64 && read == BIG as i64 && whole && pread == (BIG - at) as i64 && from_at, format_args!("3 MiB written, read, and pread from 0x400 to the end, each in one call ({wrote}, {read}, {pread})"));

    // A file mapped into memory (a private copy).
    let mapped = sys(MMAP, &[0, size as u64, 1, 0x02, fd as u64, 0]);
    let ok = mapped > 0 && {
        let data = unsafe { core::slice::from_raw_parts(mapped as *const u8, size as usize) };
        data.chunks(LINE.len()).all(|line| line == LINE)
    };
    check(ok, format_args!("mmap of the file holds its lines"));
    sys(MUNMAP, &[mapped as u64, size as u64]);
    sys(CLOSE, &[fd as u64]);

    // (Links to the file, before it goes.)
    links();
    check(sys(UNLINK, &[PATH.as_ptr() as u64]) == 0 && sys(STAT, &[PATH.as_ptr() as u64, stat.as_mut_ptr() as u64]) == -ENOENT, format_args!("unlink, and it's gone (ENOENT)"));
}

/// Makes the file at `path` hold `text` (and nothing else).
fn write_new_file(path: &core::ffi::CStr, text: &[u8]) {
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    sys(WRITE, &[fd as u64, text.as_ptr() as u64, text.len() as u64]);
    sys(CLOSE, &[fd as u64]);
}

/// What's in the file at `path` (its first 64 bytes).
fn contents(path: &core::ffi::CStr) -> ([u8; 64], usize) {
    let mut data = [0u8; 64];
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0, 0]);
    let got = sys(READ, &[fd as u64, data.as_mut_ptr() as u64, 64]);
    sys(CLOSE, &[fd as u64]);
    (data, got.max(0) as usize)
}

/// Whether a folder lists a name starting with `prefix`.
fn lists(folder: &core::ffi::CStr, prefix: &[u8]) -> bool {
    let fd = sys(OPEN, &[folder.as_ptr() as u64, 0o200000, 0]);
    let mut buffer = [0u8; 4096];
    let mut found = false;
    loop {
        let got = sys(GETDENTS64, &[fd as u64, buffer.as_mut_ptr() as u64, buffer.len() as u64]);
        if got <= 0 {
            break;
        }
        let mut at = 0;
        while at < got as usize {
            let length = u16::from_le_bytes([buffer[at + 16], buffer[at + 17]]) as usize;
            found |= buffer[at + 19..at + length].starts_with(prefix);
            at += length;
        }
    }
    sys(CLOSE, &[fd as u64]);
    found
}

/// Files opened to read and write (O_RDWR), or to write into as they are:
/// nothing's lost that isn't written over; and a file replaced (`rename`)
/// while it's open.
fn editing() {
    let (path, new) = (c"/data/linuxtest-edit.txt", c"/data/linuxtest-edit.new");
    let write_new = |path: &core::ffi::CStr, text: &[u8]| {
        let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
        sys(WRITE, &[fd as u64, text.as_ptr() as u64, text.len() as u64]);
        sys(CLOSE, &[fd as u64]);
    };
    write_new(path, b"abcdefgh");
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o2, 0]);
    let closed = sys(CLOSE, &[fd as u64]);
    let (data, len) = contents(path);
    check(fd >= 0 && closed == 0 && &data[..len] == b"abcdefgh", format_args!("open read-write, close without writing: the file is as it was ({:?})", core::str::from_utf8(&data[..len]).unwrap_or("?")));

    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o2, 0]);
    let wrote = sys(PWRITE64, &[fd as u64, b"XY".as_ptr() as u64, 2, 2]);
    let mut read = [0u8; 16];
    sys(LSEEK, &[fd as u64, 0, 0]);
    let got = sys(READ, &[fd as u64, read.as_mut_ptr() as u64, 16]);
    let cut = sys(FTRUNCATE, &[fd as u64, 6]);
    let mut stat = [0u64; 18];
    sys(FSTAT, &[fd as u64, stat.as_mut_ptr() as u64]);
    sys(CLOSE, &[fd as u64]);
    let (data, len) = contents(path);
    let ok = wrote == 2 && &read[..got.max(0) as usize] == b"abXYefgh" && cut == 0 && stat[6] == 6 && &data[..len] == b"abXYef";
    check(ok, format_args!("read-write: pwrite64 in the middle, read back, ftruncate, kept when closed ({:?})", core::str::from_utf8(&data[..len]).unwrap_or("?")));

    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1, 0]);
    sys(WRITE, &[fd as u64, b"Z".as_ptr() as u64, 1]);
    sys(CLOSE, &[fd as u64]);
    let (data, len) = contents(path);
    check(&data[..len] == b"ZbXYef", format_args!("write-only without O_TRUNC writes over its start, keeping the rest ({:?})", core::str::from_utf8(&data[..len]).unwrap_or("?")));

    // Made anew to read and write (O_RDWR, O_TRUNC, as apk unpacks): it's
    // written as it goes (a library may be over what's opened whole), and
    // read back after going back to its start.
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o2 | 0o100 | 0o1000, 0o644]);
    let wrote = sys(WRITE, &[fd as u64, b"fresh".as_ptr() as u64, 5]);
    let mut flags = sys(FCNTL, &[fd as u64, 3, 0]);
    sys(LSEEK, &[fd as u64, 0, 0]);
    let mut back = [0u8; 8];
    let got = sys(READ, &[fd as u64, back.as_mut_ptr() as u64, 8]);
    sys(CLOSE, &[fd as u64]);
    flags &= 3;
    check(wrote == 5 && flags == 2 && &back[..got.max(0) as usize] == b"fresh", format_args!("made anew to read and write: written, F_GETFL O_RDWR ({flags}), read back after lseek"));

    // Written from the start (O_TRUNC), then gone back into to fill in
    // what was left blank (as a database's maker does), then added to.
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    sys(WRITE, &[fd as u64, b"....body".as_ptr() as u64, 8]);
    let back = sys(LSEEK, &[fd as u64, 0, 0]);
    sys(WRITE, &[fd as u64, b"HEAD".as_ptr() as u64, 4]);
    let end = sys(LSEEK, &[fd as u64, 0, 2]);
    sys(WRITE, &[fd as u64, b"!".as_ptr() as u64, 1]);
    sys(CLOSE, &[fd as u64]);
    let (data, len) = contents(path);
    check(back == 0 && end == 8 && &data[..len] == b"HEADbody!", format_args!("a file being written, gone back into and filled in, then added to ({:?})", core::str::from_utf8(&data[..len]).unwrap_or("?")));

    // Mapped shared and writable: another process mapping it shared sees
    // what's written (wineserver and the Windows programs share a file so);
    // what's written is the file's once it's let go of.
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o2 | 0o100 | 0o1000, 0o644]);
    let sized = sys(FTRUNCATE, &[fd as u64, 4096]);
    let mapped = sys(MMAP, &[0, 4096, 3, 0x01, fd as u64, 0]);
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let child = fork_with(|| {
        let seen = sys(MMAP, &[0, 4096, 1, 0x01, fd as u64, 0]);
        let mut go = [0u8; 1];
        sys(READ, &[ends[0] as u64, go.as_mut_ptr() as u64, 1]);
        let word = unsafe { core::ptr::read_volatile(seen as *const u64) };
        (word == 0x5EA5_1DE5) as u64
    });
    if mapped > 0 {
        unsafe { core::ptr::write_volatile(mapped as *mut u64, 0x5EA5_1DE5) };
    }
    sys(WRITE, &[ends[1] as u64, b"!".as_ptr() as u64, 1]);
    let (_, status) = wait(child);
    sys(CLOSE, &[ends[0] as u64]);
    sys(CLOSE, &[ends[1] as u64]);
    sys(MUNMAP, &[mapped as u64, 4096]);
    sys(CLOSE, &[fd as u64]);
    let (data, len) = contents(path);
    let on_disk = len >= 8 && data[..8] == 0x5EA5_1DE5u64.to_le_bytes();
    check(sized == 0 && mapped > 0 && status >> 8 == 1 && on_disk, format_args!("a file mapped shared and writable: a child mapping it sees what's written ({}), and it's the file's after ({on_disk})", status >> 8));

    // Still open, let go of and mapped again: the new mapping has what the
    // last one wrote, and so does the file, read by its descriptor; mapped,
    // each sees what the other writes (Wine's web cache counts on it).
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o2 | 0o100 | 0o1000, 0o644]);
    sys(FTRUNCATE, &[fd as u64, 4096]);
    let word = |address: i64, at: u64| (address as u64 + at) as *mut u64;
    let by_descriptor = |at: u64| {
        let mut bytes = [0u8; 8];
        sys(PREAD64, &[fd as u64, bytes.as_mut_ptr() as u64, 8, at]);
        u64::from_le_bytes(bytes)
    };
    let first = sys(MMAP, &[0, 4096, 3, 0x01, fd as u64, 0]);
    unsafe { core::ptr::write_volatile(word(first, 0), 0xCAFE) };
    let while_mapped = by_descriptor(0) == 0xCAFE;
    sys(PWRITE64, &[fd as u64, 0xBEEFu64.to_le_bytes().as_ptr() as u64, 8, 8]);
    let seen_mapped = unsafe { core::ptr::read_volatile(word(first, 8)) } == 0xBEEF;
    sys(MUNMAP, &[first as u64, 4096]);
    let let_go = by_descriptor(0) == 0xCAFE && by_descriptor(8) == 0xBEEF;
    let again = sys(MMAP, &[0, 4096, 3, 0x01, fd as u64, 0]);
    let mapped_again = unsafe { core::ptr::read_volatile(word(again, 0)) == 0xCAFE && core::ptr::read_volatile(word(again, 8)) == 0xBEEF };
    unsafe { core::ptr::write_volatile(word(again, 16), 0xF00D) };
    sys(MUNMAP, &[again as u64, 4096]);
    sys(CLOSE, &[fd as u64]);
    let (data, len) = contents(path);
    let kept = len >= 24 && data[..8] == 0xCAFEu64.to_le_bytes() && data[8..16] == 0xBEEFu64.to_le_bytes() && data[16..24] == 0xF00Du64.to_le_bytes();
    check(
        while_mapped && seen_mapped && let_go && mapped_again && kept,
        format_args!("a file and its shared mapping are one: read as mapped ({while_mapped}), written ({seen_mapped}), let go of ({let_go}), mapped again ({mapped_again}), closed ({kept})"),
    );

    // Replaced while open: the name is the new file's; the open one reads
    // the old, which goes once it's closed.
    write_new(path, b"ZbXYef");
    let old = sys(OPEN, &[path.as_ptr() as u64, 0, 0]);
    write_new(new, b"new");
    let renamed = sys(RENAME, &[new.as_ptr() as u64, path.as_ptr() as u64]);
    let mut kept = [0u8; 16];
    let got = sys(READ, &[old as u64, kept.as_mut_ptr() as u64, 16]);
    let (data, len) = contents(path);
    let aside = lists(c"/data", b".genesis-replaced-");
    sys(CLOSE, &[old as u64]);
    let gone = !lists(c"/data", b".genesis-replaced-");
    let ok = renamed == 0 && &kept[..got.max(0) as usize] == b"ZbXYef" && &data[..len] == b"new" && aside && gone;
    check(ok, format_args!("rename onto an open file ({renamed}): the name's the new file's, the open one still reads the old, gone once closed"));
    sys(UNLINK, &[path.as_ptr() as u64]);
}

/// Files and folders renamed while programs have them open: each goes on
/// using what it opened, wherever that is now. (Wine renames every Windows
/// file so, through a handle it has open on it.)
fn moved_while_open() {
    let open = |path: &core::ffi::CStr, flags: u64| sys(OPEN, &[path.as_ptr() as u64, flags, 0o644]);
    let rename = |from: &core::ffi::CStr, to: &core::ffi::CStr| sys(RENAME, &[from.as_ptr() as u64, to.as_ptr() as u64]);
    let holds = |path: &core::ffi::CStr, text: &[u8]| {
        let (data, len) = contents(path);
        &data[..len] == text
    };
    let there = |path: &core::ffi::CStr| {
        let mut stat = [0u64; 18];
        sys(STAT, &[path.as_ptr() as u64, stat.as_mut_ptr() as u64]) == 0
    };
    let (a, b, c) = (c"/data/linuxtest-a.txt", c"/data/linuxtest-b.txt", c"/data/linuxtest-c.txt");
    for path in [a, b, c] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }

    // Open to read.
    write_new_file(a, b"read me");
    let fd = open(a, 0);
    let renamed = rename(a, b);
    let mut back = [0u8; 16];
    let got = sys(READ, &[fd as u64, back.as_mut_ptr() as u64, 16]);
    sys(CLOSE, &[fd as u64]);
    let ok = renamed == 0 && &back[..got.max(0) as usize] == b"read me" && !there(a) && holds(b, b"read me");
    check(ok, format_args!("a file renamed while open to read ({renamed}): still read, and there by its new name only"));

    // Open to change: written back where it is when it's closed.
    let fd = open(b, 0o2);
    sys(WRITE, &[fd as u64, b"RE".as_ptr() as u64, 2]);
    let renamed = rename(b, a);
    sys(WRITE, &[fd as u64, b"AD".as_ptr() as u64, 2]);
    sys(CLOSE, &[fd as u64]);
    check(renamed == 0 && holds(a, b"READ me") && !there(b), format_args!("a file renamed while open to change ({renamed}): the changes are in it, and none by its old name"));

    // Being written (a new file), then onto one that's there.
    write_new_file(b, b"old");
    let fd = open(c, 0o1 | 0o100 | 0o200);
    sys(WRITE, &[fd as u64, b"one ".as_ptr() as u64, 4]);
    let renamed = rename(c, b);
    sys(WRITE, &[fd as u64, b"two".as_ptr() as u64, 3]);
    sys(CLOSE, &[fd as u64]);
    check(renamed == 0 && holds(b, b"one two") && !there(c), format_args!("a new file renamed onto another while it's written ({renamed}): all of it's there, by that name only"));

    // Mapped shared: what's written to the memory goes to it where it is.
    let fd = open(b, 0o2);
    let mapped = sys(MMAP, &[0, 4096, 3, 0x01, fd as u64, 0]);
    let renamed = rename(b, c);
    if mapped > 0 {
        unsafe { core::ptr::write_volatile(mapped as *mut u8, b'O') };
    }
    sys(MUNMAP, &[mapped as u64, 4096]);
    sys(CLOSE, &[fd as u64]);
    check(renamed == 0 && mapped > 0 && holds(c, b"One two") && !there(b), format_args!("a file renamed while mapped shared ({renamed}): what's written to the memory is in it, and none by its old name"));

    // Made to be read back, its name gone from the start (a C library's
    // `tmpfile`): all that's written is there till it's closed.
    let fd = open(b, 0o2 | 0o100 | 0o200);
    let unlinked = sys(UNLINK, &[b.as_ptr() as u64]);
    sys(WRITE, &[fd as u64, b"passing".as_ptr() as u64, 7]);
    sys(LSEEK, &[fd as u64, 0, 0]);
    let mut back = [0u8; 16];
    let got = sys(READ, &[fd as u64, back.as_mut_ptr() as u64, 16]);
    sys(CLOSE, &[fd as u64]);
    let ok = unlinked == 0 && &back[..got.max(0) as usize] == b"passing" && !there(b);
    check(ok, format_args!("a file deleted while it's written: read back from it ({got} bytes), and gone once closed"));

    // A folder, with a file in it open, and itself.
    let (old, new) = (c"/data/linuxtest-old", c"/data/linuxtest-new");
    sys(MKDIR, &[old.as_ptr() as u64, 0o755]);
    let folder = open(old, 0o200000);
    let fd = sys(OPENAT, &[folder as u64, c"in.txt".as_ptr() as u64, 0o1 | 0o100, 0o644]);
    let renamed = rename(old, new);
    sys(WRITE, &[fd as u64, b"inside".as_ptr() as u64, 6]);
    sys(CLOSE, &[fd as u64]);
    let through = sys(OPENAT, &[folder as u64, c"in.txt".as_ptr() as u64, 0, 0]);
    let mut back = [0u8; 16];
    let got = sys(READ, &[through as u64, back.as_mut_ptr() as u64, 16]);
    sys(CLOSE, &[through as u64]);
    sys(CLOSE, &[folder as u64]);
    let ok = renamed == 0 && holds(c"/data/linuxtest-new/in.txt", b"inside") && !there(old) && &back[..got.max(0) as usize] == b"inside";
    check(ok, format_args!("a folder renamed while it, and a file being written in it, are open ({renamed}): both go on where it is now"));

    // What rename refuses.
    let into_itself = rename(new, c"/data/linuxtest-new/deeper");
    let onto_file = rename(new, c);
    let onto_folder = rename(c, new);
    let elsewhere = rename(c, c"/boot/linuxtest-c.txt");
    let ok = into_itself == -EINVAL && onto_file == -ENOTDIR && onto_folder == -EISDIR && elsewhere == -EXDEV && holds(c, b"One two");
    check(ok, format_args!("rename refuses a folder into itself ({into_itself}) or onto a file ({onto_file}), a file onto a folder ({onto_folder}), another drive ({elsewhere})"));

    sys(UNLINK, &[c"/data/linuxtest-new/in.txt".as_ptr() as u64]);
    sys(RMDIR, &[new.as_ptr() as u64]);
    for path in [a, b, c] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
}

/// Extended attributes: kept with a file or a folder, wherever it goes, and
/// gone with it. (Wine keeps a Windows symbolic link's target so.)
fn attributes() {
    let (file, moved, folder, link) = (c"/data/linuxtest-x.txt", c"/data/linuxtest-xdir/y.txt", c"/data/linuxtest-xdir", c"/data/linuxtest-xlink");
    for path in [file, moved, link] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
    sys(MKDIR, &[folder.as_ptr() as u64, 0o755]);
    let set = |path: &core::ffi::CStr, name: &core::ffi::CStr, value: &[u8], flags: u64| sys(SETXATTR, &[path.as_ptr() as u64, name.as_ptr() as u64, value.as_ptr() as u64, value.len() as u64, flags]);
    let get = |path: &core::ffi::CStr, name: &core::ffi::CStr, into: &mut [u8]| sys(GETXATTR, &[path.as_ptr() as u64, name.as_ptr() as u64, into.as_mut_ptr() as u64, into.len() as u64]);
    let mut value = [0u8; 16];

    // On a new file, still open to be written, as Wine makes a link; read
    // back by path.
    let fd = sys(OPEN, &[file.as_ptr() as u64, 0o1 | 0o100 | 0o200, 0o644]);
    let none = sys(FGETXATTR, &[fd as u64, c"user.one".as_ptr() as u64, value.as_mut_ptr() as u64, 16]);
    let was_set = sys(FSETXATTR, &[fd as u64, c"user.one".as_ptr() as u64, b"first".as_ptr() as u64, 5, 0]);
    let second = set(file, c"user.two", b"", 0);
    let got = get(file, c"user.one", &mut value);
    sys(CLOSE, &[fd as u64]);
    let ok = none == -ENODATA && was_set == 0 && second == 0 && got == 5 && &value[..5] == b"first" && get(file, c"user.two", &mut value) == 0;
    check(ok, format_args!("an attribute set on an open new file ({was_set}) is read back by its path ({got} bytes); none before ({none})"));

    // Only its size; too small a buffer; the list; the flags; names that
    // aren't a program's.
    let size = get(file, c"user.one", &mut []);
    let small = get(file, c"user.one", &mut value[..4]);
    let mut names = [0u8; 64];
    let listed = sys(LISTXATTR, &[file.as_ptr() as u64, names.as_mut_ptr() as u64, 64]);
    let again = set(file, c"user.one", b"1st", 1);
    let missing = set(file, c"user.three", b"3rd", 2);
    let others = get(file, c"system.posix_acl_access", &mut value);
    let ok = size == 5 && small == -ERANGE && &names[..listed.max(0) as usize] == b"user.one\0user.two\0" && again == -EEXIST && missing == -ENODATA && others == -EOPNOTSUPP;
    check(ok, format_args!("getxattr's size ({size}), ERANGE ({small}), listxattr ({listed} bytes), XATTR_CREATE ({again}) and XATTR_REPLACE ({missing}), system's ({others})"));

    // They aren't in the folder's list, and go where the file goes.
    let hidden = !lists(c"/data", b".genesis-attributes.");
    let renamed = sys(RENAME, &[file.as_ptr() as u64, moved.as_ptr() as u64]);
    let there = get(moved, c"user.one", &mut value);
    write_new_file(file, b"another");
    let another = get(file, c"user.one", &mut value);
    let ok = hidden && renamed == 0 && there == 5 && &value[..5] == b"first" && another == -ENODATA;
    check(ok, format_args!("not listed ({hidden}), moved with the file ({there}), not another's by its old name ({another})"));

    // A folder's; then they go with what they're on: the folder, once its
    // file is deleted, is empty.
    let on_folder = set(folder, c"user.folder", b"yes", 0);
    let of_folder = get(folder, c"user.folder", &mut value);
    let removed = sys(REMOVEXATTR, &[moved.as_ptr() as u64, c"user.one".as_ptr() as u64]);
    let after = get(moved, c"user.one", &mut value);
    sys(UNLINK, &[moved.as_ptr() as u64]);
    let emptied = sys(RMDIR, &[folder.as_ptr() as u64]);
    sys(MKDIR, &[folder.as_ptr() as u64, 0o755]);
    let made_again = get(folder, c"user.folder", &mut value);
    let ok = on_folder == 0 && of_folder == 3 && removed == 0 && after == -ENODATA && emptied == 0 && made_again == -ENODATA;
    check(ok, format_args!("a folder's ({of_folder}); one removed ({removed}, then {after}); gone with their file and folder ({emptied}, {made_again})"));

    // A link's are its target's, but for the link itself, which has none.
    sys(SYMLINK, &[file.as_ptr() as u64, link.as_ptr() as u64]);
    let through = set(link, c"user.through", b"!", 0);
    let on_target = get(file, c"user.through", &mut value);
    let on_link = sys(LSETXATTR, &[link.as_ptr() as u64, c"user.link".as_ptr() as u64, b"!".as_ptr() as u64, 1, 0]);
    let of_link = sys(LGETXATTR, &[link.as_ptr() as u64, c"user.through".as_ptr() as u64, value.as_mut_ptr() as u64, 16]);
    let ok = through == 0 && on_target == 1 && on_link == -EPERM && of_link == -ENODATA;
    check(ok, format_args!("through a link ({through}, {on_target}); a link's own refused ({on_link}, {of_link})"));

    sys(UNLINK, &[link.as_ptr() as u64]);
    sys(UNLINK, &[file.as_ptr() as u64]);
    sys(RMDIR, &[folder.as_ptr() as u64]);
}

fn now_ms() -> u64 {
    let mut time = [0u64; 2];
    sys(CLOCK_GETTIME, &[1, time.as_mut_ptr() as u64]);
    time[0] * 1000 + time[1] / 1_000_000
}

/// What /proc/self/fd says a descriptor is open on; close_range marking
/// descriptors to close when another program runs; and a signal for when
/// a process's parent ends (prctl's PR_SET_PDEATHSIG), as an image
/// loader's is set to end it with the program that started it.
fn descriptors_and_parents() {
    let path = c"/data/linuxtest-fd.txt";
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    let mut link = [0u8; 32];
    let prefix = b"/proc/self/fd/";
    link[..prefix.len()].copy_from_slice(prefix);
    let digits = [b'0' + (fd / 10) as u8, b'0' + (fd % 10) as u8];
    let at = prefix.len();
    if fd >= 10 {
        link[at..at + 2].copy_from_slice(&digits);
    } else {
        link[at] = digits[1];
    }
    let mut target = [0u8; 64];
    let got = sys(READLINK, &[link.as_ptr() as u64, target.as_mut_ptr() as u64, 64]);
    let named = core::str::from_utf8(&target[..got.max(0) as usize]).unwrap_or("?");
    check(named == "/data/linuxtest-fd.txt", format_args!("readlink /proc/self/fd/{fd}: {named:?}"));
    // Names FAT can't keep (Wine's drives are links named "c:"): kept as
    // stand-ins, listed and found as they were named.
    let odd = c"/tmp/odd:name?";
    write_new_file(odd, b"odd");
    let linked = sys(SYMLINK, &[c"/tmp".as_ptr() as u64, c"/tmp/c:".as_ptr() as u64]);
    let mut target = [0u8; 16];
    let read = sys(READLINK, &[c"/tmp/c:".as_ptr() as u64, target.as_mut_ptr() as u64, 16]);
    let (data, len) = contents(odd);
    let listed = lists(c"/tmp", b"odd:name?") && lists(c"/tmp", b"c:");
    sys(UNLINK, &[odd.as_ptr() as u64]);
    sys(UNLINK, &[c"/tmp/c:".as_ptr() as u64]);
    check(linked == 0 && &target[..read.max(0) as usize] == b"/tmp" && &data[..len] == b"odd" && listed, format_args!("names with : and ? (a link named \"c:\", as Wine's drives): made, read, listed as named"));

    // The processors, as Wine counts them for Windows programs (its
    // GetLogicalProcessorInformation failed without them) and glibc for
    // sysconf: /sys/devices/system/cpu/online names those the affinity
    // mask has.
    let (online, len) = contents(c"/sys/devices/system/cpu/online");
    let mut mask = [0u64; 16];
    let got = sys(SCHED_GETAFFINITY, &[0, 128, mask.as_mut_ptr() as u64]);
    let cores: u32 = mask.iter().map(|word| word.count_ones()).sum();
    let named = core::str::from_utf8(&online[..len]).unwrap_or("?").trim_end();
    let last = named.rsplit('-').next().and_then(|n| n.parse::<u32>().ok());
    let listed = lists(c"/sys/devices/system/cpu", b"online");
    check(got > 0 && named.starts_with('0') && last.map(|n| n + 1) == Some(cores) && listed, format_args!("/sys/devices/system/cpu/online: {named:?}, as many as sched_getaffinity's {cores}"));

    // A socket option Genesis doesn't have is said so (ENOPROTOOPT), and
    // nothing's written: SO_PEERPIDFD's answer, written as 0, was taken
    // for descriptor 0 (and closed). One it has reads as it is.
    let mut pair = [0i32; 2];
    sys(SOCKETPAIR, &[1, 1, 0, pair.as_mut_ptr() as u64]);
    let (mut value, mut len) = (-7i32, 4u32);
    let pidfd = sys(GETSOCKOPT, &[pair[0] as u64, 1, 77, &raw mut value as u64, &raw mut len as u64]);
    let (mut keep, mut keep_len) = (-7i32, 4u32);
    let keepalive = sys(GETSOCKOPT, &[pair[0] as u64, 1, 9, &raw mut keep as u64, &raw mut keep_len as u64]);
    sys(CLOSE, &[pair[0] as u64]);
    sys(CLOSE, &[pair[1] as u64]);
    check(pidfd == -92 && value == -7 && keepalive == 0 && keep == 0, format_args!("getsockopt: SO_PEERPIDFD isn't there ({pidfd}, nothing written); SO_KEEPALIVE is off ({keepalive}, {keep})"));

    // A thousand descriptors at once (Wine's processes keep many: one
    // updating its Windows folder ran out at Genesis's old 256), and
    // getrlimit says there's room for them.
    let mut dups = [0i64; 1000];
    for dup in dups.iter_mut() {
        *dup = sys(DUP, &[fd as u64]);
    }
    let all = dups.iter().all(|&dup| dup >= 0);
    let highest = dups.iter().copied().max().unwrap_or(-1);
    let mut limit = [0u64; 2];
    let limited = sys(GETRLIMIT, &[7, limit.as_mut_ptr() as u64]);
    for &dup in &dups {
        sys(CLOSE, &[dup as u64]);
    }
    check(all && highest >= 1000 && limited == 0 && limit[0] >= 1024, format_args!("1000 descriptors at once (up to {highest}); RLIMIT_NOFILE {}", limit[0]));

    let marked = sys(CLOSE_RANGE, &[fd as u64, fd as u64, 4]);
    let flags = sys(FCNTL, &[fd as u64, 1, 0]);
    check(marked == 0 && flags == 1, format_args!("close_range with CLOSE_RANGE_CLOEXEC marks it (FD_CLOEXEC: {flags})"));
    sys(CLOSE, &[fd as u64]);
    sys(UNLINK, &[path.as_ptr() as u64]);

    // A grandchild asks to be killed when its parent ends; its parent
    // ends. The grandchild's end of a pipe closes when it's gone: at once,
    // not when its ten seconds of napping are up.
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let started = now_ms();
    let child = fork_with(|| {
        fork_with(|| {
            sys(CLOSE, &[ends[0] as u64]);
            let set = sys(PRCTL, &[1, 9, 0, 0, 0]);
            let mut asked = 0i32;
            sys(PRCTL, &[2, &raw mut asked as u64, 0, 0, 0]);
            if set != 0 || asked != 9 {
                return 2;
            }
            for _ in 0..20 {
                nap(500);
            }
            0
        });
        nap(300);
        0
    });
    sys(CLOSE, &[ends[1] as u64]);
    wait(child);
    let mut byte = [0u8; 1];
    let read = sys(READ, &[ends[0] as u64, byte.as_mut_ptr() as u64, 1]);
    let took = now_ms() - started;
    sys(CLOSE, &[ends[0] as u64]);
    check(read == 0 && took < 5000, format_args!("PR_SET_PDEATHSIG: SIGKILL when its parent ends (its pipe closed after {took} ms)"));
}

/// Symbolic links, and the Linux folder.
fn links() {
    const LINK: &[u8] = b"/data/linuxtest.lnk\0";
    sys(UNLINK, &[LINK.as_ptr() as u64]);
    let made = sys(SYMLINK, &[c"linuxtest.txt".as_ptr() as u64, LINK.as_ptr() as u64]);
    let mut target = [0u8; 64];
    let len = sys(READLINK, &[LINK.as_ptr() as u64, target.as_mut_ptr() as u64, 64]);
    check(made == 0 && len == 13 && &target[..13] == b"linuxtest.txt", format_args!("symlink, and readlink says where it points"));
    let (mut link, mut file) = ([0u64; 18], [0u64; 18]);
    let lstated = sys(LSTAT, &[LINK.as_ptr() as u64, link.as_mut_ptr() as u64]);
    let stated = sys(STAT, &[LINK.as_ptr() as u64, file.as_mut_ptr() as u64]);
    let ok = lstated == 0 && stated == 0 && link[3] as u32 & 0o170000 == 0o120000 && link[6] == 13 && file[3] as u32 & 0o170000 == 0o100000 && file[6] == (LINE.len() * 1000) as u64;
    check(ok, format_args!("lstat sees the link, stat the file it points to ({} bytes)", file[6]));
    let fd = sys(OPEN, &[LINK.as_ptr() as u64, 0, 0]);
    let mut buffer = [0u8; 64];
    let got = sys(READ, &[fd as u64, buffer.as_mut_ptr() as u64, LINE.len() as u64]);
    sys(CLOSE, &[fd as u64]);
    let refused = sys(OPEN, &[LINK.as_ptr() as u64, 0o400000, 0]);
    check(got == LINE.len() as i64 && &buffer[..LINE.len()] == LINE && refused == -ELOOP, format_args!("open goes through the link (ELOOP with O_NOFOLLOW: {refused})"));
    let removed = sys(UNLINK, &[LINK.as_ptr() as u64]);
    let still = sys(STAT, &[PATH.as_ptr() as u64, file.as_mut_ptr() as u64]);
    check(removed == 0 && still == 0, format_args!("unlink takes the link, not the file"));

    // A folder at the top that isn't a drive's is in /data/linux.
    sys(MKDIR, &[c"/data/linux".as_ptr() as u64, 0o755]);
    let made = sys(MKDIR, &[c"/linuxtest-folder".as_ptr() as u64, 0o755]);
    let there = sys(STAT, &[c"/data/linux/linuxtest-folder".as_ptr() as u64, file.as_mut_ptr() as u64]);
    let fd = sys(OPEN, &[c"/".as_ptr() as u64, 0o200000, 0]);
    let mut listing = [0u8; 4096];
    let size = sys(GETDENTS64, &[fd as u64, listing.as_mut_ptr() as u64, 4096]);
    sys(CLOSE, &[fd as u64]);
    let seen = size > 0 && listing[..size as usize].windows(17).any(|w| w == b"linuxtest-folder\0");
    let gone = sys(RMDIR, &[c"/linuxtest-folder".as_ptr() as u64]);
    check(made == 0 && there == 0 && seen && gone == 0, format_args!("/linuxtest-folder is made in /data/linux, and listed at the top"));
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

    // The data drive's size and free space, and a lock on a file.
    let mut drive = [0u64; 15];
    let stated = sys(STATFS, &[c"/data".as_ptr() as u64, drive.as_mut_ptr() as u64]);
    let (block, total, free) = (drive[1], drive[2], drive[3]);
    let fd = sys(OPEN, &[c"/data".as_ptr() as u64, 0o200000]);
    let locked = sys(FLOCK, &[fd as u64, 2]);
    sys(CLOSE, &[fd as u64]);
    let mib = |blocks: u64| (blocks * block) >> 20;
    check(stated == 0 && drive[0] == 0x4D44 && block > 0 && total > 0 && free <= total && locked == 0, format_args!("statfs /data: FAT, {} MiB free of {} MiB; flock", mib(free), mib(total)));

    let mut termios = [0u8; 36];
    let mut size = [0u16; 4];
    // (Its output may go to a file: what it's typed in, then.)
    let on = if sys(IOCTL, &[1, 0x5401, termios.as_mut_ptr() as u64]) == 0 { 1 } else { 0 };
    let tty = sys(IOCTL, &[on, 0x5401, termios.as_mut_ptr() as u64]);
    let winsize = sys(IOCTL, &[on, 0x5413, size.as_mut_ptr() as u64]);
    check(tty == 0 && winsize == 0 && size[1] > 0, format_args!("the terminal: {} columns, {} rows", size[1], size[0]));

    let mut word = 5u32;
    let woke = sys(FUTEX, &[&raw mut word as u64, 1 | 128, 1]);
    let changed = sys(FUTEX, &[&raw mut word as u64, 128, 4, 0]);
    let timeout = [0u64, 20_000_000];
    let timed_out = sys(FUTEX, &[&raw mut word as u64, 128, 5, timeout.as_ptr() as u64]);
    word = 6;
    check(woke == 0 && changed == -EAGAIN && timed_out == -ETIMEDOUT, format_args!("futex: wake, EAGAIN, ETIMEDOUT ({word})"));
}

const SIGUSR1: u64 = 10;
const SIGUSR2: u64 = 12;
const SIGTERM: u64 = 15;
const SIGCHLD: u64 = 17;
const SIGALRM: u64 = 14;
const WNOHANG: u64 = 1;

/// Forks: the copy runs `child` and ends with the code it gives.
fn fork_with(child: impl FnOnce() -> u64) -> i64 {
    let pid = sys(FORK, &[]);
    if pid == 0 {
        let code = child();
        sys(EXIT_GROUP, &[code]);
        unreachable!();
    }
    pid
}

/// Waits for child `pid`: who ended, and how (its wait status).
fn wait(pid: i64) -> (i64, u32) {
    let mut status = 0u32;
    let got = sys(WAIT4, &[pid as u64, &raw mut status as u64, 0, 0]);
    (got, status)
}

fn nap(ms: u64) {
    sys(NANOSLEEP, &[[0u64, ms * 1_000_000].as_ptr() as u64, 0]);
}

/// A program whose program headers aren't in its first page, as a tool that
/// changes programs may leave one: it only ends, with 7.
fn far_headers() {
    const TABLE: usize = 0x3000;
    const CODE: usize = 0x80;
    const BASE: u64 = 0x40_0000;
    const LENGTH: usize = TABLE + 56;
    let mut file = [0u8; LENGTH];
    let mut put = |at: usize, bytes: &[u8]| file[at..at + bytes.len()].copy_from_slice(bytes);
    // The file's header: 64-bit, x86, at a fixed address, one program header.
    put(0, b"\x7fELF\x02\x01\x01");
    put(16, &[2, 0, 62, 0, 1, 0, 0, 0]);
    put(24, &(BASE + CODE as u64).to_le_bytes());
    put(32, &(TABLE as u64).to_le_bytes());
    put(52, &[64, 0, 56, 0, 1, 0]);
    // mov eax, 60 (exit); mov edi, 7; syscall
    put(CODE, &[0xB8, 60, 0, 0, 0, 0xBF, 7, 0, 0, 0, 0x0F, 0x05]);
    // All of the file, to read and run.
    put(TABLE, &[1, 0, 0, 0, 5, 0, 0, 0]);
    for (at, value) in [(16, BASE), (24, BASE), (32, LENGTH as u64), (40, LENGTH as u64), (48, 0x1000)] {
        put(TABLE + at, &u64::to_le_bytes(value));
    }
    let path = c"/data/linuxtest-far-headers".as_ptr() as u64;
    // (O_WRONLY, O_CREAT and O_TRUNC.)
    let made = sys(OPEN, &[path, 0o1101, 0o755]);
    let wrote = sys(WRITE, &[made as u64, file.as_ptr() as u64, LENGTH as u64]);
    sys(CLOSE, &[made as u64]);
    let argv = [path, 0];
    let pid = fork_with(|| sys(EXECVE, &[path, argv.as_ptr() as u64, argv[1..].as_ptr() as u64]).unsigned_abs());
    let (_, status) = wait(pid);
    sys(UNLINK, &[path]);
    check(wrote == LENGTH as i64 && status == 7 << 8, format_args!("execve of a program whose program headers are {TABLE:#x} bytes into it ({status:#x})"));
}

fn processes() {
    let me = sys(GETPID, &[]);
    let mut value = 1u64;
    let pid = fork_with(|| {
        let was = unsafe { core::ptr::read_volatile(&value) };
        unsafe { core::ptr::write_volatile(&mut value, 2) };
        let now = unsafe { core::ptr::read_volatile(&value) };
        ((sys(GETPPID, &[]) == me) as u64) << 4 | was << 1 | (now == 2) as u64
    });
    let (got, status) = wait(pid);
    let value = unsafe { core::ptr::read_volatile(&value) };
    check(pid > 0 && got == pid && status == 19 << 8 && value == 1, format_args!("fork: the copy ({pid}) has its own memory (copy-on-write), and wait4 hears it end ({status:#x})"));

    let mut ends = [0i32; 2];
    let made = sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let pid = fork_with(|| {
        sys(CLOSE, &[ends[0] as u64]);
        let message = b"through a pipe";
        sys(WRITE, &[ends[1] as u64, message.as_ptr() as u64, message.len() as u64]) as u64
    });
    sys(CLOSE, &[ends[1] as u64]);
    let (mut buffer, mut got) = ([0u8; 64], 0);
    loop {
        let read = sys(READ, &[ends[0] as u64, buffer[got..].as_mut_ptr() as u64, (buffer.len() - got) as u64]);
        if read <= 0 {
            break;
        }
        got += read as usize;
    }
    sys(CLOSE, &[ends[0] as u64]);
    let (_, status) = wait(pid);
    check(made == 0 && &buffer[..got] == b"through a pipe" && status == 14 << 8, format_args!("pipe: what the child writes, the parent reads, then the end"));

    let mut exe = [0u8; 256];
    let len = sys(READLINK, &[c"/proc/self/exe".as_ptr() as u64, exe.as_mut_ptr() as u64, 255]).max(0) as usize;
    let argv = [c"linuxtest".as_ptr() as u64, c"child".as_ptr() as u64, c"7".as_ptr() as u64, 0];
    let envp = [c"HOME=/data".as_ptr() as u64, 0];
    let pid = fork_with(|| {
        sys(EXECVE, &[exe.as_ptr() as u64, argv.as_ptr() as u64, envp.as_ptr() as u64]);
        99
    });
    let (_, status) = wait(pid);
    let missing = sys(EXECVE, &[c"/no/such/program".as_ptr() as u64, argv.as_ptr() as u64, envp.as_ptr() as u64]);
    let path = core::str::from_utf8(&exe[..len]).unwrap_or("?");
    check(status == 7 << 8, format_args!("execve runs {path} in the child, with its arguments ({status:#x})"));
    check(missing == -ENOENT, format_args!("execve of a file that isn't there: ENOENT ({missing})"));
    far_headers();

    let pid = fork_with(|| (sys(SETPGID, &[0, 0]) == 0 && sys(GETPGRP, &[]) == sys(GETPID, &[])) as u64);
    let (_, status) = wait(pid);
    check(status == 1 << 8, format_args!("setpgid puts a child in a process group of its own"));

    let pid = sys(VFORK, &[]);
    if pid == 0 {
        sys(EXIT_GROUP, &[3]);
    }
    let (got, status) = wait(pid);
    check(got == pid && status == 3 << 8, format_args!("vfork: the parent goes on once the child has ended"));

    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let mut asked = [ends[0] as u32 as u64 | 1 << 32];
    let empty = sys(POLL, &[asked.as_mut_ptr() as u64, 1, 0]);
    sys(WRITE, &[ends[1] as u64, b"x".as_ptr() as u64, 1]);
    let ready = sys(POLL, &[asked.as_mut_ptr() as u64, 1, 100]);
    let revents = asked[0] >> 48;
    sys(CLOSE, &[ends[0] as u64]);
    sys(CLOSE, &[ends[1] as u64]);
    check(empty == 0 && ready == 1 && revents & 1 != 0, format_args!("poll: a pipe is readable once written to"));
}

/// Which signals the handler has seen, a bit each.
static mut CAUGHT: u64 = 0;

extern "C" fn handler(signal: i32, _info: *const u8, _context: *const u8) {
    unsafe { CAUGHT |= 1 << signal };
}

/// Where a handler returns to: rt_sigreturn, as a C library's does.
#[unsafe(naked)]
extern "C" fn restorer() -> ! {
    naked_asm!("mov eax, 15", "syscall", "ud2");
}

/// Catches `signal` with `handler`.
fn catch(signal: u64) -> i64 {
    const SA_SIGINFO: u64 = 4;
    const SA_RESTORER: u64 = 0x0400_0000;
    let action = [handler as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, 0];
    sys(RT_SIGACTION, &[signal, action.as_ptr() as u64, 0, 8])
}

fn caught(signal: u64) -> bool {
    unsafe { core::ptr::read_volatile(&raw const CAUGHT) & 1 << signal != 0 }
}

/// What the fault handler saw: the signal, si_code, si_addr, the frame's
/// exception and error code, whether it ran on the alternate stack, and
/// whether the frame held the FPU state.
static SEEN: [core::sync::atomic::AtomicU64; 7] = [const { core::sync::atomic::AtomicU64::new(0) }; 7];
static ALT: [core::sync::atomic::AtomicU64; 2] = [const { core::sync::atomic::AtomicU64::new(0) }; 2];

/// A fault's handler (SA_SIGINFO): notes what it's told, clobbers XMM0
/// (rt_sigreturn must put it back), and goes on past the faulting
/// instruction (an 8-byte load, for SIGSEGV; int3's RIP is past it).
extern "C" fn on_fault(signal: u64, info: *const u8, context: *mut u8) {
    use core::sync::atomic::Ordering::SeqCst;
    let word = |at: *const u8| unsafe { core::ptr::read_unaligned(at as *const u64) };
    let mcontext = unsafe { context.add(40) };
    let here = &signal as *const u64 as u64;
    let (start, size) = (ALT[0].load(SeqCst), ALT[1].load(SeqCst));
    SEEN[0].store(signal, SeqCst);
    SEEN[1].store(word(unsafe { info.add(8) }) & 0xFFFF_FFFF, SeqCst);
    SEEN[2].store(word(unsafe { info.add(16) }), SeqCst);
    SEEN[3].store(word(unsafe { mcontext.add(160) }), SeqCst);
    SEEN[4].store(word(unsafe { mcontext.add(152) }), SeqCst);
    SEEN[5].store((here >= start && here < start + size) as u64, SeqCst);
    SEEN[6].store((word(unsafe { mcontext.add(184) }) != 0) as u64, SeqCst);
    unsafe { asm!("pxor xmm0, xmm0", out("xmm0") _) };
    if signal == 11 {
        let rip = unsafe { mcontext.add(128) as *mut u64 };
        unsafe { core::ptr::write_unaligned(rip, core::ptr::read_unaligned(rip) + 8) };
    }
}

/// Faults of its own as signals, as Wine needs them for Windows'
/// exceptions: SIGSEGV for a page that isn't there, on the alternate stack,
/// its handler going on past the instruction with every register back (RCX,
/// R11 and XMM0 too); SIGTRAP for int3; and the GS base (ARCH_SET_GS),
/// where Wine keeps a Windows thread's TEB.
fn faults() {
    use core::sync::atomic::Ordering::SeqCst;
    const SA_SIGINFO: u64 = 4;
    const SA_ONSTACK: u64 = 0x0800_0000;
    const SA_RESTORER: u64 = 0x0400_0000;
    let size = 64 << 10;
    let start = sys(MMAP, &[0, size, 3, 0x22, u64::MAX, 0]) as u64;
    ALT[0].store(start, SeqCst);
    ALT[1].store(size, SeqCst);
    let set = sys(SIGALTSTACK, &[[start, 0, size].as_ptr() as u64, 0]);
    let action = [on_fault as *const () as u64, SA_SIGINFO | SA_ONSTACK | SA_RESTORER, restorer as *const () as u64, 0];
    sys(RT_SIGACTION, &[11, action.as_ptr() as u64, 0, 8]);
    sys(RT_SIGACTION, &[5, action.as_ptr() as u64, 0, 8]);

    let (rcx, r11, xmm): (u64, u64, u64);
    unsafe {
        asm!(
            "mov rcx, 0x1111",
            "mov r11, 0x2222",
            "mov rdx, 0x3333",
            "movq xmm0, rdx",
            // Faults (address 16 isn't there); the handler skips it.
            "mov rax, qword ptr [16]",
            "movq rdx, xmm0",
            out("rcx") rcx,
            out("r11") r11,
            out("rdx") xmm,
            out("rax") _,
            out("xmm0") _,
        );
    }
    let seen: [u64; 7] = core::array::from_fn(|i| SEEN[i].load(SeqCst));
    let ok = set == 0 && seen[0] == 11 && seen[1] == 1 && seen[2] == 16 && seen[3] == 14 && seen[4] & 4 != 0 && seen[5] == 1 && seen[6] == 1 && rcx == 0x1111 && r11 == 0x2222 && xmm == 0x3333;
    check(ok, format_args!("a fault as SIGSEGV: SEGV_MAPERR at {:#x}, trap {} error {:#x}, on the alternate stack ({}), FPU state there ({}); back past it with RCX {rcx:#x}, R11 {r11:#x}, XMM0 {xmm:#x}", seen[2], seen[3], seen[4], seen[5], seen[6]));

    unsafe { asm!("int3") };
    let seen: [u64; 7] = core::array::from_fn(|i| SEEN[i].load(SeqCst));
    check(seen[0] == 5 && seen[1] == 0x80 && seen[3] == 3, format_args!("int3 as SIGTRAP (si_code {:#x}, trap {}), and on", seen[1], seen[3]));

    static TEB: [u64; 2] = [0x7EB0_7EB0, 0];
    let set = sys(ARCH_PRCTL, &[0x1001, TEB.as_ptr() as u64]);
    let mut got = 0u64;
    sys(ARCH_PRCTL, &[0x1004, &raw mut got as u64]);
    let through: u64;
    unsafe { asm!("mov {}, qword ptr gs:[0]", out(reg) through) };
    sys(ARCH_PRCTL, &[0x1001, 0]);
    check(set == 0 && got == TEB.as_ptr() as u64 && through == 0x7EB0_7EB0, format_args!("ARCH_SET_GS: gs:[0] reads the memory it's set to ({through:#x})"));

    // (The alternate stack off again: SS_DISABLE.)
    let disable = [0u64, 2, 0];
    sys(SIGALTSTACK, &[disable.as_ptr() as u64, 0]);
    let default = [0u64, 0, 0, 0];
    sys(RT_SIGACTION, &[11, default.as_ptr() as u64, 0, 8]);
    sys(RT_SIGACTION, &[5, default.as_ptr() as u64, 0, 8]);
    sys(MUNMAP, &[start, size]);
}

fn signals() {
    let me = sys(GETPID, &[]) as u64;
    let kept = core::hint::black_box(0x1234_5678_u64);
    let set = catch(SIGUSR1);
    let sent = sys(KILL, &[me, SIGUSR1]);
    check(set == 0 && sent == 0 && caught(SIGUSR1) && core::hint::black_box(kept) == 0x1234_5678, format_args!("a signal's handler runs, and rt_sigreturn goes back to where it was"));

    let blocked = 1u64 << (SIGUSR2 - 1);
    catch(SIGUSR2);
    sys(RT_SIGPROCMASK, &[0, &raw const blocked as u64, 0, 8]);
    sys(KILL, &[me, SIGUSR2]);
    let early = caught(SIGUSR2);
    let mut pending = 0u64;
    sys(RT_SIGPENDING, &[&raw mut pending as u64, 8]);
    sys(RT_SIGPROCMASK, &[1, &raw const blocked as u64, 0, 8]);
    check(!early && pending & blocked != 0 && caught(SIGUSR2), format_args!("a blocked signal waits, and comes when it's unblocked"));

    let pid = fork_with(|| {
        sys(PAUSE, &[]);
        0
    });
    let killed = sys(KILL, &[pid as u64, SIGTERM]);
    let (got, status) = wait(pid);
    check(killed == 0 && got == pid && status == SIGTERM as u32, format_args!("kill ends a child, and wait4 says by which signal ({status})"));

    catch(SIGCHLD);
    let pid = fork_with(|| {
        nap(30);
        5
    });
    let early = sys(WAIT4, &[pid as u64, 0, WNOHANG, 0]);
    let (_, status) = wait(pid);
    let none = sys(WAIT4, &[u64::MAX, 0, 0, 0]);
    check(early == 0 && status == 5 << 8 && caught(SIGCHLD) && none == -ECHILD, format_args!("WNOHANG, SIGCHLD as a child ends, ECHILD when there are none"));
    // (No longer caught: a child ending would cut short what another
    // thread is waiting for in a later check, now and then.)
    let default = [0u64; 4];
    sys(RT_SIGACTION, &[SIGCHLD, default.as_ptr() as u64, 0, 8]);

    unsafe { CAUGHT = 0 };
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let pid = fork_with(|| {
        nap(30);
        sys(KILL, &[sys(GETPPID, &[]) as u64, SIGUSR1]);
        nap(200);
        0
    });
    sys(CLOSE, &[ends[1] as u64]);
    let mut byte = [0u8; 1];
    let read = sys(READ, &[ends[0] as u64, byte.as_mut_ptr() as u64, 1]);
    sys(CLOSE, &[ends[0] as u64]);
    wait(pid);
    check(read == -EINTR && caught(SIGUSR1), format_args!("a signal cuts a wait short: read of a pipe says EINTR ({read})"));

    // A timer: SIGALRM in 50 ms ends a pause.
    catch(SIGALRM);
    let timer = [0u64, 0, 0, 50_000];
    let set = sys(SETITIMER, &[0, timer.as_ptr() as u64, 0]);
    let paused = sys(PAUSE, &[]);
    check(set == 0 && paused == -EINTR && caught(SIGALRM), format_args!("setitimer: SIGALRM ends a pause ({paused})"));
}

const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_SEQPACKET: u64 = 5;
const SOCK_NONBLOCK: u64 = 0o4000;

/// An IPv4 address and port as Linux takes them (`sockaddr_in`).
fn address(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut record = [0u8; 16];
    record[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    record[2..4].copy_from_slice(&port.to_be_bytes());
    record[4..8].copy_from_slice(&ip);
    record
}

/// The port a socket is bound to (`getsockname`).
fn port_of(fd: i64) -> u16 {
    let mut record = [0u8; 16];
    let mut len = 16u32;
    sys(GETSOCKNAME, &[fd as u64, record.as_mut_ptr() as u64, &raw mut len as u64]);
    u16::from_be_bytes([record[2], record[3]])
}

const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

fn sockets() {
    // A server, and a child that connects to it over the loopback.
    let server = sys(SOCKET, &[AF_INET, SOCK_STREAM, 0]);
    let here = address(LOOPBACK, 0);
    let bound = sys(BIND, &[server as u64, here.as_ptr() as u64, 16]);
    let listening = sys(LISTEN, &[server as u64, 4]);
    let port = port_of(server);
    let pid = fork_with(|| {
        let client = sys(SOCKET, &[AF_INET, SOCK_STREAM, 0]);
        let there = address(LOOPBACK, port);
        if sys(CONNECT, &[client as u64, there.as_ptr() as u64, 16]) != 0 {
            return 1;
        }
        let message = b"hello over TCP";
        sys(WRITE, &[client as u64, message.as_ptr() as u64, message.len() as u64]);
        let mut answer = [0u8; 16];
        let got = sys(READ, &[client as u64, answer.as_mut_ptr() as u64, 16]);
        let end = sys(READ, &[client as u64, answer.as_mut_ptr() as u64, 16]);
        (got == 3 && &answer[..3] == b"ack" && end == 0) as u64 * 9
    });
    let mut from = [0u8; 16];
    let mut from_len = 16u32;
    let accepted = sys(ACCEPT, &[server as u64, from.as_mut_ptr() as u64, &raw mut from_len as u64]);
    let mut buffer = [0u8; 32];
    let mut got = 0;
    while got < 14 {
        let read = sys(READ, &[accepted as u64, buffer[got..].as_mut_ptr() as u64, (32 - got) as u64]);
        if read <= 0 {
            break;
        }
        got += read as usize;
    }
    sys(WRITE, &[accepted as u64, b"ack".as_ptr() as u64, 3]);
    sys(CLOSE, &[accepted as u64]);
    let (_, status) = wait(pid);
    let ok = server >= 0 && bound == 0 && listening == 0 && port != 0 && accepted >= 0 && &buffer[..got] == b"hello over TCP" && from[4..8] == LOOPBACK && status == 9 << 8;
    check(ok, format_args!("TCP over the loopback: a server on port {port} takes a child's connection, both ways, then the end"));

    // Nothing waits on port 1: refused at once.
    let client = sys(SOCKET, &[AF_INET, SOCK_STREAM, 0]);
    let nowhere = address(LOOPBACK, 1);
    let refused = sys(CONNECT, &[client as u64, nowhere.as_ptr() as u64, 16]);
    sys(CLOSE, &[client as u64]);
    check(refused == -ECONNREFUSED, format_args!("connect to a port nothing waits on: ECONNREFUSED ({refused})"));

    // A connection made without waiting: EINPROGRESS, then poll says it's
    // writable, and SO_ERROR says it worked.
    let client = sys(SOCKET, &[AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0]);
    let there = address(LOOPBACK, port);
    let started = sys(CONNECT, &[client as u64, there.as_ptr() as u64, 16]);
    let mut asked = [client as u32 as u64 | 4 << 32];
    let ready = sys(POLL, &[asked.as_mut_ptr() as u64, 1, 2000]);
    let mut error = 1u32;
    let mut error_len = 4u32;
    sys(GETSOCKOPT, &[client as u64, 1, 4, &raw mut error as u64, &raw mut error_len as u64]);
    let mut listener = [server as u32 as u64 | 1 << 32];
    let waiting = sys(POLL, &[listener.as_mut_ptr() as u64, 1, 2000]);
    let taken = sys(ACCEPT, &[server as u64, 0, 0]);
    sys(CLOSE, &[taken as u64]);
    sys(CLOSE, &[client as u64]);
    sys(CLOSE, &[server as u64]);
    let ok = (started == -EINPROGRESS || started == 0) && ready == 1 && asked[0] >> 48 & 4 != 0 && error == 0 && waiting == 1 && taken >= 0;
    check(ok, format_args!("connect without waiting ({started}), then poll and SO_ERROR; poll sees the server's connection"));

    // UDP both ways over the loopback.
    let one = sys(SOCKET, &[AF_INET, SOCK_DGRAM, 0]);
    let two = sys(SOCKET, &[AF_INET, SOCK_DGRAM, 0]);
    sys(BIND, &[one as u64, here.as_ptr() as u64, 16]);
    let port = port_of(one);
    let to_one = address(LOOPBACK, port);
    let sent = sys(SENDTO, &[two as u64, b"ping".as_ptr() as u64, 4, 0, to_one.as_ptr() as u64, 16]);
    let (mut buffer, mut sender, mut sender_len) = ([0u8; 16], [0u8; 16], 16u32);
    let got = sys(RECVFROM, &[one as u64, buffer.as_mut_ptr() as u64, 16, 0, sender.as_mut_ptr() as u64, &raw mut sender_len as u64]);
    let ping = got == 4 && &buffer[..4] == b"ping";
    sys(SENDTO, &[one as u64, b"pong".as_ptr() as u64, 4, 0, sender.as_ptr() as u64, 16]);
    let back = sys(RECVFROM, &[two as u64, buffer.as_mut_ptr() as u64, 16, 0, 0, 0]);
    sys(CLOSE, &[one as u64]);
    sys(CLOSE, &[two as u64]);
    check(sent == 4 && ping && back == 4 && &buffer[..4] == b"pong", format_args!("UDP over the loopback: a datagram to port {port}, and the answer back"));

    // A connected pair: each one's writes are the other's reads.
    let mut pair = [0i32; 2];
    let made = sys(SOCKETPAIR, &[AF_UNIX, SOCK_STREAM, 0, pair.as_mut_ptr() as u64]);
    sys(WRITE, &[pair[0] as u64, b"there".as_ptr() as u64, 5]);
    sys(WRITE, &[pair[1] as u64, b"back".as_ptr() as u64, 4]);
    let (mut a, mut b) = ([0u8; 8], [0u8; 8]);
    let got_a = sys(READ, &[pair[1] as u64, a.as_mut_ptr() as u64, 8]);
    let got_b = sys(READ, &[pair[0] as u64, b.as_mut_ptr() as u64, 8]);
    sys(CLOSE, &[pair[0] as u64]);
    sys(CLOSE, &[pair[1] as u64]);
    check(made == 0 && got_a == 5 && &a[..5] == b"there" && got_b == 4 && &b[..4] == b"back", format_args!("socketpair: both ways"));

    // Where to ask for names: the network's name server.
    let fd = sys(OPEN, &[c"/etc/resolv.conf".as_ptr() as u64, 0]);
    let mut text = [0u8; 256];
    let read = if fd >= 0 { sys(READ, &[fd as u64, text.as_mut_ptr() as u64, 256]) } else { fd };
    sys(CLOSE, &[fd as u64]);
    let text = core::str::from_utf8(&text[..read.max(0) as usize]).unwrap_or("");
    let server = text.lines().find_map(|line| line.strip_prefix("nameserver ")).unwrap_or("none");
    check(server != "none", format_args!("/etc/resolv.conf names the name server: {server}"));
}

/// A Unix socket's name as Linux takes it (`sockaddr_un`), and its length:
/// a path (a 0 after it), or an abstract name (a 0 first).
fn unix_address(name: &[u8]) -> ([u8; 110], u64) {
    let mut record = [0u8; 110];
    record[0..2].copy_from_slice(&(AF_UNIX as u16).to_le_bytes());
    record[2..2 + name.len()].copy_from_slice(name);
    let len = 2 + name.len() as u64 + (name.first() != Some(&0)) as u64;
    (record, len)
}

/// A file's kind and permissions (`lstat`'s st_mode).
fn mode_of(path: &core::ffi::CStr) -> u32 {
    let mut record = [0u8; 144];
    if sys(LSTAT, &[path.as_ptr() as u64, record.as_mut_ptr() as u64]) != 0 {
        return 0;
    }
    u32::from_le_bytes([record[24], record[25], record[26], record[27]])
}

/// Sends `data` on socket `fd` with open file `passed` (SCM_RIGHTS).
fn send_file(fd: i64, data: &[u8], passed: i64) -> i64 {
    let mut piece = [data.as_ptr() as u64, data.len() as u64];
    // cmsghdr: its length, SOL_SOCKET, SCM_RIGHTS, then the descriptor.
    let mut control = [0u64; 3];
    control[0] = 20;
    control[1] = 1 | 1 << 32;
    control[2] = passed as u32 as u64;
    let header = [0u64, 0, piece.as_mut_ptr() as u64, 1, control.as_mut_ptr() as u64, 24, 0];
    sys(SENDMSG, &[fd as u64, header.as_ptr() as u64, 0])
}

/// Receives on socket `fd` into `buffer`: how much, the descriptor of a
/// file passed with it (-1: none), and msg_flags.
fn receive_file(fd: i64, buffer: &mut [u8]) -> (i64, i64, u32) {
    let mut piece = [buffer.as_mut_ptr() as u64, buffer.len() as u64];
    let mut control = [0u64; 4];
    let mut header = [0u64, 0, piece.as_mut_ptr() as u64, 1, control.as_mut_ptr() as u64, 32, 0];
    let got = sys(RECVMSG, &[fd as u64, header.as_mut_ptr() as u64, 0]);
    let passed = if header[5] >= 20 && control[1] == 1 | 1 << 32 { control[2] as u32 as i32 as i64 } else { -1 };
    (got, passed, header[6] as u32)
}

fn unix_sockets() {
    // A server named by a file, and a child that connects to it.
    let path = c"/tmp/linuxtest.sock";
    sys(UNLINK, &[path.as_ptr() as u64]);
    let (name, name_len) = unix_address(path.to_bytes());
    let server = sys(SOCKET, &[AF_UNIX, SOCK_STREAM, 0]);
    let bound = sys(BIND, &[server as u64, name.as_ptr() as u64, name_len]);
    let listening = sys(LISTEN, &[server as u64, 4]);
    let mode = mode_of(path);
    let other = sys(SOCKET, &[AF_UNIX, SOCK_STREAM, 0]);
    let taken = sys(BIND, &[other as u64, name.as_ptr() as u64, name_len]);
    sys(CLOSE, &[other as u64]);
    let pid = fork_with(|| {
        let client = sys(SOCKET, &[AF_UNIX, SOCK_STREAM, 0]);
        if sys(CONNECT, &[client as u64, name.as_ptr() as u64, name_len]) != 0 {
            return 1;
        }
        let (mut peer, mut peer_len) = ([0u8; 110], 110u32);
        sys(GETPEERNAME, &[client as u64, peer.as_mut_ptr() as u64, &raw mut peer_len as u64]);
        if peer_len as u64 != name_len || peer[..name_len as usize] != name[..name_len as usize] {
            return 2;
        }
        let message = b"hello through a socket file";
        sys(WRITE, &[client as u64, message.as_ptr() as u64, message.len() as u64]);
        let mut answer = [0u8; 8];
        let got = sys(READ, &[client as u64, answer.as_mut_ptr() as u64, 8]);
        let end = sys(READ, &[client as u64, answer.as_mut_ptr() as u64, 8]);
        (got == 3 && &answer[..3] == b"ack" && end == 0) as u64 * 9
    });
    // (Not waiting for ever if the child couldn't connect.)
    let mut asked = [server as u32 as u64 | 1 << 32];
    let ready = sys(POLL, &[asked.as_mut_ptr() as u64, 1, 5000]);
    let (mut from, mut from_len) = ([0u8; 110], 110u32);
    let accepted = if ready == 1 { sys(ACCEPT, &[server as u64, from.as_mut_ptr() as u64, &raw mut from_len as u64]) } else { -1 };
    let mut credentials = [0u32; 3];
    let mut credentials_len = 12u32;
    sys(GETSOCKOPT, &[accepted as u64, 1, 17, credentials.as_mut_ptr() as u64, &raw mut credentials_len as u64]);
    let mut buffer = [0u8; 40];
    let mut got = 0;
    while got < 27 {
        let read = sys(READ, &[accepted as u64, buffer[got..].as_mut_ptr() as u64, (40 - got) as u64]);
        if read <= 0 {
            break;
        }
        got += read as usize;
    }
    sys(WRITE, &[accepted as u64, b"ack".as_ptr() as u64, 3]);
    sys(CLOSE, &[accepted as u64]);
    let (_, status) = wait(pid);
    let ok = server >= 0 && bound == 0 && listening == 0 && mode & 0o170000 == 0o140000 && taken == -EADDRINUSE;
    check(ok, format_args!("a socket named by a file: bind makes it (mode {mode:o}), a second bind there: EADDRINUSE ({taken})"));
    let ok = accepted >= 0 && from_len == 2 && credentials[0] as i64 == pid && &buffer[..got] == b"hello through a socket file" && status == 9 << 8;
    check(ok, format_args!("a child connects to it by name: both ways, then the end; SO_PEERCRED names the child ({}, {status:#x})", credentials[0]));

    // Closed, its file stays (refused); removed, it's gone.
    sys(CLOSE, &[server as u64]);
    let client = sys(SOCKET, &[AF_UNIX, SOCK_STREAM, 0]);
    let refused = sys(CONNECT, &[client as u64, name.as_ptr() as u64, name_len]);
    sys(UNLINK, &[path.as_ptr() as u64]);
    let missing = sys(CONNECT, &[client as u64, name.as_ptr() as u64, name_len]);
    sys(CLOSE, &[client as u64]);
    check(refused == -ECONNREFUSED && missing == -ENOENT, format_args!("connect once its server closed: ECONNREFUSED ({refused}); its file removed: ENOENT ({missing})"));

    // An abstract name (no file): connecting doesn't wait for accept.
    let (name, name_len) = unix_address(b"\0linuxtest");
    let server = sys(SOCKET, &[AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0]);
    sys(BIND, &[server as u64, name.as_ptr() as u64, name_len]);
    sys(LISTEN, &[server as u64, 1]);
    let early = sys(ACCEPT, &[server as u64, 0, 0]);
    let client = sys(SOCKET, &[AF_UNIX, SOCK_STREAM, 0]);
    let connected = sys(CONNECT, &[client as u64, name.as_ptr() as u64, name_len]);
    let mut asked = [server as u32 as u64 | 1 << 32];
    let ready = sys(POLL, &[asked.as_mut_ptr() as u64, 1, 2000]);
    let accepted = sys(ACCEPT4, &[server as u64, 0, 0, 0]);
    sys(WRITE, &[client as u64, b"abstract".as_ptr() as u64, 8]);
    let mut buffer = [0u8; 16];
    let read = sys(READ, &[accepted as u64, buffer.as_mut_ptr() as u64, 16]);
    let (mut own, mut own_len) = ([0u8; 110], 110u32);
    sys(GETSOCKNAME, &[server as u64, own.as_mut_ptr() as u64, &raw mut own_len as u64]);
    for fd in [server, client, accepted] {
        sys(CLOSE, &[fd as u64]);
    }
    let ok = early == -EAGAIN && connected == 0 && ready == 1 && read == 8 && &buffer[..8] == b"abstract" && own_len as u64 == name_len && own[3..12] == *b"linuxtest";
    check(ok, format_args!("an abstract name: accept says EAGAIN ({early}), connect doesn't wait ({connected}), poll sees it, then accept takes it"));

    // Datagrams to a name: each whole, who sent them unnamed.
    let path = c"/tmp/linuxtest.dgram";
    sys(UNLINK, &[path.as_ptr() as u64]);
    let (name, name_len) = unix_address(path.to_bytes());
    let server = sys(SOCKET, &[AF_UNIX, SOCK_DGRAM, 0]);
    sys(BIND, &[server as u64, name.as_ptr() as u64, name_len]);
    let client = sys(SOCKET, &[AF_UNIX, SOCK_DGRAM, 0]);
    sys(SENDTO, &[client as u64, b"one".as_ptr() as u64, 3, 0, name.as_ptr() as u64, name_len]);
    sys(SENDTO, &[client as u64, b"second".as_ptr() as u64, 6, 0, name.as_ptr() as u64, name_len]);
    let (mut buffer, mut sender, mut sender_len) = ([0u8; 16], [0u8; 110], 110u32);
    let first = sys(RECVFROM, &[server as u64, buffer.as_mut_ptr() as u64, 16, 0, sender.as_mut_ptr() as u64, &raw mut sender_len as u64]);
    let one = first == 3 && &buffer[..3] == b"one" && sender_len == 0;
    // MSG_TRUNC: the whole length, though only 3 bytes fit.
    let second = sys(RECVFROM, &[server as u64, buffer.as_mut_ptr() as u64, 3, 0x20, 0, 0]);
    let cut = second == 6 && &buffer[..3] == b"sec";
    let joined = sys(CONNECT, &[client as u64, name.as_ptr() as u64, name_len]);
    sys(WRITE, &[client as u64, b"again".as_ptr() as u64, 5]);
    let again = sys(READ, &[server as u64, buffer.as_mut_ptr() as u64, 16]);
    sys(CLOSE, &[server as u64]);
    let refused = sys(WRITE, &[client as u64, b"x".as_ptr() as u64, 1]);
    sys(CLOSE, &[client as u64]);
    sys(UNLINK, &[path.as_ptr() as u64]);
    let ok = one && cut && joined == 0 && again == 5 && &buffer[..5] == b"again" && refused == -ECONNREFUSED;
    check(ok, format_args!("datagrams to a name: each whole (MSG_TRUNC: {second}), connected, then refused once it's closed ({refused})"));

    // An open file passed to another process (SCM_RIGHTS): the child
    // reads the pipe its parent made.
    let mut pair = [0i32; 2];
    sys(SOCKETPAIR, &[AF_UNIX, SOCK_STREAM, 0, pair.as_mut_ptr() as u64]);
    let pid = fork_with(|| {
        sys(CLOSE, &[pair[0] as u64]);
        let mut byte = [0u8; 4];
        let (got, passed, _) = receive_file(pair[1] as i64, &mut byte);
        if got != 1 || passed < 0 {
            return 1;
        }
        let mut text = [0u8; 32];
        let read = sys(READ, &[passed as u64, text.as_mut_ptr() as u64, 32]);
        (read == 16 && &text[..16] == b"through a socket") as u64 * 7
    });
    sys(CLOSE, &[pair[1] as u64]);
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    sys(WRITE, &[ends[1] as u64, b"through a socket".as_ptr() as u64, 16]);
    sys(CLOSE, &[ends[1] as u64]);
    let sent = send_file(pair[0] as i64, b"f", ends[0] as i64);
    sys(CLOSE, &[ends[0] as u64]);
    sys(CLOSE, &[pair[0] as u64]);
    let (_, status) = wait(pid);
    check(sent == 1 && status == 7 << 8, format_args!("an open file passed to a child (SCM_RIGHTS): it reads the pipe its parent made ({sent}, {:#x})", status));

    // Packets, and datagrams, between a pair: each message whole; the end.
    let mut ok = true;
    for kind in [SOCK_SEQPACKET, SOCK_DGRAM] {
        let mut pair = [0i32; 2];
        ok &= sys(SOCKETPAIR, &[AF_UNIX, kind, 0, pair.as_mut_ptr() as u64]) == 0;
        sys(WRITE, &[pair[0] as u64, b"ab".as_ptr() as u64, 2]);
        sys(WRITE, &[pair[0] as u64, b"cde".as_ptr() as u64, 3]);
        let mut buffer = [0u8; 16];
        ok &= sys(READ, &[pair[1] as u64, buffer.as_mut_ptr() as u64, 16]) == 2;
        ok &= sys(READ, &[pair[1] as u64, buffer.as_mut_ptr() as u64, 16]) == 3 && &buffer[..3] == b"cde";
        let mut kind_is = 0u32;
        let mut kind_len = 4u32;
        sys(GETSOCKOPT, &[pair[1] as u64, 1, 3, &raw mut kind_is as u64, &raw mut kind_len as u64]);
        ok &= kind_is as u64 == kind;
        sys(CLOSE, &[pair[0] as u64]);
        if kind == SOCK_SEQPACKET {
            ok &= sys(READ, &[pair[1] as u64, buffer.as_mut_ptr() as u64, 16]) == 0;
        }
        sys(CLOSE, &[pair[1] as u64]);
    }
    check(ok, format_args!("socketpair of packets and of datagrams: each message whole; the end once the other closes"));
}

fn shared_memory() {
    // Memory shared by its descriptor: mapped twice, the same pages; read
    // and written as a file too.
    let fd = sys(MEMFD_CREATE, &[c"linuxtest".as_ptr() as u64, 1 | 2]);
    let sized = sys(FTRUNCATE, &[fd as u64, 8192]);
    sys(WRITE, &[fd as u64, b"abc".as_ptr() as u64, 3]);
    let mut record = [0u8; 144];
    sys(FSTAT, &[fd as u64, record.as_mut_ptr() as u64]);
    let size = u64::from_le_bytes(record[48..56].try_into().unwrap());
    let one = sys(MMAP, &[0, 8192, 3, 1, fd as u64, 0]);
    let two = sys(MMAP, &[0, 8192, 3, 1, fd as u64, 0]);
    let (one, two) = (one as *mut u8, two as *mut u8);
    let mut ok = fd >= 0 && sized == 0 && size == 8192 && (one as i64) > 0 && (two as i64) > 0;
    if ok {
        let seen = unsafe { core::slice::from_raw_parts(two, 3) } == b"abc";
        unsafe { core::ptr::copy_nonoverlapping(b"xyz".as_ptr(), one.add(4096), 3) };
        let mut back = [0u8; 3];
        sys(PREAD64, &[fd as u64, back.as_mut_ptr() as u64, 3, 4096]);
        ok = seen && unsafe { core::slice::from_raw_parts(two.add(4096), 3) } == b"xyz" && &back == b"xyz";
    }
    check(ok, format_args!("memfd_create: written as a file, mapped twice (MAP_SHARED): each sees the other's writes ({size} bytes)"));

    // A copy of the program (fork) shares it too; a private mapping doesn't.
    let pid = fork_with(|| {
        unsafe { core::ptr::copy_nonoverlapping(b"child".as_ptr(), one, 5) };
        0
    });
    wait(pid);
    let from_child = unsafe { core::slice::from_raw_parts(two, 5) } == b"child";
    let private = sys(MMAP, &[0, 8192, 3, 2, fd as u64, 0]) as *mut u8;
    // Mapped private, it shows the memory as it is, changes and all, until
    // it's written (Linux's way, which Wine counts on); then that page is
    // its own.
    unsafe { core::ptr::copy_nonoverlapping(b"later".as_ptr(), one.add(4096), 5) };
    let follows = unsafe { core::slice::from_raw_parts(private.add(4096), 5) } == b"later";
    unsafe { *private = b'P' };
    unsafe { core::ptr::copy_nonoverlapping(b"again".as_ptr(), one, 5) };
    let kept = unsafe { *one } == b'a' && unsafe { *private } == b'P' && unsafe { core::slice::from_raw_parts(private.add(4096), 5) } == b"later";
    check(from_child && follows && kept, format_args!("a child's writes to shared memory are its parent's to see; mapped private, it shows others' writes until it writes, then its own"));

    // Memory with no descriptor, mapped shared, is one with a copy's too
    // (and the copy's copy's): pages touched before `fork`, and after, by
    // either. Mapped private, it isn't.
    const PAGES: u64 = 512;
    let ours = sys(MMAP, &[0, PAGES * 4096, 3, 0x21, u64::MAX, 0]) as u64;
    let own = sys(MMAP, &[0, 4096, 3, 0x22, u64::MAX, 0]) as u64;
    let word = |at: u64| unsafe { &*(at as *const core::sync::atomic::AtomicU32) };
    let place = |page: u64| word(ours + page * 4096 + page % 1000 * 4);
    use core::sync::atomic::Ordering::SeqCst;
    for page in 0..PAGES / 2 {
        place(page).store(1, SeqCst);
    }
    word(own).store(1, SeqCst);
    let pid = fork_with(|| {
        let inner = fork_with(|| {
            (0..PAGES).for_each(|page| _ = place(page).fetch_add(10, SeqCst));
            0
        });
        wait(inner);
        (0..PAGES).for_each(|page| _ = place(page).fetch_add(100, SeqCst));
        word(own).store(2, SeqCst);
        0
    });
    wait(pid);
    let together = (0..PAGES).filter(|&page| place(page).load(SeqCst) == 110 + (page < PAGES / 2) as u32).count() as u64;
    let alone = word(own).load(SeqCst) == 1;

    // A futex in it wakes a thread of the other program (as a lock between
    // processes does), in a page this one touches only then.
    let last = word(ours + (PAGES - 1) * 4096 + 2048);
    let pid = fork_with(|| {
        while last.load(SeqCst) == 0 {
            if sys(FUTEX, &[last as *const _ as u64, 0, 0, [5u64, 0].as_ptr() as u64]) == -ETIMEDOUT {
                return 1;
            }
        }
        0
    });
    nap(50);
    last.store(1, SeqCst);
    let woken = sys(FUTEX, &[last as *const _ as u64, 1, 1]);
    let status = wait(pid).1;
    sys(MUNMAP, &[ours, PAGES * 4096]);
    sys(MUNMAP, &[own, 4096]);
    check(together == PAGES && alone, format_args!("MAP_SHARED and MAP_ANONYMOUS: {together} of {PAGES} pages one with a copy's and its copy's, touched before fork or after; private ones aren't ({alone})"));
    check(woken == 1 && status == 0, format_args!("a futex in shared memory wakes another program's thread ({woken} woken, {status:#x})"));

    // Given back, whoever has it last: 64 times, so that even a little that
    // weren't would be missed.
    merging::looked_once();
    let before = free_ram();
    for time in 0..64 {
        let at = sys(MMAP, &[0, PAGES * 4096, 3, 0x21, u64::MAX, 0]) as u64;
        let touch = |from: u64| (from..PAGES).step_by(2).for_each(|page| _ = word(at + page * 4096).fetch_add(1, SeqCst));
        touch(0);
        let pid = fork_with(|| {
            touch(1);
            0
        });
        // (The parent lets go first, half the times.)
        if time % 2 == 0 {
            sys(MUNMAP, &[at, PAGES * 4096]);
            wait(pid);
        } else {
            wait(pid);
            sys(MUNMAP, &[at, PAGES * 4096]);
        }
    }
    // (The last child's goes a moment after its parent hears that it ended.)
    let lost = || before.saturating_sub(free_ram()) / 1024;
    let (at_once, mut waited) = (lost(), 0);
    while lost() >= 256 && waited < 5000 {
        nap(10);
        waited += 10;
    }
    let left = lost();
    check(left < 256, format_args!("it's given back, whoever lets go of it last: 64 times {} KiB, {at_once} KiB fewer free at once, {left} after {waited} ms", PAGES * 4));

    // Sealed against growing and shrinking.
    let sealed = sys(FCNTL, &[fd as u64, 1033, 2 | 4]);
    let grown = sys(FTRUNCATE, &[fd as u64, 16384]);
    let seals = sys(FCNTL, &[fd as u64, 1034]);
    for (at, len) in [(one as u64, 8192), (two as u64, 8192), (private as u64, 8192)] {
        sys(MUNMAP, &[at, len]);
    }
    sys(CLOSE, &[fd as u64]);
    check(sealed == 0 && grown == -1 && seals == 6, format_args!("seals: once sealed, it can't grow (ftruncate: {grown}); F_GET_SEALS {seals}"));

    // Sparse, as on Linux: 256 MiB set, mapped whole, one page touched.
    let big = sys(MEMFD_CREATE, &[c"linuxtest-big".as_ptr() as u64, 1]);
    let sized = sys(FTRUNCATE, &[big as u64, 256 << 20]);
    let mapped = sys(MMAP, &[0, 256 << 20, 3, 1, big as u64, 0]);
    let mut back = [0u8; 4];
    if mapped > 0 {
        unsafe { core::ptr::copy_nonoverlapping(b"far!".as_ptr(), (mapped as u64 + (200 << 20)) as *mut u8, 4) };
        sys(PREAD64, &[big as u64, back.as_mut_ptr() as u64, 4, 200 << 20]);
        sys(MUNMAP, &[mapped as u64, 256 << 20]);
    }
    sys(CLOSE, &[big as u64]);
    check(sized == 0 && mapped > 0 && &back == b"far!", format_args!("memfd_create: 256 MiB set and mapped, only the page touched made ({sized}, {})", core::str::from_utf8(&back).unwrap_or("?")));
}

/// Files mapped into memory share their pages (Genesis's page cache, as
/// Linux's): two processes mapping a file have one copy of its pages; a
/// private mapping shows the file as it is, a later write through a
/// descriptor included, until it writes to a page; a file opened only to
/// read, mapped shared, can't be made writable; and one replaced (rename)
/// while it's mapped stays as it was for the mapping, pages not touched yet
/// included, until it's let go of.
fn page_cache() {
    const KIB: u64 = 1024;
    const PAGES: u64 = 1024;
    const SIZE: u64 = PAGES * 4096;
    let path = c"/data/linuxtest-cache.bin";
    // 4 MiB, each page starting with its number.
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    let mut page = [0u8; 4096];
    for n in 0..PAGES {
        page[..8].copy_from_slice(&n.to_le_bytes());
        sys(WRITE, &[fd as u64, page.as_ptr() as u64, 4096]);
    }
    sys(CLOSE, &[fd as u64]);
    let number = |at: u64| unsafe { *(at as *const u64) };
    let map = |len: u64, prot: u64, flags: u64| -> u64 {
        let fd = sys(OPEN, &[path.as_ptr() as u64, 0, 0]);
        let at = sys(MMAP, &[0, len, prot, flags, fd as u64, 0]);
        sys(CLOSE, &[fd as u64]);
        at as u64
    };
    let whole = |at: u64| (at as i64) > 0 && (0..PAGES).all(|n| number(at + n * 4096) == n);

    // Two processes: the first to touch its pages reads them in; the
    // second (mapping it by itself) finds them there.
    let before = free_ram();
    let one = map(SIZE, 1, 0x02);
    let read_in = whole(one);
    let first = before.saturating_sub(free_ram());
    let pid = fork_with(|| {
        let before = free_ram();
        let two = map(SIZE, 1, 0x02);
        if !whole(two) {
            return 255;
        }
        (before.saturating_sub(free_ram()) / (16 * KIB)).min(254)
    });
    let second = ((wait(pid).1 >> 8) & 0xFF) as u64;
    check(read_in && second != 255 && second * 16 * KIB < first / 4, format_args!("a file mapped by two processes: its pages read in once ({} KiB), then shared (the second took {} KiB)", first / KIB, second * 16));

    // Mapped private, it's the file as it is until the program writes a
    // page: a later write through a descriptor shows, but not where it
    // wrote itself.
    let private = map(3 * 4096, 3, 0x02);
    let looked = number(private);
    unsafe { *((private + 4096) as *mut u64) = 0xAAAA };
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0o1, 0]);
    for at in [0, 4096, 8192] {
        sys(PWRITE64, &[fd as u64, b"written!".as_ptr() as u64, 8, at]);
    }
    let closed = sys(CLOSE, &[fd as u64]);
    let written = u64::from_le_bytes(*b"written!");
    let ok = looked == 0 && closed == 0 && number(private) == written && number(private + 4096) == 0xAAAA && number(private + 8192) == written && number(one) == written;
    check(ok, format_args!("mapped private, a file shows a later write through a descriptor, but not where the program wrote"));
    sys(MUNMAP, &[one, SIZE]);
    sys(MUNMAP, &[private, 3 * 4096]);

    // Mapped shared, opened only to read: it can't be made writable.
    let shared = map(16 * 4096, 1, 0x01);
    let refused = sys(MPROTECT, &[shared, 16 * 4096, 3]);
    check((shared as i64) > 0 && refused == -EACCES && number(shared) == written, format_args!("a file opened to read, mapped shared, can't be made writable ({refused})"));

    // Replaced by another (rename) while mapped: the mapping goes on
    // showing the old file, pages it hadn't touched too; the name is the
    // new file's; and the old one goes once it's let go of.
    write_new_file(c"/data/linuxtest-cache.new", b"the new one");
    let renamed = sys(RENAME, &[c"/data/linuxtest-cache.new".as_ptr() as u64, path.as_ptr() as u64]);
    let (now, got) = contents(path);
    let ok = renamed == 0 && &now[..got] == b"the new one" && number(shared + 12 * 4096) == 12 && number(shared + 4096) == written;
    check(ok, format_args!("a mapped file replaced (rename): the mapping keeps the old one, the name is the new one's"));
    sys(MUNMAP, &[shared, 16 * 4096]);
    let gone = !lists(c"/data", b".genesis-replaced");
    let unlinked = sys(UNLINK, &[path.as_ptr() as u64]);
    check(gone && unlinked == 0, format_args!("the old file goes once nothing has it mapped"));

    // Moved (rename) while mapped: the mapping goes on reading the file
    // where it went, pages it hadn't touched yet too; a new file at the old
    // name is another, mapped as itself (the cache follows the file, not its
    // name).
    let numbered = |at: &core::ffi::CStr, first: u64| {
        let fd = sys(OPEN, &[at.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
        let mut page = [0u8; 4096];
        for n in 0..16 {
            page[..8].copy_from_slice(&(first + n).to_le_bytes());
            sys(WRITE, &[fd as u64, page.as_ptr() as u64, 4096]);
        }
        sys(CLOSE, &[fd as u64]);
    };
    let (place, moved) = (c"/data/linuxtest-cache.move", c"/data/linuxtest-cache.moved");
    numbered(place, 0);
    let open_map = |at: &core::ffi::CStr| {
        let fd = sys(OPEN, &[at.as_ptr() as u64, 0, 0]);
        let mapped = sys(MMAP, &[0, 16 * 4096, 1, 0x01, fd as u64, 0]);
        sys(CLOSE, &[fd as u64]);
        mapped as u64
    };
    let old_one = open_map(place);
    let touched = number(old_one);
    let renamed = sys(RENAME, &[place.as_ptr() as u64, moved.as_ptr() as u64]);
    numbered(place, 100);
    let new_one = open_map(place);
    let ok = touched == 0 && renamed == 0 && (new_one as i64) > 0 && number(old_one + 5 * 4096) == 5 && number(new_one + 5 * 4096) == 105 && number(new_one) == 100;
    check(ok, format_args!("a mapped file moved (rename): its mapping reads it where it went, untouched pages too; a new file at its old name is mapped as itself"));
    sys(MUNMAP, &[old_one, 16 * 4096]);
    sys(MUNMAP, &[new_one, 16 * 4096]);
    sys(UNLINK, &[place.as_ptr() as u64]);
    sys(UNLINK, &[moved.as_ptr() as u64]);

    // Pages only the cache holds go back when memory runs short: 64 MiB of
    // a file cached, then a child and this program touching all the memory
    // there is but the kernel's reserve (1/32 of it, 16 to 256 MiB), and 32
    // MiB more.
    const MIB: u64 = 1 << 20;
    let big = c"/data/linuxtest-cache.big";
    let fd = sys(OPEN, &[big.as_ptr() as u64, 0o1 | 0o100 | 0o1000, 0o644]);
    let chunk = [7u8; 16384];
    for _ in 0..64 * MIB / 16384 {
        sys(WRITE, &[fd as u64, chunk.as_ptr() as u64, chunk.len() as u64]);
    }
    sys(CLOSE, &[fd as u64]);
    let fd = sys(OPEN, &[big.as_ptr() as u64, 0, 0]);
    let mapped = sys(MMAP, &[0, 64 * MIB, 1, 0x02, fd as u64, 0]) as u64;
    sys(CLOSE, &[fd as u64]);
    let read = (mapped as i64) > 0 && (0..64 * MIB).step_by(4096).all(|at| unsafe { *((mapped + at) as *const u8) } == 7);
    sys(MUNMAP, &[mapped, 64 * MIB]);
    let cached = cached_kib();
    let mut info = [0u64; 14];
    sys(SYSINFO, &[info.as_mut_ptr() as u64]);
    let reserve = (info[4] / 32).clamp(16 * MIB, 256 * MIB);
    // (A Linux program leaves the kernel's reserve twice.)
    let half = (info[5].saturating_sub(2 * reserve) + 32 * MIB) / 2 / 4096 * 4096;
    let touch = |at: u64| {
        if (at as i64) <= 0 {
            return false;
        }
        // (No two the same, in either: equal pages would be kept once.)
        let me = sys(GETPID, &[]) as u64;
        for page in (0..half).step_by(4096) {
            unsafe { *((at + page) as *mut u64) = me << 40 | (page + 1) };
        }
        true
    };
    let (mut ready, mut done) = ([0i32; 2], [0i32; 2]);
    sys(PIPE, &[ready.as_mut_ptr() as u64]);
    sys(PIPE, &[done.as_mut_ptr() as u64]);
    let pid = fork_with(|| {
        let theirs = sys(MMAP, &[0, half, 3, 0x22, u64::MAX, 0]) as u64;
        let ok = touch(theirs);
        sys(WRITE, &[ready[1] as u64, b"!".as_ptr() as u64, 1]);
        let mut byte = [0u8];
        sys(READ, &[done[0] as u64, byte.as_mut_ptr() as u64, 1]);
        !ok as u64
    });
    let mut byte = [0u8];
    sys(READ, &[ready[0] as u64, byte.as_mut_ptr() as u64, 1]);
    // (Only room for this half if the cache gives pages back.)
    let mine = sys(MMAP, &[0, half, 3, 0x22, u64::MAX, 0]) as u64;
    let mine_ok = touch(mine);
    let left = cached_kib();
    sys(WRITE, &[done[1] as u64, b"!".as_ptr() as u64, 1]);
    let status = wait(pid).1;
    sys(MUNMAP, &[mine, half]);
    for end in ready.iter().chain(done.iter()) {
        sys(CLOSE, &[*end as u64]);
    }
    sys(UNLINK, &[big.as_ptr() as u64]);
    let ok = read && cached >= 64 * 1024 && mine_ok && status == 0 && left + 16 * 1024 <= cached;
    check(ok, format_args!("memory short: the cache gives back pages only it has ({} MiB cached, {} MiB after two processes took {} MiB)", cached / 1024, left / 1024, 2 * half / MIB));
}

/// The page cache's size, from /proc/meminfo, in KiB.
fn cached_kib() -> u64 {
    let mut text = [0u8; 1024];
    let fd = sys(OPEN, &[c"/proc/meminfo".as_ptr() as u64, 0, 0]);
    let got = sys(READ, &[fd as u64, text.as_mut_ptr() as u64, text.len() as u64]).max(0) as usize;
    sys(CLOSE, &[fd as u64]);
    let text = core::str::from_utf8(&text[..got]).unwrap_or("");
    text.lines().find_map(|line| line.strip_prefix("Cached:")).and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok()).unwrap_or(0)
}

/// An `epoll_event`: what for, and the word handed back (packed: 12 bytes).
fn epoll_event(events: u32, data: u64) -> [u8; 12] {
    let mut raw = [0u8; 12];
    raw[0..4].copy_from_slice(&events.to_le_bytes());
    raw[4..12].copy_from_slice(&data.to_le_bytes());
    raw
}

/// Waits on epoll set `epfd` up to `ms`: how many are ready, and the
/// first's events and data.
fn epoll_wait(epfd: i64, ms: i64) -> (i64, u32, u64) {
    let mut out = [0u8; 48];
    let got = sys(EPOLL_WAIT, &[epfd as u64, out.as_mut_ptr() as u64, 4, ms as u64]);
    (got, u32::from_le_bytes(out[0..4].try_into().unwrap()), u64::from_le_bytes(out[4..12].try_into().unwrap()))
}

fn waiting_and_terminals() {
    const EPOLLIN: u32 = 1;
    const EPOLLET: u32 = 1 << 31;
    // epoll: a pipe's reading end, level-triggered then edge-triggered.
    let epfd = sys(EPOLL_CREATE1, &[0]);
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let watch = epoll_event(EPOLLIN, 0xABCD);
    let added = sys(EPOLL_CTL, &[epfd as u64, 1, ends[0] as u64, watch.as_ptr() as u64]);
    let (empty, _, _) = epoll_wait(epfd, 0);
    sys(WRITE, &[ends[1] as u64, b"x".as_ptr() as u64, 1]);
    let (ready, events, data) = epoll_wait(epfd, 1000);
    let (again, _, _) = epoll_wait(epfd, 0);
    let edge = epoll_event(EPOLLIN | EPOLLET, 7);
    sys(EPOLL_CTL, &[epfd as u64, 3, ends[0] as u64, edge.as_ptr() as u64]);
    let (first_edge, _, _) = epoll_wait(epfd, 0);
    let (second_edge, _, _) = epoll_wait(epfd, 0);
    let ok = epfd >= 0 && added == 0 && empty == 0 && ready == 1 && events == EPOLLIN && data == 0xABCD && again == 1 && first_edge == 1 && second_edge == 0;
    check(ok, format_args!("epoll: a pipe watched, ready once written to (level: again {again}; edge: once, then {second_edge})"));

    // eventfd: written to twice, read once; readable to epoll.
    let counter = sys(EVENTFD2, &[0, 0o4000]);
    sys(EPOLL_CTL, &[epfd as u64, 2, ends[0] as u64, 0]);
    let watch = epoll_event(EPOLLIN, 1);
    sys(EPOLL_CTL, &[epfd as u64, 1, counter as u64, watch.as_ptr() as u64]);
    let (idle, _, _) = epoll_wait(epfd, 0);
    sys(WRITE, &[counter as u64, 3u64.to_le_bytes().as_ptr() as u64, 8]);
    sys(WRITE, &[counter as u64, 4u64.to_le_bytes().as_ptr() as u64, 8]);
    let (woke, _, _) = epoll_wait(epfd, 1000);
    let mut value = [0u8; 8];
    let read = sys(READ, &[counter as u64, value.as_mut_ptr() as u64, 8]);
    let drained = sys(READ, &[counter as u64, value.as_mut_ptr() as u64, 8]);
    check(idle == 0 && woke == 1 && read == 8 && drained == -EAGAIN, format_args!("eventfd: 3 and 4 written, 7 read ({}), then EAGAIN; epoll sees it", u64::from_le_bytes(value)));
    sys(EPOLL_CTL, &[epfd as u64, 2, counter as u64, 0]);

    // timerfd: off in 50 ms; epoll wakes for it.
    let timer = sys(TIMERFD_CREATE, &[1, 0]);
    let watch = epoll_event(EPOLLIN, 2);
    sys(EPOLL_CTL, &[epfd as u64, 1, timer as u64, watch.as_ptr() as u64]);
    let spec = [0u64, 0, 0, 50_000_000];
    let set = sys(TIMERFD_SETTIME, &[timer as u64, 0, spec.as_ptr() as u64, 0]);
    let mut time = [0u64; 2];
    sys(CLOCK_GETTIME, &[1, time.as_mut_ptr() as u64]);
    let started = time[0] * 1000 + time[1] / 1_000_000;
    let (rang, _, which) = epoll_wait(epfd, 5000);
    sys(CLOCK_GETTIME, &[1, time.as_mut_ptr() as u64]);
    let took = time[0] * 1000 + time[1] / 1_000_000 - started;
    let read = sys(READ, &[timer as u64, value.as_mut_ptr() as u64, 8]);
    check(set == 0 && rang == 1 && which == 2 && read == 8 && u64::from_le_bytes(value) == 1 && (30..1000).contains(&took), format_args!("timerfd: set for 50 ms, epoll woke after {took} ms; read says it went off once"));

    // epoll_pwait's mask: SIGUSR1 blocked and waiting comes while it waits
    // (EINTR, the handler run), and is blocked again after.
    catch(SIGUSR1);
    unsafe { core::ptr::write_volatile(&raw mut CAUGHT, core::ptr::read_volatile(&raw const CAUGHT) & !(1 << SIGUSR1)) };
    let usr1 = 1u64 << (SIGUSR1 - 1);
    sys(RT_SIGPROCMASK, &[0, [usr1].as_ptr() as u64, 0, 8]);
    sys(KILL, &[sys(GETPID, &[]) as u64, SIGUSR1]);
    let before = caught(SIGUSR1);
    let mut out = [0u8; 12];
    let waited = sys(EPOLL_PWAIT, &[epfd as u64, out.as_mut_ptr() as u64, 1, 1000, [0u64].as_ptr() as u64, 8]);
    let mut now_blocked = 0u64;
    sys(RT_SIGPROCMASK, &[1, [usr1].as_ptr() as u64, &raw mut now_blocked as u64, 8]);
    check(!before && waited == -EINTR && caught(SIGUSR1) && now_blocked & usr1 != 0, format_args!("epoll_pwait's mask lets a blocked signal in while it waits ({waited}), and blocks it again after"));
    for fd in [epfd, counter, timer, ends[0] as i64, ends[1] as i64] {
        sys(CLOSE, &[fd as u64]);
    }

    // Shared memory by name (/dev/shm, as shm_open has it).
    let name = c"/dev/shm/linuxtest";
    let made = sys(OPEN, &[name.as_ptr() as u64, 0o2 | 0o100 | 0o200, 0o600]);
    sys(FTRUNCATE, &[made as u64, 4096]);
    let one = sys(MMAP, &[0, 4096, 3, 1, made as u64, 0]) as *mut u8;
    unsafe { core::ptr::copy_nonoverlapping(b"named".as_ptr(), one, 5) };
    let again = sys(OPEN, &[name.as_ptr() as u64, 0o2, 0]);
    let two = sys(MMAP, &[0, 4096, 1, 1, again as u64, 0]) as *const u8;
    let seen = (two as i64) > 0 && unsafe { core::slice::from_raw_parts(two, 5) } == b"named";
    let twice = sys(OPEN, &[name.as_ptr() as u64, 0o2 | 0o100 | 0o200, 0o600]);
    let removed = sys(UNLINK, &[name.as_ptr() as u64]);
    let gone = sys(OPEN, &[name.as_ptr() as u64, 0o2, 0]);
    sys(MUNMAP, &[one as u64, 4096]);
    sys(MUNMAP, &[two as u64, 4096]);
    sys(CLOSE, &[made as u64]);
    sys(CLOSE, &[again as u64]);
    check(made >= 0 && seen && twice == -EEXIST && removed == 0 && gone == -ENOENT, format_args!("/dev/shm: named memory opened twice is the same; O_EXCL: EEXIST; unlinked: ENOENT"));

    // A pseudo-terminal: what the master writes is typed on its terminal.
    let master = sys(OPEN, &[c"/dev/ptmx".as_ptr() as u64, 0o2 | 0o400, 0]);
    let unlocked = sys(IOCTL, &[master as u64, 0x4004_5431, [0u32].as_ptr() as u64]);
    let mut number = 0u32;
    sys(IOCTL, &[master as u64, 0x8004_5430, &raw mut number as u64]);
    let mut path = *b"/dev/pts/\0\0\0";
    let digits = if number >= 10 { 2 } else { 1 };
    if digits == 2 {
        path[9] = b'0' + (number / 10) as u8;
    }
    path[8 + digits] = b'0' + (number % 10) as u8;
    let terminal = sys(OPEN, &[path.as_ptr() as u64, 0o2 | 0o400, 0]);
    sys(WRITE, &[master as u64, b"hi\r".as_ptr() as u64, 3]);
    let mut line = [0u8; 16];
    let got = sys(READ, &[terminal as u64, line.as_mut_ptr() as u64, 16]);
    let mut echo = [0u8; 16];
    let echoed = sys(READ, &[master as u64, echo.as_mut_ptr() as u64, 16]);
    sys(WRITE, &[terminal as u64, b"out\n".as_ptr() as u64, 4]);
    let mut shown = [0u8; 16];
    let out = sys(READ, &[master as u64, shown.as_mut_ptr() as u64, 16]);
    let ok = master >= 0 && unlocked == 0 && terminal >= 0 && got == 3 && &line[..3] == b"hi\n" && echoed == 4 && &echo[..4] == b"hi\r\n" && out == 5 && &shown[..5] == b"out\r\n";
    check(ok, format_args!("a pseudo-terminal (/dev/pts/{number}): a line typed on it (CR as LF), shown back; its output's line ends CR LF"));

    // Raw, then Ctrl+C: a signal to its foreground group, in a child that
    // made it its session's terminal.
    let mut settings = [0u8; 60];
    sys(IOCTL, &[terminal as u64, 0x5401, settings.as_mut_ptr() as u64]);
    let lflag = u32::from_le_bytes(settings[12..16].try_into().unwrap()) & !(0o2 | 0o10);
    settings[12..16].copy_from_slice(&lflag.to_le_bytes());
    sys(IOCTL, &[terminal as u64, 0x5402, settings.as_ptr() as u64]);
    sys(WRITE, &[master as u64, b"k".as_ptr() as u64, 1]);
    let raw = sys(READ, &[terminal as u64, line.as_mut_ptr() as u64, 16]);
    let raw_ok = raw == 1 && line[0] == b'k';
    let pid = fork_with(|| {
        sys(SETSID, &[]);
        sys(IOCTL, &[terminal as u64, 0x540E, 0]);
        catch(SIGINT);
        sys(WRITE, &[terminal as u64, b"r".as_ptr() as u64, 1]);
        for _ in 0..200 {
            if caught(SIGINT) {
                return 4;
            }
            nap(10);
        }
        1
    });
    let mut ready = [0u8; 1];
    sys(READ, &[master as u64, ready.as_mut_ptr() as u64, 1]);
    sys(WRITE, &[master as u64, b"\x03".as_ptr() as u64, 1]);
    let (_, status) = wait(pid);
    sys(CLOSE, &[terminal as u64]);
    let mut after = [0u8; 4];
    let hung_up = sys(READ, &[master as u64, after.as_mut_ptr() as u64, 4]);
    sys(CLOSE, &[master as u64]);
    check(raw_ok && status == 4 << 8 && hung_up == -5, format_args!("raw mode, a key at a time; Ctrl+C signals its session's foreground ({status:#x}); closed, the master reads EIO ({hung_up})"));
}

/// Starts a thread running `f(arg)` on the stack whose top is `stack`, as
/// a C library does: in the same memory, files and handlers; its number
/// put at `tid`, which is cleared (and a futex waiter woken) when it ends.
/// Returns its number.
fn spawn(f: extern "C" fn(u64), arg: u64, stack: u64, tid: *mut u32) -> i64 {
    // CLONE_VM, FS, FILES, SIGHAND, THREAD, SYSVSEM, PARENT_SETTID,
    // CHILD_CLEARTID.
    let flags: u64 = 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000 | 0x100000 | 0x200000;
    let result: i64;
    unsafe {
        asm!(
            "syscall",
            "test rax, rax",
            "jnz 2f",
            // The new thread, on its own stack: f(arg), then it ends.
            "mov rdi, r12",
            "call r13",
            "mov eax, 60",
            "xor edi, edi",
            "syscall",
            "ud2",
            "2:",
            inlateout("rax") CLONE as i64 => result,
            in("rdi") flags,
            in("rsi") stack,
            in("rdx") tid,
            in("r10") tid,
            in("r8") 0u64,
            in("r12") arg,
            in("r13") f,
            lateout("rcx") _,
            lateout("r11") _,
        );
    }
    result
}

/// What `blocked_reader` reads into, and how much it got.
struct Reader {
    buffer: core::sync::atomic::AtomicU64,
    got: core::sync::atomic::AtomicI64,
}

static READER: Reader = Reader { buffer: core::sync::atomic::AtomicU64::new(0), got: core::sync::atomic::AtomicI64::new(0) };

/// Reads up to 16 bytes from descriptor `fd` (waiting for them).
extern "C" fn blocked_reader(fd: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    let got = sys(READ, &[fd, READER.buffer.load(SeqCst), 16]);
    READER.got.store(got, SeqCst);
}

/// A stack of 64 KiB for a thread: its top.
fn stack() -> u64 {
    let base = sys(MMAP, &[0, 64 << 10, 3, 0x22, u64::MAX, 0]);
    base as u64 + (64 << 10)
}

/// Waits for the thread whose number is at `tid` to end (it's cleared).
fn join(tid: *mut u32) {
    loop {
        let now = unsafe { core::ptr::read_volatile(tid) };
        if now == 0 {
            return;
        }
        sys(FUTEX, &[tid as u64, 0, now as u64, 0]);
    }
}

/// What two threads that add share, and say about themselves.
struct Shared {
    count: core::sync::atomic::AtomicU64,
    tids: [core::sync::atomic::AtomicU64; 2],
    pids: [core::sync::atomic::AtomicU64; 2],
    word: core::sync::atomic::AtomicU32,
    done: core::sync::atomic::AtomicU32,
}

static SHARED: Shared = Shared {
    count: core::sync::atomic::AtomicU64::new(0),
    tids: [const { core::sync::atomic::AtomicU64::new(0) }; 2],
    pids: [const { core::sync::atomic::AtomicU64::new(0) }; 2],
    word: core::sync::atomic::AtomicU32::new(0),
    done: core::sync::atomic::AtomicU32::new(0),
};

extern "C" fn adder(which: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    for _ in 0..100_000 {
        SHARED.count.fetch_add(1, SeqCst);
    }
    SHARED.tids[which as usize].store(sys(GETTID, &[]) as u64, SeqCst);
    SHARED.pids[which as usize].store(sys(GETPID, &[]) as u64, SeqCst);
}

extern "C" fn waiter(_: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    while SHARED.word.load(SeqCst) == 0 {
        sys(FUTEX, &[SHARED.word.as_ptr() as u64, 0, 0, 0]);
    }
    SHARED.done.store(1, SeqCst);
}

/// The thread a signal's handler ran on.
static HANDLED_ON: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

extern "C" fn note_thread(_: i32, _: *const u8, _: *const u8) {
    HANDLED_ON.store(sys(GETTID, &[]) as u64, core::sync::atomic::Ordering::SeqCst);
}

extern "C" fn until_signalled(_: u64) {
    while HANDLED_ON.load(core::sync::atomic::Ordering::SeqCst) == 0 {
        nap(5);
    }
}

extern "C" fn ends_all(code: u64) {
    nap(10);
    sys(EXIT_GROUP, &[code]);
}

extern "C" fn ends_last(code: u64) {
    nap(50);
    sys(EXIT, &[code]);
}

extern "C" fn sleeper(_: u64) {
    loop {
        nap(10);
    }
}

extern "C" fn forker(_: u64) {
    let pid = fork_with(|| 3);
    let (_, status) = wait(pid);
    SHARED.done.store(status, core::sync::atomic::Ordering::SeqCst);
}

/// Whether the processor has AVX and the system keeps its registers.
fn has_avx() -> bool {
    let (features, enabled): (u32, u32);
    unsafe {
        asm!("push rbx", "mov eax, 1", "xor ecx, ecx", "cpuid", "pop rbx", out("eax") _, out("ecx") features, out("edx") _);
        if features & 1 << 27 == 0 || features & 1 << 28 == 0 {
            return false;
        }
        asm!("xgetbv", in("ecx") 0, out("eax") enabled, out("edx") _);
    }
    enabled & 0b110 == 0b110
}

/// Works out a number with every register at once, and the 128 bytes below
/// the stack pointer, for a moment, making no system call: the same number
/// each time, unless something else changed one of them meanwhile. With
/// `avx`, all of the YMM registers, else the XMM ones.
fn calculate(avx: bool) -> u64 {
    let mut vectors: [u64; 64] = core::array::from_fn(|i| (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut number: u64;
    unsafe {
        asm!(
            "mov rax, 3", "mov rdx, 4", "mov rsi, 5", "mov rdi, 6",
            "mov r8, 7", "mov r9, 8", "mov r10, 9", "mov r11, 10",
            "mov r12, 11", "mov r13, 12", "mov r14, 13", "mov r15, 14",
            "mov qword ptr [rsp - 8], 15",
            "mov qword ptr [rsp - 128], 16",
            "mov ecx, 20000",
            "2:",
            "add rax, r15", "adc rdx, rax", "add rsi, rdx", "xor rdi, rsi",
            "add r8, rdi", "xor r9, r8", "add r10, r9", "xor r11, r10",
            "add r12, r11", "xor r13, r12", "add r14, r13", "xor r15, r14",
            "add [rsp - 8], r15",
            "xor r8, [rsp - 8]",
            "add [rsp - 128], rax",
            "xor r9, [rsp - 128]",
            "dec rcx",
            "jnz 2b",
            "xor rax, rdx", "xor rax, rsi", "xor rax, rdi", "xor rax, r8",
            "xor rax, r9", "xor rax, r10", "xor rax, r11", "xor rax, r12",
            "xor rax, r13", "xor rax, r14", "xor rax, r15",
            out("rax") number, out("rcx") _, out("rdx") _, out("rsi") _, out("rdi") _, out("r8") _, out("r9") _, out("r10") _,
            out("r11") _, out("r12") _, out("r13") _, out("r14") _, out("r15") _,
        );
        if avx {
            asm!(
                "vmovups ymm0, [{v} + 0]", "vmovups ymm1, [{v} + 32]", "vmovups ymm2, [{v} + 64]",
                "vmovups ymm3, [{v} + 96]", "vmovups ymm4, [{v} + 128]", "vmovups ymm5, [{v} + 160]",
                "vmovups ymm6, [{v} + 192]", "vmovups ymm7, [{v} + 224]", "vmovups ymm8, [{v} + 256]",
                "vmovups ymm9, [{v} + 288]", "vmovups ymm10, [{v} + 320]", "vmovups ymm11, [{v} + 352]",
                "vmovups ymm12, [{v} + 384]", "vmovups ymm13, [{v} + 416]", "vmovups ymm14, [{v} + 448]",
                "vmovups ymm15, [{v} + 480]",
                "mov ecx, 5000",
                "2:",
                "vxorps ymm0, ymm0, ymm15", "vxorps ymm1, ymm1, ymm0", "vxorps ymm2, ymm2, ymm1",
                "vxorps ymm3, ymm3, ymm2", "vxorps ymm4, ymm4, ymm3", "vxorps ymm5, ymm5, ymm4",
                "vxorps ymm6, ymm6, ymm5", "vxorps ymm7, ymm7, ymm6", "vxorps ymm8, ymm8, ymm7",
                "vxorps ymm9, ymm9, ymm8", "vxorps ymm10, ymm10, ymm9", "vxorps ymm11, ymm11, ymm10",
                "vxorps ymm12, ymm12, ymm11", "vxorps ymm13, ymm13, ymm12", "vxorps ymm14, ymm14, ymm13",
                "vxorps ymm15, ymm15, ymm14",
                "dec rcx",
                "jnz 2b",
                "vmovups [{v} + 0], ymm0", "vmovups [{v} + 32], ymm1", "vmovups [{v} + 64], ymm2",
                "vmovups [{v} + 96], ymm3", "vmovups [{v} + 128], ymm4", "vmovups [{v} + 160], ymm5",
                "vmovups [{v} + 192], ymm6", "vmovups [{v} + 224], ymm7", "vmovups [{v} + 256], ymm8",
                "vmovups [{v} + 288], ymm9", "vmovups [{v} + 320], ymm10", "vmovups [{v} + 352], ymm11",
                "vmovups [{v} + 384], ymm12", "vmovups [{v} + 416], ymm13", "vmovups [{v} + 448], ymm14",
                "vmovups [{v} + 480], ymm15",
                "vzeroupper",
                v = in(reg) &raw mut vectors, out("rcx") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
                out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
                out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
            );
        } else {
            asm!(
                "movups xmm0, [{v} + 0]", "movups xmm1, [{v} + 32]", "movups xmm2, [{v} + 64]",
                "movups xmm3, [{v} + 96]", "movups xmm4, [{v} + 128]", "movups xmm5, [{v} + 160]",
                "movups xmm6, [{v} + 192]", "movups xmm7, [{v} + 224]", "movups xmm8, [{v} + 256]",
                "movups xmm9, [{v} + 288]", "movups xmm10, [{v} + 320]", "movups xmm11, [{v} + 352]",
                "movups xmm12, [{v} + 384]", "movups xmm13, [{v} + 416]", "movups xmm14, [{v} + 448]",
                "movups xmm15, [{v} + 480]",
                "mov ecx, 5000",
                "2:",
                "paddq xmm0, xmm15", "pxor xmm1, xmm0", "paddq xmm2, xmm1", "pxor xmm3, xmm2",
                "paddq xmm4, xmm3", "pxor xmm5, xmm4", "paddq xmm6, xmm5", "pxor xmm7, xmm6",
                "paddq xmm8, xmm7", "pxor xmm9, xmm8", "paddq xmm10, xmm9", "pxor xmm11, xmm10",
                "paddq xmm12, xmm11", "pxor xmm13, xmm12", "paddq xmm14, xmm13", "pxor xmm15, xmm14",
                "dec rcx",
                "jnz 2b",
                "movups [{v} + 0], xmm0", "movups [{v} + 32], xmm1", "movups [{v} + 64], xmm2",
                "movups [{v} + 96], xmm3", "movups [{v} + 128], xmm4", "movups [{v} + 160], xmm5",
                "movups [{v} + 192], xmm6", "movups [{v} + 224], xmm7", "movups [{v} + 256], xmm8",
                "movups [{v} + 288], xmm9", "movups [{v} + 320], xmm10", "movups [{v} + 352], xmm11",
                "movups [{v} + 384], xmm12", "movups [{v} + 416], xmm13", "movups [{v} + 448], xmm14",
                "movups [{v} + 480], xmm15",
                v = in(reg) &raw mut vectors, out("rcx") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
                out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
                out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
            );
        }
    }
    for v in vectors {
        number = number.rotate_left(5) ^ v;
    }
    number
}

/// What a thread that only calculates shares with the one that signals it.
struct Busy {
    rounds: core::sync::atomic::AtomicU64,
    wrong: core::sync::atomic::AtomicU64,
    stop: core::sync::atomic::AtomicBool,
    /// How often its handler ran, and whether every frame held the vector
    /// registers marked as XSAVE's.
    handled: core::sync::atomic::AtomicU64,
    unmarked: core::sync::atomic::AtomicU64,
    avx: core::sync::atomic::AtomicBool,
}

static BUSY: Busy = Busy {
    rounds: core::sync::atomic::AtomicU64::new(0),
    wrong: core::sync::atomic::AtomicU64::new(0),
    stop: core::sync::atomic::AtomicBool::new(false),
    handled: core::sync::atomic::AtomicU64::new(0),
    unmarked: core::sync::atomic::AtomicU64::new(0),
    avx: core::sync::atomic::AtomicBool::new(false),
};

/// Calculates (`calculate`) until told to stop, and never makes a system
/// call.
extern "C" fn calculator(expected: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    while !BUSY.stop.load(SeqCst) {
        if calculate(BUSY.avx.load(SeqCst)) != expected {
            BUSY.wrong.fetch_add(1, SeqCst);
        }
        BUSY.rounds.fetch_add(1, SeqCst);
    }
}

/// Makes no system call until `count` signals have been handled (or two
/// seconds are over).
extern "C" fn until_handled(count: u64) {
    let started = now_ms();
    while BUSY.handled.load(core::sync::atomic::Ordering::SeqCst) < count && now_ms() - started < 2000 {}
}

/// Counts, looks at the frame's vector registers, and clears the CPU's:
/// what it interrupted must get them back.
extern "C" fn counts_and_clears(_: u64, _: *const u8, context: *const u8) {
    use core::sync::atomic::Ordering::SeqCst;
    let word = |at: u64| unsafe { core::ptr::read_unaligned(at as *const u32) };
    let vectors = unsafe { core::ptr::read_unaligned(context.add(40 + 184) as *const u64) };
    if BUSY.avx.load(SeqCst) {
        // Linux's: two magic numbers, the second after the state.
        let size = word(vectors + 464 + 16) as u64;
        if word(vectors + 464) != 0x4650_5853 || size < 832 || word(vectors + size) != 0x4650_5845 {
            BUSY.unmarked.fetch_add(1, SeqCst);
        }
        unsafe { asm!("vzeroall",
            out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
            out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
            out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
        ) };
    } else {
        unsafe { asm!(
            "pxor xmm0, xmm0", "pxor xmm1, xmm1", "pxor xmm2, xmm2", "pxor xmm3, xmm3",
            "pxor xmm4, xmm4", "pxor xmm5, xmm5", "pxor xmm6, xmm6", "pxor xmm7, xmm7",
            "pxor xmm8, xmm8", "pxor xmm9, xmm9", "pxor xmm10, xmm10", "pxor xmm11, xmm11",
            "pxor xmm12, xmm12", "pxor xmm13, xmm13", "pxor xmm14, xmm14", "pxor xmm15, xmm15",
            out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
            out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
            out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
        ) };
    }
    BUSY.handled.fetch_add(1, SeqCst);
}

/// Sends its own thread SIGUSR2, which waits (it's blocked while this
/// runs) and comes as this returns.
extern "C" fn sends_another(_: u64, _: *const u8, _: *const u8) {
    let before = BUSY.handled.load(core::sync::atomic::Ordering::SeqCst);
    sys(TGKILL, &[sys(GETPID, &[]) as u64, sys(GETTID, &[]) as u64, SIGUSR2]);
    BUSY.rounds.store((BUSY.handled.load(core::sync::atomic::Ordering::SeqCst) == before) as u64, core::sync::atomic::Ordering::SeqCst);
}

/// Signals for a thread that makes no system calls: its handler runs all
/// the same, soon, and it goes on as if nothing happened. So Wine suspends
/// Windows threads, which .NET's garbage collector does to every thread.
fn busy_signals() {
    use core::sync::atomic::Ordering::SeqCst;
    const SIGNALS: u64 = 500;
    const SA_SIGINFO: u64 = 4;
    const SA_RESTORER: u64 = 0x0400_0000;
    let me = sys(GETPID, &[]) as u64;
    let avx = has_avx();
    BUSY.avx.store(avx, SeqCst);
    let action = [counts_and_clears as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, 0];
    sys(RT_SIGACTION, &[SIGUSR2, action.as_ptr() as u64, 0, 8]);

    // As soon as clone has said a thread's number, it can be signalled,
    // though it may not have run yet.
    let (top, mut refused) = (stack(), 0);
    for n in 1..=100 {
        let mut tid = 0u32;
        let target = spawn(until_handled, n, top, &raw mut tid);
        refused += (sys(TGKILL, &[me, target as u64, SIGUSR2]) != 0) as u32;
        join(&raw mut tid);
    }
    let handled = BUSY.handled.swap(0, SeqCst);
    check(refused == 0 && handled == 100, format_args!("a signal sent to a thread as soon as it's made, 100 times: {refused} refused, {handled} handled"));

    // Which core a thread is on: one there is, node 0.
    let (mut core, mut node, mut cores) = (u32::MAX, u32::MAX, 0u64);
    let asked = sys(GETCPU, &[&raw mut core as u64, &raw mut node as u64, 0]);
    sys(SCHED_GETAFFINITY, &[0, 8, &raw mut cores as u64]);
    let (none, bad) = (sys(GETCPU, &[0, 0, 0]), sys(GETCPU, &[1, 0, 0]));
    check(asked == 0 && core < 64 && cores >> core & 1 == 1 && node == 0 && none == 0 && bad == -EFAULT, format_args!("getcpu: core {core} of those it may run on ({cores:#x}), node {node}"));

    let expected = calculate(avx);
    let mut tid = 0u32;
    let target = spawn(calculator, expected, stack(), &raw mut tid);
    let started = now_ms();
    for n in 1..=SIGNALS {
        sys(TGKILL, &[me, target as u64, SIGUSR2]);
        // (5 seconds for all of them: one that never comes mustn't hang it.)
        while BUSY.handled.load(SeqCst) < n && now_ms() - started < 5000 {
            sys(SCHED_YIELD, &[]);
        }
    }
    let (handled, took) = (BUSY.handled.load(SeqCst), now_ms() - started);
    BUSY.stop.store(true, SeqCst);
    join(&raw mut tid);
    let (rounds, wrong, unmarked) = (BUSY.rounds.load(SeqCst), BUSY.wrong.load(SeqCst), BUSY.unmarked.load(SeqCst));
    check(
        handled == SIGNALS && wrong == 0 && unmarked == 0 && rounds > 0,
        format_args!("a thread that only calculates handles {handled} of {SIGNALS} signals ({took} ms), its registers kept, {} too ({wrong} of {rounds} rounds wrong)", if avx { "AVX's" } else { "SSE's" }),
    );

    let blocked = 1u64 << (SIGUSR2 - 1);
    let action = [sends_another as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, blocked];
    sys(RT_SIGACTION, &[SIGUSR1, action.as_ptr() as u64, 0, 8]);
    let before = BUSY.handled.load(SeqCst);
    sys(TGKILL, &[me, me, SIGUSR1]);
    // (No system call between that and this.)
    let after = BUSY.handled.load(SeqCst);
    let waited = BUSY.rounds.load(SeqCst) == 1;
    check(waited && after == before + 1, format_args!("a signal its handler blocks comes as the handler returns, before anything else"));
}

fn threads() {
    use core::sync::atomic::Ordering::SeqCst;
    let me = sys(GETPID, &[]) as u64;
    let mut tids = [0u32; 2];
    let first = spawn(adder, 0, stack(), &raw mut tids[0]);
    let second = spawn(adder, 1, stack(), &raw mut tids[1]);
    join(&raw mut tids[0]);
    join(&raw mut tids[1]);
    let (a, b) = (SHARED.tids[0].load(SeqCst), SHARED.tids[1].load(SeqCst));
    let ok = first > 0 && second > 0 && SHARED.count.load(SeqCst) == 200_000 && a == first as u64 && b == second as u64 && a != b && a != me && SHARED.pids[0].load(SeqCst) == me && SHARED.pids[1].load(SeqCst) == me;
    check(ok, format_args!("two threads ({first}, {second}) add 100,000 each to shared memory: {}; one process ({me}); joined as pthread_join does", SHARED.count.load(SeqCst)));

    let mut tid = 0u32;
    spawn(waiter, 0, stack(), &raw mut tid);
    nap(20);
    let early = SHARED.done.load(SeqCst);
    SHARED.word.store(1, SeqCst);
    sys(FUTEX, &[SHARED.word.as_ptr() as u64, 1, 1]);
    join(&raw mut tid);
    check(early == 0 && SHARED.done.load(SeqCst) == 1, format_args!("a futex between threads: one waits, another wakes it"));

    const SA_SIGINFO: u64 = 4;
    const SA_RESTORER: u64 = 0x0400_0000;
    let action = [note_thread as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, 0];
    sys(RT_SIGACTION, &[SIGUSR2, action.as_ptr() as u64, 0, 8]);
    let mut tid = 0u32;
    let target = spawn(until_signalled, 0, stack(), &raw mut tid);
    nap(20);
    let sent = sys(TGKILL, &[me, target as u64, SIGUSR2]);
    join(&raw mut tid);
    let on = HANDLED_ON.load(SeqCst);
    check(sent == 0 && on == target as u64, format_args!("tgkill: the signal is handled on the thread it was sent to ({on})"));

    // A thread waiting in read while another forks: every page is shared
    // with the copy then, read-only until written, the one it reads into
    // too; the answer still gets there (the kernel takes the page back, as
    // the program would). It stopped Genesis, when Wine started a service.
    let page = sys(MMAP, &[0, 4096, 3, 0x22, u64::MAX, 0]) as u64;
    unsafe { core::ptr::write_volatile(page as *mut u8, 0) };
    READER.buffer.store(page, SeqCst);
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let mut tid = 0u32;
    spawn(blocked_reader, ends[0] as u64, stack(), &raw mut tid);
    nap(20);
    let pid = fork_with(|| 0);
    wait(pid);
    sys(WRITE, &[ends[1] as u64, b"after the fork".as_ptr() as u64, 14]);
    join(&raw mut tid);
    let got = READER.got.load(SeqCst);
    let arrived = got == 14 && unsafe { core::slice::from_raw_parts(page as *const u8, 14) } == b"after the fork";
    sys(CLOSE, &[ends[0] as u64]);
    sys(CLOSE, &[ends[1] as u64]);
    sys(MUNMAP, &[page, 4096]);
    check(arrived, format_args!("a thread waiting in read while another forks: what it reads still arrives ({got} bytes)"));

    let pid = fork_with(|| {
        let mut tid = 0u32;
        spawn(ends_all, 7, stack(), &raw mut tid);
        loop {
            sys(PAUSE, &[]);
        }
    });
    let (_, status) = wait(pid);
    check(status == 7 << 8, format_args!("exit_group from a thread ends the whole process ({status:#x})"));

    let pid = fork_with(|| {
        let mut tid = 0u32;
        spawn(ends_last, 5, stack(), &raw mut tid);
        sys(EXIT, &[0]);
        unreachable!()
    });
    let (_, status) = wait(pid);
    check(status == 5 << 8, format_args!("the first thread ends, the process goes on until the last does, with its code ({status:#x})"));

    SHARED.done.store(0, SeqCst);
    let mut tid = 0u32;
    spawn(forker, 0, stack(), &raw mut tid);
    join(&raw mut tid);
    let status = SHARED.done.load(SeqCst);
    check(status == 3 << 8, format_args!("fork from a thread: the copy has one thread, and the thread waits for it ({status:#x})"));

    let mut exe = [0u8; 256];
    sys(READLINK, &[c"/proc/self/exe".as_ptr() as u64, exe.as_mut_ptr() as u64, 255]);
    let argv = [c"linuxtest".as_ptr() as u64, c"child".as_ptr() as u64, c"6".as_ptr() as u64, 0];
    let envp = [0u64];
    let pid = fork_with(|| {
        let mut tid = 0u32;
        spawn(sleeper, 0, stack(), &raw mut tid);
        nap(10);
        sys(EXECVE, &[exe.as_ptr() as u64, argv.as_ptr() as u64, envp.as_ptr() as u64]);
        99
    });
    let (_, status) = wait(pid);
    check(status == 6 << 8, format_args!("execve with another thread running: it ends first, then the program runs ({status:#x})"));
}

/// What `blocked_writer` writes from, how much, and what it got.
struct Writer {
    buffer: core::sync::atomic::AtomicU64,
    len: core::sync::atomic::AtomicU64,
    got: core::sync::atomic::AtomicI64,
}

static WRITER: Writer = Writer {
    buffer: core::sync::atomic::AtomicU64::new(0),
    len: core::sync::atomic::AtomicU64::new(0),
    got: core::sync::atomic::AtomicI64::new(0),
};

/// Writes `WRITER`'s buffer to descriptor `fd` (waiting for room).
extern "C" fn blocked_writer(fd: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    let got = sys(WRITE, &[fd, WRITER.buffer.load(SeqCst), WRITER.len.load(SeqCst)]);
    WRITER.got.store(got, SeqCst);
}

/// Reads everything left in the pipe whose ends are `ends` (the writing
/// end closed first): how many bytes of `first` came, then of `second`,
/// then of anything else.
fn drain(ends: [i32; 2], first: u8, second: u8) -> (usize, usize, usize) {
    sys(CLOSE, &[ends[1] as u64]);
    let mut buffer = [0u8; 4096];
    let mut counts = (0, 0, 0);
    loop {
        let got = sys(READ, &[ends[0] as u64, buffer.as_mut_ptr() as u64, buffer.len() as u64]);
        if got <= 0 {
            break;
        }
        for &byte in &buffer[..got as usize] {
            match byte {
                _ if byte == first && counts.1 == 0 && counts.2 == 0 => counts.0 += 1,
                _ if byte == second && counts.2 == 0 => counts.1 += 1,
                _ => counts.2 += 1,
            }
        }
    }
    sys(CLOSE, &[ends[0] as u64]);
    counts
}

/// Set to end `unmapper`.
static STOP_UNMAPPING: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Takes the page at `page` away and gives it back (a fresh one, zero),
/// over and over, until told to stop.
extern "C" fn unmapper(page: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    while STOP_UNMAPPING.load(SeqCst) == 0 {
        sys(MUNMAP, &[page, 4096]);
        // (MAP_FIXED: in the same place.)
        sys(MMAP, &[page, 4096, 3, 0x32, u64::MAX, 0]);
    }
}

/// A thread's system call using memory another thread takes away
/// meanwhile (`munmap`, `mprotect`): Genesis goes on, and the call fails
/// as on Linux. (These stopped Genesis, the kernel's own access faulting.)
fn memory_taken_away() {
    use core::sync::atomic::Ordering::SeqCst;
    const BIG: u64 = 256 << 10;
    const PIPE_SIZE: usize = 64 << 10;

    // A big write into a pipe, waiting for room, its buffer unmapped
    // meanwhile; the pipe then drained. From a full pipe nothing of it
    // went: EFAULT. From a half-full one, what fit before it waited went:
    // a short count. (Linux the same.)
    for already in [PIPE_SIZE, PIPE_SIZE / 2] {
        let mut ends = [0i32; 2];
        sys(PIPE, &[ends.as_mut_ptr() as u64]);
        let filler = [b'a'; 4096];
        for _ in 0..already / filler.len() {
            sys(WRITE, &[ends[1] as u64, filler.as_ptr() as u64, filler.len() as u64]);
        }
        let buffer = sys(MMAP, &[0, BIG, 3, 0x22, u64::MAX, 0]) as u64;
        unsafe { core::ptr::write_bytes(buffer as *mut u8, b'b', BIG as usize) };
        WRITER.buffer.store(buffer, SeqCst);
        WRITER.len.store(BIG, SeqCst);
        WRITER.got.store(0, SeqCst);
        let mut tid = 0u32;
        spawn(blocked_writer, ends[1] as u64, stack(), &raw mut tid);
        nap(30);
        let unmapped = sys(MUNMAP, &[buffer, BIG]);
        // Room for the writer: it wakes, and finds its buffer gone.
        let mut first = [0u8; PIPE_SIZE];
        let mut read = 0;
        while read < PIPE_SIZE {
            let got = sys(READ, &[ends[0] as u64, first[read..].as_mut_ptr() as u64, (PIPE_SIZE - read) as u64]);
            if got <= 0 {
                break;
            }
            read += got as usize;
        }
        join(&raw mut tid);
        let got = WRITER.got.load(SeqCst);
        let (a, b, other) = drain(ends, b'a', b'b');
        let wrote = PIPE_SIZE - already;
        let a_first = first[..already].iter().all(|&x| x == b'a') && first[already..read].iter().all(|&x| x == b'b');
        let expected = if wrote == 0 { -EFAULT } else { wrote as i64 };
        check(
            unmapped == 0 && got == expected && read == PIPE_SIZE && a_first && a + b + other == 0,
            format_args!("a write into a {} pipe, waiting, its buffer unmapped: {got} ({}), then {read} bytes drained, the pipe empty after", if wrote == 0 { "full" } else { "half-full" }, if wrote == 0 { "EFAULT" } else { "what went before" }),
        );
    }

    // A read waiting for a pipe, into memory unmapped (or made out of
    // reach, or read-only) meanwhile: EFAULT, and what came stays in the
    // pipe for the next read. (Linux the same.)
    for how in ["unmapped", "PROT_NONE", "PROT_READ"] {
        let page = sys(MMAP, &[0, 4096, 3, 0x22, u64::MAX, 0]) as u64;
        unsafe { core::ptr::write_volatile(page as *mut u8, 0) };
        READER.buffer.store(page, SeqCst);
        READER.got.store(0, SeqCst);
        let mut ends = [0i32; 2];
        sys(PIPE, &[ends.as_mut_ptr() as u64]);
        let mut tid = 0u32;
        spawn(blocked_reader, ends[0] as u64, stack(), &raw mut tid);
        nap(30);
        let changed = match how {
            "unmapped" => sys(MUNMAP, &[page, 4096]),
            "PROT_NONE" => sys(MPROTECT, &[page, 4096, 0]),
            _ => sys(MPROTECT, &[page, 4096, 1]),
        };
        sys(WRITE, &[ends[1] as u64, b"still here".as_ptr() as u64, 10]);
        join(&raw mut tid);
        let got = READER.got.load(SeqCst);
        let mut again = [0u8; 16];
        let reread = sys(READ, &[ends[0] as u64, again.as_mut_ptr() as u64, 16]);
        // Nothing was written behind the program's back.
        let untouched = how == "unmapped" || {
            sys(MPROTECT, &[page, 4096, 3]);
            let now: [u8; 10] = unsafe { core::ptr::read_volatile(page as *const [u8; 10]) };
            now == [0; 10]
        };
        if how != "unmapped" {
            sys(MUNMAP, &[page, 4096]);
        }
        sys(CLOSE, &[ends[0] as u64]);
        sys(CLOSE, &[ends[1] as u64]);
        check(
            changed == 0 && got == -EFAULT && reread == 10 && &again[..10] == b"still here" && untouched,
            format_args!("a read waiting for a pipe into memory {how} meanwhile: {got} (EFAULT); the next read gets what came ({reread} bytes)"),
        );
    }

    // The kernel copying 1 MiB into and out of memory whose last page
    // another thread keeps unmapping and mapping again: the page can go
    // after the call checked it, while the copy is on its way there, so
    // the copy itself meets the hole (or a fresh page, given as it's
    // touched). Each call gets all, or EFAULT.
    const MIB: u64 = 1 << 20;
    let buffer = sys(MMAP, &[0, MIB, 3, 0x22, u64::MAX, 0]) as u64;
    let zero = sys(OPEN, &[c"/dev/zero".as_ptr() as u64, 0]);
    let null = sys(OPEN, &[c"/dev/null".as_ptr() as u64, 1]);
    for (name, fd, call) in [("a read from /dev/zero", zero, READ), ("a write to /dev/null", null, WRITE)] {
        STOP_UNMAPPING.store(0, SeqCst);
        let mut tid = 0u32;
        spawn(unmapper, buffer + MIB - 4096, stack(), &raw mut tid);
        let (mut whole, mut faulted, mut other) = (0, 0, 0);
        for _ in 0..300 {
            match sys(call, &[fd as u64, buffer, MIB]) {
                got if got == MIB as i64 => whole += 1,
                got if got == -EFAULT => faulted += 1,
                _ => other += 1,
            }
        }
        STOP_UNMAPPING.store(1, SeqCst);
        join(&raw mut tid);
        check(zero >= 0 && null >= 0 && other == 0, format_args!("{name} of 1 MiB, its last page unmapped and mapped again meanwhile, 300 times: {whole} whole, {faulted} EFAULT, {other} else"));
    }
    sys(CLOSE, &[zero as u64]);
    sys(CLOSE, &[null as u64]);
    sys(MUNMAP, &[buffer, MIB]);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    say!("linuxtest: panic: {info}");
    sys(EXIT_GROUP, &[101]);
    loop {}
}
