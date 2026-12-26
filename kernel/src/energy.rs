//! Where the power goes, for `power` and the hardware report: the
//! battery's drain, the processor's energy counters and the time its
//! package and cores spent in each idle state, and which devices are awake.
//!
//! The processor's counters are model-specific registers, read as Linux's
//! `turbostat` reads them on Alder Lake: Intel's RAPL counters of the
//! energy used by the package, its cores, its graphics and the whole
//! platform (PSYS), in units the processor gives (MSR_RAPL_POWER_UNIT);
//! and the time the package spent in PC2, PC3, PC6, PC8 and PC10 and a core
//! in C1, C6 and C7, counted at the cycle counter's rate. Each is read with
//! `cpu::try_read_msr`, so a processor without one (or a virtual machine)
//! just doesn't show it. The energy counters are 32 bits and wrap (at
//! 10 W, every few hours), so only differences over a short time are
//! shown. A core's counters are its own, so each core reads its own
//! (`smp::on_every_core`); the two threads of one P-core share theirs.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};

use crate::sync::Mutex;
use crate::{cpu, laptop, pci, scheduler, smp};

const RAPL_UNIT: u32 = 0x606;
const ENERGY: [(&str, u32); 4] = [("package", 0x611), ("cores", 0x639), ("graphics", 0x641), ("platform", 0x64D)];
const PACKAGE_STATES: [(&str, u32); 5] = [("PC2", 0x60D), ("PC3", 0x3F8), ("PC6", 0x3F9), ("PC8", 0x630), ("PC10", 0x632)];
const CORE_STATES: [(&str, u32); 3] = [("C1", 0x660), ("C6", 0x3FD), ("C7", 0x3FE)];

/// The counters at one moment.
#[derive(Clone, Copy)]
pub struct Sample {
    cycles: u64,
    energy: [Option<u64>; 4],
    package: [Option<u64>; 5],
    /// Each core's C1, C6 and C7 counters (`NOT_READ` for one it hasn't,
    /// or a core that isn't on).
    cores: [[u64; 3]; CORES],
}

const NOT_READ: u64 = u64::MAX;
/// What each core last read of its own idle counters.
static CORE_COUNTERS: [[AtomicU64; 3]; CORES] = [const { [const { AtomicU64::new(NOT_READ) }; 3] }; CORES];

/// Run on every core: reads its idle counters. (No lock, no allocation.)
fn read_core_counters() {
    let core = scheduler::core();
    if core >= CORES {
        return;
    }
    for (counter, &(_, msr)) in CORE_COUNTERS[core].iter().zip(CORE_STATES.iter()) {
        counter.store(cpu::try_read_msr(msr).unwrap_or(NOT_READ), Relaxed);
    }
}

/// Reads every counter now, each core's on that core. Must be called with
/// interrupts on and no locks held (see `smp::on_every_core`).
pub fn sample() -> Sample {
    smp::on_every_core(read_core_counters);
    cpu::without_interrupts(|| Sample {
        cycles: cpu::cycles(),
        energy: ENERGY.map(|(_, msr)| cpu::try_read_msr(msr)),
        package: PACKAGE_STATES.map(|(_, msr)| cpu::try_read_msr(msr)),
        cores: core::array::from_fn(|core| core::array::from_fn(|state| CORE_COUNTERS[core][state].load(Relaxed))),
    })
}

/// Microjoules per count of the energy counters (their unit is 1/2^n
/// joules, n in bits 12-8 of MSR_RAPL_POWER_UNIT).
fn microjoules_per_count() -> Option<u128> {
    let unit = cpu::try_read_msr(RAPL_UNIT)?;
    let shift = (unit >> 8) & 0x1F;
    Some((1_000_000u128 << 16) >> shift)
}

/// Watts, to a tenth.
fn watts(milliwatts: u128) -> String {
    format!("{}.{} W", milliwatts / 1000, milliwatts % 1000 / 100)
}

fn percent(part: u64, whole: u64) -> u64 {
    if whole == 0 { 0 } else { (part as u128 * 100 / whole as u128).min(100) as u64 }
}

/// What the counters say about the time from `before` to `after`: the
/// power each part drew, and how long the package and the core spent in
/// each idle state.
pub fn between(before: &Sample, after: &Sample) -> Vec<String> {
    let mut lines = Vec::new();
    let cycles = after.cycles.saturating_sub(before.cycles);
    let mhz = cpu::cycle_counter_mhz().max(1);
    let microseconds = (cycles / mhz).max(1);
    lines.push(format!("Over {}.{} s:", microseconds / 1_000_000, microseconds % 1_000_000 / 100_000));
    if let Some(per_count) = microjoules_per_count() {
        let parts: Vec<String> = ENERGY
            .iter()
            .zip(before.energy.iter().zip(after.energy.iter()))
            .filter_map(|(&(name, _), (a, b))| {
                let counts = ((*b)? as u32).wrapping_sub((*a)? as u32) as u128;
                // (A counter that never moves isn't counted by this processor.)
                (counts > 0).then(|| format!("{name} {}", watts(counts * per_count / 65536 * 1000 / microseconds as u128)))
            })
            .collect();
        if !parts.is_empty() {
            lines.push(format!("  Power: {}.", parts.join(", ")));
        }
    }
    let states = |names: &[(&str, u32)], a: &[Option<u64>], b: &[Option<u64>]| -> Vec<String> {
        names.iter().zip(a.iter().zip(b.iter())).filter_map(|(&(name, _), (a, b))| Some(format!("{name} {}%", percent((*b)?.wrapping_sub((*a)?), cycles)))).collect()
    };
    let package = states(&PACKAGE_STATES, &before.package, &after.package);
    if !package.is_empty() {
        lines.push(format!("  The package idle: {}.", package.join(", ")));
    }
    for core in 0..CORES {
        let (a, b) = (before.cores[core], after.cores[core]);
        let parts: Vec<String> = CORE_STATES
            .iter()
            .enumerate()
            .filter(|&(state, _)| a[state] != NOT_READ && b[state] != NOT_READ)
            .map(|(state, &(name, _))| format!("{name} {}%", percent(b[state].wrapping_sub(a[state]), cycles)))
            .collect();
        if !parts.is_empty() {
            lines.push(format!("  Processor {core}'s core idle: {}.", parts.join(", ")));
        }
    }
    if lines.len() == 1 {
        lines.push(String::from("  The processor's energy and idle counters can't be read here (not an Intel processor, or a virtual machine)."));
    }
    lines
}

/// The battery: how full, how fast it's draining (or charging), and how
/// long that leaves.
pub fn battery_line() -> String {
    let Some(battery) = laptop::battery() else {
        return String::from("Battery: none read (not a laptop, or the firmware's tables couldn't be read).");
    };
    let how = match (battery.charging, battery.plugged_in) {
        (true, _) => "charging",
        (false, true) => "on the charger, not charging",
        (false, false) => "on battery",
    };
    let rate = battery.milliwatts.filter(|&mw| mw > 0).map(|mw| format!(", {} {}", if battery.charging { "taking" } else { "drawing" }, watts(mw as u128))).unwrap_or_default();
    let left = match battery.minutes {
        Some(minutes) if !battery.plugged_in => format!(": {} h {} min left at that rate", minutes / 60, minutes % 60),
        Some(minutes) if battery.charging => format!(": full in {} h {} min", minutes / 60, minutes % 60),
        _ => String::new(),
    };
    format!("Battery: {}%, {how}{rate}{left}.", battery.percent)
}

/// Each device's power state (D0 awake, D3 asleep) and its PCI Express
/// link's power states (ASPM) where it has a link; and what NVMe drives
/// do by themselves.
pub fn devices() -> Vec<String> {
    let names = ["off", "L0s", "L1", "L0s and L1"];
    let mut lines = Vec::new();
    if crate::acpi::aspm_firmware_only() {
        lines.push(String::from("(The firmware keeps link power saving to itself, as its FADT says: Genesis leaves it as set, as Linux does.)"));
    }
    lines.extend(crate::nvme::power_notes().into_iter().map(|note| format!("NVMe {note}.")));
    let pci = pci::devices()
        .iter()
        .map(|d| {
            let state = d.power_state().map(|s| format!("D{s}")).unwrap_or_else(|| String::from("no power states"));
            let link = match d.link_power() {
                Some((_, _, false)) => String::from(", link down"),
                Some((supported, on, true)) => format!(", link power saving {} (it can do {})", names[on as usize & 3], names[supported as usize & 3]),
                None => String::new(),
            };
            format!("{:02x}:{:02x}.{} {:04x}:{:04x} {}: {state}{link}", d.bus, d.slot, d.function, d.vendor, d.device, d.description())
        })
        .collect::<Vec<_>>();
    lines.extend(pci);
    lines
}

/// `power`: the battery now, the counters over `seconds`, how long Intel's
/// graphics slept meanwhile, and the devices.
pub fn measure(seconds: u64) -> Vec<String> {
    let graphics = crate::gpu::slept();
    let before = sample();
    scheduler::sleep(seconds.clamp(1, 600) * 1000);
    let after = sample();
    let graphics = graphics.and_then(|before| crate::gpu::slept_since(&before));
    let mut lines = alloc::vec![battery_line(), processor_line()];
    lines.extend(between(&before, &after));
    // (The package goes deepest only while its graphics sleep.)
    lines.extend(graphics.map(|line| format!("  Intel graphics: {line}.")));
    lines.push(String::from("Devices:"));
    lines.extend(devices().into_iter().map(|d| format!("  {d}")));
    lines
}

/// The processor's energy-performance bias (EPB, Linux's intel_epb) and
/// its target ratio (PERF_CTL, as Linux's intel_pstate writes it without
/// Speed Shift): both per logical processor, both put back as they were.
/// Speed Shift stays off: once on, it can't be turned off until a restart.
const ENERGY_PERF_BIAS: u32 = 0x1B0;
const PERF_CTL: u32 = 0x199;
const PLATFORM_INFO: u32 = 0xCE;
/// EPB's values: Linux's "balance powersave" and "powersave".
const BIAS_BATTERY: u64 = 8;
const BIAS_SAVER: u64 = 15;

/// What's wanted: bits 0-4 the bias plus one (0: the firmware's own), bits
/// 8-15 the most ratio (0: as the firmware left it). Each change bumps
/// `WANTED_TIMES`; `apply_processor_policy` has every core apply it.
static WANTED: AtomicU32 = AtomicU32::new(0);
static WANTED_TIMES: AtomicU32 = AtomicU32::new(0);
/// The change every core was last asked to apply.
static APPLIED_TIMES: AtomicU32 = AtomicU32::new(0);
const CORES: usize = 64;
/// Per core: which change it last applied, and its own values before any
/// (bit 63 set once kept).
static APPLIED: [AtomicU32; CORES] = [const { AtomicU32::new(0) }; CORES];
static FIRMWARE_BIAS: [AtomicU64; CORES] = [const { AtomicU64::new(0) }; CORES];
static FIRMWARE_PERF: [AtomicU64; CORES] = [const { AtomicU64::new(0) }; CORES];
const KEPT: u64 = 1 << 63;

/// Whether this processor takes an energy-performance bias (CPUID 6, ECX
/// bit 3).
fn has_bias() -> bool {
    cpu::cpuid(0).0 >= 6 && cpu::cpuid(6).2 & (1 << 3) != 0
}

/// Sets what the processor is asked for, from the battery and the battery
/// saver: on the charger, what the firmware left (as fast as before); on
/// battery, a bias towards saving power; with the saver, the most saving
/// bias and no turbo (the most ratio its base one).
pub fn processor_policy(on_battery: bool, saver: bool) {
    let base = cpu::try_read_msr(PLATFORM_INFO).map_or(0, |info| ((info >> 8) & 0xFF) as u32);
    let wanted = match (on_battery, saver) {
        (_, true) => (BIAS_SAVER as u32 + 1) | base << 8,
        (true, false) => BIAS_BATTERY as u32 + 1,
        (false, false) => 0,
    };
    if WANTED.swap(wanted, SeqCst) != wanted {
        WANTED_TIMES.fetch_add(1, SeqCst);
    }
}

/// What the processor is asked for now, for `power`.
pub fn processor_line() -> String {
    let wanted = WANTED.load(Relaxed);
    let bias = match wanted & 0x1F {
        0 => String::from("as the firmware left it"),
        b => format!("{} of 15", b - 1),
    };
    let ratio = match (wanted >> 8) & 0xFF {
        0 => String::from("no limit"),
        r => format!("at most {}.{} GHz (no turbo)", r / 10, r % 10),
    };
    let saver = if saver_active() { "Battery saver on. " } else { "" };
    format!("{saver}Processor: energy-performance bias {bias}; speed {ratio}; Speed Shift off.")
}

/// Has every core apply what `processor_policy` asked for, if it changed:
/// from the laptop thread's loop, which holds no lock (as
/// `smp::on_every_core` needs), so at most 50 ms after it's decided. (It's
/// decided where locks may be held, such as the desktop's settings.)
pub fn apply_processor_policy() {
    let times = WANTED_TIMES.load(SeqCst);
    if APPLIED_TIMES.swap(times, SeqCst) != times {
        smp::on_every_core(processor_on_this_core);
    }
}

/// Run on every core: applies what `processor_policy` asked for, if this
/// core hasn't yet. (No lock, no allocation.)
fn processor_on_this_core() {
    let times = WANTED_TIMES.load(Relaxed);
    let core = scheduler::core();
    if core >= CORES || APPLIED[core].load(Relaxed) == times {
        return;
    }
    APPLIED[core].store(times, Relaxed);
    let wanted = WANTED.load(Relaxed);
    // This core's own values, kept the first time.
    if FIRMWARE_BIAS[core].load(Relaxed) & KEPT == 0 {
        FIRMWARE_BIAS[core].store(cpu::try_read_msr(ENERGY_PERF_BIAS).unwrap_or(0) | KEPT, Relaxed);
        FIRMWARE_PERF[core].store(cpu::try_read_msr(PERF_CTL).unwrap_or(0) | KEPT, Relaxed);
    }
    if has_bias()
        && let Some(now) = cpu::try_read_msr(ENERGY_PERF_BIAS)
    {
        let bias = match wanted & 0x1F {
            0 => FIRMWARE_BIAS[core].load(Relaxed) & 0xF,
            b => (b - 1) as u64,
        };
        cpu::try_write_msr(ENERGY_PERF_BIAS, (now & !0xF) | bias);
    }
    let firmware = FIRMWARE_PERF[core].load(Relaxed) & !KEPT;
    let ratio = ((wanted >> 8) & 0xFF) as u64;
    if firmware != 0 {
        // The target ratio in bits 8-15; the rest as the firmware had it.
        let value = if ratio == 0 { firmware } else { (firmware & !0xFF00) | ratio << 8 };
        cpu::try_write_msr(PERF_CTL, value);
    }
}

/// The charger came or went (or the battery was first read): what saves
/// power is decided again.
pub fn power_source_changed() {
    update_saver();
    processor_policy(on_battery(), saver_active());
    // (Wi-Fi, if it's on: its card dozes on battery.)
    crate::wifi::request(crate::wifi::Request::PowerSave(on_battery()));
}

/// The battery saver: on battery, by hand or below a level (Settings,
/// Power). It asks the processor for its most saving bias and no turbo,
/// dims the screen sooner and turns it off when idle, and moves things
/// straight to where they go instead of animating them.
static SAVER: AtomicBool = AtomicBool::new(false);
/// It went on or off since the desktop last looked.
static SAVER_NEWS: AtomicBool = AtomicBool::new(false);

pub fn saver_active() -> bool {
    SAVER.load(Relaxed)
}

/// Whether the saver went on or off since this was last asked.
pub fn take_saver_news() -> bool {
    SAVER_NEWS.swap(false, Relaxed)
}

/// Decides again whether the battery saver is on (the battery or the
/// setting changed), telling the processor if it changed.
pub fn update_saver() {
    use crate::gui::settings::Saver;
    let battery = laptop::battery();
    let on = match (battery, crate::gui::settings::current().saver) {
        (Some(b), Saver::OnBattery) => !b.plugged_in,
        (Some(b), Saver::Below(level)) => !b.plugged_in && b.percent <= level,
        _ => false,
    };
    if SAVER.swap(on, SeqCst) != on {
        SAVER_NEWS.store(true, Relaxed);
        processor_policy(on_battery(), on);
    }
}

/// Whether the PC runs on its battery now (not on the charger).
pub fn on_battery() -> bool {
    laptop::battery().is_some_and(|b| !b.plugged_in)
}

/// The discrete graphics chip, if the PC has one: a display controller
/// that isn't Intel's (NVIDIA's RTX 3050 on the Victus), which Genesis
/// never uses.
pub fn discrete_graphics() -> Option<pci::Device> {
    pci::devices().into_iter().find(|d| d.class == 0x03 && d.vendor != 0x8086 && d.function == 0)
}

/// Turning the discrete graphics off or on: asked here (`power gpu off`,
/// Settings), done by the laptop thread, which holds the firmware's AML.
/// 0 nothing asked, 1 off, 2 on.
static GPU_ASKED: AtomicU8 = AtomicU8::new(0);
/// How the last turning off or on went.
static GPU_DONE: Mutex<Option<String>> = Mutex::new(None);

/// Asks for the discrete graphics off (or on), and waits up to 20 seconds
/// for how it went.
pub fn switch_discrete_graphics(on: bool) -> String {
    *GPU_DONE.lock() = None;
    GPU_ASKED.store(if on { 2 } else { 1 }, SeqCst);
    for _ in 0..200 {
        scheduler::sleep(100);
        if let Some(done) = GPU_DONE.lock().clone() {
            return done;
        }
    }
    String::from("The laptop thread didn't do it within 20 seconds (it does it only where the firmware's tables could be read).")
}

/// For the laptop thread: whether the discrete graphics were asked off
/// (`Some(false)`) or on.
pub fn discrete_graphics_asked() -> Option<bool> {
    match GPU_ASKED.swap(0, SeqCst) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// For the laptop thread: how turning them off or on went.
pub fn discrete_graphics_done(how: String) {
    *GPU_DONE.lock() = Some(how);
}

/// How turning the discrete graphics off or on last went, for the report.
pub fn discrete_graphics_state() -> Option<String> {
    GPU_DONE.lock().clone()
}

/// The counters when the hardware report was last written.
static LAST: Mutex<Option<Sample>> = Mutex::new(None);

/// The hardware report's Power section: the battery, the counters since
/// the report was last written (if it was at least 5 seconds ago), the
/// package's idle states since the PC was turned on, and the devices.
pub fn report() -> Vec<String> {
    let now = sample();
    let mut lines = alloc::vec![battery_line(), processor_line()];
    if let Some(how) = discrete_graphics_state() {
        lines.push(format!("The discrete graphics: {how}"));
    }
    let last = LAST.lock().replace(now);
    let five_seconds = cpu::cycle_counter_mhz() * 5_000_000;
    if let Some(last) = last.filter(|l| now.cycles.saturating_sub(l.cycles) >= five_seconds) {
        lines.push(String::from("Since the report was last written:"));
        lines.extend(between(&last, &now));
    }
    let since_on: Vec<String> = PACKAGE_STATES.iter().zip(now.package.iter()).filter_map(|(&(name, _), count)| Some(format!("{name} {}%", percent((*count)?, now.cycles)))).collect();
    if !since_on.is_empty() {
        lines.push(format!("The package idle since the PC was turned on: {}.", since_on.join(", ")));
    }
    lines.push(String::from("Devices:"));
    lines.extend(devices().into_iter().map(|d| format!("  {d}")));
    lines
}
