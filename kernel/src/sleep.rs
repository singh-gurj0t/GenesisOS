//! Sleeping: suspend-to-idle, what Windows calls modern standby and Linux
//! s2idle. Laptops like the HP Victus (Alder Lake) have no S3 at all: their
//! firmware's tables say so (no `\_S3_`, and the FADT's "low-power S0 idle"
//! flag). They sleep by idling instead: the operating system quiets its
//! devices and tells the firmware (the LPS0 device's `_DSM`), and the cores
//! idle; the platform drops into its low-power states (S0ix) by itself when
//! everything it waits for is quiet.
//!
//! The laptop thread (see `laptop`) does the sleeping, since it holds the
//! firmware's AML and watches the lid: when the lid closes (if Settings
//! says to sleep then), or `standby` asks. Going to sleep: the screen locks,
//! Wi-Fi and Bluetooth turn off, the disks' caches are written out, the backlight goes
//! off, the desktop stops drawing and the touchpad stops being read, then
//! the firmware is told. Waking (the lid opening, the power button, or the
//! time `standby` gave passing) undoes it all in reverse, and Wi-Fi joins
//! its network again (and Bluetooth's devices come back).
//!
//! What Genesis can't do yet keeps the platform from its deepest states:
//! there's no graphics driver to put the display engine into its own
//! low-power states, and the first core keeps its timer ticking (its
//! threads run on, so all of Genesis's time goes on: see `time::woke`). So the
//! log says how much of the sleep the processor package spent in its
//! deepest idle (PC10) and the platform in S0ix, from the counters the
//! firmware's LPIT names.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use genesis_aml::lpit::{self, Counter};

use crate::{acpi, cpu, memory};

static ASLEEP: AtomicBool = AtomicBool::new(false);
/// A sleep asked for (`standby`), in seconds (`u64::MAX`: until woken); 0
/// for none.
static REQUESTED: AtomicU64 = AtomicU64::new(0);
/// The desktop's to lock the screen (going to sleep).
static LOCK: AtomicBool = AtomicBool::new(false);
/// What the laptop thread found: a lid, and the firmware's LPS0 device.
static HAS_LID: AtomicBool = AtomicBool::new(false);
static HAS_LPS0: AtomicBool = AtomicBool::new(false);

/// Whether Genesis is asleep: the desktop doesn't draw, the touchpad isn't
/// read.
pub fn asleep() -> bool {
    ASLEEP.load(SeqCst)
}

pub fn set_asleep(asleep: bool) {
    ASLEEP.store(asleep, SeqCst);
}

/// Asks the laptop thread to sleep now, for `seconds` (or until woken).
pub fn request(seconds: Option<u64>) {
    REQUESTED.store(seconds.unwrap_or(u64::MAX).max(1), SeqCst);
}

/// A sleep asked for: `Some(None)` until woken, `Some(Some(s))` for `s`
/// seconds.
pub fn take_request() -> Option<Option<u64>> {
    match REQUESTED.swap(0, SeqCst) {
        0 => None,
        u64::MAX => Some(None),
        seconds => Some(Some(seconds)),
    }
}

/// Asks the desktop to lock the screen.
pub fn ask_to_lock() {
    LOCK.store(true, SeqCst);
    crate::gui::desktop::stir();
}

/// Whether the desktop was asked to lock.
pub fn take_lock() -> bool {
    LOCK.swap(false, SeqCst)
}

/// What the laptop thread found.
pub fn found(lid: bool, lps0: bool) {
    HAS_LID.store(lid, SeqCst);
    HAS_LPS0.store(lps0, SeqCst);
}

/// Whether this PC has a lid the firmware tells about.
pub fn has_lid() -> bool {
    HAS_LID.load(SeqCst)
}

/// How this PC sleeps, for Settings and `standby`.
pub fn how() -> &'static str {
    match (acpi::low_power_s0(), HAS_LPS0.load(SeqCst)) {
        (true, true) => "suspend-to-idle (modern standby)",
        (true, false) => "suspend-to-idle (no LPS0 device)",
        _ => "idling only (the firmware doesn't offer low-power S0 idle)",
    }
}

/// Whether model-specific registers named by the firmware can be read: an
/// Intel processor (whose firmware's LPIT names them).
fn intel() -> bool {
    let (_, b, c, d) = cpu::cpuid(0);
    (b, d, c) == (0x756E_6547, 0x4965_6E69, 0x6C65_746E)
}

/// The LPIT's residency counters, read now (each state's ID, the value,
/// its rate per second).
pub fn counters() -> Vec<(u16, u64, u64)> {
    let Some(table) = acpi::lpit() else { return Vec::new() };
    let tsc = cpu::cycle_counter_mhz().max(1) * 1_000_000;
    let mut read = Vec::new();
    for state in lpit::states(table) {
        let value = match state.counter {
            Counter::Msr(msr) if intel() => Some(unsafe { cpu::read_msr(msr) }),
            Counter::Memory { address, bits } => memory::map_device_memory(address & !7, 16).map(|base| {
                let virt = base + (address & 7);
                unsafe {
                    if bits > 32 { core::ptr::read_volatile(virt as *const u64) } else { core::ptr::read_volatile(virt as *const u32) as u64 }
                }
            }),
            _ => None,
        };
        if let Some(value) = value {
            read.push((state.id, value, if state.frequency == 0 { tsc } else { state.frequency }));
        }
    }
    read
}

/// How much of a sleep of `ms` each counter says was spent in its state:
/// "state 0 (an MSR, PC10 on Intel): 85%", or why there's nothing to say.
pub fn residency(before: &[(u16, u64, u64)], after: &[(u16, u64, u64)], ms: u64) -> String {
    if before.is_empty() {
        return String::from("no residency counters (the firmware has no LPIT, or they can't be read)");
    }
    let parts: Vec<String> = before
        .iter()
        .filter_map(|&(id, start, rate)| {
            let &(_, end, _) = after.iter().find(|(i, _, _)| *i == id)?;
            let spent_ms = end.wrapping_sub(start) as u128 * 1000 / rate.max(1) as u128;
            let percent = spent_ms * 100 / ms.max(1) as u128;
            Some(format!("LPI state {id}: {spent_ms} ms ({}%)", percent.min(100)))
        })
        .collect();
    format!("time in the low-power idle states: {}", parts.join(", "))
}
