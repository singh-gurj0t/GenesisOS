//! Laptop touchpads that speak HID over I2C: nearly every laptop's since
//! about 2015 (Windows' "precision touchpads").
//!
//! A thread finds the touchpad. The ACPI tables say which devices speak
//! HID over I2C and hint at where they are; it tries the likely addresses on
//! each I2C controller until something answers with a HID descriptor. Then
//! it resets the pad, reads its report descriptor, switches it to reporting
//! fingers if it can (leaving it acting as a mouse if not), and reads it
//! every few milliseconds, turning what it says into pointer movement,
//! clicks and scrolling.
//!
//! Without a driver for the pad's interrupt line (a GPIO pin), the thread
//! polls; a pad with nothing to say answers with an empty report. Every step
//! is noted for the `touchpad` command, since this can only be tried on real
//! hardware. A bus that gets stuck is started again at the slower standard
//! speed, and the whole search is tried three times, a few seconds apart,
//! for pads slow to wake up.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use genesis_hid::acpi as hints;
use genesis_hid::report::Descriptor;
use genesis_hid::touchpad::{Frames, Gestures, InputMode, Mouse, Precision};

use crate::i2c::{self, Controller};
use crate::sync::Mutex;
use crate::{acpi, console, interrupts, mouse, pci, scheduler};

// HID-over-I2C commands.
const RESET: u8 = 0x01;
const SET_REPORT: u8 = 0x03;
const SET_POWER: u8 = 0x08;
const FEATURE: u8 = 3;

/// Addresses and descriptor registers to try when ACPI doesn't say:
/// ELAN's, Synaptics', and another seen on touchpads.
const USUAL_ADDRESSES: [u16; 3] = [0x15, 0x2C, 0x2A];
const USUAL_REGISTERS: [u16; 2] = [0x0001, 0x0020];

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FINGER_REPORTS: AtomicU64 = AtomicU64::new(0);
static MOUSE_REPORTS: AtomicU64 = AtomicU64::new(0);
static SERIAL_CONTROLLERS: Mutex<Vec<pci::Device>> = Mutex::new(Vec::new());

fn note(line: String) {
    LOG.lock().push(line);
}

fn milliseconds() -> u64 {
    interrupts::ticks() * 1000 / interrupts::TIMER_HZ
}

/// What the touchpad driver did, for the `touchpad` command.
pub fn status() -> Vec<String> {
    let mut lines = LOG.lock().clone();
    let (fingers, mice) = (FINGER_REPORTS.load(Ordering::Relaxed), MOUSE_REPORTS.load(Ordering::Relaxed));
    if fingers + mice > 0 {
        lines.push(format!("Reports so far: {fingers} with fingers, {mice} as a mouse"));
    }
    lines
}

/// Starts looking for a touchpad, if there's an Intel serial controller
/// it could be behind.
pub fn init(devices: &[pci::Device]) -> bool {
    let controllers: Vec<pci::Device> = devices.iter().filter(|d| d.vendor == 0x8086 && d.class == 0x0C && d.subclass == 0x80).copied().collect();
    if controllers.is_empty() {
        return false;
    }
    *SERIAL_CONTROLLERS.lock() = controllers;
    match scheduler::spawn("touchpad", run, 0) {
        Some(thread) => {
            scheduler::detach(thread);
            true
        }
        None => false,
    }
}

/// The 30-byte HID descriptor every HID-over-I2C device has.
#[derive(Clone, Copy)]
struct HidDescriptor {
    report_length: u16,
    report_register: u16,
    max_input: u16,
    command_register: u16,
    data_register: u16,
    vendor: u16,
    product: u16,
}

impl HidDescriptor {
    fn parse(bytes: &[u8; 30]) -> Option<HidDescriptor> {
        let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        // Its own length, then HID-over-I2C version 1.00.
        (word(0) == 30 && word(2) == 0x0100).then(|| HidDescriptor {
            report_length: word(4),
            report_register: word(6),
            max_input: word(10),
            command_register: word(16),
            data_register: word(18),
            vendor: word(20),
            product: word(22),
        })
    }
}

fn run(_: usize) {
    let serial = core::mem::take(&mut *SERIAL_CONTROLLERS.lock());
    let devices = hints::find(&acpi::aml_tables());
    if devices.is_empty() {
        note(String::from("ACPI: no device says it speaks HID over I2C"));
    }
    let mut addresses = Vec::new();
    let mut registers = Vec::new();
    for device in &devices {
        let list = |values: &[u16]| if values.is_empty() { String::from("not given") } else { values.iter().map(|v| format!("{v:#04x}")).collect::<Vec<_>>().join(", ") };
        note(format!(
            "ACPI: {} ({}) speaks HID over I2C: address {}, on {}, descriptor register {}",
            device.name,
            device.hardware_id.as_deref().unwrap_or("no plain ID"),
            list(&device.addresses),
            device.controller.as_deref().unwrap_or("an unnamed controller"),
            list(&device.registers),
        ));
        addresses.extend(device.addresses.iter().copied());
        registers.extend(device.registers.iter().copied());
    }
    addresses.extend(USUAL_ADDRESSES);
    registers.extend(USUAL_REGISTERS);
    dedup(&mut addresses);
    dedup(&mut registers);

    let mut controllers = Vec::new();
    for attempt in 1..=TRIES {
        if attempt > 1 {
            scheduler::sleep(3000);
            note(format!("Looking again (try {attempt} of {TRIES})"));
        }
        // Controllers that weren't ready are tried again too.
        if controllers.is_empty() {
            controllers = i2c::find(&serial, &mut note);
            // The controllers ACPI names go first.
            controllers.sort_by_key(|c| !devices.iter().any(|d| d.controller.as_deref().is_some_and(|path| names(path, &c.pci))));
        }
        for controller in &mut controllers {
            if search(controller, &addresses, &registers) == Search::BusStuck {
                if !controller.fast {
                    note(format!("{}: the bus didn't respond even at standard speed, so it was left alone", controller.name));
                    continue;
                }
                note(format!("{}: the bus didn't respond, so the controller is starting again at the slower standard speed", controller.name));
                match controller.restart(false) {
                    Ok(()) => {
                        if search(controller, &addresses, &registers) == Search::BusStuck {
                            note(format!("{}: the bus didn't respond at standard speed either", controller.name));
                        }
                    }
                    Err(why) => note(format!("{}: it didn't start again: {why}", controller.name)),
                }
            }
        }
    }
    note(String::from("No touchpad found."));
    console::warn(format_args!("No touchpad found ('touchpad' says what was tried)"));
}

/// How many times the whole search is made.
const TRIES: u32 = 3;

/// What looking on one controller came to (finding the touchpad, it stays
/// reading it).
#[derive(PartialEq, Eq)]
enum Search {
    NothingThere,
    BusStuck,
}

/// Looks for the touchpad at each address on `controller`, and sets it up
/// once found.
fn search(controller: &mut Controller, addresses: &[u16], registers: &[u16]) -> Search {
    let speed = if controller.fast { "fast" } else { "standard" };
    let mut silent = Vec::new();
    'addresses: for &address in addresses {
        for &register in registers {
            let mut bytes = [0u8; 30];
            // (A device that's waking up may miss the first try.)
            let mut result = controller.transfer(address, &register.to_le_bytes(), &mut bytes);
            if matches!(result, Err(i2c::Error::NotAcknowledged | i2c::Error::LostBus)) {
                scheduler::sleep(10);
                result = controller.transfer(address, &register.to_le_bytes(), &mut bytes);
            }
            match result {
                Ok(()) => match HidDescriptor::parse(&bytes) {
                    Some(hid) => {
                        note(format!(
                            "{} ({speed} speed): HID device {:04x}:{:04x} at {address:#04x}, descriptor register {register:#06x}",
                            controller.name, hid.vendor, hid.product
                        ));
                        if let Err(why) = start(controller, address, hid) {
                            note(format!("{}: {:#04x} isn't usable: {why}", controller.name, address));
                        }
                        continue 'addresses;
                    }
                    None => {}
                },
                Err(i2c::Error::NoDevice) => {
                    silent.push(format!("{address:#04x}"));
                    continue 'addresses;
                }
                Err(i2c::Error::TimedOut) => return Search::BusStuck,
                Err(error) => note(format!("{}: {address:#04x}, register {register:#06x}: {}", controller.name, error.text())),
            }
        }
        if !silent.contains(&format!("{address:#04x}")) {
            note(format!("{}: something at {address:#04x} answered, but with no HID descriptor", controller.name));
        }
    }
    if !silent.is_empty() {
        note(format!("{} ({speed} speed): nothing at {}", controller.name, silent.join(", ")));
    }
    Search::NothingThere
}

fn dedup(list: &mut Vec<u16>) {
    let mut seen = Vec::new();
    list.retain(|value| {
        let new = !seen.contains(value);
        seen.push(*value);
        new
    });
}

/// Whether the ACPI path `path` (ending "I2C0" and so on) is likely
/// `device`: Intel puts I2C0-3 at 00:15.0-3, I2C4-5 at 00:19.0-1, and
/// I2C6-7 at 00:10.0-1.
fn names(path: &str, device: &pci::Device) -> bool {
    let Some(number) = path.rsplit('.').next().and_then(|last| last.strip_prefix("I2C")).and_then(|n| n.parse::<u8>().ok()) else { return false };
    let place = match number {
        0..=3 => (0x15, number),
        4..=5 => (0x19, number - 4),
        6..=7 => (0x10, number - 6),
        _ => return false,
    };
    device.bus == 0 && (device.slot, device.function) == place
}

/// A HID-over-I2C device being talked to.
struct Device<'a> {
    bus: &'a mut Controller,
    address: u16,
    hid: HidDescriptor,
}

impl Device<'_> {
    fn command(&mut self, opcode: u8, argument: u8) -> Result<(), i2c::Error> {
        let [low, high] = self.hid.command_register.to_le_bytes();
        self.bus.transfer(self.address, &[low, high, argument, opcode], &mut [])
    }

    /// SET_REPORT for feature report `id`.
    fn set_feature(&mut self, id: u8, data: &[u8]) -> Result<(), i2c::Error> {
        let mut bytes = Vec::from(self.hid.command_register.to_le_bytes());
        if id < 15 {
            bytes.extend([FEATURE << 4 | id, SET_REPORT]);
        } else {
            bytes.extend([FEATURE << 4 | 15, SET_REPORT, id]);
        }
        bytes.extend(self.hid.data_register.to_le_bytes());
        // The length counts itself, the report ID and the data.
        let length = 2 + (id != 0) as u16 + data.len() as u16;
        bytes.extend(length.to_le_bytes());
        if id != 0 {
            bytes.push(id);
        }
        bytes.extend_from_slice(data);
        self.bus.transfer(self.address, &bytes, &mut [])
    }

    /// Reads the input register: one report, or an empty one.
    fn input(&mut self, buffer: &mut [u8]) -> Result<usize, i2c::Error> {
        self.bus.transfer(self.address, &[], buffer)?;
        let length = u16::from_le_bytes([buffer[0], buffer[1]]) as usize;
        Ok(if length > 2 && length <= buffer.len() { length } else { 0 })
    }
}

/// How the pad reports.
enum Mode {
    Fingers(Precision),
    Mouse,
}

/// Sets the pad up and, if it's a touchpad, reads it from then on.
fn start(bus: &mut Controller, address: u16, hid: HidDescriptor) -> Result<(), String> {
    let controller = bus.name.clone();
    let mut device = Device { bus, address, hid };
    let failed = |what: &str, error: i2c::Error| format!("{what} failed: {}", error.text());
    // (Each tried twice: a pad just woken may miss the first.)
    let twice = |device: &mut Device, opcode: u8| {
        device.command(opcode, 0).or_else(|_| {
            scheduler::sleep(20);
            device.command(opcode, 0)
        })
    };
    twice(&mut device, SET_POWER).map_err(|e| failed("switching it on", e))?;
    twice(&mut device, RESET).map_err(|e| failed("resetting it", e))?;
    scheduler::sleep(100);
    // It answers a reset with an empty report; and some want switching on
    // again after one.
    let mut buffer = alloc::vec![0u8; (hid.max_input as usize).clamp(4, 512)];
    let _ = device.input(&mut buffer);
    let _ = device.command(SET_POWER, 0);

    let length = hid.report_length as usize;
    if !(1..=8192).contains(&length) {
        return Err(format!("its report descriptor is {length} bytes long"));
    }
    let mut bytes = alloc::vec![0u8; length];
    let register = hid.report_register.to_le_bytes();
    device
        .bus
        .transfer(address, &register, &mut bytes)
        .or_else(|_| {
            scheduler::sleep(50);
            device.bus.transfer(address, &register, &mut bytes)
        })
        .map_err(|e| failed("reading its report descriptor", e))?;
    let descriptor = Descriptor::parse(&bytes);
    let precision = Precision::find(&descriptor);
    let mouse = Mouse::find(&descriptor);
    let input_mode = InputMode::find(&descriptor);
    note(format!(
        "Report descriptor: {length} bytes, {} fields; {}",
        descriptor.fields.len(),
        match (&precision, &mouse) {
            (Some(p), Some(_)) => format!("a precision touchpad ({} fingers a report, {} by {} mm), and a mouse", p.slots(), p.width / 1000, p.height / 1000),
            (Some(p), None) => format!("a precision touchpad ({} fingers a report)", p.slots()),
            (None, Some(_)) => String::from("a mouse"),
            (None, None) => String::from("neither a touchpad nor a mouse"),
        }
    ));

    let mode = match (precision, &input_mode) {
        (Some(precision), Some(input_mode)) => match device.set_feature(input_mode.report_id, &input_mode.report(InputMode::FINGERS)) {
            Ok(()) => {
                note(String::from("Switched it to reporting fingers"));
                Mode::Fingers(precision)
            }
            Err(error) => {
                note(format!("Couldn't switch it to reporting fingers ({}), so it's a mouse", error.text()));
                Mode::Mouse
            }
        },
        (Some(_), None) => {
            note(String::from("It can't be switched to reporting fingers, so it's a mouse"));
            Mode::Mouse
        }
        (None, _) => Mode::Mouse,
    };
    if matches!(mode, Mode::Mouse) && mouse.is_none() {
        return Err(String::from("it isn't a touchpad or a mouse"));
    }
    console::ok(format_args!(
        "Touchpad {:04x}:{:04x} on I2C controller {controller}{}",
        hid.vendor,
        hid.product,
        if matches!(mode, Mode::Fingers(_)) { ": tap to click, two fingers to scroll" } else { ", as a mouse" }
    ));
    read_forever(device, mode, mouse, descriptor.numbered, buffer);
}

/// The time between one report and the next while a finger's on the pad
/// (in ms): how many, their sum, the longest, and how many over 12 ms.
static GAPS: AtomicU64 = AtomicU64::new(0);
static GAP_TOTAL: AtomicU64 = AtomicU64::new(0);
static GAP_LONGEST: AtomicU64 = AtomicU64::new(0);
static GAPS_LONG: AtomicU64 = AtomicU64::new(0);
/// Reads of the pad: how many, their time in all and the longest (in µs),
/// and how many came back empty.
static READS: AtomicU64 = AtomicU64::new(0);
static READ_TOTAL: AtomicU64 = AtomicU64::new(0);
static READ_LONGEST: AtomicU64 = AtomicU64::new(0);
static EMPTY: AtomicU64 = AtomicU64::new(0);

/// How evenly the pad's reports came while a finger was on it, for the
/// hardware report.
pub fn evenness() -> Option<alloc::string::String> {
    let count = GAPS.load(Ordering::Relaxed);
    let reads = READS.load(Ordering::Relaxed).max(1);
    (count > 0).then(|| {
        format!(
            "While touched: a report every {:.1} ms on average, the longest wait {} ms, {} waits over 12 ms (of {count}). Reads: {} µs each on average, the longest {} µs; {} of {reads} empty",
            GAP_TOTAL.load(Ordering::Relaxed) as f32 / count as f32,
            GAP_LONGEST.load(Ordering::Relaxed),
            GAPS_LONG.load(Ordering::Relaxed),
            READ_TOTAL.load(Ordering::Relaxed) / reads,
            READ_LONGEST.load(Ordering::Relaxed),
            EMPTY.load(Ordering::Relaxed)
        )
    })
}

/// Reads the pad every few milliseconds, and moves the pointer.
fn read_forever(mut device: Device, mode: Mode, mouse: Option<Mouse>, numbered: bool, mut buffer: Vec<u8>) -> ! {
    let mut frames = Frames::default();
    let mut gestures = match &mode {
        Mode::Fingers(precision) => Some(Gestures::new(precision.width, precision.height)),
        Mode::Mouse => None,
    };
    let (mut last_report, mut failures) = (0, 0u32);
    loop {
        // Asleep: not read (it's read again on waking).
        if crate::sleep::asleep() {
            scheduler::sleep(200);
            continue;
        }
        let now = milliseconds();
        // Scrolling carrying on after a flick.
        if let Some(gestures) = &mut gestures {
            for event in gestures.tick(now) {
                mouse::inject(event.dx, event.dy, event.wheel, event.buttons);
            }
        }
        let read_from = crate::cpu::cycles();
        let result = device.input(&mut buffer);
        let read_us = crate::cpu::cycles().saturating_sub(read_from) / crate::cpu::cycle_counter_mhz().max(1);
        READS.fetch_add(1, Ordering::Relaxed);
        READ_TOTAL.fetch_add(read_us, Ordering::Relaxed);
        READ_LONGEST.fetch_max(read_us, Ordering::Relaxed);
        match result {
            Ok(0) => {
                failures = 0;
                EMPTY.fetch_add(1, Ordering::Relaxed);
            }
            Ok(length) => {
                failures = 0;
                // How evenly reports come while a finger moves.
                let gap = now.saturating_sub(last_report);
                if gap < 100 {
                    GAPS.fetch_add(1, Ordering::Relaxed);
                    GAP_TOTAL.fetch_add(gap, Ordering::Relaxed);
                    GAP_LONGEST.fetch_max(gap, Ordering::Relaxed);
                    if gap > 12 {
                        GAPS_LONG.fetch_add(1, Ordering::Relaxed);
                    }
                }
                last_report = now;
                let report = &buffer[2..length];
                let (id, body) = if numbered { (report[0], &report[1..]) } else { (0, report) };
                if let (Mode::Fingers(precision), Some(gestures)) = (&mode, &mut gestures)
                    && id == precision.report_id
                {
                    FINGER_REPORTS.fetch_add(1, Ordering::Relaxed);
                    let (contacts, count, button) = precision.decode(body);
                    if let Some(frame) = frames.add(contacts, count, button) {
                        for event in gestures.frame(&frame, now) {
                            mouse::inject(event.dx, event.dy, event.wheel, event.buttons);
                        }
                    }
                } else if let Some(mouse) = &mouse
                    && id == mouse.report_id
                {
                    MOUSE_REPORTS.fetch_add(1, Ordering::Relaxed);
                    let event = mouse.decode(body);
                    mouse::inject(event.dx, event.dy, event.wheel * mouse::NOTCH_ROWS, event.buttons);
                }
            }
            Err(error) => {
                failures += 1;
                if failures == 100 {
                    note(format!("Reading the touchpad keeps failing: {}", error.text()));
                }
            }
        }
        // Quickest while a finger's on it (it sends about every 8 ms: read
        // a moment after, not up to a whole wait later, so the pointer
        // moves evenly); less often when it's been idle a while, or isn't
        // answering.
        let wait = match () {
            _ if failures > 10 => 500,
            _ if now.saturating_sub(last_report) > 30_000 => 50,
            _ if now.saturating_sub(last_report) > 2000 => 20,
            _ if now.saturating_sub(last_report) < 100 => 2,
            _ => 5,
        };
        if wait >= 20 { scheduler::sleep_in_step(wait) } else { scheduler::sleep(wait) }
    }
}
