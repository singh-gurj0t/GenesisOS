//! The laptop screen's brightness, through Intel graphics' backlight
//! control: a PWM signal that dims the panel's LEDs, set by the firmware
//! before Genesis starts. Genesis only changes its duty cycle (how much of
//! each period the LEDs are on), never its period or whether it's enabled.
//!
//! These are the registers of Intel graphics with a Cannon Point or later
//! chipset (2018 on: Ice Lake, Tiger Lake, Alder Lake...). If they don't
//! look set up (an older chip, or the screen is driven by another graphics
//! card), brightness isn't offered at all.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::{memory, pci};

/// The backlight PWM's control, period and duty-cycle registers.
const CONTROL: u64 = 0xC8250;
const PERIOD: u64 = 0xC8254;
const DUTY: u64 = 0xC8258;
const ENABLED: u32 = 1 << 31;
/// The dimmest Genesis goes, so the screen never turns black.
const DIMMEST: u8 = 5;

/// Where the graphics' registers are mapped, once found (0 if not).
static REGISTERS: AtomicU64 = AtomicU64::new(0);

fn read(base: u64, register: u64) -> u32 {
    unsafe { core::ptr::read_volatile((base + register) as *const u32) }
}

fn write(base: u64, register: u64, value: u32) {
    unsafe { core::ptr::write_volatile((base + register) as *mut u32, value) };
}

/// Looks for an Intel graphics controller whose backlight the firmware
/// switched on. Returns a description for the boot log.
pub fn init(devices: &[pci::Device]) -> Option<&'static str> {
    let gpu = devices.iter().find(|d| d.vendor == 0x8086 && d.class == 0x03)?;
    let base = memory::map_device_memory(gpu.bar(0)?, DUTY + 4)?;
    let period = read(base, PERIOD);
    if read(base, CONTROL) & ENABLED == 0 || period == 0 || period == u32::MAX || read(base, DUTY) > period {
        return None;
    }
    REGISTERS.store(base, Relaxed);
    Some("Intel graphics backlight")
}

pub fn available() -> bool {
    REGISTERS.load(Relaxed) != 0
}

/// How bright the screen is, from 0 to 100.
pub fn level() -> Option<u8> {
    let base = REGISTERS.load(Relaxed);
    if base == 0 {
        return None;
    }
    let period = read(base, PERIOD).max(1) as u64;
    Some((read(base, DUTY) as u64 * 100 / period).min(100) as u8)
}

/// Turns the backlight's LEDs off (going to sleep): `set` brings them back.
pub fn off() {
    let base = REGISTERS.load(Relaxed);
    if base != 0 {
        write(base, DUTY, 0);
    }
}

/// Sets the screen's brightness, from 0 to 100 (never below `DIMMEST`).
pub fn set(level: u8) {
    let base = REGISTERS.load(Relaxed);
    if base == 0 {
        return;
    }
    let period = read(base, PERIOD) as u64;
    let level = level.clamp(DIMMEST, 100) as u64;
    write(base, DUTY, (period * level / 100) as u32);
}
