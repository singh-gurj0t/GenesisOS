//! Interrupts: the CPU's interrupt table (IDT) and what happens on each
//! interrupt.
//!
//! Every interrupt enters through a tiny assembly stub that pushes its vector
//! number, saves all registers and calls `dispatch`. Vectors 0-31 are CPU
//! exceptions (faults in our own code); the APIC delivers device interrupts
//! on the vectors below.

use core::arch::global_asm;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::cpu::{self, DescriptorTablePointer};
use crate::linux::Filled;
use crate::{apic, console, gdt, keyboard, memory, scheduler, smp, time};

/// A thousand ticks a second: sleeps and the desktop's frames can be timed
/// to the millisecond, fast enough for a 144 Hz display.
pub const TIMER_HZ: u64 = 1000;

pub const TIMER_VECTOR: u8 = 32;
pub const KEYBOARD_VECTOR: u8 = 33;
pub const MOUSE_VECTOR: u8 = 34;
/// Intel's graphics, while they show the desktop (see `gpu::interrupted`).
pub const GPU_VECTOR: u8 = 35;
/// A USB controller's (see `usb::interrupted`).
pub const USB_VECTOR: u8 = 36;
/// The Wi-Fi card's (see `wifi::interrupted`).
pub const WIFI_VECTOR: u8 = 38;
pub const SPURIOUS_VECTOR: u8 = 0xFF;
/// Another core unmapped memory: forget the old translations.
pub const FLUSH_VECTOR: u8 = 0xFD;
/// Wakes a core sleeping in tickless idle: there's work for it.
pub const WAKE_VECTOR: u8 = 0xFC;
/// The thread a core runs was sent a signal, or is to end: it sees to it
/// now, though it may make no system call for a long time.
pub const NUDGE_VECTOR: u8 = 0xFB;
/// Runs a function on every core (`smp::on_every_core`).
pub const EVERY_CORE_VECTOR: u8 = 37;

const NON_MASKABLE: u64 = 2;
const BREAKPOINT: u64 = 3;
const DOUBLE_FAULT: usize = 8;
const GENERAL_PROTECTION: u64 = 13;
const PAGE_FAULT: u64 = 14;
/// `int 0x80`: Linux's 32-bit system calls (see `linux::call_32bit`).
const LINUX_32BIT_CALL: u64 = 0x80;
const TIMER: u64 = TIMER_VECTOR as u64;
const KEYBOARD: u64 = KEYBOARD_VECTOR as u64;
const MOUSE: u64 = MOUSE_VECTOR as u64;
const GPU: u64 = GPU_VECTOR as u64;
const USB: u64 = USB_VECTOR as u64;
const WIFI: u64 = WIFI_VECTOR as u64;
const FLUSH: u64 = FLUSH_VECTOR as u64;
const WAKE: u64 = WAKE_VECTOR as u64;
const NUDGE: u64 = NUDGE_VECTOR as u64;
const EVERY_CORE: u64 = EVERY_CORE_VECTOR as u64;

const EXCEPTION_NAMES: [&str; 22] = [
    "Divide Error",
    "Debug",
    "Non-Maskable Interrupt",
    "Breakpoint",
    "Overflow",
    "Bound Range Exceeded",
    "Invalid Opcode",
    "Device Not Available",
    "Double Fault",
    "Coprocessor Segment Overrun",
    "Invalid TSS",
    "Segment Not Present",
    "Stack-Segment Fault",
    "General Protection Fault",
    "Page Fault",
    "Reserved",
    "x87 Floating-Point Error",
    "Alignment Check",
    "Machine Check",
    "SIMD Floating-Point Error",
    "Virtualization Exception",
    "Control Protection Exception",
];

static TICKS: AtomicU64 = AtomicU64::new(0);
static KERNEL_CRASHED: AtomicBool = AtomicBool::new(false);

/// Stops every other core, once the kernel has crashed: nothing should keep
/// running on a broken kernel or draw over the crash screen.
pub fn stop_other_cores() {
    if !KERNEL_CRASHED.swap(true, Ordering::SeqCst) && smp::cpus().count() > 1 {
        apic::interrupt_other_cores();
    }
}
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// The time since startup in ticks, `TIMER_HZ` a second: by the cycle
/// counter, whether or not a core took its timer's interrupts (see `time`).
pub fn ticks() -> u64 {
    if time::is_steady() { time::nanoseconds() / (time::SECOND / TIMER_HZ) } else { interrupts_counted() }
}

/// How many timer interrupts the first core has taken: the time, where the
/// cycle counter can't tell it.
pub fn interrupts_counted() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Breakpoint exceptions handled so far.
pub fn breakpoints() -> u64 {
    BREAKPOINTS.load(Ordering::Relaxed)
}

/// The registers saved by `isr_common`, lowest address first.
#[repr(C)]
#[allow(dead_code)] // the stub restores these; only some are read here
struct InterruptFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    vector: u64,
    error_code: u64,
    // Pushed by the CPU.
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    flags: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    const MISSING: IdtEntry = IdtEntry {
        offset_low: 0,
        selector: 0,
        ist: 0,
        flags: 0,
        offset_mid: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn new(handler: u64, ist: u8) -> IdtEntry {
        IdtEntry {
            offset_low: handler as u16,
            selector: gdt::KERNEL_CODE,
            ist,
            flags: 0x8E, // present, ring 0, interrupt gate (interrupts stay off in the handler)
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

static mut IDT: [IdtEntry; 256] = [IdtEntry::MISSING; 256];

unsafe extern "C" {
    /// The 256 entry stubs defined in assembly below, 16 bytes apart.
    fn isr_stubs();
}

/// Builds the interrupt table and installs it on this core. Interrupts stay
/// off until the caller enables them.
pub fn init() {
    let stubs = isr_stubs as *const () as u64;
    unsafe {
        let idt = &raw mut IDT;
        for vector in 0..256 {
            let ist = if vector == DOUBLE_FAULT { gdt::DOUBLE_FAULT_IST } else { 0 };
            (*idt)[vector] = IdtEntry::new(stubs + 16 * vector as u64, ist);
        }
        // int3 and into may be used by programs (ring 3), as on Linux:
        // else they'd be general protection faults. So may `int 0x80`.
        for vector in [BREAKPOINT as usize, 4, LINUX_32BIT_CALL as usize] {
            (*idt)[vector].flags = 0xEE;
        }
    }
    load();
}

/// Installs the (shared) interrupt table on this core.
pub fn load() {
    unsafe {
        cpu::load_idt(&DescriptorTablePointer {
            limit: (size_of::<[IdtEntry; 256]>() - 1) as u16,
            base: &raw const IDT as u64,
        });
    }
}

/// Called by `isr_common` for every interrupt, with interrupts off.
/// Must never touch the console lock: the code it interrupted may hold it.
extern "sysv64" fn dispatch(frame: &mut InterruptFrame) {
    match frame.vector {
        // Another core crashed and is stopping this one.
        NON_MASKABLE if KERNEL_CRASHED.load(Ordering::SeqCst) => cpu::halt_forever(),
        // A program's int3: for a Linux program SIGTRAP, to its handler if
        // it has one; else it ends.
        BREAKPOINT if frame.cs & 3 == 3 => {
            if !(scheduler::is_linux() && linux_fault_handled(frame)) {
                exception(frame);
            }
        }
        BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        }
        // A Linux program's 32-bit system call (Wine makes some from 64-bit
        // code too). Genesis's own programs have none: as before, it ends.
        LINUX_32BIT_CALL if frame.cs & 3 == 3 => {
            if !scheduler::is_linux() {
                program_crashed(frame, "General Protection Fault");
            }
            // (From user mode: no kernel locks held.)
            cpu::enable_interrupts();
            let arguments = [frame.rbx, frame.rcx, frame.rdx, frame.rsi, frame.rdi, frame.rbp].map(|r| r as u32);
            frame.rax = crate::linux::call_32bit(frame.rax as u32, arguments);
            cpu::disable_interrupts();
            stop_if_ended(frame);
        }
        // A model-specific register this processor doesn't have, read or
        // written through `cpu::try_read_msr`/`try_write_msr`: it says so
        // instead of stopping the kernel.
        GENERAL_PROTECTION if frame.cs & 3 == 0 && cpu::msr_way_out(frame.rip).is_some() => {
            frame.rip = cpu::msr_way_out(frame.rip).unwrap_or(frame.rip);
        }
        // The kernel copying to or from a program's memory (see
        // `usercopy`), which changed after the system call checked it:
        // the copy stops there, and the call fails.
        PAGE_FAULT if frame.cs & 3 == 0 && in_user_copy(frame) => user_copy_fault(frame),
        // A Linux program touching memory it has but hadn't used yet: the
        // page is given now (see linux/memory.rs), and it goes on; or, with
        // no memory left, it's the one that was ended for it. A fault of its
        // own is as any other, below.
        PAGE_FAULT if frame.cs & 3 == 3 && scheduler::is_linux() => match linux_page_given(frame) {
            Filled::Yes => {}
            Filled::NoMemory => stop_if_ended(frame),
            Filled::No => linux_fault(frame),
        },
        // A Linux program's own fault, which it handles (SIGSEGV and so
        // on: Wine makes Windows' exceptions of them): its handler runs.
        0..32 if frame.cs & 3 == 3 && scheduler::is_linux() => linux_fault(frame),
        0..32 => exception(frame),
        TIMER => {
            // Every core has a timer; only the first one's are counted.
            if smp::current().index == 0 {
                TICKS.fetch_add(1, Ordering::Relaxed);
            }
            let now = ticks();
            apic::end_of_interrupt();
            // (Any core's does: they may all but one be asleep, and it needn't
            // be the first.)
            crate::linux::ring_alarms(now);
            scheduler::tick(now, frame.cs & 3 == 3);
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        FLUSH => {
            memory::flush_requested();
            apic::end_of_interrupt();
        }
        EVERY_CORE => {
            smp::every_core_requested();
            apic::end_of_interrupt();
        }
        WAKE => {
            apic::end_of_interrupt();
            smp::current().reschedule.store(true, Ordering::Relaxed);
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        NUDGE => {
            apic::end_of_interrupt();
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        // The keyboard and mouse share one controller and one handler.
        KEYBOARD | MOUSE => {
            keyboard::handle_interrupt();
            apic::end_of_interrupt();
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        GPU => {
            crate::gpu::interrupted();
            apic::end_of_interrupt();
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        USB => {
            crate::usb::interrupted();
            apic::end_of_interrupt();
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        WIFI => {
            crate::wifi::interrupted();
            apic::end_of_interrupt();
            scheduler::on_interrupt_exit();
            stop_if_ended(frame);
        }
        // Anything else is a spurious interrupt, from the APIC or the
        // switched-off legacy PIC, and must not be acknowledged.
        _ => {}
    }
}

/// Whether a page fault in the kernel was one of `usercopy`'s copies, at
/// a program's address (any other is a fault in the kernel itself).
fn in_user_copy(frame: &InterruptFrame) -> bool {
    crate::usercopy::way_out(frame.rip).is_some() && cpu::read_cr2() < common::layout::USER_END
}

/// One of `usercopy`'s copies met a program's memory it may not use. A
/// Linux program's page is first given as to the program, if it would be:
/// one it has but hadn't used yet, or one shared after `fork` (another of
/// its threads forked while this one waited: every page is shared then,
/// until written). Then the copy goes on; otherwise it stops, short.
fn user_copy_fault(frame: &mut InterruptFrame) {
    if scheduler::is_linux() && linux_page_given_to_kernel(frame) {
        return;
    }
    if let Some(way_out) = crate::usercopy::way_out(frame.rip) {
        frame.rip = way_out;
        crate::usercopy::STOPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// A Linux program's own fault: its handler runs, if it has one, else it
/// ends.
fn linux_fault(frame: &mut InterruptFrame) {
    if !linux_fault_handled(frame) {
        exception(frame);
    }
}

/// Whether a Linux program's fault goes to its signal handler (made to run
/// now, from `frame`): see `linux::fault_to_handler`.
fn linux_fault_handled(frame: &mut InterruptFrame) -> bool {
    let (vector, error, cr2) = (frame.vector, frame.error_code, cpu::read_cr2());
    to_handler(frame, |registers| crate::linux::fault_to_handler(vector, error, cr2, registers))
}

/// Runs `deliver` with the registers of the Linux program `frame`
/// interrupted, which makes them a signal handler's (and says so) if one
/// is to run: the program then goes on there.
fn to_handler(frame: &mut InterruptFrame, deliver: impl FnOnce(&mut crate::linux::UserRegisters) -> bool) -> bool {
    // From user mode: no kernel locks held (see `linux_page_given`).
    cpu::enable_interrupts();
    let mut registers = crate::linux::UserRegisters([
        frame.r8, frame.r9, frame.r10, frame.r11, frame.r12, frame.r13, frame.r14, frame.r15, frame.rdi, frame.rsi, frame.rbp, frame.rbx, frame.rdx, frame.rax,
        frame.rcx, frame.rsp, frame.rip, frame.rflags,
    ], frame.cs as u16);
    let handled = deliver(&mut registers);
    cpu::disable_interrupts();
    if handled {
        (frame.cs, frame.ss) = (registers.1 as u64, gdt::USER_DATA as u64);
        let r = registers.0;
        (frame.r8, frame.r9, frame.r10, frame.r11, frame.r12, frame.r13, frame.r14, frame.r15) = (r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]);
        (frame.rdi, frame.rsi, frame.rbp, frame.rbx, frame.rdx, frame.rax, frame.rcx) = (r[8], r[9], r[10], r[11], r[12], r[13], r[14]);
        (frame.rsp, frame.rip) = (r[15], r[16]);
        frame.rflags = (r[17] & crate::process::USER_FLAGS_KEPT) | 0x202;
    }
    handled
}

/// Whether a Linux program's page fault was at memory it has but hadn't
/// used yet, now given a page (or there was none left, and it's to end).
fn linux_page_given(frame: &InterruptFrame) -> Filled {
    let address = cpu::read_cr2();
    // From user mode, the thread holds no kernel locks: it may wait for the
    // program's with interrupts on (another of its threads, interrupted,
    // may hold them). Off again before going back, for `swapgs`.
    cpu::enable_interrupts();
    // (Or a page it shares with a copy of itself, written to: see
    // `Process::linux_fill`.)
    let given = crate::linux::fill_on_fault(address, frame.error_code);
    cpu::disable_interrupts();
    given
}

/// For `user_copy_fault`. Only if interrupts were on (no lock held with
/// them off: giving the page may wait for the program's locks, which
/// another of its threads, interrupted, may hold).
fn linux_page_given_to_kernel(frame: &InterruptFrame) -> bool {
    const INTERRUPTS_ON: u64 = 0x200;
    let address = cpu::read_cr2();
    if address >= common::layout::USER_END || frame.rflags & INTERRUPTS_ON == 0 {
        return false;
    }
    cpu::enable_interrupts();
    let given = crate::linux::fill_on_fault(address, frame.error_code);
    cpu::disable_interrupts();
    given == Filled::Yes
}

/// A program that was ended ("End task"), or a Linux program sent a signal
/// that ends it (Ctrl+C, say, while it's busy and makes no system calls),
/// stops when an interrupt catches it running in user mode, where it holds
/// no kernel locks (so it may end with interrupts on). One sent a signal it
/// catches runs its handler, from right where it was: a thread that only
/// calculates may make no system call for a long time, and others wait for
/// it to answer (Wine suspends Windows threads so, for .NET's garbage
/// collector among others).
fn stop_if_ended(frame: &mut InterruptFrame) {
    if frame.cs & 3 != 3 {
        return;
    }
    if scheduler::should_stop() {
        cpu::enable_interrupts();
        scheduler::exit(if scheduler::is_linux() { crate::linux::stop_code() } else { -9 });
    }
    if scheduler::is_linux() && crate::linux::thread_must_end() {
        cpu::enable_interrupts();
        scheduler::exit(-9);
    }
    if scheduler::is_linux() && crate::linux::fatal_signal_pending() {
        cpu::enable_interrupts();
        crate::linux::die_of_signal();
    }
    if scheduler::is_linux() && crate::linux::signal_waiting() {
        to_handler(frame, crate::linux::signal_to_handler);
    }
}

/// Shows the crash screen for a CPU exception and stops the kernel.
fn exception(frame: &InterruptFrame) -> ! {
    let name = EXCEPTION_NAMES.get(frame.vector as usize).copied().unwrap_or("Reserved");
    if frame.cs & 3 == 3 {
        program_crashed(frame, name);
    }
    stop_other_cores();
    console::emergency(format_args!(
        "\nCPU EXCEPTION: {name} (vector {}, error code {:#x})\n  RIP {:#018x}  RSP {:#018x}  RFLAGS {:#x}\n",
        frame.vector, frame.error_code, frame.rip, frame.rsp, frame.rflags
    ));
    if frame.vector == PAGE_FAULT {
        console::emergency(format_args!("  while accessing address {:#x}\n", cpu::read_cr2()));
    }
    if frame.vector == DOUBLE_FAULT as u64 && memory::in_stack_guard(frame.rsp) {
        console::emergency(format_args!("  cause: the kernel stack overflowed into its guard page\n"));
    }
    console::emergency(format_args!(
        "  RAX {:#x}  RBX {:#x}  RCX {:#x}  RDX {:#x}\n\nThe kernel has stopped. Restart the computer to continue.\n",
        frame.rax, frame.rbx, frame.rcx, frame.rdx
    ));
    cpu::halt_forever()
}

/// A program in user mode faulted: stop that program (every thread of it),
/// and only that one.
fn program_crashed(frame: &InterruptFrame, name: &str) -> ! {
    // The fault came from user mode, so this thread holds no kernel locks
    // and can safely run with interrupts on while it reports and exits.
    let address = cpu::read_cr2();
    cpu::enable_interrupts();
    let program = scheduler::current_info();
    let (program, rip) = (program.name(), frame.rip);
    let message = "The rest of the system is fine.";
    // A Linux program's parent hears it ended by the signal Linux would
    // send for this (SIGSEGV and so on).
    if scheduler::is_linux() {
        crate::linux::crashed(frame.vector);
    }
    if frame.vector == PAGE_FAULT {
        console::notice(
            console::RED,
            format_args!("Program '{program}' crashed: {name} at {rip:#x}, accessing {address:#x}. {message}\n"),
        );
    } else {
        console::notice(console::RED, format_args!("Program '{program}' crashed: {name} at {rip:#x}. {message}\n"));
    }
    scheduler::exit_program(-1)
}

// One 16-byte stub per vector, so stub N lives at isr_stubs + 16 * N. The
// CPU pushes an error code for vectors 8, 10-14, 17, 21, 29 and 30; for all
// others the stub pushes a 0 so every frame has the same layout.
//
// isr_common then saves every general-purpose register, passes `dispatch` a
// pointer to them, restores them and returns from the interrupt. The CPU
// aligns the stack to 16 bytes on entry, and the 22 values pushed by then
// keep it aligned for the call.
global_asm!(
    ".balign 16",
    ".global isr_stubs",
    "isr_stubs:",
    ".set isr_vector, 0",
    ".rept 256",
    ".balign 16",
    ".if isr_vector == 8 || (isr_vector >= 10 && isr_vector <= 14) || isr_vector == 17 || isr_vector == 21 || isr_vector == 29 || isr_vector == 30",
    ".else",
    "pushq $0",
    ".endif",
    "pushq $isr_vector",
    "jmp isr_common",
    ".set isr_vector, isr_vector + 1",
    ".endr",
    "",
    "isr_common:",
    // Coming from user mode (the saved CS has privilege level 3)? Then GS
    // still holds the program's base; swap in this core's.
    "testb $3, 24(%rsp)",
    "jz 1f",
    "swapgs",
    "1:",
    "pushq %rax",
    "pushq %rbx",
    "pushq %rcx",
    "pushq %rdx",
    "pushq %rsi",
    "pushq %rdi",
    "pushq %rbp",
    "pushq %r8",
    "pushq %r9",
    "pushq %r10",
    "pushq %r11",
    "pushq %r12",
    "pushq %r13",
    "pushq %r14",
    "pushq %r15",
    "movq %rsp, %rdi",
    "cld",
    "call {dispatch}",
    "popq %r15",
    "popq %r14",
    "popq %r13",
    "popq %r12",
    "popq %r11",
    "popq %r10",
    "popq %r9",
    "popq %r8",
    "popq %rbp",
    "popq %rdi",
    "popq %rsi",
    "popq %rdx",
    "popq %rcx",
    "popq %rbx",
    "popq %rax",
    "addq $16, %rsp", // drop the vector and error code
    "testb $3, 8(%rsp)", // going back to user mode? Then swap GS back.
    "jz 2f",
    "swapgs",
    "2:",
    "iretq",
    dispatch = sym dispatch,
    options(att_syntax),
);
