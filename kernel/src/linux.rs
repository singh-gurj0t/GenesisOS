//! Linux programs on Genesis. A program file without Genesis's note (see
//! user/src/lib.rs) is a Linux program: it's started as Linux starts one
//! (its arguments, environment and what it's told about itself on its
//! stack), and its system calls are Linux's, which this module answers
//! with Genesis's own files, memory, time and threads. Nothing of Linux
//! is in Genesis: only the numbers and structures programs expect.
//!
//! Programs built as one file or using shared libraries (their loader,
//! Linux's "interpreter", is loaded with them and loads the libraries):
//! files, folders and symbolic links (see `paths`: a Linux system's own
//! files are in /data/linux), memory (see `memory`), processes that copy
//! themselves and run other programs, and wait for them (`fork`, `execve`,
//! `wait4`: see `processes`), signals (`signals`), pipes between them
//! (`pipes`), network sockets (`sockets`), the terminal (`terminal`), time,
//! futexes and thread-local storage, and threads that share a program's
//! memory (`threads`). A call Genesis doesn't have answers ENOSYS, and the
//! terminal says so once per call.

mod drm;
mod events;
mod inotify;
mod locks;
mod memfd;
mod memory;
mod oom;
mod paths;
mod peer;
mod pipes;
pub(crate) mod processes;
mod pty;
mod procfs;
mod signals;
mod sockets;
mod sound;
mod terminal;
mod threads;
mod tls;
pub mod unix;
mod xattr;

pub use drm::{Client as RenderClient, calls as gpu_calls, show as show_gpu};
pub use events::{Counter, Epoll, Timer};
pub use pty::{Master as PtyMaster, Slave as PtySlave};
pub use locks::opening_closed as unlock_opening;
pub use memfd::{Refused, SharedMemory};
pub use memory::{Filled, InitialArea, PROT_READ, PROT_WRITE, Pages, prot_of_segment};
pub use paths::{find_program, program_at, seen};
pub use pipes::{PipeReader, PipeWriter};
pub use sockets::Socket;
pub use sound::Pcm as SoundPcm;

/// A Linux thread about to start: its number, its process's place in the
/// table, the signals it blocks, and the word to clear when it ends.
pub struct NewThread {
    pub tid: u32,
    pub slot: usize,
    pub blocked: u64,
    pub clear_tid: u64,
}

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use alloc::format;
use alloc::sync::Arc;

use common::elf::Elf;

use crate::files::{self, OpenFile, Shared};
use crate::process::{self, Process};
use crate::scheduler::ThreadId;
use crate::sync::Mutex;
use crate::syscall::{Registers, check_user_memory};
use crate::memory as ram;
use crate::time::{self, MILLISECOND, SECOND};
use crate::{console, cpu, fs, interrupts, random, rtc, scheduler, usercopy};

use signals::Outcome;

/// A Linux program's state, besides what every program has.
pub struct State {
    /// Its name (from the file it runs, at most 15 bytes, as Linux keeps it).
    name: String,
    /// Its file, as Linux programs see it (/proc/self/exe).
    exe: String,
    /// Its place in the table of processes (see `processes`), which it
    /// keeps when it runs another program.
    slot: usize,
    /// Its memory's areas, and its break.
    memory: Mutex<memory::Areas>,
    /// Calls it made that Genesis doesn't have, said once each.
    told: Mutex<Vec<u64>>,
    /// The program is ending, as this wait status says (its code, or the
    /// signal that ends it): it ends once the call that says so has let go
    /// of the process (ending in the middle of the call would keep the
    /// process, and all it has, for good).
    ending: Mutex<Option<u32>>,
    /// What it does with each signal.
    signals: Mutex<signals::Handlers>,
    /// The program it's to run instead (`execve`), loaded: it does once the
    /// call has let go of this one.
    exec: Mutex<Option<process::Exec>>,
    /// Its first thread has ended (`exit`, others still running): the
    /// process ends when the last of them does.
    first_gone: core::sync::atomic::AtomicBool,
    /// How many threads it has: counted as each is made (before it runs)
    /// and as it ends.
    threads: core::sync::atomic::AtomicUsize,
    /// The processor time it was last told it has had (see `times_of`).
    times_told: Mutex<processes::Times>,
}

impl State {
    /// The state of the program `name` (running the file at `exe`), at
    /// `slot` in the table of processes, starting with the areas of memory
    /// in `areas` (see `memory::Areas::new`) and what to do with signals.
    fn new(name: &str, exe: &str, slot: usize, areas: memory::Areas, signals: signals::Handlers) -> State {
        State {
            name: name.chars().take(15).collect(),
            exe: String::from(exe),
            slot,
            memory: Mutex::new(areas),
            told: Mutex::new(Vec::new()),
            ending: Mutex::new(None),
            signals: Mutex::new(signals),
            exec: Mutex::new(None),
            first_gone: core::sync::atomic::AtomicBool::new(false),
            threads: core::sync::atomic::AtomicUsize::new(1),
            times_told: Mutex::new(processes::Times::NONE),
        }
    }

    /// How many threads the program has.
    fn thread_count(&self) -> usize {
        self.threads.load(core::sync::atomic::Ordering::SeqCst)
    }

    /// The state of a program Genesis's terminal (or a pipe of its) starts:
    /// a process of its own, in a process group and session of its own,
    /// which has the terminal if `terminal`.
    pub fn first(name: &str, exe: &str, areas: &[InitialArea], terminal: bool) -> Result<State, &'static str> {
        let (slot, pid) = processes::add(None).ok_or("too many Linux programs are running")?;
        if terminal {
            terminal::give(pid, pid);
        }
        Ok(State::new(name, exe, slot, memory::Areas::new(areas), signals::Handlers::new()))
    }

    /// Its place in the table of processes.
    pub fn slot(&self) -> usize {
        self.slot
    }

    /// The state of the copy `fork` makes, at `slot`: the same memory's
    /// areas, the same handlers.
    fn fork(&self, slot: usize) -> State {
        State::new(&self.name, &self.exe, slot, self.memory.lock().clone(), self.signals.lock().clone())
    }
}

/// A program Genesis started (`State::first`) has its thread (or, without
/// one, never ran: it's forgotten, and the terminal is the shell's again).
pub fn started(slot: usize, thread: Option<ThreadId>) {
    let pid = processes::entry(slot).pid;
    match thread {
        Some(thread) => {
            processes::set_thread(slot, pid, thread);
            threads::register(thread, pid, slot, 0, 0);
        }
        None => {
            processes::forget(slot);
            terminal_back();
        }
    }
}

/// The terminal is Genesis's shell's again: a program it ran has ended.
pub fn terminal_back() {
    terminal::back();
}

/// The terminal's size changed.
pub fn terminal_resized() {
    terminal::resized();
}

/// A key just pressed (in the keyboard's interrupt): whether it's one that
/// sends a signal to the program with the terminal, which it now has.
pub fn terminal_signal_key(key: u8) -> bool {
    terminal::signal_key(key)
}

/// A Linux thread is about to start, as the scheduler's thread `id`. It's
/// noted before it runs, not by itself as it starts: once `clone` has said
/// its number, signals to it must find it.
pub fn thread_starts(id: ThreadId, thread: &NewThread) {
    threads::register(id, thread.tid, thread.slot, thread.blocked, thread.clear_tid);
}

/// A Linux program's thread is ending (`first`: its process's first
/// thread, which the process ends with). One of several that ends by
/// itself clears the word it was told to and wakes a thread waiting on it
/// (`pthread_join`).
pub fn thread_ending(code: i64, first: bool) {
    let here = scheduler::current();
    let me = &threads::THREADS[here];
    threads::leave_locks();
    let clear = me.clear_tid.swap(0, core::sync::atomic::Ordering::SeqCst);
    let process = scheduler::current_process();
    let ending = process.as_ref().is_none_or(|process| process.killed());
    if clear != 0 && !first && !ending && put(clear, &0u32).is_ok() {
        scheduler::futex_wake(clear, 1);
    }
    threads::forget(here);
    let left = process.as_ref().and_then(|process| process.linux.as_ref()).map(|state| state.threads.fetch_sub(1, core::sync::atomic::Ordering::SeqCst) - 1);
    if first {
        drop(process);
        ending_process(code);
        return;
    }
    // The last of the threads, with the first gone: the process ends, with
    // this one's code (the first is waiting for that).
    if let Some(state) = process.as_ref().and_then(|process| process.linux.as_ref())
        && state.first_gone.load(core::sync::atomic::Ordering::SeqCst)
        && left.is_some_and(|left| left <= 1)
    {
        state.ending.lock().get_or_insert(((code as u32) & 0xFF) << 8);
        let first = processes::entry(state.slot).thread;
        drop(process);
        let _ = scheduler::kill(first);
    }
}

/// The running Linux thread is to end (its process runs another program,
/// or is ending).
pub fn thread_must_end() -> bool {
    threads::current().must_end.load(core::sync::atomic::Ordering::SeqCst)
}

/// The code a Linux thread stopped from outside ends with: its process's,
/// if it's ending as it said (another thread called `exit_group`), else
/// killed.
pub fn stop_code() -> i64 {
    scheduler::current_process().and_then(|process| process.linux.as_ref().and_then(|state| *state.ending.lock())).map_or(-9, exit_code)
}

/// The running Linux program's process is ending (its first thread is):
/// its open files go now (a pipe's other end hears), and its parent is
/// told how it ended: as it said, or by the signal that ended it, or (ended
/// from outside) killed.
fn ending_process(code: i64) {
    let Some(process) = scheduler::current_process() else { return };
    let Some(state) = &process.linux else { return };
    let status = state.ending.lock().take().unwrap_or(if code < 0 { signals::SIGKILL } else { ((code as u32) & 0xFF) << 8 });
    let files = process.files.lock().take_all();
    drop(files);
    // (What it wrote to files' memory is theirs by the time it's told.)
    let mapped = state.memory.lock().take_files();
    drop(mapped);
    locks::ended(processes::entry(state.slot).pid);
    let times = times_of(state);
    processes::end(state.slot, status, times);
}

pub use signals::{UserRegisters, take_full_return};

/// A fault of the running Linux program's own (CPU exception `vector`):
/// its handler for the signal runs, if it has one (see `signals::fault`);
/// `registers` are made the handler's. False if not (it crashes).
pub fn fault_to_handler(vector: u64, error: u64, cr2: u64, registers: &mut UserRegisters) -> bool {
    let Some(process) = scheduler::current_process() else { return false };
    let Some(state) = &process.linux else { return false };
    signals::fault(state, vector, error, cr2, registers)
}

/// Linux's 32-bit system calls (`int 0x80`), as a 64-bit program may make
/// them too: Wine does, for its 32-bit code's thread-local segment (see
/// `tls`). Arguments as 32-bit code passes them (EBX, ECX, EDX, ESI, EDI,
/// EBP: pointers are 32-bit). Genesis has no 32-bit programs, so only
/// those calls: any other is ENOSYS.
pub fn call_32bit(number: u32, arguments: [u32; 6]) -> u64 {
    const MODIFY_LDT: u32 = 123;
    const SET_THREAD_AREA: u32 = 243;
    const GET_THREAD_AREA: u32 = 244;
    let result = match number {
        SET_THREAD_AREA => tls::set_thread_area(arguments[0] as u64),
        GET_THREAD_AREA => tls::get_thread_area(arguments[0] as u64),
        // (Segments of a process's own table: not here. Wine wants them
        // only if `set_thread_area` fails.)
        MODIFY_LDT => Err(ENOSYS),
        _ => Err(ENOSYS),
    };
    result.unwrap_or_else(negated)
}

/// Whether a signal the running Linux program catches (or would do nothing
/// about) waits for the running thread.
pub fn signal_waiting() -> bool {
    scheduler::current_process().is_some_and(|process| process.linux.as_ref().is_some_and(|state| signals::is_waiting(state.slot)))
}

/// The signal waiting for the running thread, which an interrupt found
/// busy with the program's own code: its handler runs (`registers` are made
/// the handler's; false if there's none to run), or the program ends.
pub fn signal_to_handler(registers: &mut UserRegisters) -> bool {
    let done = {
        let Some(process) = scheduler::current_process() else { return false };
        let Some(state) = &process.linux else { return false };
        let done = signals::deliver_to_busy(state, registers);
        if let signals::Busy::Die(signal) = done {
            *state.ending.lock() = Some(signal);
        }
        done
    };
    match done {
        signals::Busy::Nothing => false,
        signals::Busy::Handler => true,
        signals::Busy::Die(signal) => scheduler::exit_program(128 + signal as i64),
    }
}

/// The same for a Linux thread about to run the program's code for the
/// first time, with every register as `frame` says (as
/// `crate::process::drop_to_user` takes them).
pub fn signal_at_start(frame: &mut [u64; 20]) {
    if signal_waiting() {
        let mut registers = UserRegisters::from_full(frame);
        if signal_to_handler(&mut registers) {
            *frame = registers.to_full();
        }
    }
}

/// The running Linux program crashed (CPU exception `vector`): its parent
/// hears it ended by the signal Linux sends for that.
pub fn crashed(vector: u64) {
    let signal = match vector {
        0 | 16 | 19 => signals::SIGFPE,
        1 | 3 => signals::SIGTRAP,
        6 => signals::SIGILL,
        17 => signals::SIGBUS,
        _ => signals::SIGSEGV,
    };
    if let Some(process) = scheduler::current_process()
        && let Some(state) = &process.linux
    {
        *state.ending.lock() = Some(signal);
    }
}

/// Whether the running Linux program has been sent a signal that ends it
/// (it doesn't catch it): an interrupt that finds it busy ends it.
pub fn fatal_signal_pending() -> bool {
    scheduler::current_process().is_some_and(|process| process.linux.as_ref().is_some_and(|state| signals::fatal(state.slot).is_some()))
}

/// Ends the running Linux program by the signal that ends it.
pub fn die_of_signal() -> ! {
    let mut signal = signals::SIGKILL;
    if let Some(process) = scheduler::current_process()
        && let Some(state) = &process.linux
    {
        signal = signals::fatal(state.slot).unwrap_or(signals::SIGKILL);
        *state.ending.lock() = Some(signal);
    }
    scheduler::exit_program(128 + signal as i64)
}

/// The code Genesis's shell is told a Linux program ended with: its own,
/// or 128 and the signal that ended it.
fn exit_code(status: u32) -> i64 {
    match status & 0x7F {
        0 => (status >> 8 & 0xFF) as i64,
        signal => 128 + signal as i64,
    }
}

// What Linux's errors are called: a call fails by returning one, negated.
type Errno = u64;
const EPERM: Errno = 1;
const ENOENT: Errno = 2;
const ESRCH: Errno = 3;
const EINTR: Errno = 4;
const EIO: Errno = 5;
const E2BIG: Errno = 7;
const ENOEXEC: Errno = 8;
const EBADF: Errno = 9;
const ECHILD: Errno = 10;
const EAGAIN: Errno = 11;
const ENOMEM: Errno = 12;
const EACCES: Errno = 13;
const EFAULT: Errno = 14;
const EBUSY: Errno = 16;
const ETXTBSY: Errno = 26;
const EEXIST: Errno = 17;
const EXDEV: Errno = 18;
const ENOTDIR: Errno = 20;
const EISDIR: Errno = 21;
const EINVAL: Errno = 22;
const EMFILE: Errno = 24;
const ENOTTY: Errno = 25;
const EFBIG: Errno = 27;
const ENOSPC: Errno = 28;
const ESPIPE: Errno = 29;
const EROFS: Errno = 30;
const EPIPE: Errno = 32;
const ERANGE: Errno = 34;
const ENAMETOOLONG: Errno = 36;
const ENOSYS: Errno = 38;
const ENOTEMPTY: Errno = 39;
const ENODEV: Errno = 19;
const ENODATA: Errno = 61;
const ELOOP: Errno = 40;
const EOPNOTSUPP: Errno = 95;
const ETIMEDOUT: Errno = 110;
/// Not Linux's to see: a call that was waiting when a signal came. It
/// starts again after the handler (if the handler asked), else says EINTR
/// (see `signals::deliver`).
const ERESTART: Errno = 512;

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
    } else if has("another drive") {
        EXDEV
    } else if has("that's a folder") || has("there's a folder") {
        EISDIR
    } else if has("not a folder") {
        ENOTDIR
    } else if fs::says_in_use(problem) {
        EBUSY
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
    } else if has("being written") {
        EBUSY
    } else if has("part of Genesis") || has("your account") || has("locked") {
        EACCES
    } else if has("name is too long") {
        ENAMETOOLONG
    } else if has("too big") || has("4 GiB") {
        EFBIG
    } else if has("valid") || has("can't be moved into itself") {
        EINVAL
    } else {
        EIO
    }
}

fn negated(code: Errno) -> u64 {
    (code as i64).wrapping_neg() as u64
}

/// Answers a Linux program's system call `number`: a result, or an error
/// as Linux returns one (negated). `registers` are the program's, as it
/// made the call, and as it'll go on: running another program (`execve`)
/// or a signal's handler changes them.
/// The program whose system calls go to the serial port as they're made
/// (the shell's `trace`): for finding what a Linux program needs, or where
/// it's stuck. Checked first without the lock, so it costs nothing off.
static TRACING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The program traced, and the shortest call noted (in milliseconds: 0,
/// every call).
static TRACED: Mutex<Option<(Vec<String>, u64)>> = Mutex::new(None);

/// Traces the system calls of Linux programs named in `names` (several,
/// with commas between; none: stops) that take at least `slowest`
/// milliseconds.
pub fn trace(names: Option<&str>, slowest: u64) {
    // (As a program's name is kept: its first 15 letters, as Linux's.)
    *TRACED.lock() = names.map(|names| (names.split(',').map(|name| name.trim().chars().take(15).collect()).collect(), slowest));
    TRACING.store(names.is_some(), core::sync::atomic::Ordering::SeqCst);
}

/// Whether what's named `name` is being traced (`trace wayland`: the
/// desktop's Wayland server's messages).
pub fn tracing(name: &str) -> bool {
    TRACING.load(core::sync::atomic::Ordering::Relaxed) && TRACED.lock().as_ref().is_some_and(|(traced, _)| traced.iter().any(|t| t == name))
}

/// How long a traced program's calls must take to be noted, if it's traced.
fn traced_slowest(name: &str) -> Option<u64> {
    match &*TRACED.lock() {
        Some((names, slowest)) if names.iter().any(|n| n == name) => Some(*slowest),
        _ => None,
    }
}

/// Calls that may wait: noted as they start too, when every call is
/// traced (one that never ends then shows where its thread waits).
fn may_wait(number: u64) -> bool {
    matches!(number, 0 | 7 | 17 | 23 | 34 | 35 | 43 | 45 | 47 | 61 | 202 | 230 | 232 | 247 | 270 | 271 | 281 | 288 | 441)
}

fn note_start(state: &State, number: u64, args: &[u64; 6]) {
    if !TRACING.load(core::sync::atomic::Ordering::Relaxed) || !may_wait(number) || traced_slowest(&state.name) != Some(0) {
        return;
    }
    let pid = processes::entry(state.slot).pid;
    let tid = threads::current().tid.load(core::sync::atomic::Ordering::Relaxed);
    let line = format!("trace {} {pid}/{tid}: {number}({:#x}, {:#x}, {:#x}, {:#x}) waits...\n", state.name, args[0], args[1], args[2], args[3]);
    write_traced(&line);
}

/// A trace line, whole, though several threads trace at once.
fn write_traced(line: &str) {
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = WRITING.lock();
    crate::serial::write_fmt(format_args!("{line}"));
}

/// When a traced call started (in timer ticks), if calls are traced.
fn call_started() -> u64 {
    if TRACING.load(core::sync::atomic::Ordering::Relaxed) { interrupts::ticks() } else { 0 }
}

fn note_call(state: &State, number: u64, args: &[u64; 6], result: u64, started: u64) {
    if !TRACING.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some(slowest) = traced_slowest(&state.name) else { return };
    let took = interrupts::ticks().saturating_sub(started) * 1000 / interrupts::TIMER_HZ;
    if took < slowest {
        return;
    }
    let pid = processes::entry(state.slot).pid;
    let tid = threads::current().tid.load(core::sync::atomic::Ordering::Relaxed);
    // The paths a call names, which say more than their addresses.
    let mut named = String::new();
    for &at in traced_paths(number) {
        if let Ok(path) = read_cstr(args[at]) {
            named.push_str(&format!(" {path:?}"));
        }
    }
    // The descriptors it hands back in memory: a pipe's or socket pair's
    // two, and those a message brought (SCM_RIGHTS).
    if result as i64 >= 0 {
        let pair_at = match number {
            nr::PIPE | nr::PIPE2 => Some(args[0]),
            53 => Some(args[3]),
            _ => None,
        };
        if let Some(at) = pair_at
            && let Ok(pair) = get::<[i32; 2]>(at)
        {
            named.push_str(&format!(" -> {pair:?}"));
        }
        if number == 47
            && let Ok(control) = get::<u64>(args[1] + 32)
            && let Ok(length) = get::<u64>(args[1] + 40)
            && length >= 20
            && let Ok(first) = get::<i32>(control + 16)
        {
            named.push_str(&format!(" files from {first} ({length} bytes of control)"));
        }
    }
    // (mmap's descriptor and offset are its fifth and sixth.)
    let more = if number == 9 { format!(", {}, {:#x}", args[4] as i64, args[5]) } else { String::new() };
    // (What came back: an error's number, a count, or an address.)
    let result = match result as i64 {
        code if code < 0x10000 => format!("{code}"),
        address => format!("{address:#x}"),
    };
    let line = format!("trace {} {pid}/{tid}: {number}({:#x}, {:#x}, {:#x}, {:#x}{more}){named} = {result} in {took} ms\n", state.name, args[0], args[1], args[2], args[3]);
    write_traced(&line);
}

/// Which of a call's arguments are paths (by their place), for `trace`.
fn traced_paths(number: u64) -> &'static [usize] {
    match number {
        // open, stat, lstat, access, chdir, mkdir, rmdir, creat, unlink,
        // readlink, chmod, truncate, execve, statfs
        2 | 4 | 6 | 21 | 80 | 83 | 84 | 85 | 87 | 89 | 90 | 76 | 59 | 137 => &[0],
        // rename, link, symlink
        82 | 86 | 88 => &[0, 1],
        // openat, mkdirat, newfstatat, unlinkat, readlinkat, fchmodat,
        // faccessat, faccessat2, statx, utimensat
        257 | 258 | 262 | 263 | 267 | 268 | 269 | 439 | 332 | 280 => &[1],
        // renameat, renameat2, linkat
        264 | 316 | 265 => &[1, 3],
        _ => &[],
    }
}

pub fn call(number: u64, args: [u64; 6], registers: &mut Registers) -> u64 {
    let Some(process) = scheduler::current_process() else {
        return negated(ENOSYS);
    };
    let Some(state) = &process.linux else {
        return negated(ENOSYS);
    };
    // One thread of several ends (`exit`; `exit_group` ends them all).
    if number == nr::EXIT && state.thread_count() > 1 {
        let first = !scheduler::current_info().worker;
        let code = (args[0] & 0xFF) as i64;
        drop(process);
        end_thread(code, first);
    }
    let started = call_started();
    note_start(state, number, &args);
    let mut result = match number {
        nr::RT_SIGRETURN => match signals::sigreturn(state, registers) {
            Outcome::Return(rax) => rax,
            Outcome::Die(signal) => {
                *state.ending.lock() = Some(signal);
                0
            }
        },
        _ => match answer(&process, state, number, args, registers) {
            Ok(result) => result,
            Err(code) => negated(code),
        },
    };
    note_call(state, number, &args, result, started);
    let exec = state.exec.lock().take();
    let full_return = threads::current().full_return.lock().is_some();
    if exec.is_none() && state.ending.lock().is_none() && full_return {
        // `rt_sigreturn` puts every register back: a signal that waited
        // for the handler to end comes there and then.
        if let signals::Busy::Die(signal) = signals::deliver_after_return(state) {
            *state.ending.lock() = Some(signal);
        }
    } else if exec.is_none() && state.ending.lock().is_none() {
        match signals::deliver(state, registers, number, result) {
            Outcome::Return(rax) => result = rax,
            Outcome::Die(signal) => *state.ending.lock() = Some(signal),
        }
    }
    // (A wait's signal mask, if no handler ran to put the old one back.)
    signals::restore_suspended();
    let (ending, slot) = (*state.ending.lock(), state.slot);
    drop(process);
    if let Some(status) = ending {
        scheduler::exit_program(exit_code(status));
    }
    // Another thread runs another program, or ends the process: this one
    // ends now.
    if thread_must_end() {
        scheduler::exit(-9);
    }
    if let Some(exec) = exec {
        // The new program starts afresh: at its entry point, on its new
        // stack, every register but those zero.
        threads::leave_locks();
        let (entry, stack) = process::finish_exec(exec);
        processes::execed(slot);
        threads::current().clear_tid.store(0, core::sync::atomic::Ordering::SeqCst);
        *registers = Registers { rcx: entry, rsp: stack, r11: 0x202, ..Registers::default() };
        return 0;
    }
    result
}

/// Ends the running thread, one of its process's several (`exit`). The
/// first thread waits instead (its process goes on until the last thread
/// ends, as on Linux); the last to end, with the first gone, ends the
/// process with its code.
fn end_thread(code: i64, first: bool) -> ! {
    if !first {
        // (`thread_ending` sees whether it's the last.)
        scheduler::exit(code);
    }
    let Some(process) = scheduler::current_process() else { scheduler::exit(code) };
    let Some(state) = &process.linux else { scheduler::exit(code) };
    state.first_gone.store(true, core::sync::atomic::Ordering::SeqCst);
    // The others ended meanwhile: the process ends now.
    if state.thread_count() <= 1 {
        *state.ending.lock() = Some(((code as u32) & 0xFF) << 8);
        drop(process);
        scheduler::exit_program(code);
    }
    drop(process);
    while !scheduler::should_stop() {
        scheduler::block_for(None);
    }
    scheduler::exit(stop_code())
}

/// Ends the program, with wait status `status`, once the call has let go
/// of it (see `State::ending`).
fn end(state: &State, status: u32) -> Result<u64, Errno> {
    *state.ending.lock() = Some(status);
    Ok(0)
}

/// Reads the loader a Linux program names (its "interpreter", such as
/// "/lib/ld-musl-x86_64.so.1"), from the Linux folder (through the page
/// cache, as a program is: see `process::read_program`).
pub fn read_loader(path: &[u8]) -> Result<process::Program, &'static str> {
    const MISSING: &str = "it's a Linux program that uses shared libraries, and its loader isn't in /data/linux (unpack the Linux system it's from there)";
    const MOST: u64 = 16 << 20;
    let path = core::str::from_utf8(path).ok().filter(|path| path.starts_with('/')).ok_or("the program's loader is malformed")?;
    let place = paths::program_at(&fs::absolute("/", path)).ok_or(MISSING)?;
    if fs::stat(&place)?.size > MOST {
        return Err("the program's loader is too big");
    }
    process::read_program(&place)
}

/// A Linux program touched memory at `address` that it has but hadn't used
/// yet, or wrote to a page it shares with a copy of itself (the page
/// fault's `error` code says how): its page is given now (its own copy).
/// Returns whether it was, for the program to go on. With no memory left
/// for it, another program is ended to make room; NoMemory if it's this one
/// itself (see `oom`).
pub fn fill_on_fault(address: u64, error: u64) -> Filled {
    const THERE: u64 = 1;
    const WRITE: u64 = 2;
    const USER: u64 = 4;
    const FETCH: u64 = 16;
    if error & THERE != 0 && error & WRITE == 0 {
        return Filled::No;
    }
    let Some(process) = scheduler::current_process() else { return Filled::No };
    let Some(state) = &process.linux else { return Filled::No };
    let touch = memory::Touch { write: error & WRITE != 0, fetch: error & FETCH != 0 };
    // The kernel's own fault, in the middle of a system call, which may hold
    // the locks reading a file takes: only pages already cached. And it
    // waits for no memory: it takes some of what's left for the kernel (the
    // call had checked the page was there: this is rare).
    if error & USER == 0 {
        return memory::fill(&process, &state.memory, address, touch, false, true);
    }
    loop {
        let filled = memory::fill(&process, &state.memory, address, touch, true, false);
        if filled != Filled::NoMemory || !oom::make_room(&process, false) {
            return filled;
        }
    }
}

/// The same, for a system call about to read (or `write`) the program's
/// memory at `page`.
pub fn fill_for_call(page: u64, write: bool) -> bool {
    let Some(process) = scheduler::current_process() else { return false };
    let Some(state) = &process.linux else { return false };
    let touch = memory::Touch { write, fetch: false };
    let mut reserve = false;
    loop {
        match memory::fill(&process, &state.memory, page, touch, true, reserve) {
            Filled::Yes => return true,
            Filled::No => return false,
            // (The call may hold what another program needs to end: it waits
            // only if there's none of the kernel's own to spare either.)
            Filled::NoMemory if !reserve => {
                oom::short();
                reserve = true;
            }
            Filled::NoMemory if oom::make_room(&process, true) => {}
            Filled::NoMemory => return false,
        }
    }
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
    pub const RT_SIGRETURN: u64 = 15;
    pub const IOCTL: u64 = 16;
    pub const PREAD64: u64 = 17;
    pub const PWRITE64: u64 = 18;
    pub const READV: u64 = 19;
    pub const WRITEV: u64 = 20;
    pub const ACCESS: u64 = 21;
    pub const PIPE: u64 = 22;
    pub const SELECT: u64 = 23;
    pub const SCHED_YIELD: u64 = 24;
    pub const MREMAP: u64 = 25;
    pub const MSYNC: u64 = 26;
    pub const MINCORE: u64 = 27;
    pub const MADVISE: u64 = 28;
    pub const DUP: u64 = 32;
    pub const DUP2: u64 = 33;
    pub const PAUSE: u64 = 34;
    pub const GETITIMER: u64 = 36;
    pub const ALARM: u64 = 37;
    pub const SETITIMER: u64 = 38;
    pub const SENDFILE: u64 = 40;
    pub const NANOSLEEP: u64 = 35;
    pub const GETPID: u64 = 39;
    pub const SOCKET: u64 = 41;
    pub const CONNECT: u64 = 42;
    pub const ACCEPT: u64 = 43;
    pub const SENDTO: u64 = 44;
    pub const RECVFROM: u64 = 45;
    pub const SENDMSG: u64 = 46;
    pub const RECVMSG: u64 = 47;
    pub const SHUTDOWN: u64 = 48;
    pub const BIND: u64 = 49;
    pub const LISTEN: u64 = 50;
    pub const GETSOCKNAME: u64 = 51;
    pub const GETPEERNAME: u64 = 52;
    pub const SOCKETPAIR: u64 = 53;
    pub const SETSOCKOPT: u64 = 54;
    pub const GETSOCKOPT: u64 = 55;
    pub const CLONE: u64 = 56;
    pub const FORK: u64 = 57;
    pub const VFORK: u64 = 58;
    pub const EXECVE: u64 = 59;
    pub const EXIT: u64 = 60;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const UNAME: u64 = 63;
    pub const FCNTL: u64 = 72;
    pub const FLOCK: u64 = 73;
    pub const FSYNC: u64 = 74;
    pub const SYNC: u64 = 162;
    pub const SYNCFS: u64 = 306;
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
    pub const GETRESUID: u64 = 118;
    pub const CAPGET: u64 = 125;
    pub const CLOSE_RANGE: u64 = 436;
    pub const CAPSET: u64 = 126;
    pub const GETRESGID: u64 = 120;
    pub const GETEGID: u64 = 108;
    pub const SETPGID: u64 = 109;
    pub const GETPPID: u64 = 110;
    pub const GETPGRP: u64 = 111;
    pub const SETSID: u64 = 112;
    pub const GETGROUPS: u64 = 115;
    pub const GETPGID: u64 = 121;
    pub const SETFSUID: u64 = 122;
    pub const SETFSGID: u64 = 123;
    pub const GETSID: u64 = 124;
    pub const RT_SIGPENDING: u64 = 127;
    pub const RT_SIGSUSPEND: u64 = 130;
    pub const SIGALTSTACK: u64 = 131;
    pub const STATFS: u64 = 137;
    pub const FSTATFS: u64 = 138;
    pub const PRCTL: u64 = 157;
    pub const ARCH_PRCTL: u64 = 158;
    pub const SET_THREAD_AREA: u64 = 205;
    pub const GET_THREAD_AREA: u64 = 211;
    pub const GETTID: u64 = 186;
    pub const TKILL: u64 = 200;
    pub const TIME: u64 = 201;
    pub const FUTEX: u64 = 202;
    pub const SCHED_GETAFFINITY: u64 = 204;
    pub const GETCPU: u64 = 309;
    pub const SCHED_SETAFFINITY: u64 = 203;
    pub const GETPRIORITY: u64 = 140;
    pub const SETPRIORITY: u64 = 141;
    pub const PREADV: u64 = 295;
    pub const PWRITEV: u64 = 296;
    pub const PREADV2: u64 = 327;
    pub const PWRITEV2: u64 = 328;
    pub const GETDENTS64: u64 = 217;
    pub const SET_TID_ADDRESS: u64 = 218;
    pub const FADVISE64: u64 = 221;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const CLOCK_GETRES: u64 = 229;
    pub const CLOCK_NANOSLEEP: u64 = 230;
    pub const EXIT_GROUP: u64 = 231;
    pub const TGKILL: u64 = 234;
    pub const WAITID: u64 = 247;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const FCHOWNAT: u64 = 260;
    pub const NEWFSTATAT: u64 = 262;
    pub const UNLINKAT: u64 = 263;
    pub const RENAMEAT: u64 = 264;
    pub const PSELECT6: u64 = 270;
    pub const READLINKAT: u64 = 267;
    pub const FCHMODAT: u64 = 268;
    pub const FACCESSAT: u64 = 269;
    pub const PPOLL: u64 = 271;
    pub const UNSHARE: u64 = 272;
    pub const SET_ROBUST_LIST: u64 = 273;
    pub const GET_ROBUST_LIST: u64 = 274;
    pub const UTIMENSAT: u64 = 280;
    pub const ACCEPT4: u64 = 288;
    pub const DUP3: u64 = 292;
    pub const PIPE2: u64 = 293;
    pub const PRLIMIT64: u64 = 302;
    pub const PROCESS_VM_READV: u64 = 310;
    pub const PROCESS_VM_WRITEV: u64 = 311;
    pub const RENAMEAT2: u64 = 316;
    pub const GETRANDOM: u64 = 318;
    pub const MEMBARRIER: u64 = 324;
    pub const MEMFD_CREATE: u64 = 319;
    pub const EPOLL_CREATE: u64 = 213;
    pub const EPOLL_CREATE1: u64 = 291;
    pub const EPOLL_CTL: u64 = 233;
    pub const EPOLL_WAIT: u64 = 232;
    pub const EPOLL_PWAIT: u64 = 281;
    pub const EPOLL_PWAIT2: u64 = 441;
    pub const EVENTFD: u64 = 284;
    pub const EVENTFD2: u64 = 290;
    pub const TIMERFD_CREATE: u64 = 283;
    pub const TIMERFD_SETTIME: u64 = 286;
    pub const TIMERFD_GETTIME: u64 = 287;
    pub const FALLOCATE: u64 = 285;
    pub const INOTIFY_INIT: u64 = 253;
    pub const INOTIFY_ADD_WATCH: u64 = 254;
    pub const INOTIFY_RM_WATCH: u64 = 255;
    pub const INOTIFY_INIT1: u64 = 294;
    pub const EXECVEAT: u64 = 322;
    pub const STATX: u64 = 332;
    pub const RSEQ: u64 = 334;
    pub const FACCESSAT2: u64 = 439;
}

/// Calls programs try and do without if they're missing: not worth a word.
const QUIET: [u64; 4] = [
    nr::STATX,
    nr::RSEQ,
    435, // clone3, tried before clone
    323, // userfaultfd, by every Wine process (it does without, as on a Linux that doesn't let it)
];

fn answer(process: &Arc<Process>, state: &State, number: u64, [a1, a2, a3, a4, a5, a6]: [u64; 6], registers: &Registers) -> Result<u64, Errno> {
    match number {
        nr::READ => read(process, state, a1, a2, a3),
        nr::WRITE => write(process, state, a1, a2, a3),
        nr::READV | nr::WRITEV => {
            let mut total = 0;
            for i in 0..a3.min(1024) {
                let [base, len]: [u64; 2] = get(a2 + i * 16)?;
                let done = match if number == nr::READV { read(process, state, a1, base, len) } else { write(process, state, a1, base, len) } {
                    Ok(done) => done,
                    // What was done before a failure counts.
                    Err(_) if total > 0 => break,
                    Err(code) => return Err(code),
                };
                total += done;
                if done < len {
                    break;
                }
            }
            Ok(total)
        }
        nr::SENDFILE => sendfile(process, a1, a2, a3, a4),
        nr::PREAD64 => pread(process, a1, a2, a3, a4),
        nr::PWRITE64 => pwrite(process, a1, a2, a3, a4),
        // Pieces read or written in turn from `a4` on (the v2 calls: from
        // where the file is, if -1, as readv and writev).
        nr::PREADV | nr::PWRITEV | nr::PREADV2 | nr::PWRITEV2 => {
            let reading = matches!(number, nr::PREADV | nr::PREADV2);
            let mut total = 0;
            for i in 0..a3.min(1024) {
                let [base, len]: [u64; 2] = get(a2 + i * 16)?;
                let done = match (reading, a4 as i64 == -1) {
                    (true, true) => read(process, state, a1, base, len),
                    (false, true) => write(process, state, a1, base, len),
                    (true, false) => pread(process, a1, base, len, a4 + total),
                    (false, false) => pwrite(process, a1, base, len, a4 + total),
                };
                let done = match done {
                    Ok(done) => done,
                    Err(_) if total > 0 => break,
                    Err(code) => return Err(code),
                };
                total += done;
                if done < len {
                    break;
                }
            }
            Ok(total)
        }
        // setxattr, lsetxattr ... fremovexattr
        188..=199 => xattr::call(process, number, a1, a2, a3, a4, a5),
        nr::PROCESS_VM_READV => peer::copy(a1, (a2, a3), (a4, a5), a6, false),
        nr::PROCESS_VM_WRITEV => peer::copy(a1, (a2, a3), (a4, a5), a6, true),
        // One priority for all (`nice` 0, as Linux says it: 20 - nice).
        nr::GETPRIORITY => Ok(20),
        nr::SETPRIORITY => Ok(0),
        // Any core will do for any thread.
        nr::SCHED_SETAFFINITY => Ok(0),
        nr::MEMFD_CREATE => memfd_create(process, a1, a2),
        nr::EPOLL_CREATE if (a1 as i32) <= 0 => Err(EINVAL),
        nr::EPOLL_CREATE => events::create(process, 0),
        nr::EPOLL_CREATE1 => events::create(process, a1),
        nr::EPOLL_CTL => events::control(process, a1, a2, a3, a4),
        nr::EPOLL_WAIT => events::wait(process, state.slot, a1, a2, a3, milliseconds(a4)),
        // (With the signals blocked while it waits, if it says: a program
        // keeps SIGCHLD blocked but while it waits, say.)
        nr::EPOLL_PWAIT => {
            if a5 != 0 {
                signals::suspend_mask(state, a5)?;
            }
            events::wait(process, state.slot, a1, a2, a3, milliseconds(a4))
        }
        nr::EPOLL_PWAIT2 => {
            let wait = if a4 == 0 { None } else { Some(nanoseconds_of(get(a4)?)) };
            if a5 != 0 {
                signals::suspend_mask(state, a5)?;
            }
            events::wait(process, state.slot, a1, a2, a3, wait)
        }
        nr::EVENTFD => events::eventfd(process, a1, 0),
        nr::EVENTFD2 => events::eventfd(process, a1, a2),
        nr::TIMERFD_CREATE => events::timerfd(process, a1, a2),
        nr::TIMERFD_SETTIME => match &*file(process, a1)?.lock() {
            OpenFile::Timer(timer) => timer.set(a2, a3, a4),
            _ => Err(EINVAL),
        },
        nr::TIMERFD_GETTIME => match &*file(process, a1)?.lock() {
            OpenFile::Timer(timer) => timer.get_time(a2),
            _ => Err(EINVAL),
        },
        nr::INOTIFY_INIT => inotify::create(process, 0),
        nr::INOTIFY_INIT1 => inotify::create(process, a1),
        nr::INOTIFY_ADD_WATCH => inotify::add(process, a1, a2, a3 as u32),
        nr::INOTIFY_RM_WATCH => inotify::remove(process, a1, a2 as i32),
        nr::FALLOCATE => {
            // (Growing memory shared by its descriptor: mode 0.)
            let file = file(process, a1)?;
            let end = a3.checked_add(a4).ok_or(EINVAL)?;
            match &*file.lock() {
                OpenFile::Memory { memory, .. } if a2 == 0 => {
                    if end > memory.size() {
                        memory.resize(end).map_err(refused)?;
                    }
                    Ok(0)
                }
                OpenFile::Memory { .. } => Err(EOPNOTSUPP),
                _ => Err(ENODEV),
            }
        }
        nr::OPEN => open(process, AT_FDCWD, a1, a2),
        nr::OPENAT => open(process, a1 as i64, a2, a3),
        nr::CLOSE => {
            let mut file = process.files.lock().take(a1).map_err(|_| EBADF)?;
            locks::closed(processes::entry(state.slot).pid, &file);
            // The last descriptor for it: closed now, so a problem saving
            // it can be told. (Closed where it is, not taken out: an
            // opening's locks go by where that is, once it's dropped.)
            match Arc::get_mut(&mut file) {
                Some(cell) => cell.lock().close().map(|()| 0).map_err(errno),
                None => Ok(0),
            }
        }
        // Closes (or, CLOSE_RANGE_CLOEXEC, marks to close when it runs
        // another program) its descriptors from a1 to a2. (Its table is its
        // own already: CLOSE_RANGE_UNSHARE asks nothing more.)
        nr::CLOSE_RANGE => {
            const UNSHARE: u64 = 2;
            const CLOEXEC: u64 = 4;
            if a3 & !(UNSHARE | CLOEXEC) != 0 || a1 > a2 {
                return Err(EINVAL);
            }
            let mut files = process.files.lock();
            let last = a2.min(files.slots().saturating_sub(1));
            let mut closing = Vec::new();
            for descriptor in a1..=last {
                if files.get(descriptor).is_err() {
                    continue;
                }
                if a3 & CLOEXEC != 0 {
                    files.set_close_on_exec(descriptor, true);
                } else if let Ok(file) = files.take(descriptor) {
                    closing.push(file);
                }
            }
            drop(files);
            // (Closed outside the table's lock: saving a file takes time.)
            closing.iter().for_each(|file| locks::closed(processes::entry(state.slot).pid, file));
            drop(closing);
            Ok(0)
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
        nr::IOCTL => ioctl(process, state, a1, a2, a3),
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
            let mut files = process.files.lock();
            let old = files.put(a2, file).map_err(|_| EBADF)?;
            if number == nr::DUP3 && a3 & O_CLOEXEC != 0 {
                files.set_close_on_exec(a2, true);
            }
            drop(files);
            if let Some(old) = &old {
                locks::closed(processes::entry(state.slot).pid, old);
            }
            drop(old);
            Ok(a2)
        }
        nr::PIPE => pipe(process, a1, 0),
        nr::PIPE2 => pipe(process, a1, a2),
        nr::ACCESS => access(process, AT_FDCWD, a1, a2),
        nr::FACCESSAT | nr::FACCESSAT2 => access(process, a1 as i64, a2, a3),
        nr::GETCWD => {
            let mut cwd = paths::seen(&process.cwd()).into_bytes();
            cwd.push(0);
            if (cwd.len() as u64) > a2 {
                return Err(ERANGE);
            }
            usercopy::write(a1, &cwd).map_err(errno)?;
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
        nr::RENAME => rename(&link_at(process, AT_FDCWD, a1)?, &link_at(process, AT_FDCWD, a2)?, true),
        nr::RENAMEAT => rename(&link_at(process, a1 as i64, a2)?, &link_at(process, a3 as i64, a4)?, true),
        nr::RENAMEAT2 => {
            const RENAME_NOREPLACE: u64 = 1;
            let (from, to) = (link_at(process, a1 as i64, a2)?, link_at(process, a3 as i64, a4)?);
            match a5 {
                0 => rename(&from, &to, true),
                RENAME_NOREPLACE if fs::exists(&from) && fs::exists(&to) => Err(EEXIST),
                RENAME_NOREPLACE => rename(&from, &to, false),
                // (Two files changing places: not on FAT, nor on Linux's.)
                _ => Err(EINVAL),
            }
        }
        nr::READLINK => readlink(process, AT_FDCWD, a1, a2, a3),
        nr::READLINKAT => readlink(process, a1 as i64, a2, a3, a4),
        // FAT has no owners or permissions, and keeps no access times.
        nr::FCHMOD | nr::FCHOWN => set_attributes_of(process, a1),
        nr::CHMOD | nr::CHOWN => set_attributes(process, &path_at(process, AT_FDCWD, a1)?),
        nr::LCHOWN => set_attributes(process, &link_at(process, AT_FDCWD, a1)?),
        nr::FCHMODAT => set_attributes(process, &path_at(process, a1 as i64, a2)?),
        nr::FCHOWNAT => set_attributes(process, &path_at_with(process, a1 as i64, a2, a5 & AT_SYMLINK_NOFOLLOW == 0)?),
        // (A program that sets a time on a file that isn't there, `touch`
        // say, then makes it.)
        nr::UTIMENSAT if a2 == 0 => set_attributes_of(process, a1),
        nr::UTIMENSAT => set_attributes(process, &path_at_with(process, a1 as i64, a2, a4 & AT_SYMLINK_NOFOLLOW == 0)?),
        nr::UMASK => Ok(0o022),
        nr::FSYNC | nr::FDATASYNC => save(&file(process, a1)?),
        // (It never fails, as on Linux; `syncfs` does. Every drive's done
        // for it too.)
        nr::SYNC => {
            let _ = files::save_all();
            Ok(0)
        }
        nr::SYNCFS => {
            file(process, a1)?;
            files::save_all().map(|()| 0).map_err(errno)
        }
        nr::FADVISE64 => Ok(0),
        nr::FLOCK => locks::flock(state.slot, &file(process, a1)?, a2),
        nr::STATFS => statfs(&path_at(process, AT_FDCWD, a1)?, a2),
        nr::FSTATFS => {
            let place = file(process, a1)?.lock().place().unwrap_or_else(|| process.cwd());
            statfs(&place, a2)
        }
        nr::FTRUNCATE => {
            let file = file(process, a1)?;
            let mut file = file.lock();
            if let OpenFile::Writing(writer) = &*file
                && writer.size() != a2
            {
                file.make_editable().map_err(errno)?;
            }
            match &mut *file {
                OpenFile::Memory { memory, .. } => memory.resize(a2).map(|()| 0).map_err(refused),
                OpenFile::Editing { file, .. } if file.writes() => file.set_size(a2).map(|()| 0).map_err(errno),
                OpenFile::Writing(_) => Ok(0),
                _ => Err(EINVAL),
            }
        }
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
        nr::MINCORE => memory::mincore(process, &state.memory, a1, a2, |at, bytes| usercopy::write(a3.wrapping_add(at), bytes).map_err(errno)),
        nr::MSYNC => memory::msync(&state.memory, a1, a2, a3),

        // A thread's name, and settings a program makes to be safer, are
        // taken; anything else isn't there.
        nr::PRCTL => match a1 {
            // PR_SET_PDEATHSIG: a signal for when its parent ends.
            1 if a2 <= 64 => {
                processes::set_death_signal(state.slot, a2 as u8);
                Ok(0)
            }
            // PR_GET_PDEATHSIG
            2 => put(a2, &(processes::entry(state.slot).death_signal as i32)).map(|()| 0),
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
        // No namespaces to make a program's own: as a Linux built without
        // them answers (a sandbox like bwrap then knows it can't make one).
        nr::UNSHARE if a1 & CLONE_NAMESPACES != 0 => Err(EINVAL),
        nr::UNSHARE => Err(EPERM),
        nr::SET_THREAD_AREA => tls::set_thread_area(a1),
        nr::GET_THREAD_AREA => tls::get_thread_area(a1),
        nr::ARCH_PRCTL => match a1 {
            0x1002 => {
                scheduler::set_fs_base(a2);
                Ok(0)
            }
            0x1003 => put(a2, &scheduler::fs_base()).map(|()| 0),
            // ARCH_SET_GS, ARCH_GET_GS (Wine keeps a Windows thread's
            // TEB there).
            0x1001 if a2 < 0x0000_8000_0000_0000 => {
                scheduler::set_gs_base(a2);
                Ok(0)
            }
            0x1001 => Err(EPERM),
            0x1004 => put(a2, &scheduler::gs_base()).map(|()| 0),
            _ => Err(EINVAL),
        },
        // One thread a process: its thread's number is the process's.
        nr::GETPID => Ok(processes::entry(state.slot).pid as u64),
        nr::GETTID => Ok(tid(state) as u64),
        nr::SET_TID_ADDRESS => {
            threads::current().clear_tid.store(a1, core::sync::atomic::Ordering::SeqCst);
            Ok(tid(state) as u64)
        }
        nr::GETPPID => Ok(processes::entry(state.slot).parent as u64),
        nr::GETPGRP => Ok(processes::entry(state.slot).group as u64),
        nr::GETPGID | nr::GETSID => {
            let entry = if a1 == 0 { processes::entry(state.slot) } else { processes::find(a1 as u32).ok_or(ESRCH)? };
            Ok(if number == nr::GETPGID { entry.group } else { entry.session } as u64)
        }
        nr::SETPGID => processes::set_group(state.slot, a1 as u32, a2 as u32).map(|()| 0),
        nr::SETSID => processes::new_session(state.slot).map(|pid| pid as u64),
        nr::GETUID | nr::GETEUID | nr::GETGID | nr::GETEGID => Ok(USER_ID),
        // The real, effective and saved ones: all the one user.
        nr::GETRESUID | nr::GETRESGID => {
            for address in [a1, a2, a3] {
                put(address, &(USER_ID as u32))?;
            }
            Ok(0)
        }
        nr::SETUID | nr::SETGID => Ok(0),
        // The user files are checked as (it's the only one): the one there
        // was is told back.
        nr::SETFSUID | nr::SETFSGID => Ok(USER_ID),
        nr::GETGROUPS => Ok(0),
        nr::CAPGET => capabilities(a1, a2, false),
        nr::CAPSET => capabilities(a1, a2, true),
        nr::SET_ROBUST_LIST if a2 != ROBUST_LIST_HEAD => Err(EINVAL),
        nr::SET_ROBUST_LIST => {
            threads::current().robust_list.store(a1, core::sync::atomic::Ordering::SeqCst);
            Ok(0)
        }
        nr::GET_ROBUST_LIST => {
            let thread = if a1 == 0 { scheduler::current() } else { threads::find(a1 as u32).ok_or(ESRCH)? };
            put(a2, &threads::THREADS[thread].robust_list.load(core::sync::atomic::Ordering::SeqCst))?;
            put(a3, &ROBUST_LIST_HEAD).map(|()| 0)
        }
        nr::FORK => fork(process, state, registers, 0, 0, 0),
        nr::VFORK => fork(process, state, registers, CLONE_VFORK, 0, 0),
        nr::CLONE => fork(process, state, registers, a1, a2, a3),
        nr::EXECVE => execve(process, state, AT_FDCWD, a1, a2, a3),
        nr::EXECVEAT => execve(process, state, a1 as i64, a2, a3, a4),
        nr::WAIT4 => wait4(state, a1 as i64, a2, a3, a4),
        nr::WAITID => waitid(state, a1, a2, a3, a4, a5),
        nr::RT_SIGACTION => signals::sigaction(state, a1, a2, a3, a4),
        nr::RT_SIGPROCMASK => signals::sigprocmask(state, a1, a2, a3, a4),
        nr::RT_SIGPENDING => put(a1, &signals::pending(state.slot)).map(|()| 0),
        nr::SIGALTSTACK => signals::sigaltstack(a1, a2, registers.rsp),
        nr::RT_SIGSUSPEND => {
            signals::suspend_mask(state, a1)?;
            wait_for_signal(state)
        }
        nr::PAUSE => wait_for_signal(state),
        nr::ALARM => {
            let ticks = a1.saturating_mul(interrupts::TIMER_HZ);
            let at = if ticks == 0 { 0 } else { interrupts::ticks().saturating_add(ticks) + 1 };
            let (old, _) = processes::set_alarm(state.slot, at, 0);
            Ok(old.saturating_sub(interrupts::ticks() + 1).div_ceil(interrupts::TIMER_HZ))
        }
        nr::GETITIMER => timer(state, a1, 0, a2),
        nr::SETITIMER => timer(state, a1, a2, a3),
        nr::KILL => {
            let target = match a1 as i32 {
                pid if pid > 0 => processes::Target::Pid(pid as u32),
                0 => processes::Target::Group(processes::entry(state.slot).group),
                -1 => processes::Target::AllBut(state.slot),
                group => processes::Target::Group(group.unsigned_abs()),
            };
            send(target, a2)
        }
        nr::TKILL => to_thread(0, a1, a2),
        nr::TGKILL => to_thread(a1 as u32, a2, a3),
        nr::EXIT | nr::EXIT_GROUP => end(state, ((a1 & 0xFF) as u32) << 8),

        nr::UNAME => uname(a1),
        nr::SYSINFO => sysinfo(a1),
        nr::GETRLIMIT => rlimit(a1, 0, a2),
        nr::PRLIMIT64 => rlimit(a2, a3, a4),
        nr::GETRUSAGE => getrusage(state, a1 as i32, a2),
        nr::TIMES => {
            // (In hundredths of a second, as Linux's.)
            if a1 != 0 {
                let (own, children) = (times_of(state), processes::entry(state.slot).children);
                put(a1, &[own.user, own.system, children.user, children.system].map(|time| time / HUNDREDTH))?;
            }
            Ok(time::nanoseconds() / HUNDREDTH)
        }
        // Which core the thread is on (it may move at once), and its memory's
        // node: all is one node here.
        nr::GETCPU => {
            let core = scheduler::core() as u32;
            if a1 != 0 {
                put(a1, &core)?;
            }
            if a2 != 0 {
                put(a2, &0u32)?;
            }
            Ok(0)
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
            let len = a2.min(1 << 20);
            check_user_memory(a1, len, true).map_err(errno)?;
            let mut buffer = vec![0; len as usize];
            random::secure(&mut buffer);
            usercopy::write(a1, &buffer).map_err(errno)?;
            Ok(len)
        }
        nr::FUTEX => futex(state, a1, a2, a3, a4, a5, a6),
        nr::MEMBARRIER => membarrier(a1),

        nr::TIME => {
            let now = realtime();
            if a1 != 0 {
                put(a1, &now)?;
            }
            Ok(now)
        }
        nr::GETTIMEOFDAY => {
            if a1 != 0 {
                let now = rtc::nanoseconds();
                put(a1, &[now / SECOND, now % SECOND / 1000])?;
            }
            Ok(0)
        }
        nr::CLOCK_GETTIME => {
            let now = clock(state, a1)?;
            put(a2, &[now / SECOND, now % SECOND]).map(|()| 0)
        }
        nr::CLOCK_GETRES => {
            clock(state, a1)?;
            if a2 != 0 {
                put(a2, &[0, if time::is_steady() { 1 } else { MILLISECOND }])?;
            }
            Ok(0)
        }
        nr::NANOSLEEP => {
            let wait: [u64; 2] = get(a1)?;
            if wait[1] >= SECOND {
                return Err(EINVAL);
            }
            sleep(state, nanoseconds_of(wait), a2)
        }
        nr::CLOCK_NANOSLEEP => {
            let wait: [u64; 2] = get(a3)?;
            if wait[1] >= SECOND {
                return Err(EINVAL);
            }
            // TIMER_ABSTIME: until then, by that clock.
            match a2 & 1 {
                0 => sleep(state, nanoseconds_of(wait), a4),
                _ => sleep(state, nanoseconds_of(wait).saturating_sub(clock(state, a1)?), 0),
            }
        }
        nr::POLL => pipes::poll(process, state.slot, a1, a2, milliseconds(a3)),
        nr::PPOLL => {
            let wait = if a3 == 0 { None } else { Some(nanoseconds_of(get(a3)?)) };
            // The signals blocked while it waits, if it says.
            if a4 != 0 {
                signals::suspend_mask(state, a4)?;
            }
            pipes::poll(process, state.slot, a1, a2, wait)
        }
        nr::SELECT => {
            let wait = if a5 == 0 { None } else { get::<[u64; 2]>(a5).map(|[s, us]| Some(nanoseconds_of([s, us.saturating_mul(1000)])))? };
            pipes::select(process, state.slot, a1, a2, a3, a4, wait)
        }
        nr::PSELECT6 => {
            let wait = if a5 == 0 { None } else { Some(nanoseconds_of(get(a5)?)) };
            if a6 != 0 {
                let [set, _]: [u64; 2] = get(a6)?;
                if set != 0 {
                    signals::suspend_mask(state, set)?;
                }
            }
            pipes::select(process, state.slot, a1, a2, a3, a4, wait)
        }
        nr::SOCKET => sockets::socket(process, a1, a2, a3),
        nr::SOCKETPAIR => sockets::socketpair(process, state.slot, a1, a2, a4),
        nr::BIND => sockets::bind(process, a1, a2, a3),
        nr::LISTEN => sockets::listen(process, state.slot, a1, a2),
        nr::ACCEPT => sockets::accept(process, state.slot, a1, a2, a3, 0),
        nr::ACCEPT4 => sockets::accept(process, state.slot, a1, a2, a3, a4),
        nr::CONNECT => sockets::connect(process, state.slot, a1, a2, a3),
        nr::SENDTO => sockets::sendto(process, state.slot, a1, a2, a3, a4, a5, a6),
        nr::RECVFROM => sockets::recvfrom(process, state.slot, a1, a2, a3, a4, a5, a6),
        nr::SENDMSG => sockets::sendmsg(process, state.slot, a1, a2, a3),
        nr::RECVMSG => sockets::recvmsg(process, state.slot, a1, a2, a3),
        nr::SHUTDOWN => sockets::shutdown(process, a1, a2),
        nr::GETSOCKNAME => sockets::name(process, a1, a2, a3, false),
        nr::GETPEERNAME => sockets::name(process, a1, a2, a3, true),
        nr::SETSOCKOPT => sockets::setsockopt(process, a1, a2, a3),
        nr::GETSOCKOPT => sockets::getsockopt(process, a1, a2, a3, a4, a5),
        _ => {
            tell(state, number);
            Err(ENOSYS)
        }
    }
}

/// What a call Genesis doesn't have yet is, for saying so.
fn name_of(number: u64) -> &'static str {
    match number {
        56 | 435 => "threads (clone sharing memory)",
        _ => "a system call",
    }
}

/// The most a read or write moves at once (as Genesis's own calls); one
/// of a file goes on a piece this size at a time (see `in_pieces`).
const MAX_TRANSFER: u64 = 1 << 20;
/// The most one read or write of a file moves, as on Linux (2 GiB less a
/// page).
const MAX_RW: u64 = 0x7FFF_F000;
/// Linux's "relative to the current folder" for the `*at` calls.
const AT_FDCWD: i64 = -100;
/// The `*at` calls' flag for "a link at the end is the link, not where it
/// points".
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
/// The user programs run as (FAT has no owners; this one owns everything).
const USER_ID: u64 = 1000;

/// How big the head of a thread's list of locks is (`set_robust_list`).
const ROBUST_LIST_HEAD: u64 = 24;

/// A value from the program's memory (plain numbers: any bytes are one).
fn get<T: Copy>(address: u64) -> Result<T, Errno> {
    let mut value = core::mem::MaybeUninit::<T>::zeroed();
    let bytes = unsafe { core::slice::from_raw_parts_mut(value.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
    usercopy::read(address, bytes).map_err(|_| EFAULT)?;
    Ok(unsafe { value.assume_init() })
}

/// Puts a value into the program's memory.
fn put<T: Copy>(address: u64, value: &T) -> Result<(), Errno> {
    let from = unsafe { core::slice::from_raw_parts((value as *const T).cast::<u8>(), size_of::<T>()) };
    usercopy::write(address, from).map_err(|_| EFAULT)
}

/// A NUL-terminated string from the program's memory (a path), copied a
/// piece at a time (never past the page the NUL is on).
fn read_cstr(address: u64) -> Result<String, Errno> {
    read_cstr_up_to(address, 4096)
}

/// The same, of up to `most` bytes.
fn read_cstr_up_to(address: u64, most: u64) -> Result<String, Errno> {
    let mut bytes = Vec::new();
    let mut piece = [0u8; 256];
    let mut at = address;
    while (bytes.len() as u64) < most {
        let size = (ram::PAGE_SIZE - at % ram::PAGE_SIZE).min(piece.len() as u64) as usize;
        usercopy::read(at, &mut piece[..size]).map_err(|_| EFAULT)?;
        match piece[..size].iter().position(|&b| b == 0) {
            Some(end) => {
                bytes.extend_from_slice(&piece[..end]);
                return String::from_utf8(bytes).map_err(|_| EINVAL);
            }
            None => bytes.extend_from_slice(&piece[..size]),
        }
        at += size as u64;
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
    find(&asked_at(process, folder, address)?, follow)
}

/// The path at `address`, from `folder` if it's not from the top, as the
/// program asks for it: links on the way aren't followed yet (see `find`).
fn asked_at(process: &Process, folder: i64, address: u64) -> Result<String, Errno> {
    let path = read_cstr(address)?;
    if path.is_empty() {
        return Err(ENOENT);
    }
    // (The current folder, and those descriptors are open on, are kept as
    // places on Genesis's drives, which are paths a Linux program can use.)
    let from = if path.starts_with('/') || folder == AT_FDCWD { process.cwd() } else { folder_of(process, folder as u64)? };
    Ok(fs::absolute(&from, &path))
}

/// Where the file a program asks for is on Genesis's drives now.
fn find(asked: &str, follow: bool) -> Result<String, Errno> {
    look(asked, follow).map(|(place, _)| place)
}

/// The same, and what's there (see `paths::look`).
fn look(asked: &str, follow: bool) -> Result<(String, Option<fs::Listed>), Errno> {
    let (place, there) = paths::look(asked, follow)?;
    // As for Genesis's programs: Genesis's own folder on a data drive (the
    // account, the keys) is out of reach.
    if fs::is_private(&place) {
        return Err(EACCES);
    }
    Ok((place, there))
}

/// Files Genesis makes up (/dev's, /proc's and /sys's: see `procfs`),
/// which aren't on any drive.
fn is_special(path: &str) -> bool {
    matches!(path, "/dev/null" | "/dev/tty" | "/dev/zero" | "/dev/urandom" | "/dev/random" | "/proc" | "/dev/shm" | "/dev/ptmx" | "/dev/pts" | "/dev/snd" | drm::FOLDER | drm::NODE)
        || made_up(path)
        || path.starts_with("/dev/shm/")
        || path.starts_with("/dev/pts/")
        || path.starts_with("/dev/snd/")
}

/// Whether `path` is in /proc or /sys, which `procfs` makes up as they're
/// read.
fn made_up(path: &str) -> bool {
    ["/proc", "/sys"].iter().any(|top| path.strip_prefix(top).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// The name of shared memory a /dev/shm path names, if it names one.
fn shm_name(path: &str) -> Option<&str> {
    path.strip_prefix("/dev/shm/").filter(|name| !name.is_empty() && !name.contains('/'))
}

/// Whether a file Genesis makes up (in /dev) is there.
fn special_exists(path: &str) -> bool {
    if let Some(number) = path.strip_prefix("/dev/pts/") {
        return pty::numbers().iter().any(|n| n == number);
    }
    // The sound card's, if there's a card.
    if path == "/dev/snd" || path.starts_with("/dev/snd/") {
        return sound::present() && (path == "/dev/snd" || path == sound::CONTROL || path == sound::PLAYBACK);
    }
    if path == drm::FOLDER || path == drm::NODE {
        return drm::present();
    }
    match shm_name(path) {
        Some(name) => memfd::named_size(name).is_some(),
        None => is_special(path) && path.starts_with("/dev/"),
    }
}

/// What's at `path` in /proc, for `process` (a link at the end followed if
/// `follow`).
fn proc_node(process: &Process, path: &str, follow: bool) -> Option<procfs::Node> {
    let state = process.linux.as_ref()?;
    if !path.starts_with("/proc") {
        return procfs::sys(path);
    }
    // Its own descriptors (/proc/self/fd): each a link to what it's open
    // on (read with `readlink`, as a library finds a file's name by).
    let own = format!("/proc/{}/fd", processes::entry(state.slot).pid);
    let rest = path.strip_prefix("/proc/self/fd").or_else(|| path.strip_prefix(own.as_str()));
    if let Some(rest) = rest.filter(|rest| rest.is_empty() || rest.starts_with('/')) {
        let files = process.files.lock();
        let name = rest.trim_matches('/');
        if name.is_empty() {
            let open = (0..files.slots()).filter(|&descriptor| files.get(descriptor).is_ok());
            return Some(procfs::Node::Folder(open.map(|descriptor| fs::Listed { name: format!("{descriptor}"), is_dir: false, size: 0, modified: (0, 0), marked: true, holds: None }).collect()));
        }
        let file = files.get(name.parse().ok()?).ok()?;
        // (Followed, it isn't a place to open again yet.)
        return (!follow).then(|| procfs::Node::Link(described(&file.lock())));
    }
    procfs::lookup(state, path, follow)
}

/// What an open file is, as Linux names it in /proc/self/fd.
fn described(file: &OpenFile) -> String {
    if let Some(place) = file.place() {
        return paths::seen(&place);
    }
    match file {
        OpenFile::Nothing => String::from("/dev/null"),
        OpenFile::Zero => String::from("/dev/zero"),
        OpenFile::Random => String::from("/dev/urandom"),
        OpenFile::Keyboard | OpenFile::Screen => String::from("/dev/tty"),
        OpenFile::PipeIn(end) => format!("pipe:[{}]", Arc::as_ptr(&end.0) as usize & 0xFF_FFFF),
        OpenFile::PipeOut(end) => format!("pipe:[{}]", Arc::as_ptr(&end.0) as usize & 0xFF_FFFF),
        OpenFile::Socket(socket) => format!("socket:[{}]", Arc::as_ptr(socket) as usize & 0xFF_FFFF),
        OpenFile::Memory { .. } => String::from("/memfd: (deleted)"),
        OpenFile::Epoll(_) => String::from("anon_inode:[eventpoll]"),
        OpenFile::Counter(_) => String::from("anon_inode:[eventfd]"),
        OpenFile::Timer(_) => String::from("anon_inode:[timerfd]"),
        OpenFile::Watcher(_) => String::from("anon_inode:inotify"),
        OpenFile::SoundControl => String::from(sound::CONTROL),
        OpenFile::SoundPcm(_) => String::from(sound::PLAYBACK),
        OpenFile::RenderNode(_) => String::from(drm::NODE),
        _ => String::from("anon_inode:[file]"),
    }
}

/// The folder the descriptor is open on.
fn folder_of(process: &Process, descriptor: u64) -> Result<String, Errno> {
    let file = file(process, descriptor)?;
    let file = file.lock();
    if !matches!(*file, OpenFile::Folder { .. }) {
        return Err(ENOTDIR);
    }
    file.place().ok_or(ENOTDIR)
}

fn change_folder(process: &Process, path: String) -> Result<u64, Errno> {
    // (A folder of /proc's is a place a program may be in: `top` is.)
    if made_up(&path) {
        return match proc_node(process, &path, true) {
            Some(procfs::Node::Folder(_)) => {
                process.set_cwd(path);
                Ok(0)
            }
            Some(_) => Err(ENOTDIR),
            None => Err(ENOENT),
        };
    }
    if !fs::exists(&path) {
        return Err(ENOENT);
    }
    if !fs::is_dir(&path) {
        return Err(ENOTDIR);
    }
    process.set_cwd(path);
    Ok(0)
}

// Reading and writing.

/// What an open file is, for reading or writing it.
enum Kind {
    Terminal,
    Pipe(Arc<pipes::Pipe>),
    Socket(Arc<Socket>),
    Counter(Arc<Counter>),
    Timer(Arc<Timer>),
    Watcher(Arc<fs::watch::Watcher>),
    /// A pseudo-terminal: its master end (true), or its terminal.
    Pty(Arc<pty::Pty>, bool),
    /// A sound stream, or (none) the sound card's control device.
    Sound(Option<Arc<SoundPcm>>),
    RenderNode(Arc<RenderClient>),
    Other,
}

fn kind(file: &Shared) -> Kind {
    match &*file.lock() {
        OpenFile::Keyboard | OpenFile::Screen => Kind::Terminal,
        OpenFile::PipeIn(reader) => Kind::Pipe(reader.0.clone()),
        OpenFile::PipeOut(writer) => Kind::Pipe(writer.0.clone()),
        OpenFile::Socket(socket) => Kind::Socket(socket.clone()),
        OpenFile::Counter(counter) => Kind::Counter(counter.clone()),
        OpenFile::Timer(timer) => Kind::Timer(timer.clone()),
        OpenFile::Watcher(watcher) => Kind::Watcher(watcher.clone()),
        OpenFile::PtyMaster(master) => Kind::Pty(master.0.clone(), true),
        OpenFile::PtySlave(slave) => Kind::Pty(slave.0.clone(), false),
        OpenFile::SoundControl => Kind::Sound(None),
        OpenFile::SoundPcm(pcm) => Kind::Sound(Some(pcm.clone())),
        OpenFile::RenderNode(client) => Kind::RenderNode(client.clone()),
        _ => Kind::Other,
    }
}

/// A read or write of a file, which Linux does whole (up to `MAX_RW`):
/// `piece(done, size)` moves `size` bytes `done` bytes in and says how many
/// it moved, and fewer than asked (the file's end) ends it. Wine reads a
/// Windows DLL's sections with one `pread` each, and doesn't read on after
/// a short one: 7-Zip's 7z.dll, whose code is 1.3 MB, ran into zeros past
/// the first 1 MiB.
fn in_pieces(len: u64, mut piece: impl FnMut(u64, u64) -> Result<u64, Errno>) -> Result<u64, Errno> {
    let len = len.min(MAX_RW);
    let mut done = 0;
    loop {
        let want = (len - done).min(MAX_TRANSFER);
        let moved = match piece(done, want) {
            Ok(moved) => moved,
            // (What was moved before it is the answer.)
            Err(_) if done > 0 => return Ok(done),
            Err(code) => return Err(code),
        };
        done += moved;
        if moved < want || done == len {
            return Ok(done);
        }
    }
}

fn read(process: &Process, state: &State, descriptor: u64, address: u64, len: u64) -> Result<u64, Errno> {
    let file = file(process, descriptor)?;
    let kind = kind(&file);
    // A file's read is whole (see `in_pieces`), each piece read into the
    // kernel, then copied (see `usercopy`); a piece that can't be copied
    // isn't read either (the file's position goes back), as on Linux.
    if matches!(kind, Kind::Other) {
        let mut buffer = vec![0; len.min(MAX_TRANSFER) as usize];
        return in_pieces(len, |done, size| {
            let piece = &mut buffer[..size as usize];
            let mut opened = file.lock();
            readable(&file, &mut opened)?;
            let before = opened.position().ok();
            let count = opened.read(piece).map_err(errno)?;
            if let Err(problem) = usercopy::write(address + done, &piece[..count]) {
                if let Some(at) = before {
                    let _ = opened.seek(at);
                }
                return Err(errno(problem));
            }
            Ok(count as u64)
        });
    }
    let len = len.min(MAX_TRANSFER);
    check_user_memory(address, len, true).map_err(errno)?;
    let nonblocking = file.status() & O_NONBLOCK as u32 != 0;
    // A pipe's bytes go straight into the program's memory; what doesn't
    // go (it was taken away meanwhile) stays in the pipe, as on Linux.
    if let Kind::Pipe(pipe) = &kind
        && matches!(*file.lock(), OpenFile::PipeIn(_))
    {
        let mut copy = |at: usize, piece: &[u8]| usercopy::write(address + at as u64, piece).is_ok();
        return pipe.read_with(len as usize, nonblocking, state.slot, &mut copy).map(|n| n as u64);
    }
    // Anything else is read into the kernel, then copied: the program may
    // take its memory away while the read waits (see `usercopy`).
    let mut buffer = vec![0; len as usize];
    let count = match kind {
        Kind::Terminal => terminal::read(&mut buffer, nonblocking, state.slot).map(|n| n as u64),
        Kind::Socket(socket) => sockets::read(&socket, state.slot, &mut buffer, nonblocking),
        Kind::Counter(counter) => counter.read(&mut buffer, nonblocking, state.slot).map(|n| n as u64),
        Kind::Timer(timer) => timer.read(&mut buffer, nonblocking, state.slot).map(|n| n as u64),
        Kind::Watcher(watcher) => inotify::read(&watcher, &mut buffer, nonblocking, state.slot).map(|n| n as u64),
        Kind::Pty(pty, true) => pty.master_read(&mut buffer, nonblocking, state.slot).map(|n| n as u64),
        Kind::Pty(pty, false) => pty.slave_read(&mut buffer, nonblocking, state.slot).map(|n| n as u64),
        // A playback stream isn't read; the card's control device has no
        // events to.
        Kind::Sound(Some(_)) => Err(EINVAL),
        // (Only a screen's node has events to read.)
        Kind::RenderNode(_) => Err(EAGAIN),
        Kind::Sound(None) if nonblocking => Err(EAGAIN),
        Kind::Sound(None) => pipes::wait_for(state.slot, None, |_| Ok(0)),
        _ => {
            let mut opened = file.lock();
            readable(&file, &mut opened)?;
            opened.read(&mut buffer).map(|n| n as u64).map_err(errno)
        }
    }?;
    usercopy::write(address, &buffer[..(count as usize).min(buffer.len())]).map_err(errno)?;
    Ok(count)
}

/// `pread64`: reads into `address` (`len` bytes at most) from `offset` in
/// the file, not moving where it is.
fn pread(process: &Process, descriptor: u64, address: u64, len: u64, offset: u64) -> Result<u64, Errno> {
    // (A negative offset, as Linux takes it, isn't one.)
    if offset > i64::MAX as u64 {
        return Err(EINVAL);
    }
    let shared = file(process, descriptor)?;
    // Whole (see `in_pieces`), each piece read into the kernel, then
    // copied (see `usercopy`).
    let mut buffer = vec![0; len.min(MAX_TRANSFER) as usize];
    in_pieces(len, |done, size| {
        let piece = &mut buffer[..size as usize];
        let at = offset + done;
        let count = {
            let mut file = shared.lock();
            readable(&shared, &mut file)?;
            match &mut *file {
                OpenFile::Reading { file, .. } => file.read_at(at, piece).map_err(errno)?,
                OpenFile::Editing { file, .. } => file.read_at(at, piece),
                OpenFile::Memory { memory, .. } => memory.read_at(at, piece),
                _ => return Err(ESPIPE),
            }
        };
        usercopy::write(address + done, &piece[..count]).map_err(errno)?;
        Ok(count as u64)
    })
}

/// `pwrite64`: writes `len` bytes from `address` at `offset` in the file.
fn pwrite(process: &Process, descriptor: u64, address: u64, len: u64, offset: u64) -> Result<u64, Errno> {
    if offset > i64::MAX as u64 {
        return Err(EINVAL);
    }
    let shared = file(process, descriptor)?;
    // Whole (see `in_pieces`), each piece copied first (see `usercopy`).
    let done = in_pieces(len, |done, size| {
        let data = &usercopy::vec(address + done, size).map_err(errno)?[..];
        let at = offset + done;
        let mut file = shared.lock();
        if let OpenFile::Writing(writer) = &*file
            && writer.size() != at
        {
            file.make_editable().map_err(errno)?;
        }
        match &mut *file {
            OpenFile::Memory { memory, .. } => memory.write_at(at, data).map(|n| n as u64).map_err(refused),
            // (Opened to read only.)
            OpenFile::Reading { .. } | OpenFile::Folder { .. } => Err(EBADF),
            OpenFile::Editing { file, .. } if !file.writes() => Err(EBADF),
            OpenFile::Editing { file, .. } => file.write_at(at, data).map(|n| n as u64).map_err(errno),
            // (At its end.)
            OpenFile::Writing(_) => file.write(data).map(|n| n as u64).map_err(errno),
            _ => Err(ESPIPE),
        }
    })?;
    written(&shared, done)
}

/// What's been written to the file so far is on its drive for good before
/// this returns (`fsync`).
fn save(file: &Shared) -> Result<u64, Errno> {
    match file.save() {
        Ok(()) => Ok(0),
        Err(files::NOT_KEPT) => Err(EINVAL),
        Err(problem) => Err(errno(problem)),
    }
}

/// `done` bytes were written to a file: that's all, unless it was opened
/// for each write to be on the drive before it returns.
fn written(file: &Shared, done: u64) -> Result<u64, Errno> {
    if done > 0 && file.status() & O_DSYNC as u32 != 0 && file.lock().claim().is_some() {
        save(file)?;
    }
    Ok(done)
}

/// A file about to be read: refused if it was opened to write only. One
/// opened to read and write that's being written as it goes is opened whole
/// to change, what's written made the file.
fn readable(file: &Shared, opened: &mut OpenFile) -> Result<(), Errno> {
    if file.status() & WRITES_ONLY != 0 {
        return Err(EBADF);
    }
    if matches!(opened, OpenFile::Writing(_)) && file.status() & READS_TOO != 0 {
        opened.make_editable().map_err(errno)?;
    }
    Ok(())
}

fn write(process: &Process, state: &State, descriptor: u64, address: u64, len: u64) -> Result<u64, Errno> {
    let file = file(process, descriptor)?;
    let kind = kind(&file);
    // A file's write is whole (see `in_pieces`), each piece copied first
    // (see `usercopy`).
    if matches!(kind, Kind::Other) {
        if !access_of(&file).1 {
            return Err(EBADF);
        }
        let done = in_pieces(len, |done, size| {
            let data = &usercopy::vec(address + done, size).map_err(errno)?[..];
            file.write(data).map(|n| n as u64).map_err(errno)
        })?;
        return written(&file, done);
    }
    let len = len.min(MAX_TRANSFER);
    check_user_memory(address, len, false).map_err(errno)?;
    let nonblocking = file.status() & O_NONBLOCK as u32 != 0;
    // Into a pipe a piece at a time, copied as room comes; if the rest is
    // taken away meanwhile, what went counts (EFAULT if nothing), as on
    // Linux.
    if let Kind::Pipe(pipe) = &kind
        && matches!(*file.lock(), OpenFile::PipeOut(_))
    {
        let mut copy = |at: usize, piece: &mut [u8]| usercopy::read(address + at as u64, piece).is_ok();
        return pipe.write_with(len as usize, nonblocking, state.slot, &mut copy).map(|n| n as u64);
    }
    // Anything else gets a copy first (see `read`).
    let data = &usercopy::vec(address, len).map_err(errno)?[..];
    match kind {
        Kind::Terminal => {
            terminal::write(data);
            Ok(data.len() as u64)
        }
        Kind::Socket(socket) => sockets::write(&socket, state.slot, data, nonblocking),
        Kind::Counter(counter) => counter.write(data, nonblocking, state.slot).map(|n| n as u64),
        Kind::Timer(_) => Err(EINVAL),
        Kind::Watcher(_) => Err(EBADF),
        Kind::Pty(pty, true) => pty.master_write(data).map(|n| n as u64),
        Kind::Pty(pty, false) => pty.slave_write(data, nonblocking, state.slot).map(|n| n as u64),
        Kind::Sound(Some(pcm)) => pcm.write(data, nonblocking, state.slot),
        Kind::Sound(None) | Kind::RenderNode(_) => Err(EINVAL),
        _ => {
            file.write(data).map(|n| n as u64).map_err(errno)
        }
    }
}

// Pipes between the kernel and a program (the clipboard, to and from a
// Wayland program): the kernel's end never waits.

/// A pipe the kernel reads what a program writes into: the end to hand the
/// program (as a file it's given), and the kernel's.
pub fn kernel_pipe() -> (Shared, KernelPipe) {
    let pipe = pipes::Pipe::new();
    let writer = files::shared_with(OpenFile::PipeOut(PipeWriter(pipe.clone())), 0);
    (writer, KernelPipe(PipeReader(pipe)))
}

/// What the kernel reads of a pipe: what's arrived, or nothing yet, or the
/// end (the program has closed its end).
pub enum Arrived {
    Bytes(usize),
    Nothing,
    End,
}

pub struct KernelPipe(PipeReader);

impl KernelPipe {
    pub fn read(&self, buffer: &mut [u8]) -> Arrived {
        match self.0.0.read(buffer, true, 0) {
            Ok(0) => Arrived::End,
            Ok(count) => Arrived::Bytes(count),
            Err(EAGAIN) => Arrived::Nothing,
            Err(_) => Arrived::End,
        }
    }

    /// Notes the running thread as waiting for it to change.
    pub fn watch(&self) {
        self.0.0.watch();
    }
}

/// Writes into a file a program handed the kernel, without waiting: how
/// much went (0: no room now); none if it can't be written any more.
pub fn kernel_write(file: &Shared, data: &[u8]) -> Option<usize> {
    match &*file.lock() {
        OpenFile::PipeOut(writer) => writer.0.try_write(data).ok(),
        _ => None,
    }
}

/// Notes the running thread as waiting for a file a program handed the
/// kernel to change (to have room).
pub fn kernel_watch(file: &Shared) {
    if let OpenFile::PipeOut(writer) = &*file.lock() {
        writer.0.watch();
    }
}

/// Ends the Linux process `pid` (SIGKILL): a window's program that stopped
/// answering.
pub fn kill_process(pid: u32) {
    let _ = processes::send(processes::Target::Pid(pid), signals::SIGKILL);
}

/// `memfd_create`: memory to share, by a new descriptor (see memfd.rs),
/// empty until it's given a size (`ftruncate`). Its name is only for
/// /proc, which doesn't show it.
fn memfd_create(process: &Process, name: u64, flags: u64) -> Result<u64, Errno> {
    const MFD_CLOEXEC: u64 = 1;
    const MFD_ALLOW_SEALING: u64 = 2;
    const MFD_HUGETLB: u64 = 4;
    const MFD_NOEXEC_SEAL: u64 = 8;
    const MFD_EXEC: u64 = 0x10;
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_HUGETLB | MFD_NOEXEC_SEAL | MFD_EXEC) != 0 || flags & MFD_HUGETLB != 0 {
        return Err(EINVAL);
    }
    if read_cstr(name)?.len() > 249 {
        return Err(EINVAL);
    }
    let memory = SharedMemory::new(flags & (MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL) != 0);
    let mut files = process.files.lock();
    let descriptor = files.add(OpenFile::Memory { memory, position: 0 }).map_err(errno)?;
    files.set_close_on_exec(descriptor, flags & MFD_CLOEXEC != 0);
    Ok(descriptor)
}

/// The error for shared memory that couldn't change.
fn refused(refused: Refused) -> Errno {
    match refused {
        Refused::Sealed => EPERM,
        Refused::NoMemory => ENOMEM,
        Refused::TooBig => EFBIG,
    }
}

/// `pipe2`: a new pipe, its reading end's descriptor and its writing
/// end's put at `address`.
fn pipe(process: &Process, address: u64, flags: u64) -> Result<u64, Errno> {
    if flags & !(O_CLOEXEC | O_NONBLOCK | O_DIRECT) != 0 {
        return Err(EINVAL);
    }
    let status = (flags & O_NONBLOCK) as u32;
    let pipe = pipes::Pipe::new();
    let mut files = process.files.lock();
    let reading = files.add_shared(files::shared_with(OpenFile::PipeIn(PipeReader(pipe.clone())), status), 0).map_err(errno)?;
    let writing = match files.add_shared(files::shared_with(OpenFile::PipeOut(PipeWriter(pipe)), status), 0) {
        Ok(writing) => writing,
        Err(problem) => {
            let _ = files.take(reading);
            return Err(errno(problem));
        }
    };
    if flags & O_CLOEXEC != 0 {
        files.set_close_on_exec(reading, true);
        files.set_close_on_exec(writing, true);
    }
    drop(files);
    if let Err(code) = put(address, &[reading as i32, writing as i32]) {
        let mut files = process.files.lock();
        let _ = (files.take(reading), files.take(writing));
        return Err(code);
    }
    Ok(0)
}

/// Sleeps for `wait` nanoseconds; a signal cuts it short (EINTR), the time
/// left put at `left` (if given).
fn sleep(state: &State, wait: u64, left: u64) -> Result<u64, Errno> {
    let until = time::nanoseconds().saturating_add(wait);
    loop {
        let now = time::nanoseconds();
        if now >= until || scheduler::should_stop() {
            return Ok(0);
        }
        if signals::interrupted(state.slot) {
            if left != 0 {
                put(left, &[(until - now) / SECOND, (until - now) % SECOND])?;
            }
            return Err(EINTR);
        }
        scheduler::block_for(Some(time::tick_at(until)));
    }
}

/// Waits for a signal to come (`pause`, `sigsuspend`): its handler runs,
/// and the call says EINTR.
fn wait_for_signal(state: &State) -> Result<u64, Errno> {
    while !signals::interrupted(state.slot) && !scheduler::should_stop() {
        scheduler::block_for(None);
    }
    Err(EINTR)
}

/// `setitimer` and `getitimer` (with no new setting): the real-time timer
/// (ITIMER_REAL), which sends SIGALRM when it runs out, and again every
/// interval; the others, which count processor time, aren't kept.
fn timer(state: &State, which: u64, new: u64, old: u64) -> Result<u64, Errno> {
    if which > 2 {
        return Err(EINVAL);
    }
    // An itimerval: the interval, then the time left, each seconds and
    // microseconds.
    let to_ticks = |s: u64, us: u64| s.saturating_mul(interrupts::TIMER_HZ).saturating_add(us.saturating_mul(interrupts::TIMER_HZ).div_ceil(1_000_000));
    let from_ticks = |ticks: u64| {
        let us = ticks.saturating_mul(1_000_000) / interrupts::TIMER_HZ;
        [us / 1_000_000, us % 1_000_000]
    };
    let now = interrupts::ticks();
    let (at, every) = if which == 0 { processes::alarm(state.slot) } else { (0, 0) };
    if which == 0 && new != 0 {
        let [interval_s, interval_us, value_s, value_us]: [u64; 4] = get(new)?;
        let value = to_ticks(value_s, value_us);
        processes::set_alarm(state.slot, if value == 0 { 0 } else { now.saturating_add(value) + 1 }, to_ticks(interval_s, interval_us));
    }
    if old != 0 {
        let [a, b] = from_ticks(every);
        let [c, d] = from_ticks(if at == 0 { 0 } else { at.saturating_sub(now + 1).max(1) });
        put(old, &[a, b, c, d])?;
    }
    Ok(0)
}

/// The first core's timer: alarms that are due ring (SIGALRM).
pub fn ring_alarms(now: u64) {
    processes::ring_alarms(now);
}

/// The tick the next alarm is due at, or `u64::MAX`.
pub fn next_alarm() -> u64 {
    processes::next_alarm()
}

/// The running thread's number (its process's, for its first thread).
fn tid(state: &State) -> u32 {
    match threads::current().tid.load(core::sync::atomic::Ordering::SeqCst) {
        0 => processes::entry(state.slot).pid,
        tid => tid,
    }
}

/// Sends a signal to one thread (`tgkill`: of process `pid`, or any).
fn to_thread(pid: u32, tid: u64, signal: u64) -> Result<u64, Errno> {
    if signal > signals::SIGNAL_COUNT as u64 || tid == 0 || tid > u32::MAX as u64 {
        return Err(EINVAL);
    }
    processes::send_to_thread(pid, tid as u32, signal as u32).map(|()| 0)
}

/// Sends a signal (`kill`): EINVAL for one that isn't.
fn send(target: processes::Target, signal: u64) -> Result<u64, Errno> {
    if signal > signals::SIGNAL_COUNT as u64 {
        return Err(EINVAL);
    }
    processes::send(target, signal as u32).map(|()| 0)
}

// Processes.

const CLONE_VFORK: u64 = 0x4000;
/// New mount, cgroup, UTS, IPC, user, PID and network namespaces.
const CLONE_NAMESPACES: u64 = 0x0002_0000 | 0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000 | 0x4000_0000;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_CHILD_SETTID: u64 = 0x1000000;

/// `fork` (and `vfork`, and `clone` making a process): a copy of the
/// program, its memory shared until written (see `Process::linux_fork_memory`),
/// its open files shared, going on from this call with 0 as its result
/// (on `stack`, if given). Its parent gets its number. After `vfork`, the
/// parent waits for the child to run another program or end.
fn fork(process: &Arc<Process>, state: &State, registers: &Registers, flags: u64, stack: u64, parent_tid: u64) -> Result<u64, Errno> {
    // (Namespaces: none, as `unshare` says.)
    if flags & CLONE_NAMESPACES != 0 {
        return Err(EINVAL);
    }
    if flags & CLONE_THREAD != 0 {
        return new_thread(process, state, registers, flags, stack, parent_tid);
    }
    let (slot, pid) = processes::add(Some(state.slot)).ok_or(EAGAIN)?;
    if flags & CLONE_PARENT_SETTID != 0
        && let Err(code) = put(parent_tid, &pid)
    {
        processes::forget(slot);
        return Err(code);
    }
    let vfork = flags & CLONE_VFORK != 0;
    if vfork {
        processes::set_vfork_parent(slot, scheduler::current());
    }
    let mut copy = *registers;
    copy.rax = 0;
    if stack != 0 {
        copy.rsp = stack;
    }
    // (One that would share the memory, as vfork's does on Linux, gets a
    // copy of it too: the same, for a program that runs another at once.)
    let fs_base = if flags & CLONE_SETTLS != 0 { registers.r8 } else { scheduler::fs_base() };
    // (CLONE_CHILD_SETTID: the child's number goes into its own memory.)
    let child_tid = (flags & CLONE_CHILD_SETTID != 0 && registers.r10 != 0).then_some((registers.r10, pid));
    let files = process.files.lock().fork();
    let blocked = threads::current().blocked.load(core::sync::atomic::Ordering::SeqCst);
    let clear_tid = if flags & CLONE_CHILD_CLEARTID != 0 { registers.r10 } else { 0 };
    let thread = NewThread { tid: pid, slot, blocked, clear_tid };
    match process::fork_linux(process, state.fork(slot), files, copy, fs_base, child_tid, thread) {
        Ok(thread) => processes::set_thread(slot, pid, thread),
        Err(problem) => {
            processes::forget(slot);
            return Err(if problem.contains("memory") { ENOMEM } else { EAGAIN });
        }
    }
    while vfork && !processes::vfork_released(slot, pid) && !scheduler::should_stop() {
        scheduler::block_for(None);
    }
    Ok(pid as u64)
}

/// `clone` making a thread (CLONE_THREAD): another thread of the program, in
/// its process, its memory, open files and handlers shared, going on from
/// this call with 0 as its result, on `stack`, with its own FS base if
/// asked (CLONE_SETTLS). Its number goes where CLONE_PARENT_SETTID and
/// CLONE_CHILD_SETTID say, and is cleared (and a waiting thread woken) as
/// it ends, if CLONE_CHILD_CLEARTID: how `pthread_join` waits. Returns its
/// number.
fn new_thread(process: &Arc<Process>, state: &State, registers: &Registers, flags: u64, stack: u64, parent_tid: u64) -> Result<u64, Errno> {
    const CLONE_VM_SIGHAND: u64 = 0x100 | 0x800;
    if flags & CLONE_VM_SIGHAND != CLONE_VM_SIGHAND || stack == 0 {
        return Err(EINVAL);
    }
    let tid = processes::new_tid();
    if flags & CLONE_PARENT_SETTID != 0 {
        put(parent_tid, &tid)?;
    }
    let child_tid = registers.r10;
    if flags & CLONE_CHILD_SETTID != 0 {
        put(child_tid, &tid)?;
    }
    let mut copy = *registers;
    copy.rax = 0;
    copy.rsp = stack;
    let fs_base = if flags & CLONE_SETTLS != 0 { registers.r8 } else { scheduler::fs_base() };
    let blocked = threads::current().blocked.load(core::sync::atomic::Ordering::SeqCst);
    let clear_tid = if flags & CLONE_CHILD_CLEARTID != 0 { child_tid } else { 0 };
    // Counted before it runs (it may end before this call returns).
    state.threads.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    if let Err(problem) = process::start_linux_thread(process, copy, fs_base, NewThread { tid, slot: state.slot, blocked, clear_tid }) {
        state.threads.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
        return Err(if problem.contains("memory") { ENOMEM } else { EAGAIN });
    }
    Ok(tid as u64)
}

/// The most arguments and environment variables a program is given, and
/// their most bytes (Linux allows a quarter of the stack).
const MAX_STRINGS: usize = 4096;
const MAX_ARGUMENT_BYTES: usize = 256 * 1024;

/// The strings a NULL-ended array of pointers at `address` points to.
fn read_strings(address: u64) -> Result<Vec<String>, Errno> {
    let mut strings = Vec::new();
    if address == 0 {
        return Ok(strings);
    }
    let mut total = 0;
    for i in 0..=MAX_STRINGS {
        let pointer: u64 = get(address + i as u64 * 8)?;
        if pointer == 0 {
            return Ok(strings);
        }
        let text = read_cstr_up_to(pointer, MAX_ARGUMENT_BYTES as u64)?;
        total += text.len() + 1;
        if total > MAX_ARGUMENT_BYTES {
            return Err(E2BIG);
        }
        strings.push(text);
    }
    Err(E2BIG)
}

/// `execve`: runs another program in this process, the file at the path at
/// `path` (from `folder`), with the arguments and environment at `argv`
/// and `envp`. A script ("#!" and its interpreter, at its start) runs its
/// interpreter, given the script. Nothing comes back if it works: the
/// program goes on as the new one (once this call has let go of the old).
fn execve(process: &Arc<Process>, state: &State, folder: i64, path: u64, argv: u64, envp: u64) -> Result<u64, Errno> {
    // The process's other threads end first (as on Linux). Only its first
    // thread can run another program while it has others.
    if state.thread_count() > 1 {
        if scheduler::current_info().worker {
            return Err(EAGAIN);
        }
        let here = scheduler::current();
        threads::each_of(state.slot, |thread| {
            if thread != here {
                threads::THREADS[thread].must_end.store(true, core::sync::atomic::Ordering::SeqCst);
                scheduler::nudge(thread);
            }
        });
        while state.thread_count() > 1 {
            if scheduler::should_stop() {
                return Err(EINTR);
            }
            scheduler::block_for(pipes::deadline(Some(2 * MILLISECOND)));
        }
    }
    let mut asked = read_cstr(path)?;
    let mut place = path_at(process, folder, path)?;
    let mut arguments = read_strings(argv)?;
    let environment = read_strings(envp)?;
    if arguments.is_empty() {
        arguments.push(asked.clone());
    }
    // A script names its interpreter (at most a few deep: a script's
    // interpreter can be a script).
    for _ in 0..4 {
        if is_special(&place) || !fs::exists(&place) {
            return Err(ENOENT);
        }
        if fs::is_dir(&place) {
            return Err(EACCES);
        }
        if files::is_written(&place) {
            return Err(ETXTBSY);
        }
        let head = files::read_start_cached(&place, 256).map_err(errno)?;
        let Some(line) = head.strip_prefix(b"#!") else { break };
        let line = line.split(|&b| b == b'\n').next().unwrap_or_default();
        let line = core::str::from_utf8(line).map_err(|_| ENOEXEC)?.trim();
        let (interpreter, argument) = match line.split_once([' ', '\t']) {
            Some((interpreter, argument)) => (interpreter, Some(argument.trim())),
            None => (line, None),
        };
        if interpreter.is_empty() {
            return Err(ENOEXEC);
        }
        let mut new = vec![String::from(interpreter)];
        new.extend(argument.filter(|a| !a.is_empty()).map(String::from));
        new.push(asked.clone());
        new.extend(arguments.drain(..).skip(1));
        arguments = new;
        asked = String::from(interpreter);
        let from = process.cwd();
        place = paths::resolve(&fs::absolute(&from, interpreter), true)?;
    }
    let program = process::read_program(&place).map_err(|problem| match problem {
        _ if problem.starts_with("not ") || problem.contains("isn't") || problem.contains("malformed") || problem.contains("unexpected") => ENOEXEC,
        _ => errno(problem),
    })?;
    let name = asked.rsplit('/').next().unwrap_or(&asked);
    let exe = paths::seen(&place);
    let start = process::LinuxStart { argv: &arguments, env: &environment, path: &asked, file: program.cached.clone() };
    let slot = state.slot;
    let handlers = state.signals.lock().for_exec(slot);
    let exec = process::prepare_exec(process, name, &program.bytes, &start, |areas| State::new(name, &exe, slot, memory::Areas::new(areas), handlers))
        .map_err(|problem| match problem {
            _ if problem.contains("memory") => ENOMEM,
            _ if problem.contains("arguments") => E2BIG,
            _ => ENOEXEC,
        })?;
    *state.exec.lock() = Some(exec);
    Ok(0)
}

const WNOHANG: u64 = 1;
const WNOWAIT: u64 = 0x0100_0000;

/// The processor time the process has had so far.
fn times_of(state: &State) -> processes::Times {
    let ran = scheduler::program_info(processes::entry(state.slot).thread).map(|info| info.ran).unwrap_or_default();
    state.times_told.lock().follow(ran)
}

/// Fills in a `struct rusage`: the processor time (the rest isn't kept).
fn put_usage(address: u64, times: processes::Times) -> Result<(), Errno> {
    let mut usage = [0u64; 18];
    for (i, time) in [times.user, times.system].into_iter().enumerate() {
        usage[i * 2..i * 2 + 2].copy_from_slice(&[time / SECOND, time % SECOND / 1000]);
    }
    put(address, &usage)
}

/// `getrusage`: for the process, its children that ended, or this thread.
fn getrusage(state: &State, who: i32, address: u64) -> Result<u64, Errno> {
    let times = match who {
        0 => times_of(state),
        -1 => processes::entry(state.slot).children,
        1 => {
            let (user, system) = scheduler::thread_ran(scheduler::current()).unwrap_or_default().split();
            processes::Times { user, system }
        }
        _ => return Err(EINVAL),
    };
    put_usage(address, times).map(|()| 0)
}

/// `wait4`: waits for a child (`pid`: that one, -1 any, 0 one in the same
/// process group, below -1 one in that group) to end, and tells how (its
/// wait status, at `status`). WNOHANG: doesn't wait (0 if none has ended).
fn wait4(state: &State, pid: i64, status: u64, options: u64, usage: u64) -> Result<u64, Errno> {
    let which = match pid {
        -1 => processes::Which::Any,
        0 => processes::Which::Group(processes::entry(state.slot).group),
        pid if pid < -1 => processes::Which::Group(pid.unsigned_abs() as u32),
        pid => processes::Which::Pid(pid as u32),
    };
    loop {
        match processes::collect(state.slot, which, false)? {
            Some(child) => {
                if status != 0 {
                    put(status, &child.status)?;
                }
                if usage != 0 {
                    put_usage(usage, child.times)?;
                }
                return Ok(child.pid as u64);
            }
            None if options & WNOHANG != 0 => return Ok(0),
            None => {}
        }
        if signals::interrupted(state.slot) {
            return Err(ERESTART);
        }
        if scheduler::should_stop() {
            return Err(EINTR);
        }
        scheduler::block_for(None);
    }
}

/// `waitid`: the same, told as a `siginfo` (at `info`); WNOWAIT leaves the
/// child to be asked about again.
fn waitid(state: &State, kind: u64, id: u64, info: u64, options: u64, usage: u64) -> Result<u64, Errno> {
    let which = match kind {
        0 => processes::Which::Any,
        1 => processes::Which::Pid(id as u32),
        2 => processes::Which::Group(if id == 0 { processes::entry(state.slot).group } else { id as u32 }),
        _ => return Err(EINVAL),
    };
    loop {
        match processes::collect(state.slot, which, options & WNOWAIT != 0)? {
            Some(processes::Ended { pid, status: how, times }) => {
                if usage != 0 {
                    put_usage(usage, times)?;
                }
                if info != 0 {
                    let mut record = [0u8; 128];
                    let (code, value) = if how & 0x7F == 0 { (1u32, how >> 8 & 0xFF) } else { (2, how & 0x7F) };
                    record[0..4].copy_from_slice(&signals::SIGCHLD.to_le_bytes());
                    record[8..12].copy_from_slice(&code.to_le_bytes());
                    record[16..20].copy_from_slice(&pid.to_le_bytes());
                    record[20..24].copy_from_slice(&(USER_ID as u32).to_le_bytes());
                    record[24..28].copy_from_slice(&value.to_le_bytes());
                    put(info, &record)?;
                }
                return Ok(0);
            }
            None if options & WNOHANG != 0 => {
                if info != 0 {
                    put(info, &[0u8; 128])?;
                }
                return Ok(0);
            }
            None => {}
        }
        if signals::interrupted(state.slot) {
            return Err(ERESTART);
        }
        if scheduler::should_stop() {
            return Err(EINTR);
        }
        scheduler::block_for(None);
    }
}

/// Says once that the program asked for a call Genesis doesn't do yet.
fn tell(state: &State, number: u64) {
    if QUIET.contains(&number) {
        return;
    }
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

// Files and folders.

const O_WRONLY: u64 = 1;
/// In an open file's status (beside O_NONBLOCK and O_APPEND), Genesis's
/// own: it was opened to read too (O_RDWR), though it's written as it
/// goes for now (read, it's opened whole to change: see `readable`).
pub(crate) const READS_TOO: u32 = 1 << 30;
/// The same, for one opened to write only (O_WRONLY).
pub(crate) const WRITES_ONLY: u32 = 1 << 29;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = crate::files::ADDS as u64;
const O_NONBLOCK: u64 = 0o4000;
/// Each write is on the drive for good before it returns (O_DSYNC; with the
/// other bit O_SYNC, which is the same here).
const O_DSYNC: u64 = 0o10000;
const O_SYNC: u64 = 0o4010000;
const O_DIRECT: u64 = 0o40000;
const O_DIRECTORY: u64 = 0o200000;
const O_NOFOLLOW: u64 = 0o400000;
const O_NOCTTY: u64 = 0o400;
const O_CLOEXEC: u64 = 0o2000000;

/// Opens a file or folder. A file opened to write from the start (O_TRUNC,
/// or a new one) or onto its end (O_APPEND) is written a piece at a time;
/// one opened to read and write (O_RDWR), or to write into as it is, is
/// opened whole to change (`fs::FileEditor`), and written back when it's
/// closed.
fn open(process: &Process, folder: i64, address: u64, flags: u64) -> Result<u64, Errno> {
    let asked = asked_at(process, folder, address)?;
    loop {
        if let Some(descriptor) = open_now(process, &asked, flags)? {
            return Ok(descriptor);
        }
        if scheduler::should_stop() {
            return Err(EINTR);
        }
    }
}

/// `open`, once: None if another program just made, moved or deleted what
/// the name led to, so that it has to be looked up again.
fn open_now(process: &Process, asked: &str, flags: u64) -> Result<Option<u64>, Errno> {
    // A link at the end is followed, unless the program says not to, or
    // asks for a new file (O_EXCL), which it then isn't.
    let exclusive = flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL;
    let follow = flags & O_NOFOLLOW == 0 && !exclusive;
    let path = find(asked, follow)?;
    if !follow && let Ok(entry) = fs::stat(&path) && fs::link_target(&path, &entry).is_some() {
        return Err(if exclusive { EEXIST } else { ELOOP });
    }
    let writing = flags & (O_WRONLY | O_RDWR) != 0;
    // Where to ask for names, as the network said (as Windows' Linux has it).
    let resolv = (!writing && paths::seen(&path) == "/etc/resolv.conf").then(sockets::resolv_conf).flatten();
    let opened = match path.as_str() {
        _ if let Some(text) = resolv => OpenFile::Piped { data: text.into_bytes(), position: 0 },
        "/dev/null" => OpenFile::Nothing,
        "/dev/zero" => OpenFile::Zero,
        "/dev/urandom" | "/dev/random" => OpenFile::Random,
        // Shared memory by name (`shm_open`).
        _ if path.starts_with("/dev/shm/") => {
            let name = shm_name(&path).ok_or(EINVAL)?;
            let memory = memfd::open_named(name, flags & O_CREAT != 0, exclusive).map_err(|why| match why {
                memfd::NotOpened::Missing => ENOENT,
                memfd::NotOpened::Exists => EEXIST,
                memfd::NotOpened::Full => ENOSPC,
            })?;
            if flags & O_TRUNC != 0 && writing {
                memory.resize(0).map_err(refused)?;
            }
            OpenFile::Memory { memory, position: 0 }
        }
        "/dev/shm" => {
            if writing {
                return Err(EISDIR);
            }
            let mut entries = vec![dot(".", &path), dot("..", &path)];
            entries.extend(memfd::names().into_iter().map(|(name, size)| fs::Listed { name, is_dir: false, size, modified: (0, 0), marked: false, holds: None }));
            OpenFile::Folder { path, follows: None, entries, next: 0 }
        }
        _ if made_up(&path) => {
            if writing {
                return Err(EACCES);
            }
            match proc_node(process, &path, true).ok_or(ENOENT)? {
                procfs::Node::File(text) => OpenFile::Piped { data: text.into_bytes(), position: 0 },
                procfs::Node::Folder(listed) => {
                    let mut entries = vec![dot(".", &path), dot("..", &path)];
                    entries.extend(listed);
                    OpenFile::Folder { path, follows: None, entries, next: 0 }
                }
                procfs::Node::Link(_) => return Err(ELOOP),
            }
        }
        // A pseudo-terminal: a new one's master end; a terminal; the
        // terminal of the opener's session, if it's a pseudo-terminal.
        "/dev/ptmx" => return add_opened(process, pty::open_master()?, flags).map(Some),
        _ if path.starts_with("/dev/pts/") => {
            let slot = process.linux.as_ref().map_or(0, |state| state.slot);
            return add_opened(process, pty::open_terminal(&path[9..], slot, flags & O_NOCTTY == 0)?, flags).map(Some);
        }
        "/dev/pts" => {
            if writing {
                return Err(EISDIR);
            }
            let mut entries = vec![dot(".", &path), dot("..", &path)];
            entries.extend(pty::numbers().into_iter().map(|name| fs::Listed { name, is_dir: false, size: 0, modified: (0, 0), marked: false, holds: None }));
            OpenFile::Folder { path, follows: None, entries, next: 0 }
        }
        // The sound card (see linux/sound.rs).
        "/dev/snd" if sound::present() => {
            if writing {
                return Err(EISDIR);
            }
            let mut entries = vec![dot(".", &path), dot("..", &path)];
            entries.extend(sound::names().iter().map(|name| fs::Listed { name: String::from(*name), is_dir: false, size: 0, modified: (0, 0), marked: false, holds: None }));
            OpenFile::Folder { path, follows: None, entries, next: 0 }
        }
        _ if path.starts_with("/dev/snd") => sound::open(&path)?,
        // The graphics chip's render node (see linux/drm.rs).
        drm::FOLDER if drm::present() => {
            if writing {
                return Err(EISDIR);
            }
            let entries = vec![dot(".", &path), dot("..", &path), fs::Listed { name: String::from(drm::NAME), is_dir: false, size: 0, modified: (0, 0), marked: false, holds: None }];
            OpenFile::Folder { path, follows: None, entries, next: 0 }
        }
        drm::FOLDER => return Err(ENOENT),
        drm::NODE => drm::open(process.linux.as_ref().map_or("?", |state| state.name.as_str()))?,
        "/dev/tty" if let Some(terminal) = process.linux.as_ref().and_then(|state| pty::of_session(processes::entry(state.slot).session)) => {
            return add_opened(process, terminal, flags).map(Some);
        }
        "/dev/tty" if writing => OpenFile::Screen,
        "/dev/tty" => OpenFile::Keyboard,
        _ if fs::is_dir(&path) => {
            if writing {
                return Err(EISDIR);
            }
            // (Before it's listed: if it's moved just then, it isn't found.)
            let follows = fs::follow_folder(&path);
            fs::watch::done(follows.as_ref().map(fs::Claim::id), fs::watch::OPENED | fs::watch::FOLDER);
            let mut entries = vec![dot(".", &path), dot("..", &path)];
            // (Genesis's own folder on a data drive is out of reach, so it
            // isn't listed either.)
            // (Names as the program gave them: see `paths::unescape`.)
            entries.extend(fs::list(&path).map_err(errno)?.into_iter().filter(|e| !fs::is_private_in(&path, &e.name)).map(fs::Listed::from).map(|mut listed| {
                listed.name = paths::unescape(&listed.name);
                listed
            }));
            // At the top, Genesis's drives and the Linux folder's folders.
            if path == "/"
                && let Ok(linux) = fs::list(paths::LINUX_FOLDER)
            {
                entries.extend(linux.into_iter().filter(|e| !fs::is_drive(&e.name)).map(fs::Listed::from));
            }
            OpenFile::Folder { path, follows, entries, next: 0 }
        }
        _ if flags & O_DIRECTORY != 0 => return Err(if fs::exists(&path) { ENOTDIR } else { ENOENT }),
        _ => match open_file(asked, follow, &path, flags)? {
            Some(opened) => opened,
            None => return Ok(None),
        },
    };
    add_opened(process, files::shared_with(opened, 0), flags).map(Some)
}

/// Opens the file at `path`, where what the program `asked` for was found
/// (links at its end `follow`ed or not). None if it isn't there any more, or
/// another is: to be looked up again.
fn open_file(asked: &str, follow: bool, path: &str, flags: u64) -> Result<Option<OpenFile>, Errno> {
    let writing = flags & (O_WRONLY | O_RDWR) != 0;
    let (makes, empties) = (flags & O_CREAT != 0, writing && flags & O_TRUNC != 0);
    // No one makes, moves or deletes it till it's made or emptied: of two
    // programs making the same one with O_EXCL, as a lock, one alone does,
    // and only the file it finds is emptied.
    let naming = (makes || empties).then(files::names);
    if naming.is_some() && find(asked, follow)? != path {
        return Ok(None);
    }
    if !fs::exists(path) {
        if !makes {
            return Err(ENOENT);
        }
        return match OpenFile::make(path) {
            Ok(mut made) if !writing => {
                made.close().map_err(errno)?;
                OpenFile::open(path, files::READ).map(Some).map_err(errno)
            }
            Ok(made) => Ok(Some(made)),
            // (By a program of Genesis's own, just now.)
            Err(fs::THERE) => Ok(None),
            Err(problem) => Err(errno(problem)),
        };
    }
    if makes && flags & O_EXCL != 0 {
        return Err(EEXIST);
    }
    if !empties {
        drop(naming);
    }
    // Emptied (O_TRUNC), or added to its end: it's written as it goes, even
    // opened to read too (there's nothing to read yet; reading, or going
    // back into it, opens it whole to change: a library apk unpacks may be
    // bigger than that can hold). To read or write into as it is: opened
    // whole to change.
    let opened = match (writing, empties || flags & O_APPEND != 0) {
        (false, _) => OpenFile::open(path, files::READ),
        (true, true) => OpenFile::open_to_write(path, !empties),
        (true, false) => OpenFile::edit(path),
    };
    match opened {
        // (A link took its place since it was looked up.)
        Ok(opened) if !empties && opened.is_link() => Ok(None),
        Ok(opened) => Ok(Some(opened)),
        // (Deleted, or moved, since.)
        Err(_) if makes && !fs::exists(path) => Ok(None),
        Err(problem) => Err(errno(problem)),
    }
}

/// Gives the process a descriptor for a file just opened, with the status
/// and close-on-exec flags `open` was given.
fn add_opened(process: &Process, file: Shared, flags: u64) -> Result<u64, Errno> {
    let access = match flags & 3 {
        O_RDWR => READS_TOO,
        O_WRONLY => WRITES_ONLY,
        _ => 0,
    };
    file.set_status((flags & (O_NONBLOCK | O_APPEND | O_SYNC)) as u32 | access);
    let mut files = process.files.lock();
    let descriptor = files.add_shared(file, 0).map_err(errno)?;
    files.set_close_on_exec(descriptor, flags & O_CLOEXEC != 0);
    Ok(descriptor)
}

/// "." or ".." in a folder's listing.
fn dot(name: &str, _folder: &str) -> fs::Listed {
    fs::Listed { name: String::from(name), is_dir: true, size: 0, modified: (0, 0), marked: false, holds: None }
}

/// 0 if there's a file or folder at `path`.
fn exists(process: &Process, path: &str) -> Result<u64, Errno> {
    if fs::exists(path) || special_exists(path) || proc_node(process, path, true).is_some() { Ok(0) } else { Err(ENOENT) }
}

/// Whether what Genesis makes up at `path` is a folder.
fn is_folder(process: &Process, path: &str) -> bool {
    matches!(path, "/" | "/dev/shm" | "/dev/pts" | "/dev/snd") || matches!(proc_node(process, path, true), Some(procfs::Node::Folder(_)))
}

/// The owner, permissions or times of what's at `path` are set: FAT keeps
/// none, so nothing changes, but who watches it is told.
fn set_attributes(process: &Process, path: &str) -> Result<u64, Errno> {
    exists(process, path)?;
    fs::watch::attributes_set(path);
    Ok(0)
}

/// The same, for an open file.
fn set_attributes_of(process: &Process, descriptor: u64) -> Result<u64, Errno> {
    if let Some(path) = file(process, descriptor)?.lock().place() {
        fs::watch::attributes_set(&path);
    }
    Ok(0)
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
    // Shared memory's name (`shm_unlink`).
    if let Some(name) = shm_name(path) {
        return if memfd::unlink_named(name) { Ok(0) } else { Err(ENOENT) };
    }
    if !fs::exists(path) {
        return Err(ENOENT);
    }
    match (folder, fs::is_dir(path)) {
        (true, false) => Err(ENOTDIR),
        (false, true) => Err(EISDIR),
        (false, false) => files::unlink(path).map(|()| 0).map_err(errno),
        (true, true) => fs::remove(path).map(|()| 0).map_err(errno),
    }
}

/// capget and capset: a program's capabilities (root's powers, in parts),
/// of which it has none (Genesis has no root): what it's asked for, as
/// Linux's version 1, 2 or 3 lays them out (a version it doesn't know is
/// told the one it should use). Setting none is all that may be done.
fn capabilities(header: u64, data: u64, set: bool) -> Result<u64, Errno> {
    const V1: u32 = 0x1998_0330;
    const V2: u32 = 0x2007_1026;
    const V3: u32 = 0x2008_0522;
    let version: u32 = get(header)?;
    let words = match version {
        V1 => 1,
        V2 | V3 => 2,
        _ => {
            put(header, &V3)?;
            return if data == 0 && !set { Ok(0) } else { Err(EINVAL) };
        }
    };
    if data == 0 {
        return if set { Err(EFAULT) } else { Ok(0) };
    }
    // Each word: effective, permitted, inheritable.
    for word in 0..words {
        let at = data + word * 12;
        if set {
            let asked: [u32; 3] = get(at)?;
            if asked != [0; 3] {
                return Err(EPERM);
            }
        } else {
            put(at, &[0u32; 3])?;
        }
    }
    Ok(0)
}

/// Renames or moves, replacing a file already at `to` (as Linux does).
fn rename(from: &str, to: &str, replacing: bool) -> Result<u64, Errno> {
    if !fs::exists(from) {
        return Err(ENOENT);
    }
    if from == to {
        return Ok(0);
    }
    // (A folder into itself.)
    let (inner, outer) = (to.as_bytes(), from.as_bytes());
    if fs::is_dir(from) && inner.len() > outer.len() && inner[outer.len()] == b'/' && inner[..outer.len()].eq_ignore_ascii_case(outer) {
        return Err(EINVAL);
    }
    if fs::exists(to) && !from.eq_ignore_ascii_case(to) {
        match (fs::is_dir(from), fs::is_dir(to)) {
            (true, true) => return Err(ENOTEMPTY),
            (false, true) => return Err(EISDIR),
            (true, false) => return Err(ENOTDIR),
            (false, false) => {}
        }
    }
    // (Even if programs have either open: they go on using the one they
    // opened.)
    files::rename(from, to, replacing).map(|()| 0).map_err(errno)
}

fn access(process: &Process, folder: i64, address: u64, mode: u64) -> Result<u64, Errno> {
    let path = path_at(process, folder, address)?;
    if special_exists(&path) || proc_node(process, &path, true).is_some() {
        return Ok(0);
    }
    if is_special(&path) {
        return Err(ENOENT);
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

fn readlink(process: &Process, folder: i64, address: u64, buffer: u64, size: u64) -> Result<u64, Errno> {
    let path = link_at(process, folder, address)?;
    let target = match proc_node(process, &path, false) {
        Some(procfs::Node::Link(target)) => target,
        _ if made_up(&path) => return Err(EINVAL),
        _ => {
            let entry = fs::stat(&path).map_err(errno)?;
            fs::link_target(&path, &entry).ok_or(EINVAL)?
        }
    };
    let count = (target.len() as u64).min(size);
    usercopy::write(buffer, &target.as_bytes()[..count as usize]).map_err(errno)?;
    Ok(count)
}

/// Makes a symbolic link to `target` (any text: it's only looked at when
/// it's followed).
fn symlink(process: &Process, target: u64, folder: i64, address: u64) -> Result<u64, Errno> {
    let target = read_cstr(target)?;
    if target.is_empty() {
        return Err(ENOENT);
    }
    let _naming = files::names();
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
        OpenFile::Reading { .. } | OpenFile::Editing { .. } | OpenFile::Writing(_) | OpenFile::Piped { .. } | OpenFile::Nothing | OpenFile::Memory { .. } => {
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
        _ => Err(ESPIPE),
    }
}

/// Copies from one open file to another (`cp` does this), through the
/// kernel: from `offset`'s position if it's given (updating it, not the
/// file's), else from the file's.
fn sendfile(process: &Process, to: u64, from: u64, offset: u64, count: u64) -> Result<u64, Errno> {
    let (source, target) = (file(process, from)?, file(process, to)?);
    readable(&source, &mut source.lock())?;
    if !access_of(&target).1 {
        return Err(EBADF);
    }
    let mut at = if offset != 0 { get::<u64>(offset)? } else { source.lock().position().map_err(|_| EINVAL)? };
    let mut piece = vec![0u8; count.min(MAX_TRANSFER) as usize];
    let mut done = 0;
    while done < count {
        let want = (count - done).min(piece.len() as u64) as usize;
        let got = match &mut *source.lock() {
            OpenFile::Reading { file, .. } => file.read_at(at, &mut piece[..want]).map_err(errno)?,
            OpenFile::Editing { file, .. } => file.read_at(at, &mut piece[..want]),
            _ => return Err(EINVAL),
        };
        if got == 0 {
            break;
        }
        target.write(&piece[..got]).map_err(errno)?;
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
    let size = size.min(1 << 20);
    check_user_memory(address, size, true).map_err(errno)?;
    let mut buffer = vec![0; size as usize];
    let file = file(process, descriptor)?;
    let mut file = file.lock();
    let (place, claim) = (file.place(), file.claim());
    let OpenFile::Folder { entries, next, .. } = &mut *file else {
        return Err(ENOTDIR);
    };
    let path = place.as_deref().unwrap_or("/");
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
    usercopy::write(address, &buffer[..used]).map_err(errno)?;
    if used > 0 {
        fs::watch::done(claim, fs::watch::READ | fs::watch::FOLDER);
    }
    Ok(used as u64)
}

/// A file's number (st_ino): see `fs::number`.
fn inode(path: &str) -> u64 {
    fs::number(path)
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
    // (The user's alone: there's no one else on Genesis to share them
    // with, and a program may insist on that, as wineserver does of its
    // folder.)
    let base = match (is_dir, name.contains('.')) {
        (true, _) => 0o040700,
        (false, false) => 0o100700,
        (false, true) => 0o100600,
    };
    if writable { base } else { base & !0o222 }
}

fn stat_path(process: &Process, folder: i64, address: u64, buffer: u64, follow: bool) -> Result<u64, Errno> {
    let (path, there) = look(&asked_at(process, folder, address)?, follow)?;
    let record = match path.as_str() {
        "/dev/null" => stat_record(0o020666, 0, 0, 3, 0x103),
        "/dev/zero" => stat_record(0o020666, 0, 0, 8, 0x105),
        "/dev/urandom" | "/dev/random" => stat_record(0o020666, 0, 0, 9, 0x109),
        _ if made_up(&path) => match proc_node(process, &path, follow).ok_or(ENOENT)? {
            procfs::Node::File(text) => stat_record(0o100444, text.len() as u64, 0, inode(&path), 0),
            procfs::Node::Folder(_) => stat_record(0o040555, 0, 0, inode(&path), 0),
            procfs::Node::Link(target) => stat_record(0o120777, target.len() as u64, 0, inode(&path), 0),
        },
        "/dev/tty" => stat_record(0o020620, 0, 0, 4, 0x500),
        "/dev/ptmx" => stat_record(0o020666, 0, 0, 10, 0x502),
        "/dev/pts" => stat_record(0o040755, 0, 0, inode(&path), 0),
        _ if path.starts_with("/dev/pts/") => {
            let number: u64 = path[9..].parse().map_err(|_| ENOENT)?;
            if !special_exists(&path) {
                return Err(ENOENT);
            }
            stat_record(0o020620, 0, 0, inode(&path), 0x8800 + number)
        }
        "/dev/shm" => stat_record(0o041777, 0, 0, inode(&path), 0),
        _ if path.starts_with("/dev/snd") && !special_exists(&path) => return Err(ENOENT),
        "/dev/snd" => stat_record(0o040755, 0, 0, inode(&path), 0),
        sound::CONTROL => stat_record(0o020666, 0, 0, inode(&path), sound::CONTROL_DEVICE),
        drm::FOLDER | drm::NODE if !drm::present() => return Err(ENOENT),
        drm::FOLDER => stat_record(0o040755, 0, 0, inode(&path), 0),
        drm::NODE => stat_record(0o020666, 0, 0, inode(&path), drm::DEVICE),
        sound::PLAYBACK => stat_record(0o020666, 0, 0, inode(&path), sound::PLAYBACK_DEVICE),
        _ if path.starts_with("/dev/shm/") => stat_record(0o100600, memfd::named_size(shm_name(&path).ok_or(ENOENT)?).ok_or(ENOENT)?, 0, inode(&path), 0),
        _ => {
            // (If nothing is there, why.)
            let entry = there.map_or_else(|| fs::stat(&path).map_err(errno), Ok)?;
            match (!follow).then(|| fs::link_target(&path, &entry)).flatten() {
                Some(target) => stat_record(0o120777, target.len() as u64, fat_seconds(entry.modified), inode(&path), 0),
                // A socket's file (see linux/unix.rs).
                None if fs::socket_id(&path, &entry).is_some() => stat_record(0o140755, 0, fat_seconds(entry.modified), inode(&path), 0),
                None => stat_record(mode_for(&path, entry.is_dir), entry.size, fat_seconds(entry.modified), inode(&path), 0),
            }
        }
    };
    put(buffer, &record).map(|()| 0)
}

fn fstat(process: &Process, descriptor: u64, buffer: u64) -> Result<u64, Errno> {
    let file = file(process, descriptor)?;
    // When a file opened from a path was last changed, as stat says (0 if
    // it's gone): a program checks a cache it reads is newer than what it
    // was made from so (fontconfig threw away every cache, its time 0, and
    // looked at every font again in every program, each of Wine's too).
    let modified = |path: &str| fs::stat(path).map_or(0, |entry| fat_seconds(entry.modified));
    let opened = file.lock();
    // (By where it is now: it's the same file wherever it's moved.)
    let place = opened.place().unwrap_or_default();
    let number = opened.number().unwrap_or_else(|| inode(&place));
    let record = match &*opened {
        OpenFile::Keyboard | OpenFile::Screen => stat_record(0o020620, 0, 0, 4, 0x8800),
        OpenFile::Nothing => stat_record(0o020666, 0, 0, 3, 0x103),
        OpenFile::Zero => stat_record(0o020666, 0, 0, 8, 0x105),
        OpenFile::Random => stat_record(0o020666, 0, 0, 9, 0x109),
        OpenFile::Piped { data, .. } => stat_record(0o010600, data.len() as u64, 0, 5, 0),
        OpenFile::Caught(_) => stat_record(0o010600, 0, 0, 6, 0),
        // (The same file has the same number, as a loader checks it hasn't
        // loaded a library already.)
        OpenFile::Reading { file, .. } => stat_record(mode_for(&place, false), file.size(), modified(&place), number, 0),
        // (Being written: now.)
        OpenFile::Writing(file) => stat_record(mode_for(&place, false), file.size(), realtime(), number, 0),
        OpenFile::Editing { file, .. } => stat_record(mode_for(&place, false), file.size(), modified(&place), number, 0),
        OpenFile::Folder { .. } => stat_record(0o040700, 0, modified(&place), number, 0),
        OpenFile::PipeIn(end) => stat_record(0o010600, end.0.available() as u64, 0, Arc::as_ptr(&end.0) as u64, 0),
        OpenFile::PipeOut(end) => stat_record(0o010600, 0, 0, Arc::as_ptr(&end.0) as u64, 0),
        OpenFile::Socket(socket) => stat_record(0o140777, 0, 0, Arc::as_ptr(socket) as u64, 0),
        OpenFile::Memory { memory, .. } => stat_record(0o100777, memory.size(), 0, Arc::as_ptr(memory) as u64, 0),
        OpenFile::Epoll(epoll) => stat_record(0o600, 0, 0, Arc::as_ptr(epoll) as u64, 0),
        OpenFile::Counter(counter) => stat_record(0o600, 0, 0, Arc::as_ptr(counter) as u64, 0),
        OpenFile::Timer(timer) => stat_record(0o600, 0, 0, Arc::as_ptr(timer) as u64, 0),
        OpenFile::Watcher(watcher) => stat_record(0o600, 0, 0, Arc::as_ptr(watcher) as u64, 0),
        OpenFile::PtyMaster(_) => stat_record(0o020666, 0, 0, 10, 0x502),
        OpenFile::PtySlave(slave) => stat_record(0o020620, 0, 0, 0x8800 + slave.0.number as u64, 0x8800 + slave.0.number as u64),
        OpenFile::SoundControl => stat_record(0o020666, 0, 0, inode(sound::CONTROL), sound::CONTROL_DEVICE),
        OpenFile::SoundPcm(_) => stat_record(0o020666, 0, 0, inode(sound::PLAYBACK), sound::PLAYBACK_DEVICE),
        OpenFile::RenderNode(_) => stat_record(0o020666, 0, 0, inode(drm::NODE), drm::DEVICE),
        OpenFile::Closed => return Err(EBADF),
    };
    put(buffer, &record).map(|()| 0)
}

/// `statfs`: the drive a place is on: FAT's kind, its size and free space
/// in clusters, names' longest.
fn statfs(place: &str, buffer: u64) -> Result<u64, Errno> {
    const MSDOS_SUPER_MAGIC: u64 = 0x4D44;
    const ST_RDONLY: u64 = 1;
    // /proc and /dev: a drive of nothing.
    let (block, total, free, read_only) = fs::free_space(place).unwrap_or((4096, 0, 0, true));
    let fsid = inode(place.split('/').nth(1).unwrap_or("")) & 0xFFFF_FFFF;
    let record: [u64; 15] = [MSDOS_SUPER_MAGIC, block, total, free, free, 0, 0, fsid, 255, block, if read_only { ST_RDONLY } else { 0 }, 0, 0, 0, 0];
    put(buffer, &record).map(|()| 0)
}

/// `ioctl`: for every open file, whether it waits (FIONBIO) and closes
/// when another program runs (FIOCLEX); the terminal's settings, size and
/// process group (see `terminal`; a program asks whether its output is a
/// terminal this way); what a pipe has to read.
fn ioctl(process: &Process, state: &State, descriptor: u64, request: u64, argument: u64) -> Result<u64, Errno> {
    const FIONREAD: u64 = 0x541B;
    const FIONBIO: u64 = 0x5421;
    const FIONCLEX: u64 = 0x5450;
    const FIOCLEX: u64 = 0x5451;
    // The request is a C `int` to Linux (an `unsigned int` in the kernel):
    // musl passes it sign-extended, so one with its top bit set (ALSA's
    // that read, TIOCGPTN) comes with the upper half all ones.
    let request = request & 0xFFFF_FFFF;
    let file = file(process, descriptor)?;
    match request {
        FIONBIO => {
            let on: u32 = get(argument)?;
            let status = file.status() & !(O_NONBLOCK as u32);
            file.set_status(status | if on != 0 { O_NONBLOCK as u32 } else { 0 });
            return Ok(0);
        }
        FIOCLEX | FIONCLEX => {
            process.files.lock().set_close_on_exec(descriptor, request == FIOCLEX);
            return Ok(0);
        }
        _ => {}
    }
    match kind(&file) {
        Kind::Terminal => terminal::ioctl(state.slot, request, argument),
        Kind::Pty(pty, master) => pty::Pty::ioctl(&pty, process, state.slot, master, request, argument),
        Kind::Sound(Some(pcm)) => pcm.ioctl(request, argument, file.status() & O_NONBLOCK as u32 != 0, state.slot),
        Kind::Sound(None) => sound::control_ioctl(request, argument),
        Kind::RenderNode(client) => drm::ioctl(&client, process, state.slot, request, argument),
        Kind::Watcher(watcher) if request == FIONREAD => put(argument, &(inotify::available(&watcher) as u32)).map(|()| 0),
        Kind::Pipe(pipe) if request == FIONREAD => put(argument, &(pipe.available() as u32)).map(|()| 0),
        Kind::Socket(socket) if request == FIONREAD => put(argument, &(sockets::available(&socket) as u32)).map(|()| 0),
        _ => Err(ENOTTY),
    }
}

/// Whether `file` was opened to read, and to write.
fn access_of(file: &Shared) -> (bool, bool) {
    match &*file.lock() {
        _ if file.status() & READS_TOO != 0 => (true, true),
        _ if file.status() & WRITES_ONLY != 0 => (false, true),
        OpenFile::Writing(_) | OpenFile::Screen | OpenFile::Caught(_) | OpenFile::PipeOut(_) => (false, true),
        OpenFile::Editing { file, .. } => (true, file.writes()),
        OpenFile::Nothing | OpenFile::Socket(_) | OpenFile::Memory { .. } | OpenFile::Epoll(_) | OpenFile::Counter(_) | OpenFile::Timer(_) | OpenFile::PtyMaster(_) | OpenFile::PtySlave(_) | OpenFile::SoundControl | OpenFile::SoundPcm(_) | OpenFile::RenderNode(_) => (true, true),
        _ => (true, false),
    }
}

/// The running process has closed `files` (another program runs in it).
pub fn files_closed(files: Vec<Shared>) {
    let pid = scheduler::current_process().and_then(|process| process.linux.as_ref().map(|state| processes::entry(state.slot).pid));
    if let Some(pid) = pid {
        files.iter().for_each(|file| locks::closed(pid, file));
    }
}

fn fcntl(process: &Process, descriptor: u64, command: u64, argument: u64) -> Result<u64, Errno> {
    const FD_CLOEXEC: u64 = 1;
    let file = file(process, descriptor)?;
    match command {
        // F_DUPFD, F_DUPFD_CLOEXEC
        0 | 1030 => {
            let mut files = process.files.lock();
            let copy = files.add_shared(file, argument as usize).map_err(errno)?;
            files.set_close_on_exec(copy, command == 1030);
            Ok(copy)
        }
        // F_GETFD, F_SETFD: whether it closes when another program runs.
        1 => Ok(if process.files.lock().closes_on_exec(descriptor) { FD_CLOEXEC } else { 0 }),
        2 => {
            process.files.lock().set_close_on_exec(descriptor, argument & FD_CLOEXEC != 0);
            Ok(0)
        }
        // F_GETFL: how it was opened, and whether it waits.
        3 => {
            let access = match access_of(&file) {
                (true, true) => O_RDWR,
                (false, true) => O_WRONLY,
                _ => 0,
            };
            Ok(access | (file.status() & !(READS_TOO | WRITES_ONLY)) as u64)
        }
        // F_SETFL: whether it waits (and adds at the end).
        4 => {
            file.set_status((argument & (O_NONBLOCK | O_APPEND)) as u32 | (file.status() & (READS_TOO | WRITES_ONLY | O_SYNC as u32)));
            Ok(0)
        }
        // F_GETLK, F_SETLK, F_SETLKW, and an opening's: see `locks`.
        5..=7 | 36..=38 => {
            let slot = process.linux.as_ref().map_or(0, |state| state.slot);
            locks::fcntl(slot, processes::entry(slot).pid, &file, access_of(&file), command, argument)
        }
        // Who hears of input (F_SETOWN, F_GETOWN).
        8 | 9 => Ok(0),
        // F_GETPIPE_SZ
        1032 => Ok(64 * 1024),
        // F_ADD_SEALS, F_GET_SEALS: on shared memory only.
        1033 | 1034 => match &*file.lock() {
            OpenFile::Memory { memory, .. } if command == 1034 => Ok(memory.seals() as u64),
            OpenFile::Memory { memory, .. } => if memory.add_seals(argument as u32) { Ok(0) } else { Err(EPERM) },
            _ => Err(EINVAL),
        },
        _ => Err(EINVAL),
    }
}

// Time, and the rest.

/// The time now by the PC's clock, in seconds since 1970.
fn realtime() -> u64 {
    rtc::nanoseconds() / SECOND
}

/// A `timespec` (seconds and nanoseconds) in nanoseconds.
fn nanoseconds_of([seconds, nanos]: [u64; 2]) -> u64 {
    seconds.saturating_mul(SECOND).saturating_add(nanos)
}

/// What Linux counts processor time in for `times` and /proc.
const HUNDREDTH: u64 = SECOND / 100;

/// A wait given in milliseconds, in nanoseconds: none if it's negative.
fn milliseconds(wait: u64) -> Option<u64> {
    (wait as i32 >= 0).then_some(wait as i32 as u64 * MILLISECOND)
}

/// What Linux's clock number `which` says, in nanoseconds.
fn clock(state: &State, which: u64) -> Result<u64, Errno> {
    match which {
        // CLOCK_REALTIME, its coarse kind, and the one that would wake the
        // computer.
        0 | 5 | 8 => Ok(rtc::nanoseconds()),
        // Monotonic, raw, coarse.
        1 | 4 | 6 => Ok(time::nanoseconds()),
        // The process's processor time, and the thread's.
        2 => Ok(processor_time(state, state.slot, 2)),
        3 => Ok(scheduler::thread_ran(scheduler::current()).unwrap_or_default().time),
        // CLOCK_BOOTTIME, which goes on while the computer sleeps, and the
        // one that would wake it.
        7 | 9 => Ok(time::with_sleep()),
        // Another's (`clock_getcpuclockid`, `pthread_getcpuclockid`): its
        // number (0: one's own), all bits turned, then whether that's a
        // thread's, and which kind: both, the program's own code only, or
        // both counted to the nanosecond (as all are here).
        _ if (which as i32) < 0 && which & 3 != 3 => {
            let number = !(which as i32 >> 3) as u32;
            let (of_thread, kind) = (which & 4 != 0, which & 3);
            let thread = match number {
                0 => scheduler::current(),
                _ => threads::find(number).ok_or(EINVAL)?,
            };
            let slot = threads::slot_of(thread).ok_or(EINVAL)?;
            match of_thread {
                true if slot != state.slot => Err(EINVAL),
                true => {
                    let ran = scheduler::thread_ran(thread).unwrap_or_default();
                    Ok(if kind == 1 { ran.split().0 } else { ran.time })
                }
                false => Ok(processor_time(state, slot, kind)),
            }
        }
        _ => Err(EINVAL),
    }
}

/// How long the process at `slot` has had a processor (`kind` 1: in its own
/// code).
fn processor_time(state: &State, slot: usize, kind: u64) -> u64 {
    if slot == state.slot && kind == 1 {
        return times_of(state).user;
    }
    let ran = scheduler::program_info(processes::entry(slot).thread).map(|info| info.ran).unwrap_or_default();
    if kind == 1 { ran.split().0 } else { ran.time }
}

/// `membarrier`: every core running the program sees its memory as this
/// thread left it, in order, before the call returns (a C library uses it
/// rather than signalling each thread). Every other core takes an
/// interrupt, which orders what it does around it.
fn membarrier(command: u64) -> Result<u64, Errno> {
    const QUERY: u64 = 0;
    const GLOBAL: u64 = 1;
    const PRIVATE_EXPEDITED: u64 = 8;
    const REGISTER_PRIVATE_EXPEDITED: u64 = 16;
    match command {
        QUERY => Ok(GLOBAL | PRIVATE_EXPEDITED | REGISTER_PRIVATE_EXPEDITED),
        REGISTER_PRIVATE_EXPEDITED => Ok(0),
        GLOBAL | PRIVATE_EXPEDITED => {
            ram::flush_everywhere(0, 0);
            Ok(0)
        }
        _ => Err(EINVAL),
    }
}

/// `futex`: waiting on a word in memory (until a value changes), and
/// waking those waiting: what C libraries' locks, condition variables and
/// `pthread_join` are made of.
#[allow(clippy::too_many_arguments)]
fn futex(state: &State, address: u64, operation: u64, value: u64, timeout: u64, other: u64, third: u64) -> Result<u64, Errno> {
    // (Shared memory another program touched first: its page has to be
    // there to tell whose word it is.)
    if process::read_word(cpu::read_cr3(), address).is_none() {
        let _ = get::<u32>(address);
    }
    match operation & 0x7F {
        // FUTEX_WAIT, FUTEX_WAIT_BITSET
        0 | 9 => {
            let wait = if timeout == 0 {
                None
            } else {
                let wait = nanoseconds_of(get(timeout)?);
                // WAIT_BITSET's time is when, not how long.
                match operation & 0x7F {
                    9 => Some(wait.saturating_sub(clock(state, if operation & 256 != 0 { 0 } else { 1 })?)),
                    _ => Some(wait),
                }
            };
            let deadline = pipes::deadline(wait);
            match scheduler::futex_wait(address, value as u32, deadline).map_err(errno)? {
                scheduler::FutexWait::Woken => Ok(0),
                scheduler::FutexWait::Changed => Err(EAGAIN),
                // Cut short by a signal for this thread: EINTR. Woken for
                // something else (a wake meant for another wait it once
                // made): 0, as Linux allows, and the C library looks again;
                // EINTR there would tell it a signal came (a semaphore wait
                // would give up). Out of time only once the time is up.
                scheduler::FutexWait::TimedOut if signals::interrupted(state.slot) => Err(EINTR),
                scheduler::FutexWait::TimedOut if deadline.is_none_or(|until| interrupts::ticks() < until) => Ok(0),
                scheduler::FutexWait::TimedOut => Err(ETIMEDOUT),
            }
        }
        // FUTEX_WAKE, FUTEX_WAKE_BITSET
        1 | 10 => Ok(scheduler::futex_wake(address, value)),
        // FUTEX_REQUEUE, FUTEX_CMP_REQUEUE: wakes `value` waiters, and
        // moves up to `timeout` (a count here) to the word at `other`. They
        // aren't moved but woken too: waking more than asked is allowed (a
        // condition variable's waiters look again).
        3 | 4 => {
            if operation & 0x7F == 4 && get::<u32>(address)? != third as u32 {
                return Err(EAGAIN);
            }
            let _ = other;
            Ok(scheduler::futex_wake(address, value.saturating_add(timeout.min(u32::MAX as u64))))
        }
        // FUTEX_WAKE_OP: changes the word at `other` as `third` says, wakes
        // `value` waiters on `address`, and, if the word's old value passes
        // `third`'s test, `timeout` (a count) on `other`.
        5 => {
            if !other.is_multiple_of(4) {
                return Err(EINVAL);
            }
            let (op, test) = ((third >> 28) & 0xF, (third >> 24) & 0xF);
            let mut argument = ((third >> 12) & 0xFFF) as u32;
            let against = (third & 0xFFF) as u32;
            if op & 8 != 0 {
                argument = 1 << argument.min(31);
            }
            // Changed atomically (another thread may change it too).
            let mut old = get::<u32>(other)?;
            loop {
                let new = match op & 7 {
                    0 => argument,
                    1 => old.wrapping_add(argument),
                    2 => old | argument,
                    3 => old & !argument,
                    _ => old ^ argument,
                };
                match usercopy::exchange(other, old, new).map_err(|_| EFAULT)? {
                    found if found == old => break,
                    found => old = found,
                }
            }
            let passes = match test {
                0 => old == against,
                1 => old != against,
                2 => old < against,
                3 => old <= against,
                4 => old > against,
                _ => old >= against,
            };
            let mut woken = scheduler::futex_wake(address, value);
            if passes {
                woken += scheduler::futex_wake(other, timeout.min(u32::MAX as u64));
            }
            Ok(woken)
        }
        // Priority-inheriting locks (LOCK_PI, UNLOCK_PI, TRYLOCK_PI, the
        // requeues to them, LOCK_PI2): not here. Said as EOPNOTSUPP, which
        // musl passes on when asked for such a mutex (it tries LOCK_PI to
        // see), and programs take for "not supported" (glibc says ENOTSUP
        // on a Linux without them): libpulse aborted on ENOSYS, and with
        // it Wine's sound.
        6..=8 | 11..=13 => Err(EOPNOTSUPP),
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
    record[0..8].copy_from_slice(&(time::with_sleep() / SECOND).to_le_bytes());
    record[32..40].copy_from_slice(&stats.total.to_le_bytes());
    record[40..48].copy_from_slice(&stats.free.to_le_bytes());
    record[80..82].copy_from_slice(&(processes::all().len() as u16).to_le_bytes()); // procs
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
        7 => files::MAX_OPEN as u64, // RLIMIT_NOFILE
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
pub fn initial_stack(elf: &Elf, bias: u64, entry: u64, loader: u64, start: &process::LinuxStart, top: u64) -> Result<(Vec<u8>, u64), &'static str> {
    let (argv, environment) = (start.argv, start.env);

    // The strings, from the top down: what the pointers point at.
    let mut strings: Vec<u8> = Vec::new();
    let mut offsets = Vec::new();
    for text in argv.iter().chain(environment.iter()).map(String::as_str).chain(["x86_64", start.path]) {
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
        (31, address(platform + 1)), // AT_EXECFN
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

/// The environment a program Genesis's terminal runs starts with.
pub fn environment() -> Vec<String> {
    [
        "HOME=/data",
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/data/bin:/data",
        "TERM=xterm-256color",
        "USER=genesis",
        "LANG=C.UTF-8",
        "SHELL=/bin/sh",
        // Where the desktop's Wayland server is: /run/wayland-0.
        "XDG_RUNTIME_DIR=/run",
        "WAYLAND_DISPLAY=wayland-0",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// Splits a command line's arguments at spaces, keeping what's in quotes
/// ("like this" or 'this') together.
pub fn split_arguments(line: &str) -> Vec<String> {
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
