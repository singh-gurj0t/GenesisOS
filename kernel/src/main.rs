//! Genesis OS kernel.
//!
//! Our bootloader loads this file into the top of the address space, sets up
//! its first page tables and stack, and calls `_start` with a `BootInfo`
//! describing the machine. The firmware is already gone by then: every byte
//! of memory and every device belongs to us.

#![no_std]
#![no_main]

extern crate alloc;

#[macro_use]
mod console;
mod accounts;
mod acpi;
mod ahci;
mod apic;
mod audio;
mod backlight;
mod bell;
mod block;
mod bluetooth;
mod clipboard;
mod cpu;
mod e1000;
mod ec;
mod crypto;
mod energy;
mod fat;
mod files;
mod fs;
mod gdt;
mod gpu;
mod gui;
mod hda;
mod heap;
mod i2c;
mod interrupts;
mod keyboard;
mod keychain;
mod laptop;
mod linux;
// The same memcpy/memmove/memset every program gets: compiler_builtins'
// cost tens of cycles per call even for a few bytes.
#[path = "../../user/src/mem.rs"]
mod mem;
mod memory;
mod mouse;
mod net;
mod nvme;
mod pci;
mod power;
mod process;
mod random;
mod report;
mod rtc;
mod rtl8168;
mod scheduler;
mod serial;
mod shell;
mod sleep;
mod smp;
mod storage;
mod sync;
mod syscall;
mod time;
mod touchpad;
mod usb;
mod usercopy;
mod vault;
mod vectors;
mod wifi;

use core::mem::MaybeUninit;
use core::panic::PanicInfo;

use common::boot_info::{BOOT_INFO_MAGIC, BootInfo, FileCheck, legacy};

/// What the bootloader found: whether Secure Boot was on, and how checking
/// Genesis's files against their signed list went (Task Manager shows it).
pub static FILE_CHECK: spin::Once<(bool, FileCheck)> = spin::Once::new();

const OS_NAME: &str = "Genesis OS";
const OS_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

const MIB: u64 = 1024 * 1024;

/// Where what an older bootloader handed over is kept, in this kernel's
/// layout (see `handed_over`). Zeros are an empty, valid `BootInfo`.
static mut FROM_OLDER_BOOTLOADER: MaybeUninit<BootInfo> = MaybeUninit::zeroed();

/// What the bootloader handed over. A bootloader older than this kernel
/// (part 40 or earlier, still on some boot drive) left it in the old
/// layout, which has no magic word and room for 16 programs: its facts
/// are moved into this layout, and the second value says so.
///
/// # Safety
/// `raw` is the bootloader's `BootInfo`, in either layout; called once,
/// before anything else reads it.
unsafe fn handed_over(raw: *const BootInfo) -> (&'static BootInfo, bool) {
    unsafe {
        if (*raw).magic == BOOT_INFO_MAGIC {
            return (&*raw, false);
        }
        let old = &*(raw as *const legacy::BootInfo);
        let new = (*(&raw mut FROM_OLDER_BOOTLOADER)).assume_init_mut();
        new.magic = BOOT_INFO_MAGIC;
        new.framebuffer = old.framebuffer;
        new.memory_regions.copy_from_slice(&old.memory_regions);
        new.memory_region_count = old.memory_region_count.min(old.memory_regions.len());
        new.modules[..old.modules.len()].copy_from_slice(&old.modules);
        new.module_count = old.module_count.min(old.modules.len());
        new.rsdp = old.rsdp;
        new.secure_boot = old.secure_boot;
        new.files = old.files;
        new.programs_skipped = old.programs_skipped;
        (new, true)
    }
}

#[unsafe(no_mangle)]
extern "sysv64" fn _start(raw: *const BootInfo) -> ! {
    // The firmware's interrupt handlers are gone; interrupts stay off until
    // we install our own.
    cpu::disable_interrupts();
    vectors::enable_this_cpu();
    let (boot_info, older_bootloader) = unsafe { handed_over(raw) };

    serial::init();
    let screen = &boot_info.framebuffer;
    console::init(screen, OS_NAME, OS_VERSION);
    let ok = console::ok;

    ok(format_args!("Loaded by our own bootloader"));
    if older_bootloader {
        console::warn(format_args!(
            "Started by an older Genesis bootloader, which passes at most {} programs: copy this build's EFI\\BOOT\\BOOTX64.EFI to the drive it started from",
            legacy::MAX_MODULES
        ));
    }
    FILE_CHECK.call_once(|| (boot_info.secure_boot, boot_info.files));
    match (boot_info.files, boot_info.secure_boot) {
        (FileCheck::Matched, true) => ok(format_args!("Secure Boot on: the bootloader, kernel and programs are all signed with Genesis's key")),
        (FileCheck::Matched, false) => ok(format_args!("The kernel and programs match their signed list (Secure Boot is off)")),
        (FileCheck::Mismatched, _) => console::warn(format_args!("Some of Genesis's files don't match their signed list; Secure Boot is off, so they ran anyway")),
        (FileCheck::Unchecked, _) => {}
    }
    if boot_info.programs_skipped > 0 {
        console::warn(format_args!("{} programs were left out: they don't match their signed list", boot_info.programs_skipped));
    }
    ok(format_args!("Kernel running in the top half of memory, at {:#x}", _start as *const () as usize));
    ok(format_args!("Screen driver online: {}x{} pixels", screen.width, screen.height));
    ok(format_args!("Serial port COM1 online"));

    smp::init_boot_cpu(gdt::init());
    ok(format_args!("Loaded our own GDT, with an emergency stack for double faults"));
    interrupts::init();
    ok(format_args!("Interrupt and CPU exception handlers installed"));

    memory::init(boot_info);
    ok(format_args!(
        "Physical memory manager: {} MiB of RAM free",
        memory::stats().free / MIB
    ));
    ok(format_args!("Kernel code is read-only and its data can't be executed"));
    heap::init();
    console::start_history();
    ok(format_args!("Kernel heap ready"));
    if console::use_write_combining() {
        ok(format_args!("Screen memory is write-combining"));
    } else {
        console::warn(format_args!("Couldn't make screen memory write-combining; drawing may be slow"));
    }

    let madt = acpi::init(boot_info.rsdp).unwrap_or_else(|problem| panic!("{problem}"));
    ok(format_args!(
        "ACPI tables: {} CPU cores, {} I/O APICs",
        madt.cpus.len(),
        madt.io_apics.len()
    ));
    match time::init() {
        Ok(time::Rate::Said(by)) => ok(format_args!("Time is counted by the processor's cycle counter: {}, as {by} says", mhz(time::rate()))),
        Ok(time::Rate::Measured(by)) => ok(format_args!("Time is counted by the processor's cycle counter: {}, measured against {by}", mhz(time::rate()))),
        Err(why) => console::warn(format_args!("Time is counted by the first core's timer, and may run slow: {why}")),
    }
    rtc::start();
    let apic = apic::init();
    ok(format_args!(
        "Interrupts now go through the APIC{}; legacy PIC switched off",
        if apic.x2apic { " (x2APIC mode)" } else { "" }
    ));
    match apic.timer_frequency {
        Some(hz) => ok(format_args!(
            "APIC timer measured at {} MHz, ticking {} times a second",
            hz / 1_000_000,
            interrupts::TIMER_HZ
        )),
        None => console::warn(format_args!("Couldn't measure the APIC timer; uptime may be off")),
    }

    if keyboard::init() {
        ok(format_args!("Keyboard driver online (PS/2)"));
        if mouse::init() {
            let wheel = if mouse::has_wheel() { ", with wheel" } else { "" };
            ok(format_args!("Mouse driver online (PS/2{wheel})"));
        } else {
            console::warn(format_args!("No PS/2 mouse found"));
        }
    } else {
        console::warn(format_args!("No PS/2 keyboard controller found"));
    }
    scheduler::init();
    ok(format_args!("Scheduler running: threads take turns every 20 ms"));
    ok(format_args!("Programs' threads keep their own vector registers: {}", vectors::description()));
    syscall::init_this_cpu();
    match cpu::enable_protections() {
        "" => console::warn(format_args!("This processor has no SMEP or UMIP protections to turn on")),
        on => ok(format_args!("Processor protections on: {on}")),
    }
    // The processor's speed, as the firmware left it. (Speed Shift,
    // balanced, held the Victus's cores at 2.9 GHz; the firmware runs them
    // at turbo, 4.6.)
    if let Some(speed) = cpu::busy_speed_mhz(10) {
        ok(format_args!("Processor speed: {} when busy", cpu::ghz_text(speed)));
    }
    process::init(boot_info.modules());
    ok(format_args!(
        "User mode ready: {} programs found on the boot drive",
        process::programs().len()
    ));
    cpu::enable_interrupts();
    // The timer works now: the boot animation can move.
    gui::splash::start();

    let started = smp::start_other_cpus();
    ok(format_args!("{} CPU cores running", 1 + started));
    let how = match cpu::idle_hint(u64::MAX) {
        Some(0x60) => "as deep as C10",
        Some(0x40) => "as deep as C8",
        Some(0x20) => "as deep as C6",
        Some(_) => "in C1E",
        None => "with HLT",
    };
    let which = if time::is_steady() { "Idle cores" } else { "Idle cores but the first" };
    ok(format_args!("{which} stop their tick and sleep {how}"));
    if let Some(apart) = time::apart() {
        console::warn(format_args!("The cores' cycle counters don't agree (by up to {apart} ns): made up for, so time goes on evenly"));
    }
    if started + 1 < madt.cpus.len() {
        console::warn(format_args!("{} CPU cores didn't start", madt.cpus.len() - 1 - started));
    }

    // Disks need the timer running: their driver uses it for timeouts.
    let devices = pci::devices();
    ok(format_args!("PCI bus: {} devices", devices.len()));
    storage::init(&devices);
    for controller in usb::init(&devices) {
        ok(format_args!("USB controller (xHCI): {controller}"));
    }
    // The touchpad is looked for in the background; it says when found.
    if touchpad::init(&devices) {
        ok(format_args!("Looking for a touchpad (HID over I2C)"));
    }
    for disk in storage::disks() {
        let size = disk.device.sectors() * block::SECTOR_SIZE as u64 / MIB;
        ok(format_args!("Disk {}: {}, {} MiB", disk.name, disk.model, size));
    }
    fs::mount_all();
    for mount in fs::mounts() {
        let access = if mount.read_only { ", read-only" } else { "" };
        ok(format_args!("Mounted {} ({}{access}) at /{}", mount.source, mount.kind(), mount.name));
    }
    match net::init(&devices) {
        Some(card) => ok(format_args!("Network: {card}; asking for an address")),
        None if net::with(|net| net.through_phone()).unwrap_or(false) => {}
        None => console::warn(format_args!("No network card in use (Genesis knows Intel e1000 and Realtek RTL8111/8168 cards)")),
    }
    match wifi::init(&devices) {
        Some((card, true)) => ok(format_args!("Wi-Fi: {card}")),
        Some((card, false)) => console::warn(format_args!("Wi-Fi: {card} ('wifi' says more; a phone's USB tethering works instead)")),
        None => {}
    }
    if let Some(backlight) = backlight::init(&devices) {
        ok(format_args!("Screen brightness: {backlight}"));
    }
    // The battery, the charger, the power button and the keys the firmware
    // looks after: found in the background, from the ACPI tables' AML.
    laptop::start();
    // The heap gives long free stretches' pages back now and then.
    heap::start_trimming();
    scheduler::start_cleanup();
    // Linux programs' equal pages are kept once.
    process::merge::start();
    match audio::init(&devices) {
        Some(sound) => ok(format_args!("Sound: {sound}")),
        None => console::warn(format_args!("No sound card found (Genesis knows Intel HD Audio)")),
    }
    if crypto::self_test() {
        let how = if crypto::uses_sha_instructions() { ", with the processor's SHA instructions" } else { "" };
        ok(format_args!("Password hashing checked (SHA-256, PBKDF2{how})"));
    } else {
        console::warn(format_args!("Password hashing failed its self-test"));
    }
    if let Some((rate, off)) = time::measure_again() {
        ok(format_args!("The cycle counter's rate, measured again: {} ({off:+} millionths)", mhz(Some(rate))));
    }
    ok(format_args!("Starting the desktop"));
    report::start();

    // Let the boot animation finish, then start the desktop. The shell
    // carries on in its terminal window, which has the boot log.
    gui::splash::finish();
    gui::start();
    shell::run()
}

/// "2688.000 MHz".
fn mhz(rate: Option<u64>) -> alloc::string::String {
    let kilohertz = (rate.unwrap_or(0) + 500) / 1000;
    alloc::format!("{}.{:03} MHz", kilohertz / 1000, kilohertz % 1000)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    interrupts::stop_other_cores();
    console::emergency(format_args!("\nKERNEL PANIC: {info}\n"));
    cpu::halt_forever()
}
