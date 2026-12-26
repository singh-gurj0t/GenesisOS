//! The APIC interrupt controllers, which replaced the PC's original 8259 PIC:
//! a local APIC in every CPU core, with its own timer, and one or more I/O
//! APICs that route device interrupts to the cores.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use crate::acpi::{self, IoApic, Override};
use crate::cpu::{self, inb, inl, outb};
use crate::interrupts::{KEYBOARD_VECTOR, MOUSE_VECTOR, SPURIOUS_VECTOR, TIMER_HZ, TIMER_VECTOR};
use crate::memory::phys_to_virt;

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

// The PIT, used once to measure the local APIC timer's speed.
const PIT_FREQUENCY: u64 = 1_193_182;
const PIT_CHANNEL2: u16 = 0x42;
const PIT_COMMAND: u16 = 0x43;
const PIT_GATE_PORT: u16 = 0x61;
const PIT_GATE: u8 = 1 << 0;
const SPEAKER: u8 = 1 << 1;
const PIT_CHANNEL2_DONE: u8 = 1 << 5;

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
    write(TIMER_INITIAL_COUNT, TICKS_PER_PERIOD.load(Relaxed));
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
/// machines, so it is first measured: against the ACPI power-management
/// timer where there is one, otherwise the PIT. Each is measured three
/// times, keeping the middle (PM timer) or lowest (PIT) result, since a
/// hiccup while measuring (an emulator busy opening its window, say) only
/// ever makes a measurement too high. Returns the measured frequency, or
/// `None` if measuring failed and a guess is used.
fn start_timer() -> Option<u64> {
    // Measured over 10 ms, long enough to be accurate whatever the tick rate.
    const MEASURE_HZ: u64 = 100;
    write(TIMER_DIVIDE, DIVIDE_BY_16);
    write(LVT_TIMER, MASKED);
    let middle_of_three = |measure: &dyn Fn() -> Option<u64>| {
        let mut results: alloc::vec::Vec<u64> = (0..3).filter_map(|_| measure()).collect();
        results.sort_unstable();
        results.get(results.len() / 2).copied()
    };
    let measured = if let Some(crystal) = crystal_frequency() {
        // Recent Intel processors say how fast their crystal runs, and it
        // drives the APIC timer: nothing to measure.
        Some(crystal / 16)
    } else if let Some((port, mask)) = acpi::pm_timer() {
        let read_pm = move || unsafe { inl(port) as u64 } & mask as u64;
        middle_of_three(&|| measure_against(&read_pm, 3_579_545, mask as u64))
    } else if let Some(hpet) = acpi::hpet().and_then(start_hpet) {
        middle_of_three(&|| measure_against(&|| hpet.read(), hpet.frequency, hpet.mask))
    } else {
        (0..3).filter_map(|_| measure_timer((PIT_FREQUENCY / MEASURE_HZ) as u16)).min().map(|ticks| ticks as u64 * MEASURE_HZ)
    };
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

/// A running HPET: how to read its counter, and how fast it counts.
struct Hpet {
    base: u64,
    frequency: u64,
    mask: u64,
}

impl Hpet {
    fn read(&self) -> u64 {
        unsafe { ((self.base + 0xF0) as *const u64).read_volatile() & self.mask }
    }
}

/// Starts the HPET's counter (if it isn't already) and works out its speed.
fn start_hpet(address: u64) -> Option<Hpet> {
    let base = crate::memory::map_device_memory(address, 0x400)?;
    let capabilities = unsafe { (base as *const u64).read_volatile() };
    let femtoseconds = capabilities >> 32;
    if femtoseconds == 0 || femtoseconds > 100_000_000 {
        return None;
    }
    let config = (base + 0x10) as *mut u64;
    unsafe { config.write_volatile(config.read_volatile() | 1) };
    let mask = if capabilities & (1 << 13) != 0 { u64::MAX } else { u32::MAX as u64 };
    Some(Hpet { base, frequency: 1_000_000_000_000_000 / femtoseconds, mask })
}

/// Measures the local APIC timer's frequency against a reference counter
/// (the PM timer or the HPET) counting `hz` times a second, over about
/// 20 ms. Both are read at the start and at the end, so however long it
/// actually took, the ratio holds; and each APIC reading is bracketed by
/// reference readings, retried until the two are close, so a hold-up
/// between reading one and the other can't skew it.
fn measure_against(reference: &dyn Fn() -> u64, hz: u64, mask: u64) -> Option<u64> {
    // 20 µs: as far apart as the bracketing readings may be.
    let tight = (hz / 50_000).max(2);
    // A reference time and an APIC count taken (as near as can be) together.
    let together = || {
        for _ in 0..1000 {
            let before = reference();
            let count = read(TIMER_CURRENT_COUNT);
            let after = reference();
            let width = after.wrapping_sub(before) & mask;
            if width <= tight {
                return Some((before.wrapping_add(width / 2) & mask, count));
            }
        }
        None
    };
    write(TIMER_INITIAL_COUNT, u32::MAX);
    let result = (|| {
        let (start, apic_start) = together()?;
        let target = hz / 50;
        for _ in 0..100_000_000 {
            if reference().wrapping_sub(start) & mask >= target {
                break;
            }
        }
        let (end, apic_end) = together()?;
        let elapsed = end.wrapping_sub(start) & mask;
        if elapsed < target {
            return None; // the reference never moved
        }
        Some(apic_start.wrapping_sub(apic_end) as u64 * hz / elapsed)
    })();
    write(TIMER_INITIAL_COUNT, 0);
    result
}

/// Counts local APIC timer ticks while the PIT counts down `pit_ticks`.
fn measure_timer(pit_ticks: u16) -> Option<u32> {
    unsafe {
        // Channel 2 runs while its gate bit is set; keep the speaker off.
        outb(PIT_GATE_PORT, (inb(PIT_GATE_PORT) & !SPEAKER) | PIT_GATE);
        outb(PIT_COMMAND, 0xB0); // channel 2, low byte then high byte, count down once
        outb(PIT_CHANNEL2, pit_ticks as u8);
        outb(PIT_CHANNEL2, (pit_ticks >> 8) as u8);
        write(TIMER_INITIAL_COUNT, u32::MAX);
        for _ in 0..100_000_000 {
            if inb(PIT_GATE_PORT) & PIT_CHANNEL2_DONE != 0 {
                let elapsed = u32::MAX - read(TIMER_CURRENT_COUNT);
                write(TIMER_INITIAL_COUNT, 0);
                return Some(elapsed);
            }
        }
    }
    write(TIMER_INITIAL_COUNT, 0);
    None
}
