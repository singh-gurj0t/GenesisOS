//! A laptop's own hardware, as its firmware describes it in the ACPI tables'
//! AML: the battery, the charger, the power button, and keys the keyboard
//! doesn't send itself (on HP's, brightness comes this way).
//!
//! A thread loads the tables into the AML interpreter, switches the PC into
//! ACPI mode (from then on the firmware leaves these events to the operating
//! system, as for Windows and Linux), tells the firmware the embedded
//! controller can be used (`_REG`), and runs the firmware's own start-up as
//! Windows would. Then, twenty times a second, it asks the embedded
//! controller whether anything happened, running the `_Qxx` method it
//! names; what those tell devices (`Notify`) becomes keys for the desktop or
//! a fresh look at the battery. The battery is read every 15 s besides.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use genesis_aml::{Handler, Interpreter, Space, Value, battery};
use spin::Mutex;

use crate::{acpi, console, cpu, ec, interrupts, keyboard, memory, pci, scheduler};

/// How the battery is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// On the charger, charging or not (it stops when full).
    pub plugged_in: bool,
    /// Minutes until empty (or, charging, full), when the firmware says.
    pub minutes: Option<u64>,
}

static BATTERY: Mutex<Option<Battery>> = Mutex::new(None);
/// The battery changed since the desktop last looked.
static NEWS: AtomicBool = AtomicBool::new(false);
/// What was found and done, for the hardware report: how it started, then
/// the latest events.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// How many lines of the log are the start (kept); the rest roll.
const START_LINES: usize = 40;
const LOG_LINES: usize = 100;

/// How often to look for events, and to read the battery regardless.
const POLL_MS: u64 = 50;
const BATTERY_EVERY: u64 = 15_000 / POLL_MS;

/// The stack AML may take: thread stacks are 64 KiB.
const AML_STACK: usize = 40 * 1024;

pub fn battery() -> Option<Battery> {
    *BATTERY.lock()
}

/// Whether the battery changed since this was last asked.
pub fn take_news() -> bool {
    NEWS.swap(false, Relaxed)
}

/// What the report says about the laptop.
pub fn report() -> Vec<String> {
    LOG.lock().clone()
}

fn note(text: String) {
    let mut log = LOG.lock();
    if log.len() >= LOG_LINES {
        log.remove(START_LINES);
    }
    log.push(text);
}

pub fn start() {
    if let Some(thread) = scheduler::spawn("laptop", run, 0) {
        scheduler::detach(thread);
    }
}

/// The machine, as the AML interpreter reaches it.
#[derive(Default)]
struct Machine {
    /// What the AML told devices, to act on once it's finished.
    notified: Vec<(String, u64)>,
}

fn read_memory(address: u64, width: u8) -> Option<u64> {
    let virt = memory::map_device_memory(address, width as u64)?;
    // Firmware reads its fields aligned; anything else goes a byte at a time.
    unsafe {
        Some(match width {
            1 => core::ptr::read_volatile(virt as *const u8) as u64,
            2 if virt % 2 == 0 => core::ptr::read_volatile(virt as *const u16) as u64,
            4 if virt % 4 == 0 => core::ptr::read_volatile(virt as *const u32) as u64,
            8 if virt % 8 == 0 => core::ptr::read_volatile(virt as *const u64),
            _ => (0..width as u64).fold(0, |v, i| v | (core::ptr::read_volatile((virt + i) as *const u8) as u64) << (8 * i)),
        })
    }
}

fn write_memory(address: u64, width: u8, value: u64) -> Option<()> {
    let virt = memory::map_device_memory(address, width as u64)?;
    unsafe {
        match width {
            1 => core::ptr::write_volatile(virt as *mut u8, value as u8),
            2 if virt % 2 == 0 => core::ptr::write_volatile(virt as *mut u16, value as u16),
            4 if virt % 4 == 0 => core::ptr::write_volatile(virt as *mut u32, value as u32),
            8 if virt % 8 == 0 => core::ptr::write_volatile(virt as *mut u64, value),
            _ => (0..width as u64).for_each(|i| core::ptr::write_volatile((virt + i) as *mut u8, (value >> (8 * i)) as u8)),
        }
    }
    Some(())
}

impl Handler for Machine {
    fn read(&mut self, space: Space, address: u64, width: u8) -> Option<u64> {
        match space {
            Space::Memory => read_memory(address, width),
            Space::Io => {
                let port = u16::try_from(address).ok()?;
                unsafe {
                    Some(match width {
                        1 => cpu::inb(port) as u64,
                        2 => cpu::inw(port) as u64,
                        4 => cpu::inl(port) as u64,
                        _ => return None,
                    })
                }
            }
            Space::Pci { bus, device, function } => pci::config_read(bus, device, function, address as u16, width).map(u64::from),
            Space::EmbeddedControl => {
                let mut value = 0;
                for i in 0..width as u64 {
                    value |= (ec::read(u8::try_from(address + i).ok()?)? as u64) << (8 * i);
                }
                Some(value)
            }
            _ => None,
        }
    }

    fn write(&mut self, space: Space, address: u64, width: u8, value: u64) -> Option<()> {
        match space {
            Space::Memory => write_memory(address, width, value),
            Space::Io => {
                let port = u16::try_from(address).ok()?;
                unsafe {
                    match width {
                        1 => cpu::outb(port, value as u8),
                        2 => cpu::outw(port, value as u16),
                        4 => cpu::outl(port, value as u32),
                        _ => return None,
                    }
                }
                Some(())
            }
            Space::Pci { bus, device, function } => pci::config_write(bus, device, function, address as u16, width, value as u32),
            Space::EmbeddedControl => {
                for i in 0..width as u64 {
                    ec::write(u8::try_from(address + i).ok()?, (value >> (8 * i)) as u8)?;
                }
                Some(())
            }
            _ => None,
        }
    }

    fn sleep(&mut self, ms: u64) {
        scheduler::sleep(ms);
    }

    fn stall(&mut self, us: u64) {
        // An I/O port write takes about a microsecond.
        for _ in 0..us {
            cpu::io_wait();
        }
    }

    fn notify(&mut self, path: &str, value: u64) {
        self.notified.push((String::from(path), value));
    }

    fn timer(&mut self) -> u64 {
        interrupts::ticks() * (10_000_000 / interrupts::TIMER_HZ)
    }
}

/// ACPI mode's switch, in PM1's control register.
const SCI_ENABLED: u16 = 1;
/// The power button's bit in PM1's status (written back to clear it).
const POWER_BUTTON_PRESSED: u16 = 1 << 8;

/// Asks the firmware to hand events over, unless it already has.
fn acpi_mode(events: &acpi::Events) -> (bool, &'static str) {
    let on = || unsafe { cpu::inw(events.pm1_control) } & SCI_ENABLED != 0;
    if events.pm1_control == 0 {
        return (false, "the tables don't say where its switch is");
    }
    if on() {
        return (true, "was already on");
    }
    if events.smi_command == 0 || events.acpi_enable == 0 {
        return (false, "the tables don't say how to turn it on");
    }
    unsafe { cpu::outb(events.smi_command, events.acpi_enable) };
    for _ in 0..300 {
        if on() {
            return (true, "turned on");
        }
        scheduler::sleep(10);
    }
    (false, "didn't come on")
}

/// What the laptop has, as found in the tables.
struct Laptop {
    aml: Interpreter,
    machine: Machine,
    battery: Option<String>,
    /// Its `_BIX` (or `_BIF`), read once and again when the firmware says
    /// it changed.
    info: Option<battery::Info>,
    adapters: Vec<String>,
    power_buttons: Vec<String>,
    /// The embedded controller's device, if there's one.
    ec: Option<String>,
}

impl Laptop {
    fn evaluate(&mut self, path: &str, args: &[Value]) -> Result<Value, genesis_aml::Error> {
        self.aml.evaluate(path, args, &mut self.machine)
    }

    fn integer(&mut self, path: &str) -> Option<u64> {
        self.evaluate(path, &[]).ok()?.integer()
    }

    /// The battery's rate from its embedded controller's current (`MCUR`),
    /// converted to milliwatts by the firmware's own `ATOW`, as HP's
    /// `UPBS` does when its `BRTM` is on (see `battery::current_size`).
    /// Only reads; `None` if this firmware has no such names.
    fn rate_from_current(&mut self, battery: &str) -> Option<u64> {
        let ec = self.ec.clone()?;
        let mcur = format!("{ec}.MCUR");
        if !self.aml.exists(&mcur) {
            return None;
        }
        let atow = self.aml.find_up(battery, "ATOW").or_else(|| self.aml.find_up(&ec, "ATOW"))?;
        let current = battery::current_size(self.integer(&mcur)?)?;
        self.evaluate(&atow, &[Value::Integer(current)]).ok()?.integer()
    }

    fn read_info(&mut self) {
        let Some(path) = self.battery.clone() else { return };
        let extended = self.aml.exists(&format!("{path}._BIX"));
        let method = format!("{path}.{}", if extended { "_BIX" } else { "_BIF" });
        match self.evaluate(&method, &[]) {
            Ok(value) => {
                self.info = battery::info(&value, extended);
                if let Some(info) = &self.info {
                    let unit = if info.milliwatts { "mWh" } else { "mAh" };
                    note(format!(
                        "Battery: {} {} {}, {:?} {unit} new, {:?} {unit} when last full, {:?} cycles",
                        info.maker, info.model, info.chemistry, info.design_capacity, info.full_capacity, info.cycles
                    ));
                }
            }
            Err(e) => note(format!("{method}: {e}")),
        }
    }

    fn read_battery(&mut self) {
        let Some(path) = self.battery.clone() else { return };
        // _STA's bit 4: a battery is in.
        let present = self.integer(&format!("{path}._STA")).is_none_or(|sta| sta & 0x10 != 0);
        let state = if present {
            if self.info.is_none() {
                self.read_info();
            }
            let mut status = match self.evaluate(&format!("{path}._BST"), &[]) {
                Ok(value) => battery::status(&value),
                Err(e) => {
                    note(format!("{path}._BST: {e}"));
                    None
                }
            };
            // Some firmware keeps the rate to itself (HP's gives it only if
            // a switch is on that nothing turns on): read it as it would.
            if let Some(status) = status.as_mut().filter(|s| s.rate.is_none()) {
                status.rate = self.rate_from_current(&path);
            }
            let adapter = self.adapters.first().cloned();
            let on_charger = adapter.and_then(|a| self.integer(&format!("{a}._PSR")));
            match (&self.info, status) {
                (Some(info), Some(status)) => battery::percent(info, &status).map(|percent| Battery {
                    percent,
                    charging: status.charging,
                    plugged_in: on_charger.map_or(status.charging, |p| p == 1),
                    minutes: battery::minutes_left(info, &status),
                }),
                _ => None,
            }
        } else {
            None
        };
        let mut current = BATTERY.lock();
        if *current != state {
            if current.is_none() || state.is_none() || current.map(|c| (c.charging, c.plugged_in)) != state.map(|s| (s.charging, s.plugged_in)) {
                note(format!("Battery now: {state:?}"));
            }
            *current = state;
            NEWS.store(true, Relaxed);
        }
    }

    /// Acts on what the AML told devices.
    fn act(&mut self, why: &str) {
        let notified = core::mem::take(&mut self.machine.notified);
        let mut battery = false;
        let mut info = false;
        for (path, value) in notified {
            match value {
                0x86 => keyboard::press(keyboard::BRIGHTNESS_UP),
                0x87 => keyboard::press(keyboard::BRIGHTNESS_DOWN),
                0x80 if self.power_buttons.contains(&path) => keyboard::press(keyboard::POWER_BUTTON),
                0x80 if self.battery.as_ref() == Some(&path) || self.adapters.contains(&path) => battery = true,
                0x81 if self.battery.as_ref() == Some(&path) => info = true,
                _ => {}
            }
            let at = interrupts::ticks();
            note(format!("{why}: Notify ({path}, {value:#x}) at {}.{:02} s", at / 1000, at % 1000 / 10));
        }
        if info {
            self.info = None;
        }
        if battery || info {
            self.read_battery();
        }
    }
}

fn run(_: usize) {
    let started = interrupts::ticks();
    let mut aml = Interpreter::new();
    aml.set_stack_limit(AML_STACK);
    let mut machine = Machine::default();
    let tables = acpi::aml_tables();
    for table in &tables {
        if let Err(e) = aml.load(table, &mut machine) {
            note(format!("A table couldn't be read: {e}"));
        }
    }
    machine.notified.clear();
    let summary = format!(
        "{} tables, {} objects, read in {} ms; {} parts skipped",
        tables.len(),
        aml.len(),
        interrupts::ticks() - started,
        aml.problems().len()
    );
    console::ok(format_args!("Firmware's AML read: {summary}"));
    note(format!("AML: {summary}"));
    for problem in aml.problems().iter().take(6) {
        note(format!("  skipped: {problem}"));
    }

    // ACPI mode: from now on the firmware leaves events to Genesis.
    let events = acpi::events();
    let acpi_on = match &events {
        Some(events) => {
            let (on, how) = acpi_mode(events);
            note(format!("ACPI mode {how}"));
            on
        }
        None => false,
    };

    let mut laptop = Laptop { aml, machine, battery: None, info: None, adapters: Vec::new(), power_buttons: Vec::new(), ec: None };

    // The embedded controller: its ports (from _CRS), then _REG says the
    // AML may use it.
    let controller = laptop.aml.devices_with_id("PNP0C09", &mut laptop.machine).into_iter().next();
    if let Some(path) = &controller {
        let ports = match laptop.evaluate(&format!("{path}._CRS"), &[]) {
            Ok(Value::Buffer(bytes)) => io_ports(&bytes),
            _ => Vec::new(),
        };
        let (data, command) = match ports.as_slice() {
            [data, command, ..] => (*data, *command),
            _ => (0x62, 0x66),
        };
        ec::start(data, command);
        laptop.ec = Some(path.clone());
        note(format!("Embedded controller {path}, ports {data:#x} and {command:#x}"));
        let reg = format!("{path}._REG");
        if laptop.aml.exists(&reg)
            && let Err(e) = laptop.evaluate(&reg, &[Value::Integer(3), Value::Integer(1)])
        {
            note(format!("{reg}: {e}"));
        }
    }

    // The firmware's own start-up, as Windows has it run: it learns which
    // Windows it's talking to (Genesis answers as Windows does).
    let mut inits = Vec::from([String::from("\\_SB_._INI")]);
    for id in ["PNP0A08", "PNP0A03"] {
        for bridge in laptop.aml.devices_with_id(id, &mut laptop.machine) {
            inits.push(format!("{bridge}._INI"));
        }
    }
    for init in inits {
        if laptop.aml.exists(&init)
            && let Err(e) = laptop.evaluate(&init, &[])
        {
            note(format!("{init}: {e}"));
        }
    }

    laptop.battery = laptop.aml.devices_with_id("PNP0C0A", &mut laptop.machine).into_iter().next();
    laptop.adapters = laptop.aml.devices_with_id("ACPI0003", &mut laptop.machine);
    laptop.power_buttons = laptop.aml.devices_with_id("PNP0C0C", &mut laptop.machine);
    laptop.machine.notified.clear();
    note(format!("Battery: {:?}; charger: {:?}", laptop.battery, laptop.adapters));
    laptop.read_battery();
    match (battery(), &laptop.battery) {
        (Some(b), _) => console::ok(format_args!("Battery: {}%{}", b.percent, if b.charging { ", charging" } else { "" })),
        (None, Some(path)) => console::warn(format_args!("A battery ({path}) is described, but couldn't be read")),
        (None, None) => {}
    }

    // The power button's own bit, if it has one: a stale press from turning
    // on is cleared, and its event enabled (some chipsets, and QEMU, only
    // note presses then). That would interrupt, but Genesis leaves the
    // firmware's interrupt (the SCI) masked: it looks every 50 ms instead.
    let power_button = events.filter(|e| acpi_on && !e.power_button_device && e.pm1_events != 0).map(|e| (e.pm1_events, e.pm1_length));
    if let Some((port, length)) = power_button {
        unsafe {
            cpu::outw(port, POWER_BUTTON_PRESSED);
            if length >= 4 {
                let enables = port + length as u16 / 2;
                cpu::outw(enables, cpu::inw(enables) | POWER_BUTTON_PRESSED);
            }
        }
    }
    let power_button = power_button.map(|(port, _)| port);
    note(format!("Ready, {} ms after starting", interrupts::ticks() - started));

    let mut round = 0u64;
    loop {
        scheduler::sleep(POLL_MS);
        round += 1;
        if let Some(port) = power_button
            && unsafe { cpu::inw(port) } & POWER_BUTTON_PRESSED != 0
        {
            unsafe { cpu::outw(port, POWER_BUTTON_PRESSED) };
            note(String::from("Power button pressed"));
            keyboard::press(keyboard::POWER_BUTTON);
        }
        if controller.is_some() && acpi_on {
            // Up to a few events a round, in case one keeps coming.
            for _ in 0..8 {
                if !ec::has_event() {
                    break;
                }
                let Some(query) = ec::query().filter(|&q| q != 0) else { break };
                let method = format!("{}._Q{query:02X}", controller.as_deref().unwrap_or(""));
                if laptop.aml.exists(&method) {
                    if let Err(e) = laptop.evaluate(&method, &[]) {
                        note(format!("{method}: {e}"));
                    }
                    laptop.act(&format!("_Q{query:02X}"));
                } else {
                    note(format!("The embedded controller asked for _Q{query:02X}, which isn't there"));
                }
            }
        }
        if round % BATTERY_EVERY == 0 {
            laptop.read_battery();
        }
    }
}

/// The I/O ports a resource template lists, in order.
fn io_ports(bytes: &[u8]) -> Vec<u16> {
    let mut ports = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let tag = bytes[at];
        if tag & 0x80 != 0 {
            // A large item: tag, then a 16-bit length.
            let length = bytes.get(at + 1..at + 3).map_or(0, |l| u16::from_le_bytes([l[0], l[1]]) as usize);
            at += 3 + length;
            continue;
        }
        let length = (tag & 7) as usize;
        match tag >> 3 {
            // IO: decode, minimum (2 bytes), maximum, alignment, length.
            0x08 if length >= 7 => {
                if let Some(min) = bytes.get(at + 2..at + 4) {
                    ports.push(u16::from_le_bytes([min[0], min[1]]));
                }
            }
            // Fixed IO: base (2 bytes), length.
            0x09 if length >= 3 => {
                if let Some(base) = bytes.get(at + 1..at + 3) {
                    ports.push(u16::from_le_bytes([base[0], base[1]]) & 0x3FF);
                }
            }
            0x0F => break,
            _ => {}
        }
        at += 1 + length;
    }
    ports
}
