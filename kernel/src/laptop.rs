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
//!
//! It watches the lid too (its device's `_LID`, when the firmware notifies
//! it), and does the sleeping (see `sleep`): when the lid closes, if
//! Settings says to, or when `standby` asks.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use genesis_aml::{Handler, Interpreter, Space, Value, battery, lps0};

use crate::sync::Mutex;
use crate::{acpi, backlight, console, cpu, ec, interrupts, keyboard, memory, pci, scheduler, sleep, storage, time};

/// How the battery is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// On the charger, charging or not (it stops when full).
    pub plugged_in: bool,
    /// Minutes until empty (or, charging, full), when the firmware says.
    pub minutes: Option<u64>,
    /// How fast it's draining or charging, in milliwatts, when known.
    pub milliwatts: Option<u64>,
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
        // (In tenths of a microsecond.)
        time::nanoseconds() / 100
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
    /// Whether ACPI mode is on (the firmware's events are Genesis's).
    acpi_on: bool,
    /// The power button's own status register, if it has a fixed bit.
    power_button: Option<u16>,
    /// The lid's device, and the low-power S0 idle device with its `_DSM`
    /// function masks (Intel's UUID, Microsoft's).
    lid: Option<String>,
    lps0: Option<(String, u32, u32)>,
    /// What the AML said since last looked: the lid changed, the power
    /// button was pressed (while asleep: it wakes).
    lid_changed: bool,
    power_pressed: bool,
    /// The discrete graphics, once turned off: the headers of its root port
    /// and its functions, to put back when it's turned on.
    discrete_off: Option<DiscreteOff>,
}

/// What turning the discrete graphics off kept, to turn them on again.
struct DiscreteOff {
    port: pci::Device,
    port_header: [u32; 15],
    functions: Vec<(pci::Device, [u32; 15])>,
    resources: Vec<String>,
    port_node: Option<String>,
    gpu_node: Option<String>,
}

/// How long after starting Settings' "turn the discrete graphics off" is
/// first acted on (so a laptop where it goes wrong has started and
/// written its report first).
const DISCRETE_AFTER: u64 = 30_000 / POLL_MS;

/// How often the embedded controller is asked for events while asleep.
const ASLEEP_POLL_MS: u64 = 200;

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
                    milliwatts: battery::milliwatts(info, &status),
                }),
                _ => None,
            }
        } else {
            None
        };
        let source_changed = {
            let mut current = BATTERY.lock();
            let changed = current.map(|c| c.plugged_in) != state.map(|s| s.plugged_in);
            if *current != state {
                if current.is_none() || state.is_none() || current.map(|c| (c.charging, c.plugged_in)) != state.map(|s| (s.charging, s.plugged_in)) {
                    note(format!("Battery now: {state:?}"));
                }
                *current = state;
                NEWS.store(true, Relaxed);
                crate::gui::desktop::stir();
            }
            changed
        };
        // On battery or the charger now: what saves power changes. (And the
        // battery saver may come on as the battery runs down.)
        if source_changed {
            crate::energy::power_source_changed();
        } else {
            crate::energy::update_saver();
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
                0x80 if self.power_buttons.contains(&path) && sleep::asleep() => self.power_pressed = true,
                0x80 if self.power_buttons.contains(&path) => keyboard::press(keyboard::POWER_BUTTON),
                0x80 if self.lid.as_ref() == Some(&path) => self.lid_changed = true,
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

    /// The embedded controller's events (a few at most, in case one keeps
    /// coming): each one's `_Qxx` run and what it told acted on.
    fn events(&mut self) {
        let Some(controller) = self.ec.clone().filter(|_| self.acpi_on) else { return };
        for _ in 0..8 {
            if !ec::has_event() {
                break;
            }
            let Some(query) = ec::query().filter(|&q| q != 0) else { break };
            let method = format!("{controller}._Q{query:02X}");
            if self.aml.exists(&method) {
                if let Err(e) = self.evaluate(&method, &[]) {
                    note(format!("{method}: {e}"));
                }
                self.act(&format!("_Q{query:02X}"));
            } else {
                note(format!("The embedded controller asked for _Q{query:02X}, which isn't there"));
            }
        }
    }

    /// Whether the power button's fixed bit says it was pressed (clearing
    /// it).
    fn power_button_pressed(&mut self) -> bool {
        let Some(port) = self.power_button else { return false };
        let pressed = unsafe { cpu::inw(port) } & POWER_BUTTON_PRESSED != 0;
        if pressed {
            unsafe { cpu::outw(port, POWER_BUTTON_PRESSED) };
        }
        pressed
    }

    /// Whether the lid is open, as its `_LID` says.
    fn lid_open(&mut self) -> Option<bool> {
        let lid = self.lid.clone()?;
        self.integer(&format!("{lid}._LID")).map(|v| v != 0)
    }

    /// The low-power S0 idle device's `_DSM` functions `calls`, each made
    /// if its UUID's mask has it (with revision 1, as Linux on Intel).
    /// Returns the functions made.
    fn lps0_calls(&mut self, calls: &[(&[u8; 16], u64)]) -> Vec<u64> {
        let Some((device, intel, microsoft)) = self.lps0.clone() else { return Vec::new() };
        let mut made = Vec::new();
        for &(uuid, function) in calls {
            let mask = if *uuid == lps0::INTEL { intel } else { microsoft };
            if mask & (1 << function) == 0 {
                continue;
            }
            match self.evaluate(&format!("{device}._DSM"), &lps0::arguments(uuid, 1, function)) {
                Ok(_) => made.push(function),
                Err(e) => note(format!("{device}._DSM function {function}: {e}")),
            }
        }
        self.act("LPS0");
        made
    }

    /// The ACPI device for PCI function `slot`.`function` under `parent`
    /// (whose `_ADR` says so), if the tables describe it.
    fn node_for(&mut self, parent: &str, slot: u8, function: u8) -> Option<String> {
        let wanted = (slot as u64) << 16 | function as u64;
        let children: Vec<String> = self.aml.children(parent).into_iter().filter(|c| self.aml.is_device(c)).collect();
        children.into_iter().find(|child| self.integer(&format!("{child}._ADR")) == Some(wanted))
    }

    /// Runs `method` on `node` if it's there, saying how in `steps`.
    fn run_if_there(&mut self, node: &Option<String>, method: &str, steps: &mut Vec<String>) {
        let Some(node) = node else { return };
        let path = format!("{node}.{method}");
        if !self.aml.exists(&path) {
            return;
        }
        let at = interrupts::ticks();
        match self.evaluate(&path, &[]) {
            Ok(_) => steps.push(format!("{path} ({} ms)", interrupts::ticks() - at)),
            Err(e) => steps.push(format!("{path} failed: {e}")),
        }
        self.machine.notified.clear();
    }

    /// Turns the discrete graphics off (`on` false) or back on, as Linux
    /// puts an unused PCI Express device into D3cold: its functions into
    /// D3hot (the audio one first) and its own `_PS3`, then its root port
    /// into D3hot and the port's `_PS3`, then the power resources the
    /// port's `_PR3` lists switched off (`_OFF`). On, the reverse, putting
    /// back the headers kept. Never when the screen is on it. Says how.
    fn discrete_graphics(&mut self, on: bool) -> String {
        let Some(gpu) = crate::energy::discrete_graphics() else { return String::from("there's no discrete graphics chip") };
        if on {
            let Some(off) = self.discrete_off.take() else { return String::from("it wasn't turned off by Genesis") };
            let mut steps = Vec::new();
            for resource in &off.resources {
                let resource = Some(resource.clone());
                self.run_if_there(&resource, "_ON", &mut steps);
            }
            self.run_if_there(&off.port_node, "_PS0", &mut steps);
            off.port.power_on();
            off.port.restore_header(&off.port_header);
            // The link comes up within a second (Linux waits up to one).
            let mut up = false;
            for _ in 0..20 {
                scheduler::sleep(50);
                if gpu.read(0) & 0xFFFF != 0xFFFF {
                    up = true;
                    break;
                }
            }
            if !up {
                return format!("turning it on: it didn't answer within a second ({})", steps.join(", "));
            }
            self.run_if_there(&off.gpu_node, "_PS0", &mut steps);
            for (function, header) in &off.functions {
                function.power_on();
                function.restore_header(header);
            }
            return format!("on again ({}).", steps.join(", "));
        }
        if self.discrete_off.is_some() {
            return String::from("it's off already");
        }
        // Never the chip the screen is on.
        let bars = gpu.memory_bars();
        if let Some((screen, ..)) = console::screen_memory()
            && bars.iter().any(|&bar| bar != 0 && screen >= bar && screen < bar + 0x1000_0000)
        {
            return String::from("not turned off: the screen is on it");
        }
        let all = pci::devices();
        let Some(port) = all.iter().find(|d| d.class == 0x06 && d.subclass == 0x04 && ((d.read(0x18) >> 8) & 0xFF) as u8 == gpu.bus).copied() else {
            return String::from("not turned off: its root port wasn't found");
        };
        let port_node = self.node_for("\\_SB_.PC00", port.slot, port.function);
        let gpu_node = port_node.clone().and_then(|node| self.node_for(&node, gpu.slot, 0));
        let resources: Vec<String> = match port_node.as_ref().map(|node| self.evaluate(&format!("{node}._PR3"), &[])) {
            Some(Ok(Value::Package(items))) => items.iter().filter_map(|item| match item {
                Value::Path(path) => Some(path.clone()),
                _ => None,
            }).collect(),
            _ => Vec::new(),
        };
        let functions: Vec<(pci::Device, [u32; 15])> = all.iter().filter(|d| d.bus == gpu.bus && d.slot == gpu.slot).map(|d| (*d, d.save_header())).collect();
        let port_header = port.save_header();
        let mut steps = Vec::new();
        // The chip's functions, the audio one (and any other) before the
        // graphics (function 0).
        for (function, _) in functions.iter().rev() {
            match function.to_d3hot() {
                Ok(()) => steps.push(format!("{:02x}:{:02x}.{} D3hot", function.bus, function.slot, function.function)),
                Err(why) => steps.push(format!("{:02x}:{:02x}.{}: {why}", function.bus, function.slot, function.function)),
            }
        }
        self.run_if_there(&gpu_node, "_PS3", &mut steps);
        // (Kept from here on, so `power gpu on` undoes whatever was done.)
        self.discrete_off = Some(DiscreteOff { port, port_header, functions, resources: resources.clone(), port_node: port_node.clone(), gpu_node });
        match port.to_d3hot() {
            Ok(()) => steps.push(String::from("its root port D3hot")),
            Err(why) => {
                steps.push(format!("its root port: {why}"));
                return format!("left in D3hot, not powered off ({})", steps.join(", "));
            }
        }
        self.run_if_there(&port_node, "_PS3", &mut steps);
        for resource in &resources {
            let node = Some(resource.clone());
            self.run_if_there(&node, "_OFF", &mut steps);
        }
        let powered: Vec<String> = resources.iter().filter(|r| self.integer(&format!("{r}._STA")) != Some(0)).cloned().collect();
        let answers = gpu.read(0) & 0xFFFF != 0xFFFF;
        let how = if resources.is_empty() {
            "in D3hot (the tables give its port no power resource to switch off)"
        } else if !powered.is_empty() || answers {
            "in D3hot; the firmware's power resource didn't switch it off"
        } else {
            "powered off (D3cold)"
        };
        format!("{how} ({}).", steps.join(", "))
    }

    /// Sleeps until the lid opens, the power button is pressed, or
    /// `seconds` pass (see `sleep`), then wakes everything. `why` is what
    /// started it.
    fn sleep(&mut self, why: &str, seconds: Option<u64>) {
        let at = interrupts::ticks();
        note(format!("Going to sleep ({why}) at {}.{:02} s", at / 1000, at % 1000 / 10));
        // The screen locks first (the desktop draws it before it stops), so
        // waking shows it.
        sleep::ask_to_lock();
        scheduler::sleep(500);
        // Wi-Fi off; on again after, when it joins its network again.
        let wifi_on = !matches!(crate::wifi::state(), crate::wifi::State::Off | crate::wifi::State::Failed(_));
        if wifi_on {
            crate::wifi::request(crate::wifi::Request::Off);
            for _ in 0..100 {
                if crate::wifi::state() == crate::wifi::State::Off {
                    break;
                }
                scheduler::sleep(50);
            }
        }
        // Bluetooth too: its devices come back by themselves.
        let bluetooth_on = crate::bluetooth::on();
        if bluetooth_on {
            crate::bluetooth::turn_off();
            for _ in 0..40 {
                if !crate::bluetooth::on() {
                    break;
                }
                scheduler::sleep(50);
            }
        }
        // The report (with what the firmware said about sleeping) is on the
        // drive before sleeping, in case it never wakes.
        let _ = crate::report::save();
        storage::flush_all();
        let brightness = backlight::level();
        backlight::off();
        sleep::set_asleep(true);
        let entered = self.lps0_calls(&lps0::ENTERING);
        let lid_closed = self.lid_open() == Some(false);
        let before = sleep::counters();
        let from = time::nanoseconds();
        let elapsed_ms = || time::nanoseconds().saturating_sub(from) / time::MILLISECOND;
        let asleep = time::falling_asleep();
        self.lid_changed = false;
        self.power_pressed = false;
        let mut round = 0u64;
        let woke = loop {
            scheduler::sleep(ASLEEP_POLL_MS);
            round += 1;
            if self.power_button_pressed() {
                break "the power button";
            }
            self.events();
            if core::mem::take(&mut self.power_pressed) {
                break "the power button";
            }
            // The lid opening: its event, or (in case that went unseen) its
            // state every two seconds.
            let look = core::mem::take(&mut self.lid_changed) || (lid_closed && round % 10 == 0);
            if look && self.lid_open() == Some(true) {
                break "the lid opened";
            }
            if seconds.is_some_and(|s| elapsed_ms() >= s * 1000) {
                break "its time was up";
            }
            if round % BATTERY_EVERY == 0 {
                self.read_battery();
            }
        };
        // (With what the cycle counter missed, if it stopped too.)
        let missed = time::woke(asleep);
        let ms = elapsed_ms() + missed;
        let after = sleep::counters();
        let left = self.lps0_calls(&lps0::LEAVING);
        sleep::set_asleep(false);
        if let Some(level) = brightness {
            backlight::set(level);
        }
        if wifi_on {
            crate::wifi::turn_on();
        }
        if bluetooth_on {
            crate::bluetooth::turn_on();
        }
        let told = if self.lps0.is_none() {
            String::from("no LPS0 device to tell")
        } else {
            let list = |functions: &[u64]| functions.iter().map(|f| format!("{f}")).collect::<Vec<_>>().join(" ");
            format!("LPS0 functions {} going to sleep, {} waking", list(&entered), list(&left))
        };
        let stopped = if missed > 0 { format!(" (the cycle counter stood still for {missed} ms of it)") } else { String::new() };
        note(format!("Woke ({woke}) after {}.{} s{stopped}; {told}; {}", ms / 1000, ms % 1000 / 100, sleep::residency(&before, &after, ms)));
        let _ = crate::report::save();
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

    let mut laptop = Laptop {
        aml,
        machine,
        battery: None,
        info: None,
        adapters: Vec::new(),
        power_buttons: Vec::new(),
        ec: None,
        acpi_on,
        power_button: None,
        lid: None,
        lps0: None,
        lid_changed: false,
        power_pressed: false,
        discrete_off: None,
    };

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
    laptop.power_button = power_button.map(|(port, _)| port);
    find_sleep(&mut laptop);
    note(format!("Ready, {} ms after starting", interrupts::ticks() - started));

    let mut round = 0u64;
    let mut discrete_setting: Option<bool> = None;
    loop {
        scheduler::sleep_in_step(POLL_MS);
        round += 1;
        if laptop.power_button_pressed() {
            note(String::from("Power button pressed"));
            keyboard::press(keyboard::POWER_BUTTON);
        }
        laptop.events();
        if core::mem::take(&mut laptop.lid_changed)
            && let Some(open) = laptop.lid_open()
        {
            let sleeps = crate::gui::settings::current().lid_sleep;
            note(format!("The lid {}{}", if open { "opened" } else { "closed" }, if !open && !sleeps { " (Settings says to stay awake)" } else { "" }));
            if !open && sleeps {
                laptop.sleep("the lid closed", None);
            }
        }
        if let Some(seconds) = sleep::take_request() {
            laptop.sleep("standby", seconds);
        }
        // The discrete graphics: off or on when asked (`power gpu`), and
        // when Settings says so (from 30 s after starting, then as it
        // changes).
        let asked = crate::energy::discrete_graphics_asked();
        let setting = crate::gui::settings::current().discrete_off;
        let changed = round >= DISCRETE_AFTER && discrete_setting != Some(setting);
        if changed {
            discrete_setting = Some(setting);
        }
        let wanted = asked.or((changed && (setting || laptop.discrete_off.is_some())).then_some(!setting));
        if let Some(on) = wanted
            && crate::energy::discrete_graphics().is_some()
        {
            note(format!("Turning the discrete graphics {}...", if on { "on" } else { "off" }));
            let _ = crate::report::save();
            let how = laptop.discrete_graphics(on);
            note(format!("The discrete graphics: {how}"));
            crate::energy::discrete_graphics_done(how);
        } else if asked.is_some() {
            crate::energy::discrete_graphics_done(String::from("there's no discrete graphics chip"));
        }
        if round % BATTERY_EVERY == 0 {
            laptop.read_battery();
        }
        // What the processor is asked for, on every core, if it changed.
        crate::energy::apply_processor_policy();
    }
}

/// What the firmware says about sleeping: its sleep states, the lid, and
/// the low-power S0 idle device (its `_DSM` functions, and the devices it
/// waits for), for the report.
fn find_sleep(laptop: &mut Laptop) {
    let states: Vec<&str> = ["_S0_", "_S3_", "_S4_", "_S5_"].into_iter().filter(|s| laptop.aml.exists(&format!("\\{s}"))).collect();
    laptop.lid = laptop.aml.devices_with_id("PNP0C0D", &mut laptop.machine).into_iter().next();
    let lps0 = laptop.aml.devices_with_id(lps0::ID, &mut laptop.machine).into_iter().next();
    if let Some(device) = lps0 {
        let mut mask = |uuid: &[u8; 16], revision: u64| {
            laptop.evaluate(&format!("{device}._DSM"), &lps0::arguments(uuid, revision, 0)).ok().and_then(|v| lps0::function_mask(&v)).unwrap_or(0)
        };
        let (intel, microsoft) = (mask(&lps0::INTEL, 1), mask(&lps0::MICROSOFT, 0));
        if intel | microsoft != 0 {
            laptop.lps0 = Some((device, intel, microsoft));
        }
    }
    let lid = match (laptop.lid.clone(), laptop.lid_open()) {
        (Some(path), Some(open)) => format!("{path} ({})", if open { "open" } else { "closed" }),
        (Some(path), None) => format!("{path} (its _LID couldn't be read)"),
        (None, _) => String::from("none"),
    };
    let device = match &laptop.lps0 {
        Some((path, intel, microsoft)) => format!("{path} (Intel's functions {intel:#x}, Microsoft's {microsoft:#x})"),
        None => String::from("none"),
    };
    sleep::found(laptop.lid.is_some(), laptop.lps0.is_some());
    note(format!(
        "Sleep: {}; states {}; low-power S0 idle {}; lid {lid}; LPS0 device {device}; LPIT {}",
        sleep::how(),
        states.join(" "),
        if acpi::low_power_s0() { "yes" } else { "no" },
        if acpi::lpit().is_some() { "yes" } else { "no" }
    ));
    // The devices the platform waits for before it reaches S0ix.
    if let Some((device, intel, _)) = laptop.lps0.clone()
        && intel & (1 << lps0::CONSTRAINTS) != 0
        && let Ok(answer) = laptop.evaluate(&format!("{device}._DSM"), &lps0::arguments(&lps0::INTEL, 1, lps0::CONSTRAINTS))
    {
        let list: Vec<String> = lps0::constraints(&answer).into_iter().map(|(path, state)| format!("{path} D{state}")).collect();
        note(format!("  S0ix waits for ({}): {}", list.len(), if list.is_empty() { String::from("nothing listed") } else { list.join(", ") }));
    }
    laptop.machine.notified.clear();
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
