//! The APIC interrupt controllers, which replaced the PC's original 8259 PIC:
//! a local APIC in every CPU core, with its own timer, and one or more I/O
//! APICs that route device interrupts to the cores.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use crate::acpi::{self, IoApic, Override};
use crate::cpu::{self, outb};
use crate::interrupts::{KEYBOARD_VECTOR, MOUSE_VECTOR, SPURIOUS_VECTOR, TIMER_HZ, TIMER_VECTOR};
use crate::memory::phys_to_virt;
use crate::time;

const KEYBOARD_IRQ: u8 = 1;
const MOUSE_IRQ: u8 = 12;

// Local APIC registers, as offsets into its memory-mapped page.
const ID: u32 = 0x20;
const TASK_PRIORITY: u32 = 0x80;
const END_OF_INTERRUPT: u32 = 0xB0;
const SPURIOUS: u32 = 0xF0;
const INTERRUPT_COMMAND_LOW: u32 = 0x300;
const INTERRUPT_COMMAND_HIGH: u32 = 0x310;
const LVT_TIMER: u32 = 0x320;
const LVT_LINT0: u32 = 0x350;
const TIMER_INITIAL_COUNT: u32 = 0x380;
const TIMER_CURRENT_COUNT: u32 = 0x390;
const TIMER_DIVIDE: u32 = 0x3E0;

const APIC_BASE_MSR: u32 = 0x1B;
const APIC_BASE_ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;
const APIC_BASE_X2APIC: u64 = 1 << 10;
const APIC_BASE_ENABLE: u64 = 1 << 11;
/// In x2APIC mode, register `r` is MSR `0x800 + r / 16`.
const X2APIC_MSRS: u32 = 0x800;

/// In x2APIC mode the interrupt command register is one 64-bit MSR.
const X2APIC_INTERRUPT_COMMAND: u32 = 0x830;

const SOFTWARE_ENABLE: u32 = 1 << 8;
const MASKED: u32 = 1 << 16;
// Inter-processor interrupts: INIT and STARTUP messages, "assert" level.
const IPI_INIT: u32 = 0x4500;
const IPI_STARTUP: u32 = 0x4600;
const IPI_PENDING: u32 = 1 << 12;
/// A non-maskable interrupt to every core but this one.
const IPI_NMI_TO_OTHERS: u32 = (0b11 << 18) | (1 << 14) | (0b100 << 8);
const TIMER_PERIODIC: u32 = 1 << 17;
const DIVIDE_BY_16: u32 = 0b0011;

// I/O APIC registers.
const IO_APIC_VERSION: u32 = 0x01;
const IO_APIC_REDIRECTION: u32 = 0x10;
const ACTIVE_LOW: u32 = 1 << 13;
const LEVEL_TRIGGERED: u32 = 1 << 15;

// The legacy PIC, which we switch off.
const PIC1_COMMAND: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_COMMAND: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;
/// Where the legacy PIC's spurious interrupts land, out of everyone's way.
const PIC_VECTORS: u8 = 0xE0;

/// Virtual address of the local APIC's registers (unused in x2APIC mode).
static LOCAL_APIC: AtomicU64 = AtomicU64::new(0);
static X2APIC_MODE: AtomicBool = AtomicBool::new(false);
/// Local APIC timer ticks per scheduler tick, measured once and used on
/// every core.
static TICKS_PER_PERIOD: AtomicU32 = AtomicU32::new(0);

fn read(register: u32) -> u32 {
    if X2APIC_MODE.load(Relaxed) {
        unsafe { cpu::read_msr(X2APIC_MSRS + register / 16) as u32 }
    } else {
        unsafe { ((LOCAL_APIC.load(Relaxed) + register as u64) as *const u32).read_volatile() }
    }
}

fn write(register: u32, value: u32) {
    if X2APIC_MODE.load(Relaxed) {
        unsafe { cpu::write_msr(X2APIC_MSRS + register / 16, value as u64) };
    } else {
        unsafe { ((LOCAL_APIC.load(Relaxed) + register as u64) as *mut u32).write_volatile(value) };
    }
}

/// Where a device writes an interrupt's vector to send it to the core with
/// APIC ID `apic_id` (MSI); `None` for an ID past what fits there.
pub fn message_address(apic_id: u32) -> Option<u32> {
    (apic_id < 0xFF).then_some(0xFEE0_0000 | apic_id << 12)
}

/// Tells the local APIC the current interrupt has been handled.
pub fn end_of_interrupt() {
    write(END_OF_INTERRUPT, 0);
}

/// This core's local APIC ID.
pub fn local_apic_id() -> u32 {
    if X2APIC_MODE.load(Relaxed) { read(ID) } else { read(ID) >> 24 }
}

/// Turns on this core's local APIC.
fn enable_local_apic() {
    let base = unsafe { cpu::read_msr(APIC_BASE_MSR) };
    unsafe { cpu::write_msr(APIC_BASE_MSR, base | APIC_BASE_ENABLE) };
    write(TASK_PRIORITY, 0);
    write(LVT_LINT0, MASKED); // the line the legacy PIC used
    write(SPURIOUS, SOFTWARE_ENABLE | SPURIOUS_VECTOR as u32);
}

/// Sets up the local APIC and its timer on a core other than the first.
pub fn init_this_cpu() {
    enable_local_apic();
    write(TIMER_DIVIDE, DIVIDE_BY_16);
    write(LVT_TIMER, TIMER_VECTOR as u32 | TIMER_PERIODIC);
    write(TIMER_INITIAL_COUNT, TICKS_PER_PERIOD.load(Relaxed));
}

/// Tells the core with `apic_id` to reset and wait for a STARTUP message.
pub fn send_init(apic_id: u32) {
    send_ipi(apic_id, IPI_INIT);
}

/// Tells a waiting core to start running real-mode code at `page * 4096`.
pub fn send_startup(apic_id: u32, page: u8) {
    send_ipi(apic_id, IPI_STARTUP | page as u32);
}

/// Interrupts every other core with an NMI, which even a core with
/// interrupts off can't ignore.
pub fn interrupt_other_cores() {
    send_ipi(0, IPI_NMI_TO_OTHERS);
}

/// Interrupts the core with APIC ID `apic_id` with `vector`.
pub fn interrupt_core(apic_id: u32, vector: u8) {
    send_ipi(apic_id, vector as u32);
}

/// Stops this core's tick (tickless idle).
pub fn stop_tick() {
    write(TIMER_INITIAL_COUNT, 0);
}

/// Starts this core's tick again.
pub fn start_tick() {
    // (Stopped first: with an alarm's short count still in it, it would
    // repeat that until the new one's written. QEMU never catches up.)
    write(TIMER_INITIAL_COUNT, 0);
    write(LVT_TIMER, TIMER_VECTOR as u32 | TIMER_PERIODIC);
    write(TIMER_INITIAL_COUNT, TICKS_PER_PERIOD.load(Relaxed));
}

/// Has this core's timer interrupt it once, `nanoseconds` from now, in place
/// of its tick (sooner, if the timer can't count that far: the core then
/// sets it again).
pub fn alarm(nanoseconds: u64) {
    let each = TICKS_PER_PERIOD.load(Relaxed) as u128 * TIMER_HZ as u128;
    let count = (nanoseconds as u128 * each).div_ceil(1_000_000_000).clamp(1, u32::MAX as u128) as u32;
    write(TIMER_INITIAL_COUNT, 0);
    write(LVT_TIMER, TIMER_VECTOR as u32);
    write(TIMER_INITIAL_COUNT, count);
}

/// Interrupts every other core with `vector`, an ordinary interrupt.
pub fn interrupt_others(vector: u8) {
    send_ipi(0, (0b11 << 18) | (1 << 14) | vector as u32);
}

fn send_ipi(apic_id: u32, command: u32) {
    if X2APIC_MODE.load(Relaxed) {
        unsafe { cpu::write_msr(X2APIC_INTERRUPT_COMMAND, (apic_id as u64) << 32 | command as u64) };
        return;
    }
    write(INTERRUPT_COMMAND_HIGH, apic_id << 24);
    write(INTERRUPT_COMMAND_LOW, command);
    while read(INTERRUPT_COMMAND_LOW) & IPI_PENDING != 0 {
        core::hint::spin_loop();
    }
}

/// What `init` found, for the boot log.
pub struct Summary {
    pub x2apic: bool,
    /// Local APIC timer ticks per second.
    pub timer_frequency: Option<u64>,
}

/// Switches from the legacy PIC to the APICs, routes the keyboard and
/// starts the timer. Interrupts stay off until the caller enables them.
pub fn init() -> Summary {
    disable_legacy_pic();

    let base = unsafe { cpu::read_msr(APIC_BASE_MSR) };
    let x2apic = base & APIC_BASE_X2APIC != 0;
    X2APIC_MODE.store(x2apic, Relaxed);
    LOCAL_APIC.store(phys_to_virt(base & APIC_BASE_ADDRESS), Relaxed);
    enable_local_apic();

    let madt = acpi::madt();
    for io_apic in &madt.io_apics {
        for input in 0..input_count(io_apic) {
            io_apic_write(io_apic, IO_APIC_REDIRECTION + 2 * input, MASKED);
        }
    }
    route_isa_irq(KEYBOARD_IRQ, KEYBOARD_VECTOR, local_apic_id());
    route_isa_irq(MOUSE_IRQ, MOUSE_VECTOR, local_apic_id());

    Summary { x2apic, timer_frequency: start_timer() }
}

/// Moves the legacy PIC's vectors out of the way (it can still raise
/// spurious interrupts) and masks every line.
fn disable_legacy_pic() {
    unsafe {
        for (command, data, vectors, wiring) in [
            (PIC1_COMMAND, PIC1_DATA, PIC_VECTORS, 1 << 2), // second PIC hangs off line 2
            (PIC2_COMMAND, PIC2_DATA, PIC_VECTORS + 8, 2),
        ] {
            outb(command, 0x11); // start initialising, four setup bytes follow
            cpu::io_wait();
            outb(data, vectors);
            cpu::io_wait();
            outb(data, wiring);
            cpu::io_wait();
            outb(data, 0x01); // 8086 mode
            cpu::io_wait();
            outb(data, 0xFF); // mask everything
        }
    }
}

fn io_apic_read(io_apic: &IoApic, register: u32) -> u32 {
    let base = phys_to_virt(io_apic.address) as *mut u32;
    unsafe {
        base.write_volatile(register);
        base.add(4).read_volatile() // data window at offset 0x10
    }
}

fn io_apic_write(io_apic: &IoApic, register: u32, value: u32) {
    let base = phys_to_virt(io_apic.address) as *mut u32;
    unsafe {
        base.write_volatile(register);
        base.add(4).write_volatile(value);
    }
}

fn input_count(io_apic: &IoApic) -> u32 {
    ((io_apic_read(io_apic, IO_APIC_VERSION) >> 16) & 0xFF) + 1
}

/// Delivers ISA interrupt `irq` as `vector` to the core with `apic_id`.
fn route_isa_irq(irq: u8, vector: u8, apic_id: u32) {
    let madt = acpi::madt();
    // ISA interrupts are edge-triggered and active-high, unless the
    // firmware says this one is wired differently.
    let wiring = madt.overrides.iter().find(|o| o.irq == irq).copied().unwrap_or(Override {
        irq,
        gsi: irq as u32,
        active_low: false,
        level_triggered: false,
    });
    let Some(io_apic) = madt
        .io_apics
        .iter()
        .find(|io| (io.gsi_base..io.gsi_base + input_count(io)).contains(&wiring.gsi))
    else {
        return;
    };
    let mut entry = vector as u32;
    if wiring.active_low {
        entry |= ACTIVE_LOW;
    }
    if wiring.level_triggered {
        entry |= LEVEL_TRIGGERED;
    }
    let register = IO_APIC_REDIRECTION + 2 * (wiring.gsi - io_apic.gsi_base);
    io_apic_write(io_apic, register + 1, apic_id << 24);
    io_apic_write(io_apic, register, entry);
}

/// Starts the local APIC timer at `TIMER_HZ`. Its speed differs between
/// machines: recent Intel processors say what it is (their crystal's, which
/// drives it), and else it's measured (see `time::rate_of`). Returns it, or
/// `None` if measuring failed and a guess is used.
fn start_timer() -> Option<u64> {
    write(TIMER_DIVIDE, DIVIDE_BY_16);
    write(LVT_TIMER, MASKED);
    let measured = crystal_frequency().map(|crystal| crystal / 16).or_else(|| {
        write(TIMER_INITIAL_COUNT, u32::MAX);
        let rate = time::rate_of(&|| (u32::MAX - read(TIMER_CURRENT_COUNT)) as u64);
        write(TIMER_INITIAL_COUNT, 0);
        rate
    });
    let frequency = measured.unwrap_or(100_000_000);
    let ticks_per_period = (frequency / TIMER_HZ) as u32;
    TICKS_PER_PERIOD.store(ticks_per_period, Relaxed);
    write(LVT_TIMER, TIMER_VECTOR as u32 | TIMER_PERIODIC);
    write(TIMER_INITIAL_COUNT, ticks_per_period);
    measured.map(|_| frequency)
}

/// The core crystal's frequency, on Intel processors that report it
/// (CPUID leaf 0x15): what the local APIC timer runs on.
fn crystal_frequency() -> Option<u64> {
    let cpuid = |leaf: u32| {
        let (eax, ebx, ecx, edx): (u32, u32, u32, u32);
        unsafe {
            core::arch::asm!("push rbx", "cpuid", "mov {b:e}, ebx", "pop rbx", b = out(reg) ebx, inout("eax") leaf => eax, inout("ecx") 0 => ecx, out("edx") edx);
        }
        (eax, ebx, ecx, edx)
    };
    let (max, vendor_b, vendor_c, vendor_d) = cpuid(0);
    let intel = (vendor_b, vendor_d, vendor_c) == (0x756E_6547, 0x4965_6E69, 0x6C65_746E); // "GenuineIntel"
    if !intel || max < 0x15 {
        return None;
    }
    let (_, _, crystal, _) = cpuid(0x15);
    (crystal != 0).then_some(crystal as u64)
}
