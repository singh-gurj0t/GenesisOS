//! Linux programs on Genesis. A program file without Genesis's note (see
//! user/src/lib.rs) is a Linux program: it's started as Linux starts one
//! (its arguments, environment and what it's told about itself on its
//! stack), and its system calls are Linux's, which this module answers
//! with Genesis's own files, memory, time and threads. Nothing of Linux
//! is in Genesis: only the numbers and structures programs expect.
//!
//! So far: programs that run as one process, built as one file or using
//! shared libraries (their loader, Linux's "interpreter", is loaded with
//! them and loads the libraries): files, folders and symbolic links (see
//! `paths`: a Linux system's own files are in /data/linux), memory (see
//! `memory`), the terminal, time, futexes and thread-local storage. Not
//! yet: fork and exec, pipes, signals, sockets, threads (clone). A call
//! Genesis doesn't have answers ENOSYS, and the terminal says so once per
//! call.

mod memory;
mod paths;

pub use memory::{PROT_READ, PROT_WRITE, prot_of_segment};
pub use paths::{find_program, program_at};

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::sync::Arc;

use common::elf::Elf;
use spin::Mutex;

use crate::files::{self, OpenFile, Shared};
use crate::process::{self, Process};
use crate::syscall::{check_user_memory, user_bytes, user_bytes_mut};
use crate::memory as ram;
use crate::{console, cpu, fs, interrupts, keyboard, random, rtc, scheduler};

/// A Linux program's state, besides what every program has.
pub struct State {
    /// Its name (`argv[0]`).
    name: String,
    /// Its memory's areas, and its break.
    memory: Mutex<memory::Areas>,
    /// What was typed at the terminal and not read yet: a line at a time,
    /// as a terminal gives it.
    typed: Mutex<VecDeque<u8>>,
    /// Calls it made that Genesis doesn't have, said once each.
    told: Mutex<Vec<u64>>,
    /// The program is ending, with this code: it ends once the call that
    /// says so has let go of the process (ending in the middle of the
    /// call would keep the process, and all it has, for good).
    ending: Mutex<Option<i64>>,
}

impl State {
    /// The state of the program `name`, which starts with the areas of
    /// memory in `areas` (see `memory::Areas::new`).
    pub fn new(name: &str, areas: &[(u64, u64, u64)]) -> State {
        State {
            name: String::from(name),
            memory: Mutex::new(memory::Areas::new(areas)),
            typed: Mutex::new(VecDeque::new()),
            told: Mutex::new(Vec::new()),
            ending: Mutex::new(None),
        }
    }
}

// What Linux's errors are called: a call fails by returning one, negated.
type Errno = u64;
const EPERM: Errno = 1;
const ENOENT: Errno = 2;
const EIO: Errno = 5;
const EBADF: Errno = 9;
const EAGAIN: Errno = 11;
const ENOMEM: Errno = 12;
const EACCES: Errno = 13;
const EFAULT: Errno = 14;
const EBUSY: Errno = 16;
const EEXIST: Errno = 17;
const ENOTDIR: Errno = 20;
const EISDIR: Errno = 21;
const EINVAL: Errno = 22;
const EMFILE: Errno = 24;
const ENOTTY: Errno = 25;
const EFBIG: Errno = 27;
const ENOSPC: Errno = 28;
const ESPIPE: Errno = 29;
const EROFS: Errno = 30;
const ERANGE: Errno = 34;
const ENAMETOOLONG: Errno = 36;
const ENOSYS: Errno = 38;
const ENOTEMPTY: Errno = 39;
const ENODEV: Errno = 19;
const ELOOP: Errno = 40;
const ETIMEDOUT: Errno = 110;

/// The Linux error closest to one of Genesis's (which are sentences).
fn errno(problem: &str) -> Errno {
    let has = |words: &str| problem.contains(words);
    if has("no such") || has("wasn't found") {
        ENOENT
    } else if has("isn't open") {
        EBADF
    } else if has("bad memory address") {
        EFAULT
    } else if has("memory") {
        ENOMEM
    } else if has("that's a folder") || has("there's a folder") {
        EISDIR
    } else if has("not a folder") {
        ENOTDIR
    } else if has("already") || has("is already there") {
        EEXIST
    } else if has("read-only") {
        EROFS
    } else if has("isn't empty") {
        ENOTEMPTY
    } else if has("disk is full") {
        ENOSPC
    } else if has("too many open files") {
        EMFILE
    } else if has("open in a program") || has("being written") {
        EBUSY
    } else if has("part of Genesis") || has("your account") || has("locked") {
        EACCES
    } else if has("too big") || has("4 GiB") {
        EFBIG
    } else if has("valid") || has("can't be moved into itself") {
        EINVAL
    } else {
        EIO
    }
}

/// Answers a Linux program's system call `number`: a result, or an error
/// as Linux returns one (negated).
pub fn call(number: u64, args: [u64; 6]) -> u64 {
    let Some(process) = scheduler::current_process() else {
        return (ENOSYS as i64).wrapping_neg() as u64;
    };
    let result = match answer(&process, number, args) {
        Ok(result) => result,
        Err(code) => (code as i64).wrapping_neg() as u64,
    };
    let ending = process.linux.as_ref().and_then(|state| state.ending.lock().take());
    drop(process);
    if let Some(code) = ending {
        scheduler::exit_program(code);
    }
    result
}

/// Ends the program once the call has let go of it (see `State::ending`).
fn end(state: &State, code: i64) -> Result<u64, Errno> {
    *state.ending.lock() = Some(code);
    Ok(0)
}

/// Reads the loader a Linux program names (its "interpreter", such as
/// "/lib/ld-musl-x86_64.so.1"), from the Linux folder.
pub fn read_loader(path: &[u8]) -> Result<Vec<u8>, &'static str> {
    const MISSING: &str = "it's a Linux program that uses shared libraries, and its loader isn't in /data/linux (unpack the Linux system it's from there)";
    const MOST: u64 = 16 << 20;
    let path = core::str::from_utf8(path).ok().filter(|path| path.starts_with('/')).ok_or("the program's loader is malformed")?;
    let place = paths::program_at(&fs::absolute("/", path)).ok_or(MISSING)?;
    if fs::stat(&place)?.size > MOST {
        return Err("the program's loader is too big");
    }
    fs::read(&place)
}

/// A Linux program touched memory at `address` that it has but hadn't used
/// yet (the page fault's `error` code says how): its page is given now.
/// Returns whether it was, for the program to go on.
pub fn fill_on_fault(address: u64, error: u64) -> bool {
    const THERE: u64 = 1;
    const WRITE: u64 = 2;
    const FETCH: u64 = 16;
    if error & THERE != 0 {
        return false;
    }
    let Some(process) = scheduler::current_process() else { return false };
    let Some(state) = &process.linux else { return false };
    memory::fill(&process, &state.memory, address, error & WRITE != 0, error & FETCH != 0)
}

/// The same, for a system call about to read (or `write`) the program's
/// memory at `page`.
pub fn fill_for_call(page: u64, write: bool) -> bool {
    let Some(process) = scheduler::current_process() else { return false };
    let Some(state) = &process.linux else { return false };
    memory::fill(&process, &state.memory, page, write, false)
}

/// Linux's numbers for the system calls answered here (x86-64).
mod nr {
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const OPEN: u64 = 2;
    pub const CLOSE: u64 = 3;
    pub const STAT: u64 = 4;
    pub const FSTAT: u64 = 5;
    pub const LSTAT: u64 = 6;
    pub const POLL: u64 = 7;
    pub const LSEEK: u64 = 8;
    pub const MMAP: u64 = 9;
    pub const MPROTECT: u64 = 10;
    pub const MUNMAP: u64 = 11;
    pub const BRK: u64 = 12;
    pub const RT_SIGACTION: u64 = 13;
    pub const RT_SIGPROCMASK: u64 = 14;
    pub const IOCTL: u64 = 16;
    pub const PREAD64: u64 = 17;
    pub const READV: u64 = 19;
    pub const WRITEV: u64 = 20;
    pub const ACCESS: u64 = 21;
    pub const SCHED_YIELD: u64 = 24;
    pub const MREMAP: u64 = 25;
    pub const MSYNC: u64 = 26;
    pub const MADVISE: u64 = 28;
    pub const DUP: u64 = 32;
    pub const DUP2: u64 = 33;
    pub const SENDFILE: u64 = 40;
    pub const NANOSLEEP: u64 = 35;
    pub const GETPID: u64 = 39;
    pub const EXIT: u64 = 60;
    pub const KILL: u64 = 62;
    pub const UNAME: u64 = 63;
    pub const FCNTL: u64 = 72;
    pub const FSYNC: u64 = 74;
    pub const FDATASYNC: u64 = 75;
    pub const FTRUNCATE: u64 = 77;
    pub const GETCWD: u64 = 79;
    pub const CHDIR: u64 = 80;
    pub const FCHDIR: u64 = 81;
    pub const RENAME: u64 = 82;
    pub const MKDIR: u64 = 83;
    pub const RMDIR: u64 = 84;
    pub const LINK: u64 = 86;
    pub const UNLINK: u64 = 87;
    pub const SYMLINK: u64 = 88;
    pub const LINKAT: u64 = 265;
    pub const SYMLINKAT: u64 = 266;
    pub const READLINK: u64 = 89;
    pub const CHMOD: u64 = 90;
    pub const FCHMOD: u64 = 91;
    pub const CHOWN: u64 = 92;
    pub const FCHOWN: u64 = 93;
    pub const LCHOWN: u64 = 94;
    pub const UMASK: u64 = 95;
    pub const GETTIMEOFDAY: u64 = 96;
    pub const GETRLIMIT: u64 = 97;
    pub const GETRUSAGE: u64 = 98;
    pub const SYSINFO: u64 = 99;
    pub const TIMES: u64 = 100;
    pub const GETUID: u64 = 102;
    pub const GETGID: u64 = 104;
    pub const SETUID: u64 = 105;
    pub const SETGID: u64 = 106;
    pub const GETEUID: u64 = 107;
    pub const GETEGID: u64 = 108;
    pub const SETPGID: u64 = 109;
    pub const GETPPID: u64 = 110;
    pub const GETPGRP: u64 = 111;
    pub const SETSID: u64 = 112;
    pub const GETGROUPS: u64 = 115;
    pub const GETPGID: u64 = 121;
    pub const GETSID: u64 = 124;
    pub const RT_SIGSUSPEND: u64 = 130;
    pub const SIGALTSTACK: u64 = 131;
    pub const PRCTL: u64 = 157;
    pub const ARCH_PRCTL: u64 = 158;
    pub const GETTID: u64 = 186;
    pub const TKILL: u64 = 200;
    pub const TIME: u64 = 201;
    pub const FUTEX: u64 = 202;
    pub const SCHED_GETAFFINITY: u64 = 204;
    pub const GETDENTS64: u64 = 217;
    pub const SET_TID_ADDRESS: u64 = 218;
    pub const FADVISE64: u64 = 221;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const CLOCK_GETRES: u64 = 229;
    pub const CLOCK_NANOSLEEP: u64 = 230;
    pub const EXIT_GROUP: u64 = 231;
    pub const TGKILL: u64 = 234;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const FCHOWNAT: u64 = 260;
    pub const NEWFSTATAT: u64 = 262;
    pub const UNLINKAT: u64 = 263;
    pub const RENAMEAT: u64 = 264;
    pub const READLINKAT: u64 = 267;
    pub const FCHMODAT: u64 = 268;
    pub const FACCESSAT: u64 = 269;
    pub const PPOLL: u64 = 271;
    pub const UNSHARE: u64 = 272;
    pub const SET_ROBUST_LIST: u64 = 273;
    pub const UTIMENSAT: u64 = 280;
    pub const DUP3: u64 = 292;
    pub const PRLIMIT64: u64 = 302;
    pub const RENAMEAT2: u64 = 316;
    pub const GETRANDOM: u64 = 318;
    pub const STATX: u64 = 332;
    pub const RSEQ: u64 = 334;
    pub const FACCESSAT2: u64 = 439;
}

/// Calls programs try and do without if they're missing: not worth a word.
const QUIET: [u64; 3] = [nr::STATX, nr::RSEQ, 435 /* clone3, tried before clone */];

fn answer(process: &Arc<Process>, number: u64, [a1, a2, a3, a4, a5, a6]: [u64; 6]) -> Result<u64, Errno> {
    let state = process.linux.as_ref().ok_or(ENOSYS)?;
    match number {
        nr::READ => read(process, state, a1, a2, a3),
        nr::WRITE => {
            let data = user_bytes(a2, a3.min(MAX_TRANSFER)).map_err(errno)?;
            file(process, a1)?.lock().write(data).map(|n| n as u64).map_err(errno)
        }
        nr::READV | nr::WRITEV => {
            let mut total = 0;
            for i in 0..a3.min(1024) {
                let [base, len]: [u64; 2] = get(a2 + i * 16)?;
                let done = if number == nr::READV { read(process, state, a1, base, len)? } else {
                    let data = user_bytes(base, len.min(MAX_TRANSFER)).map_err(errno)?;
                    file(process, a1)?.lock().write(data).map_err(errno)? as u64
                };
                total += done;
                if done < len {
                    break;
                }
            }
            Ok(total)
        }
        nr::SENDFILE => sendfile(process, a1, a2, a3, a4),
        nr::PREAD64 => {
            let buffer = user_bytes_mut(a2, a3.min(MAX_TRANSFER)).map_err(errno)?;
            let file = file(process, a1)?;
            let mut file = file.lock();
            match &mut *file {
                OpenFile::Reading { file, .. } => file.read_at(a4, buffer).map(|n| n as u64).map_err(errno),
                _ => Err(ESPIPE),
            }
        }
        nr::OPEN => open(process, AT_FDCWD, a1, a2),
        nr::OPENAT => open(process, a1 as i64, a2, a3),
        nr::CLOSE => {
            let file = process.files.lock().take(a1).map_err(|_| EBADF)?;
            // The last descriptor for it: closed now, so a problem saving
            // it can be told.
            match Arc::try_unwrap(file) {
                Ok(cell) => {
                    let result = cell.lock().close();
                    result.map(|()| 0).map_err(errno)
                }
                Err(_) => Ok(0),
            }
        }
        nr::STAT => stat_path(process, AT_FDCWD, a1, a2, true),
        nr::LSTAT => stat_path(process, AT_FDCWD, a1, a2, false),
        nr::NEWFSTATAT => {
            // AT_EMPTY_PATH with "": the descriptor itself.
            if a4 & 0x1000 != 0 && read_cstr(a2)?.is_empty() {
                return fstat(process, a1, a3);
            }
            stat_path(process, a1 as i64, a2, a3, a4 & AT_SYMLINK_NOFOLLOW == 0)
        }
        nr::FSTAT => fstat(process, a1, a2),
        nr::LSEEK => lseek(process, a1, a2 as i64, a3),
        nr::GETDENTS64 => getdents(process, a1, a2, a3),
        nr::IOCTL => ioctl(process, a1, a2, a3),
        nr::FCNTL => fcntl(process, a1, a2, a3),
        nr::DUP => {
            let file = file(process, a1)?;
            process.files.lock().add_shared(file, 0).map_err(errno)
        }
        nr::DUP2 | nr::DUP3 => {
            let file = file(process, a1)?;
            if a1 == a2 {
                return if number == nr::DUP3 { Err(EINVAL) } else { Ok(a2) };
            }
            let old = process.files.lock().put(a2, file).map_err(|_| EBADF)?;
            drop(old);
            Ok(a2)
        }
        nr::ACCESS => access(process, AT_FDCWD, a1, a2),
        nr::FACCESSAT | nr::FACCESSAT2 => access(process, a1 as i64, a2, a3),
        nr::GETCWD => {
            let mut cwd = paths::seen(&process.cwd()).into_bytes();
            cwd.push(0);
            if (cwd.len() as u64) > a2 {
                return Err(ERANGE);
            }
            user_bytes_mut(a1, cwd.len() as u64).map_err(errno)?.copy_from_slice(&cwd);
            Ok(cwd.len() as u64)
        }
        nr::CHDIR => {
            let path = path_at(process, AT_FDCWD, a1)?;
            change_folder(process, path)
        }
        nr::FCHDIR => {
            let path = folder_of(process, a1)?;
            change_folder(process, path)
        }
        nr::MKDIR => make_dir(&link_at(process, AT_FDCWD, a1)?),
        nr::MKDIRAT => make_dir(&link_at(process, a1 as i64, a2)?),
        nr::RMDIR => remove(&link_at(process, AT_FDCWD, a1)?, true),
        nr::UNLINK => remove(&link_at(process, AT_FDCWD, a1)?, false),
        nr::UNLINKAT => remove(&link_at(process, a1 as i64, a2)?, a3 & 0x200 != 0),
        nr::RENAME => rename(&link_at(process, AT_FDCWD, a1)?, &link_at(process, AT_FDCWD, a2)?),
        nr::RENAMEAT | nr::RENAMEAT2 => rename(&link_at(process, a1 as i64, a2)?, &link_at(process, a3 as i64, a4)?),
        nr::READLINK => readlink(process, state, AT_FDCWD, a1, a2, a3),
        nr::READLINKAT => readlink(process, state, a1 as i64, a2, a3, a4),
        // FAT has no owners or permissions, and keeps no access times.
        nr::FCHMOD | nr::FCHOWN => file(process, a1).map(|_| 0),
        nr::CHMOD | nr::CHOWN => exists(&path_at(process, AT_FDCWD, a1)?),
        nr::LCHOWN => exists(&link_at(process, AT_FDCWD, a1)?),
        nr::FCHMODAT => exists(&path_at(process, a1 as i64, a2)?),
        nr::FCHOWNAT => exists(&path_at_with(process, a1 as i64, a2, a5 & AT_SYMLINK_NOFOLLOW == 0)?),
        // (A program that sets a time on a file that isn't there, `touch`
        // say, then makes it.)
        nr::UTIMENSAT if a2 == 0 => file(process, a1).map(|_| 0),
        nr::UTIMENSAT => exists(&path_at_with(process, a1 as i64, a2, a4 & AT_SYMLINK_NOFOLLOW == 0)?),
        nr::UMASK => Ok(0o022),
        nr::FSYNC | nr::FDATASYNC | nr::FADVISE64 => Ok(0),
        nr::FTRUNCATE => Err(EINVAL),
        nr::SYMLINK => symlink(process, a1, AT_FDCWD, a2),
        nr::SYMLINKAT => symlink(process, a1, a2 as i64, a3),
        // FAT has no hard links.
        nr::LINK | nr::LINKAT => Err(EPERM),

        nr::MMAP => memory::mmap(process, &state.memory, a1, a2, a3, a4, a5 as i64, a6),
        nr::MUNMAP => memory::munmap(process, &state.memory, a1, a2),
        nr::MREMAP => memory::mremap(process, &state.memory, a1, a2, a3, a4),
        nr::BRK => Ok(memory::brk(process, &state.memory, a1)),
        nr::MPROTECT => memory::mprotect(process, &state.memory, a1, a2, a3),
        nr::MADVISE => memory::madvise(process, &state.memory, a1, a2, a3),
        nr::MSYNC => Ok(0),

        // A thread's name, and settings a program makes to be safer, are
        // taken; anything else isn't there.
        nr::PRCTL => match a1 {
            // PR_SET_DUMPABLE, PR_SET_NAME, PR_SET_NO_NEW_PRIVS
            4 | 15 | 38 => Ok(0),
            // PR_GET_DUMPABLE
            3 => Ok(1),
            // PR_GET_NAME: the program's, at most 15 bytes and a NUL.
            16 => {
                let mut name = [0u8; 16];
                let count = state.name.len().min(15);
                name[..count].copy_from_slice(&state.name.as_bytes()[..count]);
                put(a2, &name).map(|()| 0)
            }
            _ => Err(EINVAL),
        },
        // No namespaces to make a program's own.
        nr::UNSHARE => Err(EPERM),
        nr::ARCH_PRCTL => match a1 {
            0x1002 => {
                scheduler::set_fs_base(a2);
                Ok(0)
            }
            0x1003 => put(a2, &scheduler::fs_base()).map(|()| 0),
            _ => Err(EINVAL),
        },
        nr::SET_TID_ADDRESS | nr::GETTID | nr::GETPID | nr::GETPGRP | nr::GETPGID | nr::GETSID | nr::SETSID => {
            Ok(scheduler::current() as u64)
        }
        nr::GETPPID => Ok(1),
        nr::GETUID | nr::GETEUID | nr::GETGID | nr::GETEGID => Ok(USER_ID),
        nr::SETUID | nr::SETGID | nr::SETPGID => Ok(0),
        nr::GETGROUPS => Ok(0),
        nr::SET_ROBUST_LIST => Ok(0),
        // Signals aren't sent yet, so there's nothing to set up.
        nr::RT_SIGACTION => {
            if a3 != 0 {
                user_bytes_mut(a3, 32).map_err(errno)?.fill(0);
            }
            Ok(0)
        }
        nr::RT_SIGPROCMASK => {
            if a3 != 0 {
                user_bytes_mut(a3, a4.min(128)).map_err(errno)?.fill(0);
            }
            Ok(0)
        }
        nr::SIGALTSTACK => Ok(0),
        nr::RT_SIGSUSPEND => Err(EINVAL),
        nr::KILL | nr::TKILL | nr::TGKILL => {
            let signal = if number == nr::TGKILL { a3 } else { a2 };
            match signal {
                0 => Ok(0),
                // Sent to itself (abort(), say): it ends, as by the signal.
                _ => end(state, 128 + signal as i64),
            }
        }
        nr::EXIT | nr::EXIT_GROUP => end(state, (a1 & 0xFF) as i64),

        nr::UNAME => uname(a1),
        nr::SYSINFO => sysinfo(a1),
        nr::GETRLIMIT => rlimit(a1, 0, a2),
        nr::PRLIMIT64 => rlimit(a2, a3, a4),
        nr::GETRUSAGE => user_bytes_mut(a2, 144).map_err(errno).map(|b| {
            b.fill(0);
            0
        }),
        nr::TIMES => {
            if a1 != 0 {
                user_bytes_mut(a1, 32).map_err(errno)?.fill(0);
            }
            Ok(interrupts::ticks() / 10)
        }
        nr::SCHED_GETAFFINITY => {
            let cores = scheduler::cores().iter().flatten().count().min(64);
            let mask: u64 = if cores == 64 { u64::MAX } else { (1 << cores) - 1 };
            let size = a2.min(8);
            if size < 8 {
                return Err(EINVAL);
            }
            put(a3, &mask)?;
            Ok(8)
        }
        nr::SCHED_YIELD => {
            scheduler::yield_now();
            Ok(0)
        }
        nr::GETRANDOM => {
            let buffer = user_bytes_mut(a1, a2.min(1 << 20)).map_err(errno)?;
            random::secure(buffer);
            Ok(buffer.len() as u64)
        }
        nr::FUTEX => futex(a1, a2, a3, a4),

        nr::TIME => {
            let now = rtc::now().seconds();
            if a1 != 0 {
                put(a1, &now)?;
            }
            Ok(now)
        }
        nr::GETTIMEOFDAY => {
            if a1 != 0 {
                let (seconds, nanos) = realtime();
                put(a1, &[seconds, nanos / 1000])?;
            }
            Ok(0)
        }
        nr::CLOCK_GETTIME => {
            let (seconds, nanos) = clock(a1)?;
            put(a2, &[seconds, nanos]).map(|()| 0)
        }
        nr::CLOCK_GETRES => {
            if a2 != 0 {
                put(a2, &[0u64, 1_000_000])?;
            }
            Ok(0)
        }
        nr::NANOSLEEP => {
            let [seconds, nanos]: [u64; 2] = get(a1)?;
            scheduler::sleep(seconds.saturating_mul(1000).saturating_add(nanos.div_ceil(1_000_000)));
            Ok(0)
        }
        nr::CLOCK_NANOSLEEP => {
            let [seconds, nanos]: [u64; 2] = get(a3)?;
            let mut ms = seconds.saturating_mul(1000).saturating_add(nanos.div_ceil(1_000_000));
            // TIMER_ABSTIME: until then, by that clock.
            if a2 & 1 != 0 {
                let (now_s, now_n) = clock(a1)?;
                ms = ms.saturating_sub(now_s * 1000 + now_n / 1_000_000);
            }
            scheduler::sleep(ms);
            Ok(0)
        }
        // Every descriptor is ready: reading the terminal then waits for a
        // line, which is what a program polling it wants.
        nr::POLL | nr::PPOLL => {
            for i in 0..a2.min(256) {
                let [fd_events, _]: [u32; 2] = get(a1 + i * 8)?;
                let events = (fd_events >> 16) as u16 & 0x5;
                let bytes = user_bytes_mut(a1 + i * 8 + 6, 2).map_err(errno)?;
                bytes.copy_from_slice(&events.to_le_bytes());
            }
            Ok(a2)
        }
        _ => {
            if !QUIET.contains(&number) {
                let mut told = state.told.lock();
                if !told.contains(&number) {
                    told.push(number);
                    drop(told);
                    console::warn(format_args!(
                        "Linux program '{}' asked for something Genesis doesn't do yet ({}, Linux's system call {number})",
                        state.name,
                        name_of(number)
                    ));
                }
            }
            Err(ENOSYS)
        }
    }
}

/// What a call Genesis doesn't have yet is, for saying so.
fn name_of(number: u64) -> &'static str {
    match number {
        22 | 293 => "pipes",
        41..=55 => "network sockets",
        56 | 435 => "threads or processes (clone)",
        57 | 58 => "starting a process (fork)",
        59 | 322 => "running another program (exec)",
        61 | 247 => "waiting for a process",
        137 | 138 => "a drive's free space (statfs)",
        _ => "a system call",
    }
}

/// The most a read or write moves at once (as Genesis's own calls).
const MAX_TRANSFER: u64 = 1 << 20;
/// Linux's "relative to the current folder" for the `*at` calls.
const AT_FDCWD: i64 = -100;
/// The `*at` calls' flag for "a link at the end is the link, not where it
/// points".
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
/// The user programs run as (FAT has no owners; this one owns everything).
const USER_ID: u64 = 1000;

/// A value from the program's memory.
fn get<T: Copy>(address: u64) -> Result<T, Errno> {
    let bytes = user_bytes(address, size_of::<T>() as u64).map_err(|_| EFAULT)?;
    Ok(unsafe { bytes.as_ptr().cast::<T>().read_unaligned() })
}

/// Puts a value into the program's memory.
fn put<T: Copy>(address: u64, value: &T) -> Result<(), Errno> {
    let bytes = user_bytes_mut(address, size_of::<T>() as u64).map_err(|_| EFAULT)?;
    let from = unsafe { core::slice::from_raw_parts((value as *const T).cast::<u8>(), size_of::<T>()) };
    bytes.copy_from_slice(from);
    Ok(())
}

/// A NUL-terminated string from the program's memory (a path), checked a
/// page at a time.
fn read_cstr(address: u64) -> Result<String, Errno> {
    const MOST: u64 = 4096;
    let mut bytes = Vec::new();
    let mut at = address;
    while (bytes.len() as u64) < MOST {
        let page_left = ram::PAGE_SIZE - at % ram::PAGE_SIZE;
        check_user_memory(at, page_left, false).map_err(|_| EFAULT)?;
        let chunk = unsafe { core::slice::from_raw_parts(at as *const u8, page_left as usize) };
        match chunk.iter().position(|&b| b == 0) {
            Some(end) => {
                bytes.extend_from_slice(&chunk[..end]);
                return String::from_utf8(bytes).map_err(|_| EINVAL);
            }
            None => bytes.extend_from_slice(chunk),
        }
        at += page_left;
    }
    Err(ENAMETOOLONG)
}

fn file(process: &Process, descriptor: u64) -> Result<Shared, Errno> {
    process.files.lock().get(descriptor).map_err(|_| EBADF)
}

/// Where what a `*at` call names is on Genesis's drives (see `paths`):
/// `address`'s string, relative to the folder `folder` is open on (or the
/// current one), links followed.
fn path_at(process: &Process, folder: i64, address: u64) -> Result<String, Errno> {
    path_at_with(process, folder, address, true)
}

/// The same, a link at the end not followed: for calls about the link
/// itself (`lstat`, `unlink`, `rename` ...).
fn link_at(process: &Process, folder: i64, address: u64) -> Result<String, Errno> {
    path_at_with(process, folder, address, false)
}

fn path_at_with(process: &Process, folder: i64, address: u64, follow: bool) -> Result<String, Errno> {
    let path = read_cstr(address)?;
    if path.is_empty() {
        return Err(ENOENT);
    }
    // (The current folder, and those descriptors are open on, are kept as
    // places on Genesis's drives, which are paths a Linux program can use.)
    let from = if path.starts_with('/') || folder == AT_FDCWD { process.cwd() } else { folder_of(process, folder as u64)? };
    let place = paths::resolve(&fs::absolute(&from, &path), follow)?;
    // As for Genesis's programs: Genesis's own folder on a data drive (the
    // account, the keys) is out of reach.
    if fs::is_private(&place) {
        return Err(EACCES);
    }
    Ok(place)
}

/// Files Genesis makes up (/dev's, /proc's), which aren't on any drive.
const PROC_FILES: [&str; 5] = ["/proc/meminfo", "/proc/uptime", "/proc/version", "/proc/loadavg", "/proc/cpuinfo"];

fn is_special(path: &str) -> bool {
    matches!(path, "/dev/null" | "/dev/tty" | "/proc/self/exe") || PROC_FILES.contains(&path)
}

/// The folder the descriptor is open on.
fn folder_of(process: &Process, descriptor: u64) -> Result<String, Errno> {
    match &*file(process, descriptor)?.lock() {
        OpenFile::Folder { path, .. } => Ok(path.clone()),
        _ => Err(ENOTDIR),
    }
}

fn change_folder(process: &Process, path: String) -> Result<u64, Errno> {
    if !fs::exists(&path) {
        return Err(ENOENT);
    }
    if !fs::is_dir(&path) {
        return Err(ENOTDIR);
    }
    process.set_cwd(path);
    Ok(0)
}

// Reading the terminal.

const CTRL_C: u8 = 3;
const CTRL_D: u8 = 4;

fn read(process: &Process, state: &State, descriptor: u64, address: u64, len: u64) -> Result<u64, Errno> {
    let buffer = user_bytes_mut(address, len.min(MAX_TRANSFER)).map_err(errno)?;
    let file = file(process, descriptor)?;
    if matches!(*file.lock(), OpenFile::Keyboard) {
        return Ok(read_terminal(state, buffer) as u64);
    }
    file.lock().read(buffer).map(|n| n as u64).map_err(errno)
}

/// Reads typed text a line at a time, as a terminal does: shown as it's
/// typed, Backspace taking back a character, Enter ending the line
/// (handed over with its "\n"), Ctrl+D ending the input and Ctrl+C the
/// program.
fn read_terminal(state: &State, buffer: &mut [u8]) -> usize {
    if state.typed.lock().is_empty() {
        let mut line = Vec::new();
        loop {
            console::show_cursor(true);
            let key = keyboard::read_key();
            console::show_cursor(false);
            match key {
                b'\n' => {
                    crate::println!();
                    line.push(b'\n');
                    break;
                }
                keyboard::BACKSPACE => {
                    if line.pop().is_some() {
                        console::backspace();
                    }
                }
                CTRL_D if line.is_empty() => return 0,
                CTRL_D => break,
                CTRL_C => {
                    crate::println!("^C");
                    *state.ending.lock() = Some(130);
                    return 0;
                }
                // An ended program stops waiting.
                0 => return 0,
                b' '..=b'~' | b'\t' => {
                    line.push(key);
                    crate::print!("{}", key as char);
                }
                _ => {}
            }
        }
        state.typed.lock().extend(line);
    }
    let mut typed = state.typed.lock();
    let count = buffer.len().min(typed.len());
    for (slot, byte) in buffer.iter_mut().zip(typed.drain(..count)) {
        *slot = byte;
    }
    count
}

// Files and folders.

const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o200000;
const O_NOFOLLOW: u64 = 0o400000;

/// Opens a file or folder. Genesis's files are read, or written from the
/// start or the end, so one opened for reading and writing (O_RDWR) is
/// opened to write.
fn open(process: &Process, folder: i64, address: u64, flags: u64) -> Result<u64, Errno> {
    // A link at the end is followed, unless the program says not to, or
    // asks for a new file (O_EXCL), which it then isn't.
    let exclusive = flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL;
    let follow = flags & O_NOFOLLOW == 0 && !exclusive;
    let path = path_at_with(process, folder, address, follow)?;
    if !follow && let Ok(entry) = fs::stat(&path) && fs::link_target(&path, &entry).is_some() {
        return Err(if exclusive { EEXIST } else { ELOOP });
    }
    let writing = flags & (O_WRONLY | O_RDWR) != 0;
    let opened = match path.as_str() {
        "/dev/null" => OpenFile::Nothing,
        _ if proc_file(&path).is_some() => {
            if writing {
                return Err(EACCES);
            }
            OpenFile::Piped { data: proc_file(&path).unwrap_or_default().into_bytes(), position: 0 }
        }
        "/dev/tty" if writing => OpenFile::Screen,
        "/dev/tty" => OpenFile::Keyboard,
        _ if fs::is_dir(&path) => {
            if writing {
                return Err(EISDIR);
            }
            let mut entries = vec![dot(".", &path), dot("..", &path)];
            // (Genesis's own folder on a data drive is out of reach, so it
            // isn't listed either.)
            entries.extend(fs::list(&path).map_err(errno)?.iter().filter(|e| !fs::is_private(&fs::absolute(&path, &e.name))).map(fs::Listed::from));
            // At the top, Genesis's drives and the Linux folder's folders.
            if path == "/"
                && let Ok(linux) = fs::list(paths::LINUX_FOLDER)
            {
                entries.extend(linux.iter().filter(|e| !fs::is_drive(&e.name)).map(fs::Listed::from));
            }
            OpenFile::Folder { path, entries, next: 0 }
        }
        _ if flags & O_DIRECTORY != 0 => return Err(if fs::exists(&path) { ENOTDIR } else { ENOENT }),
        _ => {
            let exists = fs::exists(&path);
            if exists && flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL {
                return Err(EEXIST);
            }
            if !exists && flags & O_CREAT == 0 {
                return Err(ENOENT);
            }
            if !writing {
                if !exists {
                    fs::write(&path, &[]).map_err(errno)?;
                }
                OpenFile::open(&path, files::READ).map_err(errno)?
            } else {
                // (O_TRUNC, or a new file: written from the start.)
                let _ = O_TRUNC;
                let mode = if flags & O_APPEND != 0 { files::APPEND } else { files::WRITE };
                OpenFile::open(&path, mode).map_err(errno)?
            }
        }
    };
    process.files.lock().add(opened).map_err(errno)
}

/// What Linux's /proc tells about the computer, for the few files simple
/// programs read (`free`, `uptime`).
fn proc_file(path: &str) -> Option<String> {
    let stats = ram::stats();
    let ms = interrupts::ticks() * 1000 / interrupts::TIMER_HZ;
    Some(match path {
        "/proc/meminfo" => format!(
            "MemTotal:       {} kB\nMemFree:        {} kB\nMemAvailable:   {} kB\nBuffers:               0 kB\nCached:                0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n",
            stats.total / 1024,
            stats.free / 1024,
            stats.free / 1024
        ),
        "/proc/uptime" => format!("{}.{:02} 0.00\n", ms / 1000, ms % 1000 / 10),
        "/proc/version" => format!("Linux version 6.6.0-genesis (Genesis OS {})\n", crate::OS_VERSION.trim_start_matches('v')),
        "/proc/loadavg" => String::from("0.00 0.00 0.00 1/1 1\n"),
        "/proc/cpuinfo" => {
            let cores = scheduler::cores().iter().flatten().count();
            (0..cores).map(|i| format!("processor\t: {i}\nvendor_id\t: GenuineIntel\nmodel name\t: x86-64\n\n")).collect()
        }
        _ => return None,
    })
}

/// "." or ".." in a folder's listing.
fn dot(name: &str, _folder: &str) -> fs::Listed {
    fs::Listed { name: String::from(name), is_dir: true, size: 0, modified: (0, 0), marked: false }
}

/// 0 if there's a file or folder at `path`.
fn exists(path: &str) -> Result<u64, Errno> {
    if fs::exists(path) || matches!(path, "/dev/null" | "/dev/tty") || proc_file(path).is_some() { Ok(0) } else { Err(ENOENT) }
}

fn make_dir(path: &str) -> Result<u64, Errno> {
    if fs::exists(path) || is_special(path) {
        return Err(EEXIST);
    }
    fs::make_dir(path).map(|()| 0).map_err(errno)
}

/// Deletes a file (as Linux does, one still open goes once it's closed)
/// or an empty folder.
fn remove(path: &str, folder: bool) -> Result<u64, Errno> {
    if !fs::exists(path) {
        return Err(ENOENT);
    }
    match (folder, fs::is_dir(path)) {
        (true, false) => Err(ENOTDIR),
        (false, true) => Err(EISDIR),
        (false, false) => fs::remove_when_closed(path).map(|()| 0).map_err(errno),
        (true, true) => fs::remove(path).map(|()| 0).map_err(errno),
    }
}

/// Renames or moves, replacing a file already at `to` (as Linux does).
fn rename(from: &str, to: &str) -> Result<u64, Errno> {
    if !fs::exists(from) {
        return Err(ENOENT);
    }
    if from.eq_ignore_ascii_case(to) {
        return Ok(0);
    }
    if fs::exists(to) {
        if fs::is_dir(to) {
            return Err(if fs::is_dir(from) { ENOTEMPTY } else { EISDIR });
        }
        fs::remove(to).map_err(errno)?;
    }
    fs::move_to(from, to).map(|()| 0).map_err(errno)
}

fn access(process: &Process, folder: i64, address: u64, mode: u64) -> Result<u64, Errno> {
    let path = path_at(process, folder, address)?;
    if matches!(path.as_str(), "/dev/null" | "/dev/tty") || proc_file(&path).is_some() {
        return Ok(0);
    }
    if !fs::exists(&path) {
        return Err(ENOENT);
    }
    // W_OK on a read-only drive.
    if mode & 2 != 0 && !fs::writable(&fs::absolute(&path, "..")) {
        return Err(EROFS);
    }
    Ok(0)
}

fn readlink(process: &Process, state: &State, folder: i64, address: u64, buffer: u64, size: u64) -> Result<u64, Errno> {
    let path = link_at(process, folder, address)?;
    let target = match path.as_str() {
        "/proc/self/exe" => state.name.clone(),
        _ => {
            let entry = fs::stat(&path).map_err(errno)?;
            fs::link_target(&path, &entry).ok_or(EINVAL)?
        }
    };
    let count = (target.len() as u64).min(size);
    user_bytes_mut(buffer, count).map_err(errno)?.copy_from_slice(&target.as_bytes()[..count as usize]);
    Ok(count)
}

/// Makes a symbolic link to `target` (any text: it's only looked at when
/// it's followed).
fn symlink(process: &Process, target: u64, folder: i64, address: u64) -> Result<u64, Errno> {
    let target = read_cstr(target)?;
    if target.is_empty() {
        return Err(ENOENT);
    }
    let path = link_at(process, folder, address)?;
    if fs::exists(&path) || is_special(&path) {
        return Err(EEXIST);
    }
    fs::make_link(&path, &target).map(|()| 0).map_err(errno)
}

fn lseek(process: &Process, descriptor: u64, offset: i64, whence: u64) -> Result<u64, Errno> {
    let file = file(process, descriptor)?;
    let mut file = file.lock();
    match &mut *file {
        OpenFile::Folder { next, .. } if offset == 0 && whence == 0 => {
            *next = 0;
            Ok(0)
        }
        OpenFile::Reading { .. } | OpenFile::Piped { .. } | OpenFile::Nothing => {
            let base = match whence {
                0 => 0,
                1 => file.position().map_err(errno)? as i64,
                2 => file.size().unwrap_or(0) as i64,
                _ => return Err(EINVAL),
            };
            let to = base.checked_add(offset).filter(|&to| to >= 0).ok_or(EINVAL)? as u64;
            if !matches!(*file, OpenFile::Nothing) {
                file.seek(to).map_err(errno)?;
            }
            Ok(to)
        }
        // A file being written is where it ends.
        OpenFile::Writing(_) if offset == 0 && whence != 0 => file.position().map_err(errno),
        _ => Err(ESPIPE),
    }
}

/// Copies from one open file to another (`cp` does this), through the
/// kernel: from `offset`'s position if it's given (updating it, not the
/// file's), else from the file's.
fn sendfile(process: &Process, to: u64, from: u64, offset: u64, count: u64) -> Result<u64, Errno> {
    let (source, target) = (file(process, from)?, file(process, to)?);
    let mut at = if offset != 0 { get::<u64>(offset)? } else { source.lock().position().map_err(|_| EINVAL)? };
    let mut piece = vec![0u8; count.min(MAX_TRANSFER) as usize];
    let mut done = 0;
    while done < count {
        let want = (count - done).min(piece.len() as u64) as usize;
        let got = match &mut *source.lock() {
            OpenFile::Reading { file, .. } => file.read_at(at, &mut piece[..want]).map_err(errno)?,
            _ => return Err(EINVAL),
        };
        if got == 0 {
            break;
        }
        target.lock().write(&piece[..got]).map_err(errno)?;
        at += got as u64;
        done += got as u64;
    }
    if offset != 0 {
        put(offset, &at)?;
    } else {
        source.lock().seek(at).map_err(errno)?;
    }
    Ok(done)
}

/// Lists a folder into the program's buffer as Linux's `linux_dirent64`s.
fn getdents(process: &Process, descriptor: u64, address: u64, size: u64) -> Result<u64, Errno> {
    let buffer = user_bytes_mut(address, size.min(1 << 20)).map_err(errno)?;
    let file = file(process, descriptor)?;
    let mut file = file.lock();
    let OpenFile::Folder { path, entries, next } = &mut *file else {
        return Err(ENOTDIR);
    };
    let mut used = 0;
    while let Some(entry) = entries.get(*next) {
        let length = (19 + entry.name.len() + 1).next_multiple_of(8);
        if used + length > buffer.len() {
            if used == 0 {
                return Err(EINVAL);
            }
            break;
        }
        let record = &mut buffer[used..used + length];
        record.fill(0);
        record[0..8].copy_from_slice(&inode(&fs::absolute(path, &entry.name)).to_le_bytes());
        record[8..16].copy_from_slice(&(*next as u64 + 1).to_le_bytes());
        record[16..18].copy_from_slice(&(length as u16).to_le_bytes());
        // DT_DIR, DT_REG; a file marked as a link may be one (DT_UNKNOWN:
        // the program asks lstat).
        record[18] = if entry.is_dir { 4 } else if entry.marked { 0 } else { 8 };
        record[19..19 + entry.name.len()].copy_from_slice(entry.name.as_bytes());
        used += length;
        *next += 1;
    }
    Ok(used as u64)
}

/// A number that stands for a file (FAT has none): from its path, without
/// regard to case, as FAT's names are.
fn inode(path: &str) -> u64 {
    path.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, b| (hash ^ b.to_ascii_lowercase() as u64).wrapping_mul(0x100_0000_01b3)).max(2)
}

/// Seconds since 1970 for FAT's date and time.
fn fat_seconds((date, time): (u16, u16)) -> u64 {
    if date == 0 {
        return 0;
    }
    let (year, month, day) = (1980 + (date >> 9) as i64, ((date >> 5) & 0xF) as i64, (date & 0x1F) as i64);
    // Days since 1970 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = (time >> 11) as i64 * 3600 + ((time >> 5) & 0x3F) as i64 * 60 + (time & 0x1F) as i64 * 2;
    (days * 86_400 + seconds).max(0) as u64
}

/// Linux's `struct stat` for a file or folder.
fn stat_record(mode: u32, size: u64, modified: u64, inode: u64, device: u64) -> [u8; 144] {
    let mut record = [0u8; 144];
    let mut put = |at: usize, bytes: &[u8]| record[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &1u64.to_le_bytes()); // st_dev
    put(8, &inode.to_le_bytes());
    put(16, &(if mode & 0o170000 == 0o040000 { 2u64 } else { 1 }).to_le_bytes());
    put(24, &mode.to_le_bytes());
    put(28, &(USER_ID as u32).to_le_bytes());
    put(32, &(USER_ID as u32).to_le_bytes());
    put(40, &device.to_le_bytes()); // st_rdev
    put(48, &size.to_le_bytes());
    put(56, &4096u64.to_le_bytes());
    put(64, &size.div_ceil(512).to_le_bytes());
    for at in [72, 88, 104] {
        put(at, &modified.to_le_bytes());
    }
    record
}

/// A file's mode: folders and files, readable by all and changeable by
/// their owner on a drive Genesis writes to; files without a "." in their
/// name (as Linux's programs are named) runnable too.
fn mode_for(path: &str, is_dir: bool) -> u32 {
    let writable = fs::writable(&fs::absolute(path, ".."));
    let name = path.rsplit('/').next().unwrap_or("");
    let base = match (is_dir, name.contains('.')) {
        (true, _) => 0o040755,
        (false, false) => 0o100755,
        (false, true) => 0o100644,
    };
    if writable { base } else { base & !0o222 }
}

fn stat_path(process: &Process, folder: i64, address: u64, buffer: u64, follow: bool) -> Result<u64, Errno> {
    let path = path_at_with(process, folder, address, follow)?;
    let record = match path.as_str() {
        "/dev/null" => stat_record(0o020666, 0, 0, 3, 0x103),
        _ if proc_file(&path).is_some() => stat_record(0o100444, 0, 0, inode(&path), 0),
        "/dev/tty" => stat_record(0o020620, 0, 0, 4, 0x500),
        _ => {
            let entry = fs::stat(&path).map_err(errno)?;
            match (!follow).then(|| fs::link_target(&path, &entry)).flatten() {
                Some(target) => stat_record(0o120777, target.len() as u64, fat_seconds(entry.modified), inode(&path), 0),
                None => stat_record(mode_for(&path, entry.is_dir), entry.size, fat_seconds(entry.modified), inode(&path), 0),
            }
        }
    };
    put(buffer, &record).map(|()| 0)
}

fn fstat(process: &Process, descriptor: u64, buffer: u64) -> Result<u64, Errno> {
    let file = file(process, descriptor)?;
    let record = match &*file.lock() {
        OpenFile::Keyboard | OpenFile::Screen => stat_record(0o020620, 0, 0, 4, 0x8800),
        OpenFile::Nothing => stat_record(0o020666, 0, 0, 3, 0x103),
        OpenFile::Piped { data, .. } => stat_record(0o010600, data.len() as u64, 0, 5, 0),
        OpenFile::Caught(_) => stat_record(0o010600, 0, 0, 6, 0),
        // (The same file has the same number, as a loader checks it hasn't
        // loaded a library already.)
        OpenFile::Reading { file, path, .. } => stat_record(mode_for(path, false), file.size(), 0, inode(path), 0),
        OpenFile::Writing(file) => stat_record(0o100644, file.size(), 0, 7 + descriptor, 0),
        OpenFile::Folder { path, .. } => stat_record(0o040755, 0, 0, inode(path), 0),
        OpenFile::Closed => return Err(EBADF),
    };
    put(buffer, &record).map(|()| 0)
}

/// The terminal's settings and size (a program asks whether its output is
/// a terminal this way).
fn ioctl(process: &Process, descriptor: u64, request: u64, argument: u64) -> Result<u64, Errno> {
    const TCGETS: u64 = 0x5401;
    const TIOCGPGRP: u64 = 0x540F;
    const TIOCGWINSZ: u64 = 0x5413;
    const FIONREAD: u64 = 0x541B;
    let is_terminal = matches!(*file(process, descriptor)?.lock(), OpenFile::Keyboard | OpenFile::Screen);
    if !is_terminal {
        return Err(ENOTTY);
    }
    match request {
        TCGETS => {
            // A terminal in its usual mode: lines at a time, shown as typed.
            let mut termios = [0u8; 36];
            termios[0..4].copy_from_slice(&(0o400u32 | 0o2000).to_le_bytes()); // ICRNL, IXON
            termios[4..8].copy_from_slice(&(1u32 | 4).to_le_bytes()); // OPOST, ONLCR
            termios[8..12].copy_from_slice(&(0o17u32 | 0o60 | 0o200).to_le_bytes()); // B38400, CS8, CREAD
            termios[12..16].copy_from_slice(&(1u32 | 2 | 0o10 | 0o20 | 0o40 | 0o1000 | 0o4000 | 0o100000).to_le_bytes());
            // Ctrl+C, Ctrl+\, Backspace, Ctrl+U, Ctrl+D, time, min.
            termios[17..24].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1]);
            put(argument, &termios).map(|()| 0)
        }
        // Setting it is taken, though lines stay lines.
        0x5402..=0x5404 => Ok(0),
        TIOCGWINSZ => {
            let size = [console::visible_rows() as u16, console::columns() as u16, 0, 0];
            put(argument, &size).map(|()| 0)
        }
        TIOCGPGRP => put(argument, &(scheduler::current() as u32)).map(|()| 0),
        FIONREAD => put(argument, &0u32).map(|()| 0),
        _ => Ok(0),
    }
}

fn fcntl(process: &Process, descriptor: u64, command: u64, argument: u64) -> Result<u64, Errno> {
    let file = file(process, descriptor)?;
    match command {
        // F_DUPFD, F_DUPFD_CLOEXEC
        0 | 1030 => process.files.lock().add_shared(file, argument as usize).map_err(errno),
        // F_GETFL: how it was opened.
        3 => Ok(match &*file.lock() {
            OpenFile::Writing(_) | OpenFile::Screen | OpenFile::Caught(_) => O_WRONLY,
            OpenFile::Nothing => O_RDWR,
            _ => 0,
        }),
        // F_GETFD, F_SETFD, F_SETFL, and locks (no one else is writing).
        1 | 2 | 4 | 5 | 6 | 7 => Ok(0),
        _ => Err(EINVAL),
    }
}

// Time, and the rest.

/// The time now by the PC's clock, as seconds and nanoseconds since 1970.
fn realtime() -> (u64, u64) {
    let ms = interrupts::ticks() * 1000 / interrupts::TIMER_HZ;
    (rtc::now().seconds(), (ms % 1000) * 1_000_000)
}

fn clock(which: u64) -> Result<(u64, u64), Errno> {
    match which {
        // CLOCK_REALTIME, and its coarse kind.
        0 | 5 => Ok(realtime()),
        // Monotonic, raw, coarse, boot time; and processor time (not kept
        // per program yet: time since starting does).
        1..=4 | 6 | 7 => {
            let ms = interrupts::ticks() * 1000 / interrupts::TIMER_HZ;
            Ok((ms / 1000, (ms % 1000) * 1_000_000))
        }
        _ => Err(EINVAL),
    }
}

fn futex(address: u64, operation: u64, value: u64, timeout: u64) -> Result<u64, Errno> {
    match operation & 0x7F {
        // FUTEX_WAIT, FUTEX_WAIT_BITSET
        0 | 9 => {
            let ms = if timeout == 0 {
                None
            } else {
                let [seconds, nanos]: [u64; 2] = get(timeout)?;
                let mut ms = seconds.saturating_mul(1000).saturating_add(nanos.div_ceil(1_000_000));
                // WAIT_BITSET's time is when, not how long.
                if operation & 0x7F == 9 {
                    let (now_s, now_n) = clock(if operation & 256 != 0 { 0 } else { 1 })?;
                    ms = ms.saturating_sub(now_s * 1000 + now_n / 1_000_000);
                }
                Some(ms)
            };
            match scheduler::futex_wait(address, value as u32, ms).map_err(errno)? {
                scheduler::FutexWait::Woken => Ok(0),
                scheduler::FutexWait::Changed => Err(EAGAIN),
                scheduler::FutexWait::TimedOut => Err(ETIMEDOUT),
            }
        }
        // FUTEX_WAKE, FUTEX_WAKE_BITSET
        1 | 10 => Ok(scheduler::futex_wake(address, value)),
        _ => Err(ENOSYS),
    }
}

fn uname(address: u64) -> Result<u64, Errno> {
    let mut record = [0u8; 65 * 6];
    let version = format!("Genesis OS {}", crate::OS_VERSION.trim_start_matches('v'));
    for (i, field) in ["Linux", "genesis", "6.6.0-genesis", version.as_str(), "x86_64", "(none)"].iter().enumerate() {
        let bytes = field.as_bytes();
        let count = bytes.len().min(64);
        record[i * 65..i * 65 + count].copy_from_slice(&bytes[..count]);
    }
    put(address, &record).map(|()| 0)
}

fn sysinfo(address: u64) -> Result<u64, Errno> {
    let stats = ram::stats();
    let mut record = [0u8; 112];
    record[0..8].copy_from_slice(&(interrupts::ticks() / interrupts::TIMER_HZ).to_le_bytes());
    record[32..40].copy_from_slice(&stats.total.to_le_bytes());
    record[40..48].copy_from_slice(&stats.free.to_le_bytes());
    record[80..82].copy_from_slice(&1u16.to_le_bytes()); // procs
    record[104..108].copy_from_slice(&1u32.to_le_bytes()); // mem_unit
    put(address, &record).map(|()| 0)
}

/// Linux's limits: what Genesis allows a program, roughly.
fn rlimit(resource: u64, _new: u64, old: u64) -> Result<u64, Errno> {
    if old == 0 {
        return Ok(0);
    }
    let limit = match resource {
        3 => process::LINUX_STACK, // RLIMIT_STACK
        4 => 0,                   // RLIMIT_CORE
        7 => 16,                  // RLIMIT_NOFILE
        _ => u64::MAX,
    };
    put(old, &[limit, limit]).map(|()| 0)
}

// Starting.

/// What a Linux program finds on its stack when it starts, as Linux leaves
/// it (the System V ABI): the number of arguments, pointers to them and to
/// the environment's variables, then the auxiliary vector (where its
/// program headers are, the page size, its entry point, 16 random bytes
/// and so on), above them the strings themselves. `loader`: where the
/// program's loader is, if it has one. Returns the stack's top part, to go
/// just below `top`, and the stack pointer to start with.
pub fn initial_stack(elf: &Elf, bias: u64, entry: u64, loader: u64, name: &str, args: &str, top: u64) -> Result<(Vec<u8>, u64), &'static str> {
    let mut argv = vec![String::from(name)];
    argv.extend(split_arguments(args));
    let environment = [
        "HOME=/data",
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/data/bin:/data",
        "TERM=dumb",
        "USER=genesis",
        "LANG=C.UTF-8",
        "SHELL=/bin/sh",
    ];

    // The strings, from the top down: what the pointers point at.
    let mut strings: Vec<u8> = Vec::new();
    let mut offsets = Vec::new();
    for text in argv.iter().map(String::as_str).chain(environment.iter().copied()).chain(["x86_64"]) {
        offsets.push(strings.len());
        strings.extend_from_slice(text.as_bytes());
        strings.push(0);
    }
    let random_at = strings.len();
    let mut random_bytes = [0u8; 16];
    random::secure(&mut random_bytes);
    strings.extend_from_slice(&random_bytes);
    let strings_start = (top - strings.len() as u64) & !0xF;
    let address = |i: usize| strings_start + offsets[i] as u64;

    let (phdr, phnum) = elf.program_headers_in_memory().ok_or("the program's headers aren't in its memory")?;
    let (_, _, _, features) = cpu::cpuid(1);
    let platform = argv.len() + environment.len();
    let auxv: [(u64, u64); 19] = [
        (3, bias + phdr),            // AT_PHDR
        (4, 56),                     // AT_PHENT
        (5, phnum as u64),           // AT_PHNUM
        (6, ram::PAGE_SIZE),      // AT_PAGESZ
        (7, loader),                 // AT_BASE
        (8, 0),                      // AT_FLAGS
        (9, entry),                  // AT_ENTRY
        (11, USER_ID),               // AT_UID
        (12, USER_ID),               // AT_EUID
        (13, USER_ID),               // AT_GID
        (14, USER_ID),               // AT_EGID
        (15, address(platform)),     // AT_PLATFORM
        (16, features as u64),       // AT_HWCAP
        (17, 100),                   // AT_CLKTCK
        (23, 0),                     // AT_SECURE
        (25, strings_start + random_at as u64), // AT_RANDOM
        (26, 0),                     // AT_HWCAP2
        (31, address(0)),            // AT_EXECFN
        (0, 0),                      // AT_NULL
    ];
    let mut words: Vec<u64> = vec![argv.len() as u64];
    words.extend((0..argv.len()).map(address));
    words.push(0);
    words.extend((argv.len()..argv.len() + environment.len()).map(address));
    words.push(0);
    for (kind, value) in auxv {
        words.extend([kind, value]);
    }
    let stack = (strings_start - words.len() as u64 * 8) & !0xF;
    if top - stack > process::STACK_SIZE / 2 {
        return Err("the program's arguments are too long");
    }
    let mut image = vec![0u8; (top - stack) as usize];
    for (i, word) in words.iter().enumerate() {
        image[i * 8..i * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    let at = (strings_start - stack) as usize;
    image[at..at + strings.len()].copy_from_slice(&strings);
    Ok((image, stack))
}

/// Splits a command line's arguments at spaces, keeping what's in quotes
/// ("like this" or 'this') together.
fn split_arguments(line: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (Some(q), _) if c == q => quote = None,
            (None, ' ' | '\t') => {
                if started {
                    arguments.push(core::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
}
