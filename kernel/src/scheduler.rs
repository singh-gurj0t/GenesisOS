//! Threads and the scheduler. Every thread has its own kernel stack, and
//! each core's timer interrupt moves that core between threads every few
//! milliseconds (preemptive multitasking), so no thread can hog the
//! machine. All cores share one list of threads; each also has an idle
//! thread of its own for when nothing else is ready.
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
use crate::{cpu, gdt, interrupts, syscall};

pub type ThreadId = usize;

pub const MAX_THREADS: usize = 64;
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
    /// Nobody will wait for it, so an idle thread cleans it up.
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
}

impl Thread {
    /// Whether any core may start running it now.
    fn can_run(&self) -> bool {
        self.state == State::Ready && self.idle_for.is_none() && !self.on_cpu.load(Acquire)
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
        let from = &raw mut old.saved_rsp;
        cpu.previous.store(&raw const old.on_cpu as *mut AtomicBool, Relaxed);
        cpu.current.store(next, Relaxed);
        let new = self.thread(next);
        new.state = State::Running;
        new.on_cpu.store(true, Relaxed);
        new.cpu = cpu.index;
        Some(Switch {
            from,
            to: new.saved_rsp,
            address_space: new.address_space,
            kernel_stack_top: new.kernel_stack_top,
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

fn name_bytes(name: &str) -> [u8; NAME_LEN] {
    let mut bytes = [0; NAME_LEN];
    for (slot, byte) in bytes.iter_mut().zip(name.bytes()) {
        *slot = byte;
    }
    bytes
}

/// Adds a thread to the list. Fails if every slot is taken.
fn add(thread: Box<Thread>) -> Option<ThreadId> {
    let result = cpu::without_interrupts(|| SCHEDULER.lock().insert(thread));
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
    }))
}

/// Removes a thread from the list without freeing anything it owns.
pub fn forget(id: ThreadId) {
    let thread = cpu::without_interrupts(|| SCHEDULER.lock().threads[id].take());
    core::mem::forget(thread);
}

/// Creates a thread that will run `entry(arg)` in the kernel.
fn new_thread(
    name: &str,
    entry: fn(usize),
    arg: usize,
    address_space: u64,
    process: Option<Arc<Process>>,
) -> Option<Box<Thread>> {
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

/// Lets thread `id` be cleaned up by an idle thread when it exits, as
/// nobody will `wait` for it.
pub fn detach(id: ThreadId) {
    cpu::without_interrupts(|| {
        if let Some(thread) = SCHEDULER.lock().threads[id].as_deref_mut() {
            thread.detached = true;
        }
    });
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

pub fn current_info() -> ThreadInfo {
    cpu::without_interrupts(|| {
        let id = smp::current().current.load(Relaxed);
        SCHEDULER.lock().info(id).expect("the current thread is missing")
    })
}

/// Switches to another thread if one is due. Call with interrupts off.
fn reschedule() {
    let switch = SCHEDULER.lock().pick_next(smp::current());
    if let Some(switch) = switch {
        unsafe { perform(switch) };
    }
}

/// Switches threads. Call with interrupts off and the scheduler unlocked;
/// returns when the current thread is switched back to, possibly on
/// another core.
unsafe fn perform(switch: Switch) {
    gdt::set_kernel_stack(switch.kernel_stack_top);
    syscall::set_kernel_stack(switch.kernel_stack_top);
    if cpu::read_cr3() != switch.address_space {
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

pub fn wake(id: ThreadId) {
    cpu::without_interrupts(|| {
        if let Some(thread) = SCHEDULER.lock().threads[id].as_deref_mut() {
            if thread.state == State::Blocked {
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

/// Ends the program that thread `id` belongs to ("End task"). Returns its
/// name. Kernel threads, such as the desktop's, can't be ended.
pub fn kill(id: ThreadId) -> Result<String, &'static str> {
    let process = cpu::without_interrupts(|| {
        SCHEDULER.lock().threads.get(id).and_then(|t| t.as_deref()).and_then(|t| t.process.clone())
    })
    .ok_or("that isn't a running program")?;
    process.kill();
    // It may be waiting for something: let it run, and stop.
    wake(id);
    Ok(process.name.clone())
}

/// Whether the current thread's program was ended and should stop now.
pub fn should_stop() -> bool {
    process::any_killed() && current_process().is_some_and(|process| process.killed())
}

/// Ends the current thread.
pub fn exit(code: i64) -> ! {
    cpu::disable_interrupts();
    let switch = {
        let mut scheduler = SCHEDULER.lock();
        let current = smp::current().current.load(Relaxed);
        let thread = scheduler.thread(current);
        thread.state = State::Exited { code };
        if let Some(waiter) = thread.waiter
            && let Some(waiter) = scheduler.threads[waiter].as_deref_mut()
            && waiter.state == State::Blocked
        {
            waiter.state = State::Ready;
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

/// Copies out every thread's name and state.
pub fn snapshot() -> [Option<ThreadInfo>; MAX_THREADS] {
    cpu::without_interrupts(|| {
        let scheduler = SCHEDULER.lock();
        core::array::from_fn(|id| scheduler.info(id))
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
    for thread in scheduler.threads.iter_mut().flatten() {
        if let State::Sleeping { until } = thread.state
            && until <= now
        {
            thread.state = State::Ready;
        }
    }
    drop(scheduler);
    let left = cpu.slice_left.load(Relaxed).saturating_sub(1);
    cpu.slice_left.store(left, Relaxed);
    if left == 0 || cpu.current.load(Relaxed) == cpu.idle.load(Relaxed) {
        cpu.reschedule.store(true, Relaxed);
    }
}

/// Called at the end of each hardware interrupt, with interrupts off:
/// switches threads if the interrupt made that necessary.
pub fn on_interrupt_exit() {
    if smp::current().reschedule.swap(false, Relaxed) {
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
    loop {
        clean_up_detached();
        cpu::enable_interrupts_and_wait();
    }
}

/// Frees threads that exited with nobody waiting for them.
fn clean_up_detached() {
    let mut finished: [Option<Box<Thread>>; MAX_THREADS] = [const { None }; MAX_THREADS];
    cpu::without_interrupts(|| {
        let mut scheduler = SCHEDULER.lock();
        for (slot, out) in scheduler.threads.iter_mut().zip(finished.iter_mut()) {
            if slot.as_ref().is_some_and(|t| {
                t.detached && matches!(t.state, State::Exited { .. }) && !t.on_cpu.load(Acquire)
            }) {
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
/// "return" lands in the other thread.
///
/// The vector (SSE) registers aren't saved: nothing keeps anything in them
/// across a switch (see `cpu::enable_sse`). They're zeroed, so no thread
/// sees what another left there.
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
        "pxor xmm0, xmm0",
        "pxor xmm1, xmm1",
        "pxor xmm2, xmm2",
        "pxor xmm3, xmm3",
        "pxor xmm4, xmm4",
        "pxor xmm5, xmm5",
        "pxor xmm6, xmm6",
        "pxor xmm7, xmm7",
        "pxor xmm8, xmm8",
        "pxor xmm9, xmm9",
        "pxor xmm10, xmm10",
        "pxor xmm11, xmm11",
        "pxor xmm12, xmm12",
        "pxor xmm13, xmm13",
        "pxor xmm14, xmm14",
        "pxor xmm15, xmm15",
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
