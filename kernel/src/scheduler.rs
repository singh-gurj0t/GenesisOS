//! Threads and the scheduler. Every thread has its own kernel stack, and
//! each core's timer interrupt moves that core between threads every few
//! milliseconds (preemptive multitasking), so no thread can hog the
//! machine. All cores share one list of threads; each also has an idle
//! thread of its own for when nothing else is ready.
//!
//! A program starts with one thread and may start more (`spawn_worker`),
//! which share its memory. They can wait for each other with `join` and
//! on words in their memory with `futex_wait` and `futex_wake`. Each
//! program thread has its own vector registers, which a core saves and
//! loads when it switches threads (see `vectors`).
//!
//! Rules that keep this safe:
//! - The scheduler lock is only taken with interrupts off, so whoever holds
//!   it can't be interrupted, and interrupt handlers can always take it.
//! - Nothing is allocated or freed under the lock: the heap lock may belong
//!   to a thread that isn't running.
//! - A thread a core is switching away from isn't picked up by another core
//!   until its registers are saved (`on_cpu`).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::format;
use alloc::sync::Arc;
use core::arch::naked_asm;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering::*};

use common::layout::BOOT_STACK_TOP;
use spin::Mutex;

use crate::memory::{self, KernelStack};
use crate::process::{self, Process};
use crate::smp::{self, Cpu};
use crate::vectors::{self, VectorState};
use crate::{cpu, gdt, interrupts, syscall};

pub type ThreadId = usize;

pub const MAX_THREADS: usize = 128;
const NAME_LEN: usize = 16;
/// Timer ticks a thread may run before others get a turn.
/// How long a thread runs before the next gets a turn: 20 ms, in ticks.
const TIME_SLICE: u64 = 20 * interrupts::TIMER_HZ / 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Running,
    /// Waiting for `wake`.
    Blocked,
    Sleeping { until: u64 },
    Exited { code: i64 },
}

pub struct Thread {
    name: [u8; NAME_LEN],
    state: State,
    /// Where `switch_context` left the stack pointer when it switched away.
    saved_rsp: u64,
    /// `None` for the boot thread, which keeps the bootloader's stack.
    _stack: Option<KernelStack>,
    kernel_stack_top: u64,
    /// Physical address of the thread's page tables.
    address_space: u64,
    /// The program this thread runs, if any; freed along with the thread.
    process: Option<Arc<Process>>,
    /// The thread waiting for this one to exit.
    waiter: Option<ThreadId>,
    /// Nobody will wait for it, so the cleanup thread frees it.
    detached: bool,
    /// A wake arrived while the thread wasn't blocked.
    wake_pending: bool,
    /// Set while a core runs this thread or is still switching away from it.
    on_cpu: AtomicBool,
    /// The core it runs (or last ran) on.
    cpu: usize,
    /// For an idle thread: the one core it belongs to.
    idle_for: Option<usize>,
    /// Timer ticks it was running when they came: its share of the
    /// processor, in milliseconds.
    cpu_ticks: u64,
    /// When it started, in ticks.
    started: u64,
    /// A program thread's vector registers, while another thread runs on
    /// its core (`None` for the kernel's threads, which keep nothing there).
    vectors: Option<VectorState>,
    /// A thread a program started for itself, besides its first.
    worker: bool,
    /// The word it waits on in `futex_wait`: its address space and address.
    /// Cleared by `futex_wake`, which is how the thread knows it was woken.
    futex: Option<(u64, u64)>,
    /// Its FS segment's base: a Linux program's thread-local storage.
    fs_base: u64,
    /// Its GS segment's base, in user mode (Wine keeps a Windows thread's
    /// TEB there, where Windows code looks for it).
    gs_base: u64,
    /// Its thread-local segments (`set_thread_area`), for its core's table.
    tls: [u64; gdt::TLS_ENTRIES],
    /// The selector its own code left in FS, as it left its core: 0, or one
    /// of its segments (32-bit code reaches Wine's 32-bit TEB through FS).
    fs_selector: u16,
    /// What it left in DS and ES, which 32-bit code uses (Wine loads its
    /// data segment there): a thread's own, as on Linux, not its core's.
    data_selectors: [u16; 2],
    /// It runs a Linux program, whose system calls are Linux's.
    linux: bool,
    /// Waiting in `block_for`: `wake` ends the wait even if it has a time
    /// limit (a sleep that something else may cut short: a signal, say).
    interruptible: bool,
}

impl Thread {
    /// Whether any core may start running it now.
    fn can_run(&self) -> bool {
        self.state == State::Ready && self.idle_for.is_none() && !self.on_cpu.load(Acquire)
    }

    /// Whether it has ended with nobody to wait for it: the cleanup
    /// thread's to free.
    fn is_left(&self) -> bool {
        self.detached && matches!(self.state, State::Exited { .. })
    }
}

#[derive(Clone, Copy)]
pub struct ThreadInfo {
    pub id: ThreadId,
    name: [u8; NAME_LEN],
    /// It runs a program (rather than being part of the kernel), so it can
    /// be ended.
    pub program: bool,
    pub state: State,
    /// The core it's running on, if it's running.
    pub cpu: Option<usize>,
    /// How long it has had a processor, in timer ticks (milliseconds).
    pub cpu_ticks: u64,
    /// When it started, in ticks.
    pub started: u64,
    /// The memory its program has, in bytes (0 for the kernel's threads).
    pub memory: u64,
    /// It's a core's idle thread (which runs when nothing else needs to).
    pub idle: bool,
    /// A thread a program started for itself, besides its first. Its first
    /// stands for the whole program in `snapshot`: its `cpu_ticks` include
    /// those of the others (and of those that have ended), and `threads`
    /// counts them.
    pub worker: bool,
    /// For a program's first thread, in `snapshot`: how many threads the
    /// program has, and how many of them are running or ready to.
    pub threads: usize,
    pub busy_threads: usize,
    /// Which program it belongs to (the same for all of a program's
    /// threads), or 0 for the kernel's threads.
    pub program_id: usize,
}

impl ThreadInfo {
    pub fn name(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}

struct Scheduler {
    threads: [Option<Box<Thread>>; MAX_THREADS],
}

/// What `perform` needs to switch from the current thread to another.
struct Switch {
    from: *mut u64,
    to: u64,
    address_space: u64,
    kernel_stack_top: u64,
    /// Where to save the old thread's vector registers, and to load the new
    /// one's from (null for none).
    save_vectors: *mut u8,
    load_vectors: *mut u8,
    fs_base: u64,
    gs_base: u64,
    /// For a program's thread: its thread-local segments, FS selector, and
    /// DS and ES.
    user: Option<([u64; gdt::TLS_ENTRIES], u16, [u16; 2])>,
    linux: bool,
}

static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler { threads: [const { None }; MAX_THREADS] });

impl Scheduler {
    fn thread(&mut self, id: ThreadId) -> &mut Thread {
        self.threads[id].as_deref_mut().expect("no such thread")
    }

    fn info(&self, id: ThreadId) -> Option<ThreadInfo> {
        self.threads[id].as_ref().map(|t| ThreadInfo {
            id,
            name: t.name,
            program: t.process.is_some(),
            state: t.state,
            cpu: (t.state == State::Running).then_some(t.cpu),
            cpu_ticks: t.cpu_ticks,
            started: t.started,
            // (Only counters are read: nothing here takes another lock.)
            memory: t.process.as_ref().map_or(0, |p| p.memory()),
            idle: t.idle_for.is_some(),
            worker: t.worker,
            threads: 1,
            busy_threads: matches!(t.state, State::Running | State::Ready) as usize,
            program_id: program_of(t),
        })
    }

    /// Picks what `cpu` should run next, round-robin. `None` means keep
    /// running the current thread.
    fn pick_next(&mut self, cpu: &Cpu) -> Option<Switch> {
        let current = cpu.current.load(Relaxed);
        let ready = (1..=MAX_THREADS)
            .map(|i| (current + i) % MAX_THREADS)
            .find(|&id| self.threads[id].as_ref().is_some_and(|t| t.can_run()));
        let still_running = self.thread(current).state == State::Running;
        let next = match ready {
            Some(id) => id,
            None if still_running => return None,
            None => cpu.idle.load(Relaxed),
        };
        if next == current {
            return None;
        }

        cpu.slice_left.store(TIME_SLICE, Relaxed);
        let old = self.thread(current);
        if old.state == State::Running {
            old.state = State::Ready;
        }
        // (FS still holds what a program's thread left there: the kernel
        // never loads it.)
        if old.process.is_some() {
            old.fs_selector = cpu::read_fs();
            old.data_selectors = cpu::read_data_selectors();
        }
        let from = &raw mut old.saved_rsp;
        // (A thread that has exited won't need its registers again.)
        let save_vectors = match (&old.vectors, old.state) {
            (Some(vectors), state) if !matches!(state, State::Exited { .. }) => vectors.as_ptr(),
            _ => null_mut(),
        };
        cpu.previous.store(&raw const old.on_cpu as *mut AtomicBool, Relaxed);
        cpu.current.store(next, Relaxed);
        let new = self.thread(next);
        new.state = State::Running;
        new.interruptible = false;
        new.on_cpu.store(true, Relaxed);
        new.cpu = cpu.index;
        Some(Switch {
            from,
            to: new.saved_rsp,
            address_space: new.address_space,
            kernel_stack_top: new.kernel_stack_top,
            save_vectors,
            load_vectors: new.vectors.as_ref().map_or(null_mut(), VectorState::as_ptr),
            fs_base: new.fs_base,
            gs_base: new.gs_base,
            user: new.process.is_some().then_some((new.tls, new.fs_selector, new.data_selectors)),
            linux: new.linux,
        })
    }

    fn insert(&mut self, thread: Box<Thread>) -> Result<ThreadId, Box<Thread>> {
        match self.threads.iter().position(Option::is_none) {
            Some(id) => {
                self.threads[id] = Some(thread);
                Ok(id)
            }
            None => Err(thread),
        }
    }
}

/// Which program a thread belongs to, as a number (0 for none).
fn program_of(thread: &Thread) -> usize {
    thread.process.as_ref().map_or(0, |process| Arc::as_ptr(process) as usize)
}

fn name_bytes(name: &str) -> [u8; NAME_LEN] {
    let mut bytes = [0; NAME_LEN];
    for (slot, byte) in bytes.iter_mut().zip(name.bytes()) {
        *slot = byte;
    }
    bytes
}

/// Adds a thread to the list. Fails if every slot is taken.
fn add(thread: Box<Thread>) -> Option<ThreadId> {
    add_noted(thread, |_| {})
}

/// Like `add`, and `note` is told its number before any core can run it
/// (with the scheduler locked: it only stores things).
fn add_noted(thread: Box<Thread>, note: impl FnOnce(ThreadId)) -> Option<ThreadId> {
    let result = cpu::without_interrupts(|| SCHEDULER.lock().insert(thread).inspect(|&id| note(id)));
    // A rejected thread is dropped here, outside the lock.
    result.ok()
}

/// Turns the code running now (the boot sequence, which goes on to run the
/// shell) into a thread, and gives the boot core its idle thread. Call
/// after `smp::init_boot_cpu`.
pub fn init() {
    let mut idle = new_thread("idle 0", idle_loop, 0, memory::kernel_tables(), None).expect("no memory for the idle thread");
    idle.idle_for = Some(0);
    let shell = Box::new(Thread {
        name: name_bytes("shell"),
        state: State::Running,
        saved_rsp: 0,
        _stack: None,
        kernel_stack_top: BOOT_STACK_TOP,
        address_space: memory::kernel_tables(),
        process: None,
        waiter: None,
        detached: false,
        wake_pending: false,
        on_cpu: AtomicBool::new(true),
        cpu: 0,
        idle_for: None,
        cpu_ticks: 0,
        started: 0,
        vectors: None,
        worker: false,
        futex: None,
        fs_base: 0,
        gs_base: 0,
        tls: [0; gdt::TLS_ENTRIES],
        fs_selector: 0,
        data_selectors: [0; 2],
        linux: false,
        interruptible: false,
    });
    let idle = add(idle).expect("no slot for the idle thread");
    let shell = add(shell).expect("no slot for the shell thread");
    let cpu = smp::current();
    cpu.idle.store(idle, Relaxed);
    cpu.current.store(shell, Relaxed);
    cpu.slice_left.store(TIME_SLICE, Relaxed);
    gdt::set_kernel_stack(BOOT_STACK_TOP);
    syscall::set_kernel_stack(BOOT_STACK_TOP);
}

/// Registers the thread a core about to start will run first: its idle
/// thread, already running on `stack`.
pub fn add_idle(cpu_index: usize, stack: KernelStack) -> Option<ThreadId> {
    let name = format!("idle {cpu_index}");
    add(Box::new(Thread {
        name: name_bytes(&name),
        state: State::Running,
        saved_rsp: 0,
        kernel_stack_top: stack.top(),
        _stack: Some(stack),
        address_space: memory::kernel_tables(),
        process: None,
        waiter: None,
        detached: false,
        wake_pending: false,
        on_cpu: AtomicBool::new(true),
        cpu: cpu_index,
        idle_for: Some(cpu_index),
        cpu_ticks: 0,
        started: interrupts::ticks(),
        vectors: None,
        worker: false,
        futex: None,
        fs_base: 0,
        gs_base: 0,
        tls: [0; gdt::TLS_ENTRIES],
        fs_selector: 0,
        data_selectors: [0; 2],
        linux: false,
        interruptible: false,
    }))
}

/// Removes a thread from the list without freeing anything it owns.
pub fn forget(id: ThreadId) {
    let thread = cpu::without_interrupts(|| SCHEDULER.lock().threads[id].take());
    core::mem::forget(thread);
}

/// Creates a thread that will run `entry(arg)` in the kernel. A program's
/// thread gets vector registers of its own.
fn new_thread(
    name: &str,
    entry: fn(usize),
    arg: usize,
    address_space: u64,
    process: Option<Arc<Process>>,
) -> Option<Box<Thread>> {
    let vectors = match process {
        Some(_) => Some(VectorState::new()?),
        None => None,
    };
    let linux = process.as_ref().is_some_and(|p| p.linux.is_some());
    let stack = KernelStack::new()?;
    let top = stack.top();
    // The registers `switch_context` pops when it first switches here:
    // flags (interrupts off), r15, r14, r13 = arg, r12 = entry, rbx, rbp,
    // then the address it "returns" to.
    let frame: [u64; 8] = [0x2, 0, 0, arg as u64, entry as usize as u64, 0, 0, thread_trampoline as *const () as u64];
    let saved_rsp = top - size_of_val(&frame) as u64;
    unsafe { (saved_rsp as *mut [u64; 8]).write(frame) };
    Some(Box::new(Thread {
        name: name_bytes(name),
        state: State::Ready,
        saved_rsp,
        kernel_stack_top: top,
        _stack: Some(stack),
        address_space,
        process,
        waiter: None,
        detached: false,
        wake_pending: false,
        on_cpu: AtomicBool::new(false),
        cpu: 0,
        idle_for: None,
        cpu_ticks: 0,
        started: interrupts::ticks(),
        vectors,
        worker: false,
        futex: None,
        fs_base: 0,
        gs_base: 0,
        tls: [0; gdt::TLS_ENTRIES],
        fs_selector: 0,
        data_selectors: [0; 2],
        linux,
        interruptible: false,
    }))
}

/// Starts a kernel thread running `entry(arg)`, in the kernel's address
/// space. Returns `None` if there's no memory or no free thread slot.
pub fn spawn(name: &str, entry: fn(usize), arg: usize) -> Option<ThreadId> {
    spawn_in(name, entry, arg, memory::kernel_tables(), None)
}

/// Like `spawn`, but in the address space whose page tables are at
/// `address_space`. The thread takes ownership of `memory`, if given.
pub fn spawn_in(
    name: &str,
    entry: fn(usize),
    arg: usize,
    address_space: u64,
    process: Option<Arc<Process>>,
) -> Option<ThreadId> {
    add(new_thread(name, entry, arg, address_space, process)?)
}

/// Starts another thread for a program, running `entry(arg)` in the kernel
/// (which then drops into the program) in the program's address space,
/// `address_space`. The program may `join` it or `detach_worker` it.
pub fn spawn_worker(process: Arc<Process>, address_space: u64, entry: fn(usize), arg: usize) -> Option<ThreadId> {
    let name = process.name.clone();
    let mut thread = new_thread(&name, entry, arg, address_space, Some(process))?;
    thread.worker = true;
    add(thread)
}

/// Starts a Linux thread, for `process`: another of its threads if it's a
/// `worker`, else its first. `note` is told its number before it runs.
pub fn spawn_linux(process: Arc<Process>, address_space: u64, worker: bool, entry: fn(usize), arg: usize, note: impl FnOnce(ThreadId)) -> Option<ThreadId> {
    let name = process.name.clone();
    let mut thread = new_thread(&name, entry, arg, address_space, Some(process))?;
    thread.worker = worker;
    add_noted(thread, note)
}

/// Lets thread `id` be freed by the cleanup thread when it exits, as
/// nobody will `wait` for it.
pub fn detach(id: ThreadId) {
    cpu::without_interrupts(|| {
        if let Some(thread) = SCHEDULER.lock().threads[id].as_deref_mut() {
            thread.detached = true;
        }
    });
}

/// The number of the core the current thread is on.
pub fn core() -> usize {
    cpu::without_interrupts(|| smp::current().index)
}

pub fn current() -> ThreadId {
    cpu::without_interrupts(|| smp::current().current.load(Relaxed))
}

/// The program the current thread runs, if it runs one.
pub fn current_process() -> Option<Arc<Process>> {
    cpu::without_interrupts(|| {
        let id = smp::current().current.load(Relaxed);
        // Cloning an `Arc` only counts a reference; nothing is allocated.
        SCHEDULER.lock().threads[id].as_ref()?.process.clone()
    })
}

/// The program thread `id` runs, if it runs one.
pub fn process_of(id: ThreadId) -> Option<Arc<Process>> {
    cpu::without_interrupts(|| SCHEDULER.lock().threads.get(id)?.as_ref()?.process.clone())
}

pub fn current_info() -> ThreadInfo {
    cpu::without_interrupts(|| {
        let id = smp::current().current.load(Relaxed);
        SCHEDULER.lock().info(id).expect("the current thread is missing")
    })
}

/// Gives the running thread a new program to run (a Linux program's `exec`):
/// `process`, in the address space whose page tables are at `tables`,
/// named `name`, which it switches to now. Returns the program it ran, for
/// the caller to let go of (once nothing of it is in use).
pub fn replace_process(process: Arc<Process>, tables: u64, name: &str) -> Option<Arc<Process>> {
    cpu::without_interrupts(|| {
        let old = {
            let mut scheduler = SCHEDULER.lock();
            let thread = scheduler.thread(smp::current().current.load(Relaxed));
            thread.name = name_bytes(name);
            thread.address_space = tables;
            thread.linux = process.linux.is_some();
            thread.process.replace(process)
        };
        let here = smp::current();
        here.linux.store(true, Relaxed);
        // Said before it's done: see `memory::flush_program`.
        here.address_space.store(tables, SeqCst);
        unsafe { cpu::write_cr3(tables) };
        old
    })
}

/// Switches to another thread if one is due. Call with interrupts off.
fn reschedule() {
    let switch = SCHEDULER.lock().pick_next(smp::current());
    if let Some(switch) = switch {
        unsafe { perform(switch) };
    }
}

/// The FS segment base's register.
const FS_BASE: u32 = 0xC000_0100;

/// Sets the running thread's FS base (a Linux program's `arch_prctl`). A
/// segment its 32-bit code loaded in FS gives way to it, as on Linux.
pub fn set_fs_base(base: u64) {
    cpu::without_interrupts(|| {
        let here = smp::current();
        let mut scheduler = SCHEDULER.lock();
        let thread = scheduler.thread(here.current.load(Relaxed));
        (thread.fs_base, thread.fs_selector) = (base, 0);
        unsafe {
            cpu::load_fs(0);
            cpu::write_msr(FS_BASE, base);
        }
        here.fs_base.store(base, Relaxed);
    });
}

/// The running thread's thread-local segments.
pub fn tls() -> [u64; gdt::TLS_ENTRIES] {
    cpu::without_interrupts(|| SCHEDULER.lock().thread(smp::current().current.load(Relaxed)).tls)
}

/// Sets the running thread's thread-local segments (a new thread's, as
/// its creator's; none, for a new program), in its core's table too.
pub fn set_all_tls(tls: [u64; gdt::TLS_ENTRIES]) {
    cpu::without_interrupts(|| {
        SCHEDULER.lock().thread(smp::current().current.load(Relaxed)).tls = tls;
        gdt::set_tls(&tls);
    });
}

/// Sets the running thread's thread-local segment `index` (`set_thread_area`):
/// in its core's table at once, and FS loaded again if it holds it, as on
/// Linux (else FS keeps the old segment's base until it's loaded).
pub fn set_tls(index: usize, descriptor: u64) {
    cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        let thread = scheduler.thread(smp::current().current.load(Relaxed));
        thread.tls[index] = descriptor;
        gdt::set_tls(&thread.tls);
        let selector = ((gdt::TLS_FIRST + index) << 3 | 3) as u16;
        if cpu::read_fs() == selector {
            unsafe { cpu::load_fs(if gdt::loadable(selector) { selector } else { 0 }) };
            smp::current().fs_base.store(u64::MAX, Relaxed);
        }
    });
}

/// Sets the running thread's DS and ES (a new thread's, as its creator's;
/// none, for a new program).
pub fn set_data_selectors(selectors: [u16; 2]) {
    cpu::without_interrupts(|| {
        let selectors = selectors.map(|selector| if gdt::loadable(selector) { selector } else { 0 });
        SCHEDULER.lock().thread(smp::current().current.load(Relaxed)).data_selectors = selectors;
        unsafe { cpu::load_data_selectors(selectors) };
    });
}

/// The running thread's FS base.
pub fn fs_base() -> u64 {
    cpu::without_interrupts(|| smp::current().fs_base.load(Relaxed))
}

/// Sets the running thread's GS base in user mode (a Linux program's
/// `arch_prctl`): while the kernel runs, that's in KERNEL_GS_BASE (the
/// way in swapped it there), and the way out swaps it back.
pub fn set_gs_base(base: u64) {
    cpu::without_interrupts(|| {
        let here = smp::current();
        SCHEDULER.lock().thread(here.current.load(Relaxed)).gs_base = base;
        unsafe { cpu::write_msr(smp::KERNEL_GS_BASE, base) };
        here.gs_base.store(base, Relaxed);
    });
}

/// The running thread's GS base in user mode.
pub fn gs_base() -> u64 {
    cpu::without_interrupts(|| smp::current().gs_base.load(Relaxed))
}

/// Whether the running thread runs a Linux program.
pub fn is_linux() -> bool {
    cpu::without_interrupts(|| smp::current().linux.load(Relaxed))
}

/// Switches threads. Call with interrupts off and the scheduler unlocked;
/// returns when the current thread is switched back to, possibly on
/// another core.
unsafe fn perform(switch: Switch) {
    gdt::set_kernel_stack(switch.kernel_stack_top);
    syscall::set_kernel_stack(switch.kernel_stack_top);
    // Nothing else can use either save area now: the old thread stays
    // `on_cpu` (so no other core takes it) until `finish_switch`, and the
    // new one's last core finished saving into it before letting it go.
    if !switch.save_vectors.is_null() {
        unsafe { vectors::save(switch.save_vectors) };
    }
    if !switch.load_vectors.is_null() {
        unsafe { vectors::restore(switch.load_vectors) };
    }
    let here = smp::current();
    here.vector_state.store(switch.load_vectors, Relaxed);
    here.linux.store(switch.linux, Relaxed);
    // A program's thread-local segments go in this core's table, and FS
    // gets what its code left there: a segment loaded again (its base the
    // segment's), or none, with the base `arch_prctl` set. (u64::MAX: the
    // base isn't known to be anyone's.)
    if let Some((tls, fs_selector, data_selectors)) = switch.user {
        gdt::set_tls(&tls);
        // (A thread-local segment it left in one may have gone since.)
        let data_selectors = data_selectors.map(|selector| if gdt::loadable(selector) { selector } else { 0 });
        if cpu::read_data_selectors() != data_selectors {
            unsafe { cpu::load_data_selectors(data_selectors) };
        }
        if fs_selector != 0 && gdt::loadable(fs_selector) {
            unsafe { cpu::load_fs(fs_selector) };
            here.fs_base.store(u64::MAX, Relaxed);
        } else if cpu::read_fs() != 0 {
            unsafe { cpu::load_fs(0) };
            here.fs_base.store(u64::MAX, Relaxed);
        }
    }
    if switch.user.is_none_or(|(_, selector, _)| selector == 0 || !gdt::loadable(selector)) && here.fs_base.load(Relaxed) != switch.fs_base {
        unsafe { cpu::write_msr(FS_BASE, switch.fs_base) };
        here.fs_base.store(switch.fs_base, Relaxed);
    }
    if here.gs_base.load(Relaxed) != switch.gs_base {
        unsafe { cpu::write_msr(smp::KERNEL_GS_BASE, switch.gs_base) };
        here.gs_base.store(switch.gs_base, Relaxed);
    }
    if cpu::read_cr3() != switch.address_space {
        // Said before it's done: see `memory::flush_program`.
        smp::current().address_space.store(switch.address_space, SeqCst);
        unsafe { cpu::write_cr3(switch.address_space) };
    }
    unsafe { switch_context(switch.from, switch.to) };
    finish_switch();
}

/// Runs first thing after every switch, on the new thread: the old one's
/// registers are saved now, so other cores may run it.
fn finish_switch() {
    let previous = smp::current().previous.swap(null_mut(), Relaxed);
    if let Some(previous) = unsafe { previous.as_ref() } {
        previous.store(false, Release);
    }
}

/// Puts the current thread into `state` and runs something else until it
/// is `Ready` again.
fn switch_away(state: State) {
    cpu::without_interrupts(|| {
        let switch = {
            let mut scheduler = SCHEDULER.lock();
            let cpu = smp::current();
            scheduler.thread(cpu.current.load(Relaxed)).state = state;
            scheduler.pick_next(cpu)
        };
        if let Some(switch) = switch {
            unsafe { perform(switch) };
        }
    });
}

/// Gives other ready threads a turn.
pub fn yield_now() {
    cpu::without_interrupts(reschedule);
}

/// Stops the current thread until another calls `wake` for it. If a wake
/// arrived since the thread last blocked (perhaps from another core, just
/// after the thread checked for work), returns at once instead: callers
/// check their condition again in a loop, so nothing is ever missed.
pub fn block() {
    cpu::without_interrupts(|| {
        let switch = {
            let mut scheduler = SCHEDULER.lock();
            let cpu = smp::current();
            let thread = scheduler.thread(cpu.current.load(Relaxed));
            if core::mem::take(&mut thread.wake_pending) {
                return;
            }
            thread.state = State::Blocked;
            scheduler.pick_next(cpu)
        };
        if let Some(switch) = switch {
            unsafe { perform(switch) };
        }
    });
}

/// Like `block`, but gives up at tick `until`, if given: whichever comes
/// first, `wake` or the time. (Callers check what they wait for again.)
pub fn block_for(until: Option<u64>) {
    cpu::without_interrupts(|| {
        let switch = {
            let mut scheduler = SCHEDULER.lock();
            let cpu = smp::current();
            let thread = scheduler.thread(cpu.current.load(Relaxed));
            if core::mem::take(&mut thread.wake_pending) || until.is_some_and(|until| until <= interrupts::ticks()) {
                return;
            }
            thread.state = match until {
                Some(until) => State::Sleeping { until },
                None => State::Blocked,
            };
            thread.interruptible = true;
            scheduler.pick_next(cpu)
        };
        if let Some(switch) = switch {
            unsafe { perform(switch) };
        }
    });
}

/// Like `wake`, but also ends a futex wait with a time limit (a signal, or
/// its program ending, cuts any wait short), and interrupts another core
/// that's running the thread, so it notices at once (see
/// `interrupts::NUDGE_VECTOR`).
pub fn nudge(id: ThreadId) {
    cpu::without_interrupts(|| {
        let mut running_on = None;
        if let Some(thread) = SCHEDULER.lock().threads[id].as_deref_mut() {
            let sleeping = matches!(thread.state, State::Sleeping { .. }) && (thread.interruptible || thread.futex.is_some());
            if thread.state == State::Blocked || sleeping {
                thread.state = State::Ready;
                smp::current().reschedule.store(true, Relaxed);
            } else {
                thread.wake_pending = true;
                running_on = (thread.state == State::Running).then_some(thread.cpu);
            }
        }
        // (The lock's free again: the core may be waiting for it.)
        if let Some(index) = running_on
            && index != smp::current().index
            && let Some(core) = smp::cpus().find(|core| core.index == index)
        {
            crate::apic::interrupt_core(core.apic_id.load(Relaxed), interrupts::NUDGE_VECTOR);
        }
    });
}

pub fn wake(id: ThreadId) {
    cpu::without_interrupts(|| {
        if let Some(thread) = SCHEDULER.lock().threads[id].as_deref_mut() {
            if thread.state == State::Blocked || (thread.interruptible && matches!(thread.state, State::Sleeping { .. })) {
                thread.state = State::Ready;
                smp::current().reschedule.store(true, Relaxed);
            } else {
                // Not asleep yet: make its next `block` return at once.
                thread.wake_pending = true;
            }
        }
    });
}

pub fn sleep(milliseconds: u64) {
    let ticks = milliseconds.saturating_mul(interrupts::TIMER_HZ).div_ceil(1000).max(1);
    let until = interrupts::ticks().saturating_add(ticks);
    switch_away(State::Sleeping { until });
}

/// Ends the program that thread `id` belongs to ("End task"), every
/// thread of it. Returns its name. Kernel threads, such as the desktop's,
/// can't be ended.
pub fn kill(id: ThreadId) -> Result<String, &'static str> {
    let process = cpu::without_interrupts(|| {
        SCHEDULER.lock().threads.get(id).and_then(|t| t.as_deref()).and_then(|t| t.process.clone())
    })
    .ok_or("that isn't a running program")?;
    process.kill();
    stop_program(&process);
    Ok(process.name.clone())
}

/// Makes every thread of `process`, which has been marked ended, stop at
/// its next chance: those waiting for something are woken to notice, and
/// the threads it started are left for the cleanup thread to free.
fn stop_program(process: &Arc<Process>) {
    let program = Arc::as_ptr(process) as usize;
    cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        let mut woke = false;
        for thread in scheduler.threads.iter_mut().flatten().filter(|t| program_of(t) == program) {
            if thread.worker {
                thread.detached = true;
            }
            match thread.state {
                State::Exited { .. } => {}
                // (Sleeps run out by themselves; a futex wait may not.)
                State::Blocked => {
                    thread.state = State::Ready;
                    woke = true;
                }
                State::Sleeping { .. } if thread.futex.is_some() || thread.interruptible => {
                    thread.state = State::Ready;
                    woke = true;
                }
                // Not waiting yet: its next wait returns at once.
                _ => thread.wake_pending = true,
            }
        }
        if woke {
            smp::current().reschedule.store(true, Relaxed);
        }
    });
}

/// Ends the current thread's whole program with `code`: its other threads
/// stop at their next chance, and this one now. (With no other threads,
/// just `exit`.)
pub fn exit_program(code: i64) -> ! {
    if let Some(process) = current_process() {
        let program = Arc::as_ptr(&process) as usize;
        let others = cpu::without_interrupts(|| {
            let scheduler = SCHEDULER.lock();
            let current = smp::current().current.load(Relaxed);
            scheduler.threads.iter().enumerate().any(|(id, t)| {
                id != current && t.as_ref().is_some_and(|t| program_of(t) == program && !matches!(t.state, State::Exited { .. }))
            })
        });
        if others {
            process.kill();
            stop_program(&process);
        }
        // (Dropped before exiting, or the program would never be freed.)
        drop(process);
    }
    exit(code)
}

/// Whether the current thread's program was ended and should stop now.
pub fn should_stop() -> bool {
    process::any_killed() && current_process().is_some_and(|process| process.killed())
}

/// Ends the current thread.
pub fn exit(code: i64) -> ! {
    // A Linux program's thread: forgotten, a thread waiting to join it
    // woken; its process ends with its first thread (its parent is told,
    // and its files are let go of now: a pipe's other end sees it).
    if is_linux() {
        crate::linux::thread_ending(code, !current_info().worker);
    }
    cpu::disable_interrupts();
    let switch = {
        let mut scheduler = SCHEDULER.lock();
        let current = smp::current().current.load(Relaxed);
        let thread = scheduler.thread(current);
        thread.state = State::Exited { code };
        thread.futex = None;
        if thread.worker
            && let Some(process) = &thread.process
        {
            // Its share of the processor stays counted for its program.
            process.add_ended_ticks(core::mem::take(&mut thread.cpu_ticks));
            // Its program is ending, so nobody will join it.
            if process.killed() {
                thread.detached = true;
            }
        }
        let detached = thread.detached;
        if let Some(waiter) = thread.waiter
            && let Some(waiter) = scheduler.threads[waiter].as_deref_mut()
            && waiter.state == State::Blocked
        {
            waiter.state = State::Ready;
        }
        // Nobody will wait for it: an idle core tells the cleanup thread.
        // With every core busy none does, and ended threads would take
        // every slot, so that no program could start: past a few, it's
        // told here (at each one's end, it would get in the way of the
        // program waiting for this one).
        let many = detached && scheduler.threads.iter().flatten().filter(|t| t.is_left()).count() >= MANY_LEFT;
        if many && let Some(cleanup) = scheduler.threads.get_mut(CLEANUP.load(Relaxed)).and_then(|t| t.as_deref_mut()) {
            if cleanup.state == State::Blocked {
                cleanup.state = State::Ready;
            } else {
                cleanup.wake_pending = true;
            }
        }
        scheduler.pick_next(smp::current())
    };
    unsafe { perform(switch.expect("nothing to switch to")) };
    unreachable!("an exited thread was switched back to");
}

/// Waits for thread `id` to exit, cleans it up and returns its exit code,
/// or `None` if there is no such thread.
pub fn wait(id: ThreadId) -> Option<i64> {
    enum Step {
        Missing,
        Finished(Option<Box<Thread>>, i64),
        TryAgain,
    }
    loop {
        let step = cpu::without_interrupts(|| {
            let switch = {
                let mut scheduler = SCHEDULER.lock();
                let Some(thread) = scheduler.threads[id].as_deref_mut() else {
                    return Step::Missing;
                };
                match thread.state {
                    // Another core may still be saving its registers.
                    State::Exited { .. } if thread.on_cpu.load(Acquire) => return Step::TryAgain,
                    State::Exited { code } => return Step::Finished(scheduler.threads[id].take(), code),
                    _ => {
                        let cpu = smp::current();
                        let current = cpu.current.load(Relaxed);
                        thread.waiter = Some(current);
                        scheduler.thread(current).state = State::Blocked;
                        scheduler.pick_next(cpu)
                    }
                }
            };
            if let Some(switch) = switch {
                unsafe { perform(switch) };
            }
            Step::TryAgain
        });
        match step {
            Step::Missing => return None,
            // The thread is dropped here, with interrupts back on.
            Step::Finished(_thread, code) => return Some(code),
            Step::TryAgain => core::hint::spin_loop(),
        }
    }
}

const NOT_YOURS: &str = "there's no such thread in this program";

/// Checks thread `id` is one the current thread's program started (and
/// isn't the current thread), and returns it with the current thread's id.
fn own_worker(scheduler: &mut Scheduler, id: ThreadId) -> Result<(&mut Thread, ThreadId), &'static str> {
    let current = smp::current().current.load(Relaxed);
    let program = program_of(scheduler.thread(current));
    let thread = scheduler.threads.get_mut(id).and_then(|t| t.as_deref_mut()).ok_or(NOT_YOURS)?;
    if id == current || program == 0 || program_of(thread) != program || !thread.worker || thread.detached {
        return Err(NOT_YOURS);
    }
    Ok((thread, current))
}

/// Waits for thread `id`, one the current thread's program started, to
/// exit, cleans it up and returns its exit code. Gives up if the program
/// is ended meanwhile.
pub fn join(id: ThreadId) -> Result<i64, &'static str> {
    enum Step {
        Finished(Option<Box<Thread>>, i64),
        TryAgain,
    }
    loop {
        let step = cpu::without_interrupts(|| {
            let switch = {
                let mut scheduler = SCHEDULER.lock();
                let (thread, current) = own_worker(&mut scheduler, id)?;
                match thread.state {
                    // Another core may still be saving its registers.
                    State::Exited { .. } if thread.on_cpu.load(Acquire) => return Ok(Step::TryAgain),
                    State::Exited { code } => return Ok(Step::Finished(scheduler.threads[id].take(), code)),
                    _ => {
                        thread.waiter = Some(current);
                        scheduler.thread(current).state = State::Blocked;
                        scheduler.pick_next(smp::current())
                    }
                }
            };
            if let Some(switch) = switch {
                unsafe { perform(switch) };
            }
            Ok(Step::TryAgain)
        })?;
        match step {
            // The thread is dropped here, with interrupts back on.
            Step::Finished(_thread, code) => return Ok(code),
            Step::TryAgain if should_stop() => return Err("the program is ending"),
            Step::TryAgain => core::hint::spin_loop(),
        }
    }
}

/// Lets thread `id`, one the current thread's program started, be cleaned
/// up when it exits, as the program won't `join` it.
pub fn detach_worker(id: ThreadId) -> Result<(), &'static str> {
    cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        own_worker(&mut scheduler, id)?.0.detached = true;
        Ok(())
    })
}

/// How a `futex_wait` ended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FutexWait {
    /// `futex_wake` woke it.
    Woken,
    /// The word didn't hold the expected value, so it didn't wait.
    Changed,
    /// The time ran out, or something else woke it (its program being
    /// ended, say).
    TimedOut,
}

/// Waits while the 32-bit word at `address` in the current program's
/// memory holds `expected`, until `futex_wake` for that address wakes it,
/// `timeout` milliseconds pass (if given), or the program is ended. The
/// word is checked, and the wait begins, under the scheduler's lock, which
/// `futex_wake` takes too, so a wake can't slip in between and be lost.
/// The word is read through the direct map (`read_word`), so another
/// thread unmapping it meanwhile can't fault the kernel.
pub fn futex_wait(address: u64, expected: u32, timeout: Option<u64>) -> Result<FutexWait, &'static str> {
    let until = timeout.map(|ms| {
        interrupts::ticks().saturating_add(ms.saturating_mul(interrupts::TIMER_HZ).div_ceil(1000))
    });
    let early = cpu::without_interrupts(|| {
        let switch = {
            let mut scheduler = SCHEDULER.lock();
            let cpu = smp::current();
            let thread = scheduler.thread(cpu.current.load(Relaxed));
            let space = thread.address_space;
            let value = crate::process::read_word(space, address).ok_or("the program passed a bad futex address")?;
            if value != expected {
                return Ok(Some(FutexWait::Changed));
            }
            let ending = thread.process.as_ref().is_some_and(|p| p.killed());
            if core::mem::take(&mut thread.wake_pending) || ending || until.is_some_and(|until| until <= interrupts::ticks()) {
                return Ok(Some(FutexWait::TimedOut));
            }
            thread.futex = Some((space, address));
            thread.state = match until {
                Some(until) => State::Sleeping { until },
                None => State::Blocked,
            };
            scheduler.pick_next(cpu)
        };
        if let Some(switch) = switch {
            unsafe { perform(switch) };
        }
        Ok(None)
    })?;
    if let Some(early) = early {
        return Ok(early);
    }
    // Running again: `futex_wake` cleared the word it waited on, or not.
    let waiting = cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        let current = smp::current().current.load(Relaxed);
        scheduler.thread(current).futex.take().is_some()
    });
    Ok(if waiting { FutexWait::TimedOut } else { FutexWait::Woken })
}

/// Wakes up to `count` threads of the current program waiting on the word
/// at `address` (`futex_wait`), and returns how many it woke.
pub fn futex_wake(address: u64, count: u64) -> u64 {
    cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        let cpu = smp::current();
        let key = Some((scheduler.thread(cpu.current.load(Relaxed)).address_space, address));
        let mut woken = 0;
        for thread in scheduler.threads.iter_mut().flatten() {
            if woken == count {
                break;
            }
            if thread.futex == key && matches!(thread.state, State::Blocked | State::Sleeping { .. }) {
                thread.futex = None;
                thread.state = State::Ready;
                woken += 1;
            }
        }
        if woken > 0 {
            cpu.reschedule.store(true, Relaxed);
        }
        woken
    })
}

/// Copies out every thread's name and state. A program's first thread
/// stands for the whole program: its processor time includes its other
/// threads' (and theirs that have ended), and it counts them.
pub fn snapshot() -> [Option<ThreadInfo>; MAX_THREADS] {
    cpu::without_interrupts(|| {
        let scheduler = SCHEDULER.lock();
        let mut infos: [Option<ThreadInfo>; MAX_THREADS] = core::array::from_fn(|id| scheduler.info(id));
        for (id, thread) in scheduler.threads.iter().enumerate() {
            if let Some(thread) = thread
                && !thread.worker
                && let Some(process) = &thread.process
                && let Some(info) = &mut infos[id]
            {
                info.cpu_ticks += process.ended_ticks();
            }
        }
        for worker in 0..MAX_THREADS {
            let Some(info) = infos[worker].filter(|info| info.worker) else { continue };
            let first = infos.iter_mut().flatten().find(|i| !i.worker && i.program_id == info.program_id);
            if let Some(first) = first {
                first.cpu_ticks += info.cpu_ticks;
                first.threads += 1;
                first.busy_threads += info.busy_threads;
            }
        }
        infos
    })
}

/// Every running core and the thread it's running, all at one moment.
pub fn cores() -> [Option<(&'static Cpu, Option<ThreadInfo>)>; smp::MAX_CPUS] {
    cpu::without_interrupts(|| {
        let scheduler = SCHEDULER.lock();
        let mut cores = [None; smp::MAX_CPUS];
        for (slot, cpu) in cores.iter_mut().zip(smp::cpus()) {
            *slot = Some((cpu, scheduler.info(cpu.current.load(Relaxed))));
        }
        cores
    })
}

/// Called on every timer tick, with interrupts off.
pub fn tick(now: u64) {
    let cpu = smp::current();
    let current = cpu.current.load(Relaxed);
    // Whatever is running when the tick comes gets it: over a second, that
    // shares the time out fairly. Ticks the idle thread gets are idle time.
    cpu.ticks.fetch_add(1, Relaxed);
    if current != cpu.idle.load(Relaxed) {
        cpu.busy_ticks.fetch_add(1, Relaxed);
    }
    let mut scheduler = SCHEDULER.lock();
    if let Some(thread) = scheduler.threads[current].as_deref_mut() {
        thread.cpu_ticks += 1;
    }
    let mut ready = 0;
    for thread in scheduler.threads.iter_mut().flatten() {
        if let State::Sleeping { until } = thread.state
            && until <= now
        {
            thread.state = State::Ready;
        }
        ready += thread.can_run() as usize;
    }
    drop(scheduler);
    // The first core wakes a core in tickless idle for work it can't take
    // itself (it takes one if it's idle), one a tick.
    if cpu.index == 0 && ready > (current == cpu.idle.load(Relaxed)) as usize
        && let Some(core) = smp::cpus().find(|c| c.index != 0 && c.sleeping.swap(false, SeqCst))
    {
        core.reschedule.store(true, Relaxed);
        core.wake_word.fetch_add(1, SeqCst);
        crate::apic::interrupt_core(core.apic_id.load(Relaxed), interrupts::WAKE_VECTOR);
    }
    let left = cpu.slice_left.load(Relaxed).saturating_sub(1);
    cpu.slice_left.store(left, Relaxed);
    if left == 0 || cpu.current.load(Relaxed) == cpu.idle.load(Relaxed) {
        cpu.reschedule.store(true, Relaxed);
    }
}

/// Called at the end of each hardware interrupt, with interrupts off:
/// switches threads if the interrupt made that necessary.
pub fn on_interrupt_exit() {
    let cpu = smp::current();
    resume_tick(cpu);
    if cpu.reschedule.swap(false, Relaxed) {
        reschedule();
    }
}

/// Becomes this core's idle thread. For cores other than the first, whose
/// startup code turns into their idle thread.
pub fn run_idle() -> ! {
    cpu::enable_interrupts();
    idle_loop(0);
    unreachable!()
}

fn idle_loop(_: usize) {
    let cpu = smp::current();
    loop {
        hand_over_detached();
        // The first core keeps ticking: it keeps the time and wakes
        // sleeping threads (and other cores, for work it can't take).
        if cpu.index == 0 {
            cpu::enable_interrupts_and_wait();
            continue;
        }
        // Others, with nothing to do, stop their tick and sleep until an
        // interrupt: the first core's wake-up, a TLB flush...
        cpu::disable_interrupts();
        if cpu.reschedule.load(Relaxed) || ready_waiting() > 0 {
            cpu::enable_interrupts();
            yield_now();
            continue;
        }
        cpu.slept_at.store(interrupts::ticks(), Relaxed);
        crate::apic::stop_tick();
        cpu.tick_stopped.store(true, SeqCst);
        cpu.sleeping.store(true, SeqCst);
        match cpu::idle_hint() {
            Some(hint) => cpu::wait_with_mwait(&cpu.wake_word, hint),
            None => cpu::enable_interrupts_and_wait(),
        }
        cpu.sleeping.store(false, SeqCst);
        cpu::without_interrupts(|| resume_tick(cpu));
    }
}

/// Threads ready to run that no core is running (not counting the cores'
/// idle threads, which wait as "ready" too).
fn ready_waiting() -> usize {
    cpu::without_interrupts(|| SCHEDULER.lock().threads.iter().flatten().filter(|t| t.can_run()).count())
}

/// A core woken from tickless idle starts its tick again (before it runs
/// anything, so time slices go on), and counts the time asleep as idle.
fn resume_tick(cpu: &smp::Cpu) {
    if cpu.tick_stopped.swap(false, SeqCst) {
        crate::apic::start_tick();
        let slept = interrupts::ticks().saturating_sub(cpu.slept_at.load(Relaxed));
        cpu.ticks.fetch_add(slept, Relaxed);
    }
}

/// The thread that frees threads that exited with nobody waiting for them
/// (`start_cleanup`), once there is one.
static CLEANUP: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(usize::MAX);

/// How many ended threads may be left before one ending wakes the cleanup
/// thread itself, rather than leaving that to an idle core.
const MANY_LEFT: usize = 16;

/// Starts the thread that frees threads that exited with nobody waiting
/// for them (and with them, often, a Linux program's process: its memory,
/// files and mappings). Not a core's idle thread, which once did it: an
/// idle thread runs only when nothing else is ready, so one switched away
/// while holding a lock (the kernel heap's, freeing) could wait forever
/// behind the threads waiting for that lock.
pub fn start_cleanup() {
    if let Some(thread) = spawn("thread cleanup", |_| loop {
        clean_up_detached();
        block();
    }, 0) {
        CLEANUP.store(thread, Relaxed);
        detach(thread);
    }
}

/// An idle thread's part: wakes the cleanup thread if a thread is still
/// left to free, one that was on its way off its core when the cleanup
/// thread looked (or frees them itself, before there is one, while
/// starting up).
fn hand_over_detached() {
    let cleanup = CLEANUP.load(Relaxed);
    if cleanup == usize::MAX {
        clean_up_detached();
        return;
    }
    let left = cpu::without_interrupts(|| {
        SCHEDULER.lock().threads.iter().flatten().any(|t| t.is_left() && !t.on_cpu.load(Acquire))
    });
    if left {
        wake(cleanup);
    }
}

/// Frees threads that exited with nobody waiting for them.
fn clean_up_detached() {
    let mut finished: [Option<Box<Thread>>; MAX_THREADS] = [const { None }; MAX_THREADS];
    cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        for (slot, out) in scheduler.threads.iter_mut().zip(finished.iter_mut()) {
            if slot.as_ref().is_some_and(|t| t.is_left() && !t.on_cpu.load(Acquire)) {
                *out = slot.take();
            }
        }
    });
    drop(finished); // frees their stacks, with interrupts back on
}

/// Where a new thread starts: hands `entry` and `arg` from the registers
/// `new_thread` set up to `thread_start`.
#[unsafe(naked)]
unsafe extern "sysv64" fn thread_trampoline() {
    naked_asm!("mov rdi, r12", "mov rsi, r13", "call {start}", "ud2", start = sym thread_start)
}

extern "sysv64" fn thread_start(entry: usize, arg: usize) -> ! {
    finish_switch();
    // SAFETY: `new_thread` stored a `fn(usize)` here.
    let entry: fn(usize) = unsafe { core::mem::transmute(entry) };
    cpu::enable_interrupts();
    entry(arg);
    exit(0)
}

/// Saves the callee-saved registers and flags on the current stack, stores
/// the stack pointer in `*from`, then does the reverse with `to`: the
/// "return" lands in the other thread. (`perform` saves and loads program
/// threads' vector registers.)
#[unsafe(naked)]
unsafe extern "sysv64" fn switch_context(from: *mut u64, to: u64) {
    naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "pushfq",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        "popfq",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    )
}
