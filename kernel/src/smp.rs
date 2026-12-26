//! Multi-core support: each core's own state, and starting the other cores.
//!
//! The firmware hands the kernel one running core (the "bootstrap
//! processor"). The others wait for an INIT and then a STARTUP interrupt
//! from it, and begin in 16-bit real mode at a page below 1 MiB. The
//! trampoline we copy there walks them through 32-bit mode into 64-bit mode
//! and into `ap_entry`.
//!
//! Every core finds its own `Cpu` through the GS segment base, which points
//! at it whenever the core runs kernel code.

use alloc::boxed::Box;
use core::arch::{asm, global_asm};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

use common::layout::PAGE_SIZE;
use common::paging::{self, WRITABLE};

use crate::gdt::{self, CpuTables};
use crate::memory::{self, KernelFrames, KernelStack};
use crate::{acpi, apic, cpu, interrupts, scheduler, syscall, time};

pub const MAX_CPUS: usize = 16;

const GS_BASE: u32 = 0xC000_0101;
pub const KERNEL_GS_BASE: u32 = 0xC000_0102;

/// One core's state. The first three fields are read from assembly by
/// offset, so they must stay where they are.
#[repr(C)]
pub struct Cpu {
    /// Points at this structure (offset 0).
    self_ptr: AtomicU64,
    /// The kernel stack `syscall_entry` switches to (offset 8).
    pub kernel_rsp: AtomicU64,
    /// Where `syscall_entry` parks the program's stack pointer (offset 16).
    user_rsp: AtomicU64,
    pub index: usize,
    pub apic_id: AtomicU32,
    pub tables: AtomicPtr<CpuTables>,
    pub online: AtomicBool,
    // The scheduler's state for this core, which only this core changes.
    pub current: AtomicUsize,
    pub idle: AtomicUsize,
    pub slice_left: AtomicU64,
    pub reschedule: AtomicBool,
    /// Not zero while the running thread mustn't lose its turn (see
    /// `scheduler::stay`), which is then taken as soon as it may.
    pub staying: AtomicU32,
    /// Tickless idle: asleep with its tick stopped; `sleeping` until someone
    /// wakes it, `tick_stopped` until it starts its tick again; what its
    /// MWAIT watches.
    pub sleeping: AtomicBool,
    pub tick_stopped: AtomicBool,
    pub wake_word: AtomicU64,
    /// How many times it has gone to sleep for want of work.
    pub sleeps: AtomicU64,
    /// When it last did, and how long it usually sleeps then, lately, in
    /// microseconds.
    pub asleep_from: AtomicU64,
    pub usual_sleep: AtomicU64,
    /// The thread this core is switching away from, whose `on_cpu` flag is
    /// cleared once its registers are safely saved.
    pub previous: AtomicPtr<AtomicBool>,
    /// How long this core has been busy (not running its idle thread), and
    /// idle, in nanoseconds, up to when that was last counted
    /// (`time::nanoseconds`); and how many ticks found it busy, in a
    /// program's own code and in the kernel. (See `scheduler::Ran`.)
    pub busy_time: AtomicU64,
    pub idle_time: AtomicU64,
    pub counted: AtomicU64,
    pub program_ticks: AtomicU64,
    pub kernel_ticks: AtomicU64,
    /// Where the program thread this core runs keeps its vector registers
    /// while it isn't running, or null for a kernel thread (see `vectors`).
    pub vector_state: AtomicPtr<u8>,
    /// The page tables this core has loaded (set before loading them), so
    /// memory a program gives back is forgotten only by the cores that may
    /// remember it: loading other tables forgets a program's pages.
    pub address_space: AtomicU64,
    /// The running thread's FS base (as last loaded), its GS base (as
    /// last loaded into KERNEL_GS_BASE, where a program's is while the
    /// kernel runs), and whether it runs a Linux program.
    pub fs_base: AtomicU64,
    pub gs_base: AtomicU64,
    pub linux: AtomicBool,
    /// How far its cycle counter is ahead of the first core's, if they
    /// don't agree (see `time::meet`).
    pub cycles_ahead: AtomicI64,
}

impl Cpu {
    const fn new(index: usize) -> Cpu {
        Cpu {
            self_ptr: AtomicU64::new(0),
            kernel_rsp: AtomicU64::new(0),
            user_rsp: AtomicU64::new(0),
            index,
            apic_id: AtomicU32::new(0),
            tables: AtomicPtr::new(null_mut()),
            online: AtomicBool::new(false),
            current: AtomicUsize::new(0),
            idle: AtomicUsize::new(0),
            slice_left: AtomicU64::new(0),
            reschedule: AtomicBool::new(false),
            staying: AtomicU32::new(0),
            sleeping: AtomicBool::new(false),
            tick_stopped: AtomicBool::new(false),
            wake_word: AtomicU64::new(0),
            sleeps: AtomicU64::new(0),
            asleep_from: AtomicU64::new(0),
            usual_sleep: AtomicU64::new(0),
            previous: AtomicPtr::new(null_mut()),
            busy_time: AtomicU64::new(0),
            idle_time: AtomicU64::new(0),
            counted: AtomicU64::new(0),
            program_ticks: AtomicU64::new(0),
            kernel_ticks: AtomicU64::new(0),
            vector_state: AtomicPtr::new(null_mut()),
            address_space: AtomicU64::new(0),
            fs_base: AtomicU64::new(0),
            gs_base: AtomicU64::new(0),
            linux: AtomicBool::new(false),
            cycles_ahead: AtomicI64::new(0),
        }
    }
}

static BOOT_CPU: Cpu = Cpu::new(0);
static CPUS: [AtomicPtr<Cpu>; MAX_CPUS] = [const { AtomicPtr::new(null_mut()) }; MAX_CPUS];
static CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Whether `current` works yet: the boot core has its `Cpu` (the screen is
/// drawn on before that).
static READY: AtomicBool = AtomicBool::new(false);

/// Whether `current` may be called yet.
pub fn ready() -> bool {
    READY.load(Relaxed)
}

/// The core this code is running on. With interrupts on, the thread may
/// move to another core straight afterwards.
pub fn current() -> &'static Cpu {
    let cpu: u64;
    unsafe { asm!("mov {}, gs:[0]", out(reg) cpu, options(nostack, readonly, preserves_flags)) };
    unsafe { &*(cpu as *const Cpu) }
}

/// Core `index`, if it's there.
pub fn cpu(index: usize) -> Option<&'static Cpu> {
    unsafe { CPUS.get(index)?.load(Acquire).as_ref() }
}

/// Every core that is running.
pub fn cpus() -> impl Iterator<Item = &'static Cpu> {
    CPUS.iter()
        .take(CPU_COUNT.load(Acquire))
        .filter_map(|cpu| unsafe { cpu.load(Acquire).as_ref() })
        .filter(|cpu| cpu.online.load(Acquire))
}

/// Makes GS point at `cpu` on this core while in the kernel. (User mode
/// gets a zero GS base; `swapgs` exchanges the two on the way in and out.)
unsafe fn adopt(cpu: &'static Cpu) {
    let address = cpu as *const Cpu as u64;
    cpu.self_ptr.store(address, Relaxed);
    unsafe {
        cpu::write_msr(GS_BASE, address);
        cpu::write_msr(KERNEL_GS_BASE, 0);
    }
}

/// Sets up the boot core's state. Call right after `gdt::init`.
pub fn init_boot_cpu(tables: *mut CpuTables) {
    BOOT_CPU.tables.store(tables, Relaxed);
    BOOT_CPU.online.store(true, Relaxed);
    unsafe { adopt(&BOOT_CPU) };
    CPUS[0].store(&raw const BOOT_CPU as *mut Cpu, Release);
    CPU_COUNT.store(1, Release);
    READY.store(true, Relaxed);
}

/// Starts every other core the ACPI tables list, one at a time, and
/// returns how many came online. Needs interrupts on and the scheduler
/// running, as it sleeps while it waits.
pub fn start_other_cpus() -> usize {
    let boot_apic = apic::local_apic_id();
    BOOT_CPU.apic_id.store(boot_apic, Relaxed);
    let Some([trampoline, temporary_tables]) = memory::low_pages() else {
        return 0;
    };
    prepare_trampoline(trampoline, temporary_tables);

    let mut started = 0;
    for &apic_id in acpi::madt().cpus.iter().filter(|&&id| id != boot_apic) {
        let index = CPU_COUNT.load(Relaxed);
        if index == MAX_CPUS {
            break;
        }
        if start_cpu(index, apic_id, trampoline) {
            started += 1;
        }
    }
    started
}

fn start_cpu(index: usize, apic_id: u32, trampoline: u64) -> bool {
    let Some(stack) = KernelStack::new() else {
        return false;
    };
    let stack_top = stack.top();
    let cpu: &'static Cpu = Box::leak(Box::new(Cpu::new(index)));
    cpu.apic_id.store(apic_id, Relaxed);
    // The new core's startup code becomes its idle thread.
    let Some(idle) = scheduler::add_idle(index, stack) else {
        return false;
    };
    cpu.idle.store(idle, Relaxed);
    cpu.current.store(idle, Relaxed);
    CPUS[index].store(cpu as *const Cpu as *mut Cpu, Release);
    set_launch(trampoline, stack_top, cpu);
    time::expect();

    // Intel's start-up sequence: INIT, a pause, then STARTUP (twice if
    // needed). A virtual machine's processor may take its time, on a busy
    // or a slow computer, and mustn't turn up once it's been given up on.
    apic::send_init(apic_id);
    scheduler::sleep(10);
    for tries in [20, 500] {
        apic::send_startup(apic_id, (trampoline / PAGE_SIZE) as u8);
        for _ in 0..tries {
            scheduler::sleep(10);
            if time::meet(cpu) {
                // (It's about to say so.)
                scheduler::sleep(1);
            }
            if cpu.online.load(Acquire) {
                CPU_COUNT.store(index + 1, Release);
                return true;
            }
        }
    }
    // The core never answered. Its stack stays allocated in case it wakes
    // up late; everything else about it is forgotten.
    scheduler::forget(idle);
    CPUS[index].store(null_mut(), Release);
    false
}

/// Where a started core arrives, in 64-bit mode, on its own stack, but still
/// on the trampoline's temporary page tables.
extern "sysv64" fn ap_entry(cpu: &'static Cpu) -> ! {
    // The same memory types as every other core, before using the kernel's
    // page tables (which use them).
    cpu::set_page_attributes();
    cpu::enable_protections();
    crate::vectors::enable_this_cpu();
    unsafe { cpu::write_cr3(memory::kernel_tables()) };
    // (Before its own tables too, which come from the heap: whose lock needs
    // to know the core. Loading them clears GS again.)
    unsafe { adopt(cpu) };
    cpu.tables.store(gdt::init_ap(), Relaxed);
    unsafe { adopt(cpu) };
    interrupts::load();
    syscall::init_this_cpu();
    apic::init_this_cpu();
    time::answer();
    cpu.online.store(true, Release);
    scheduler::run_idle()
}

// The trampoline's data, at a fixed offset in its page. `prepare_trampoline`
// and `set_launch` fill it in; the assembly reads it at these offsets.
const DATA: u64 = 0x800;
const GDT: u64 = DATA; // 4 entries
const GDT_POINTER: u64 = DATA + 0x20; // limit (16 bits), base (32 bits)
const JUMP_32: u64 = DATA + 0x28; // offset (32 bits), selector (16 bits)
const JUMP_64: u64 = DATA + 0x30; // offset (32 bits), selector (16 bits)
const PAGE_TABLES: u64 = DATA + 0x38; // physical address, below 4 GiB
const EFER_BITS: u64 = DATA + 0x40;
const STACK: u64 = DATA + 0x50;
const ENTRY: u64 = DATA + 0x58;
const ARGUMENT: u64 = DATA + 0x60;

// The trampoline's own GDT: 32-bit code and data, then 64-bit code.
const TRAMPOLINE_GDT: [u64; 4] = [0, 0x00CF_9A00_0000_FFFF, 0x00CF_9200_0000_FFFF, 0x00AF_9A00_0000_FFFF];
const CODE_32: u16 = 0x08;
const CODE_64: u16 = 0x18;

const EFER_LONG_MODE: u32 = 1 << 8;
const EFER_NO_EXECUTE: u32 = 1 << 11;

unsafe extern "C" {
    fn ap_trampoline_start();
    fn ap_protected_mode();
    fn ap_long_mode();
    fn ap_trampoline_end();
}

fn offset_of(label: unsafe extern "C" fn()) -> u64 {
    label as *const () as u64 - ap_trampoline_start as *const () as u64
}

/// Copies the trampoline into `page` and builds its temporary page tables
/// in `tables`. Both are below 1 MiB, where a waking core can reach them.
fn prepare_trampoline(page: u64, tables: u64) {
    let length = offset_of(ap_trampoline_end) as usize;
    assert!(length as u64 <= DATA, "the trampoline code overlaps its data");
    let base = memory::phys_to_virt(page);
    unsafe { core::ptr::copy_nonoverlapping(ap_trampoline_start as *const u8, base as *mut u8, length) };

    // The kernel half as usual, plus the first 2 MiB at their physical
    // address, so the trampoline keeps running once paging is on.
    let top = paging::table_at(&KernelFrames, tables);
    top.fill(0);
    top[256..].copy_from_slice(&paging::table_at(&KernelFrames, memory::kernel_tables())[256..]);
    paging::map(&mut KernelFrames, tables, 0, 0, WRITABLE, true).expect("no memory for the trampoline's page tables");

    let write = |offset: u64, bytes: &[u8]| unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + offset) as *mut u8, bytes.len())
    };
    for (i, entry) in TRAMPOLINE_GDT.iter().enumerate() {
        write(GDT + 8 * i as u64, &entry.to_le_bytes());
    }
    write(GDT_POINTER, &(size_of_val(&TRAMPOLINE_GDT) as u16 - 1).to_le_bytes());
    write(GDT_POINTER + 2, &((page + GDT) as u32).to_le_bytes());
    write(JUMP_32, &((page + offset_of(ap_protected_mode)) as u32).to_le_bytes());
    write(JUMP_32 + 4, &CODE_32.to_le_bytes());
    write(JUMP_64, &((page + offset_of(ap_long_mode)) as u32).to_le_bytes());
    write(JUMP_64 + 4, &CODE_64.to_le_bytes());
    write(PAGE_TABLES, &(tables as u32).to_le_bytes());
    let no_execute = if memory::no_execute() != 0 { EFER_NO_EXECUTE } else { 0 };
    write(EFER_BITS, &(EFER_LONG_MODE | no_execute).to_le_bytes());
}

/// Tells the trampoline which stack and `Cpu` the next core gets.
fn set_launch(page: u64, stack_top: u64, cpu: &'static Cpu) {
    let base = memory::phys_to_virt(page);
    unsafe {
        ((base + STACK) as *mut u64).write_volatile(stack_top);
        ((base + ENTRY) as *mut u64).write_volatile(ap_entry as *const () as u64);
        ((base + ARGUMENT) as *mut u64).write_volatile(cpu as *const Cpu as u64);
    }
}

// The trampoline. It's assembled into the kernel as data and copied to a
// page below 1 MiB; a core starts at its first byte in 16-bit real mode,
// with CS set to the page's address / 16.
global_asm!(
    ".pushsection .rodata.ap_trampoline, \"a\"",
    ".global ap_trampoline_start",
    ".global ap_protected_mode",
    ".global ap_long_mode",
    ".global ap_trampoline_end",
    ".code16",
    "ap_trampoline_start:",
    "cli",
    "cld",
    "mov %cs, %ax",
    "mov %ax, %ds",
    // EBX = the page's physical address, used as a base from 32-bit mode on.
    "xor %ebx, %ebx",
    "mov %cs, %bx",
    "shl $4, %ebx",
    "lgdtl {gdt_pointer}",
    "mov %cr0, %eax",
    "or $1, %eax", // protected mode on
    "mov %eax, %cr0",
    "ljmpl *{jump_32}",
    ".code32",
    "ap_protected_mode:",
    "mov $0x10, %ax",
    "mov %ax, %ds",
    "mov %ax, %es",
    "mov %ax, %ss",
    "mov %cr4, %eax",
    "or $0x20, %eax", // 64-bit page table entries (PAE)
    "mov %eax, %cr4",
    "mov {page_tables}(%ebx), %eax",
    "mov %eax, %cr3",
    "mov $0xC0000080, %ecx", // EFER: long mode, and no-execute if we use it
    "rdmsr",
    "or {efer_bits}(%ebx), %eax",
    "wrmsr",
    "mov %cr0, %eax",
    "or $0x80000000, %eax", // paging on, which activates long mode
    "mov %eax, %cr0",
    "ljmpl *{jump_64}(%ebx)",
    ".code64",
    "ap_long_mode:",
    "mov %ebx, %ebx", // clear the upper half of RBX
    "mov {stack}(%rbx), %rsp",
    "mov {argument}(%rbx), %rdi",
    "call *{entry}(%rbx)",
    "ud2",
    "ap_trampoline_end:",
    ".popsection",
    gdt_pointer = const GDT_POINTER,
    jump_32 = const JUMP_32,
    jump_64 = const JUMP_64,
    page_tables = const PAGE_TABLES,
    efer_bits = const EFER_BITS,
    stack = const STACK,
    argument = const ARGUMENT,
    entry = const ENTRY,
    options(att_syntax),
);

/// What `on_every_core` asked every other core to run, and how many
/// haven't yet.
static EVERY_FUNCTION: AtomicUsize = AtomicUsize::new(0);
static EVERY_WAITING: AtomicUsize = AtomicUsize::new(0);
static EVERY_LOCK: crate::sync::Mutex<()> = crate::sync::Mutex::new(());

/// Runs `f` on every core that's online, this one too (with interrupts
/// off), and returns once all have: for what each core keeps for itself,
/// such as its model-specific registers. `f` mustn't lock or allocate (it
/// runs in an interrupt). Must be called with interrupts on and no locks
/// held, so the other cores can be waited for; one caller at a time, each
/// spinning with interrupts on for its turn, as `memory::flush_everywhere`
/// does, so two callers (or a flush) can't wait for each other. A core
/// asleep in MWAIT wakes for it and goes back to sleep.
pub fn on_every_core(f: fn()) {
    let others = cpus().filter(|cpu| cpu.online.load(Relaxed)).count().saturating_sub(1);
    let _only_one_at_a_time = loop {
        match EVERY_LOCK.try_lock() {
            Some(guard) => break guard,
            None => core::hint::spin_loop(),
        }
    };
    EVERY_FUNCTION.store(f as usize, SeqCst);
    if others > 0 {
        EVERY_WAITING.store(others, SeqCst);
        apic::interrupt_others(interrupts::EVERY_CORE_VECTOR);
    }
    cpu::without_interrupts(f);
    while EVERY_WAITING.load(SeqCst) != 0 {
        core::hint::spin_loop();
    }
}

/// Called on each other core by `on_every_core`'s interrupt.
pub fn every_core_requested() {
    let address = EVERY_FUNCTION.load(SeqCst);
    if address != 0 {
        // (Only ever a `fn()` stored by `on_every_core`.)
        let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(address) };
        f();
    }
    // (Never below 0: a core that came online after the caller counted
    // them mustn't leave it waiting for ever.)
    let _ = EVERY_WAITING.try_update(SeqCst, SeqCst, |n| n.checked_sub(1));
}
