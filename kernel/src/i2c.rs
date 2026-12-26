//! I2C, through the DesignWare I2C controllers in Intel's chipsets (their
//! "Serial IO", or LPSS, controllers): the two-wire bus that laptop
//! touchpads hang off.
//!
//! The controller has a FIFO of commands (a byte to send, or "read a
//! byte", each perhaps marked to restart or stop the transfer after it) and
//! one of bytes received. We fill the first and empty the second, sleeping
//! while the bus catches up. No interrupts: whoever transfers waits.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{interrupts, memory, pci, scheduler};

// Registers.
const CON: u64 = 0x00;
const TAR: u64 = 0x04;
const DATA_CMD: u64 = 0x10;
const SS_SCL_HCNT: u64 = 0x14;
const SS_SCL_LCNT: u64 = 0x18;
const FS_SCL_HCNT: u64 = 0x1C;
const FS_SCL_LCNT: u64 = 0x20;
const INTR_MASK: u64 = 0x30;
const RAW_INTR_STAT: u64 = 0x34;
const RX_TL: u64 = 0x38;
const TX_TL: u64 = 0x3C;
const CLR_INTR: u64 = 0x40;
const CLR_TX_ABRT: u64 = 0x54;
const CLR_STOP_DET: u64 = 0x60;
const ENABLE: u64 = 0x6C;
const STATUS: u64 = 0x70;
const TXFLR: u64 = 0x74;
const RXFLR: u64 = 0x78;
const SDA_HOLD: u64 = 0x7C;
const TX_ABRT_SOURCE: u64 = 0x80;
const ENABLE_STATUS: u64 = 0x9C;
const COMP_PARAM_1: u64 = 0xF4;
const COMP_VERSION: u64 = 0xF8;
const COMP_TYPE: u64 = 0xFC;
/// What `COMP_TYPE` says on a DesignWare controller.
const DESIGNWARE: u32 = 0x4457_0140;

// Intel's own registers around it: its clock, reset, the clock's gating,
// where it is (for its DMA), its idle state (D0i3), and what it is.
const CLOCK: u64 = 0x200;
const RESETS: u64 = 0x204;
const CLOCK_GATE: u64 = 0x238;
const REMAP: u64 = 0x240;
const DEVICE_IDLE: u64 = 0x24C;
const CAPABILITIES: u64 = 0x2FC;
/// CLOCK_GATE: the clock forced on (rather than gated when idle).
const CLOCK_FORCED_ON: u32 = 0b11;
/// CLOCK: the clock on (bit 0), divided by 1 (M = 1 in bits 1-15, N = 1
/// in bits 16-30), and "take these values" (bit 31). Firmware normally
/// sets this up; when it left the controller untouched, nothing has.
const CLOCK_ON_UNDIVIDED: u32 = 1 << 31 | 1 << 16 | 1 << 1 | 1;
/// DEVICE_IDLE: a command in progress, idle (D0i3), restore required.
const IDLE_BUSY: u32 = 1 << 0;
const IDLE: u32 = 1 << 2;
const IDLE_RESTORE: u32 = 1 << 3;

// CON: controller (not target) mode, restarts allowed, never act as a
// target; and fast mode (up to 400 kHz) or standard mode (100 kHz).
const CON_SETTINGS: u32 = 1 | 1 << 5 | 1 << 6;
const CON_FAST: u32 = 2 << 1;
const CON_STANDARD: u32 = 1 << 1;
// DATA_CMD bits.
const READ: u32 = 1 << 8;
const STOP: u32 = 1 << 9;
const RESTART: u32 = 1 << 10;
// RAW_INTR_STAT bits.
const TX_ABORT: u32 = 1 << 6;
const STOP_DETECTED: u32 = 1 << 9;
// STATUS bits.
const CONTROLLER_ACTIVE: u32 = 1 << 5;

/// The Intel I2C controllers Genesis knows, by PCI device ID (Sunrise
/// Point to Meteor Lake). Others are used only if the firmware left them
/// running.
const KNOWN: &[u16] = &[
    0x9D60, 0x9D61, 0x9D62, 0x9D63, 0x9D64, 0x9D65, // Sunrise Point-LP
    0xA160, 0xA161, 0xA162, 0xA2E0, 0xA2E1, 0xA2E2, 0xA2E3, // Sunrise Point-H, Kaby Lake-H
    0x9DE8, 0x9DE9, 0x9DEA, 0x9DEB, 0x9DC5, 0x9DC6, // Cannon Lake-LP
    0xA368, 0xA369, 0xA36A, 0xA36B, // Cannon Lake-H
    0x02E8, 0x02E9, 0x02EA, 0x02EB, 0x02C5, 0x02C6, // Comet Lake-LP
    0x06E8, 0x06E9, 0x06EA, 0x06EB, // Comet Lake-H
    0x34E8, 0x34E9, 0x34EA, 0x34EB, 0x34C5, 0x34C6, // Ice Lake-LP
    0x4DE8, 0x4DE9, 0x4DEA, 0x4DEB, 0x4DC5, 0x4DC6, // Jasper Lake
    0xA0E8, 0xA0E9, 0xA0EA, 0xA0EB, 0xA0C5, 0xA0C6, // Tiger Lake-LP
    0x43E8, 0x43E9, 0x43EA, 0x43EB, 0x43AD, 0x43AE, // Tiger Lake-H
    0x51E8, 0x51E9, 0x51EA, 0x51EB, 0x51C5, 0x51C6, // Alder Lake-P (and its laptops' -H chips)
    0x7ACC, 0x7ACD, 0x7ACE, 0x7ACF, 0x7AFC, 0x7AFD, // Alder Lake-S
    0x7A4C, 0x7A4D, 0x7A4E, 0x7A4F, 0x7A7C, 0x7A7D, // Raptor Lake-S
    0x7E50, 0x7E51, 0x7E78, 0x7E79, 0x7E7A, 0x7E7B, // Meteor Lake-P
];

pub struct Controller {
    /// Such as "00:15.0".
    pub name: String,
    pub pci: pci::Device,
    registers: u64,
    tx_depth: u32,
    rx_depth: u32,
    /// The address the controller is set to talk to.
    target: Option<u16>,
    /// Fast mode (400 kHz), rather than standard (100 kHz).
    pub fast: bool,
}

/// Why a transfer failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// Nothing answered at that address.
    NoDevice,
    /// The device stopped answering partway.
    NotAcknowledged,
    /// Another controller took the bus.
    LostBus,
    TimedOut,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::NoDevice => "nothing answered",
            Error::NotAcknowledged => "it stopped answering",
            Error::LostBus => "the bus was busy",
            Error::TimedOut => "the bus didn't respond",
        }
    }
}

fn read32(address: u64) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

fn write32(address: u64, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

fn milliseconds() -> u64 {
    interrupts::ticks() * 1000 / interrupts::TIMER_HZ
}

/// The I2C controllers among `devices`, switched on and set up. `note`
/// hears what happened to each.
pub fn find(devices: &[pci::Device], note: &mut dyn FnMut(String)) -> Vec<Controller> {
    let mut found = Vec::new();
    for device in devices.iter().filter(|d| d.vendor == 0x8086 && d.class == 0x0C && d.subclass == 0x80) {
        let name = format!("{:02x}:{:02x}.{}", device.bus, device.slot, device.function);
        match Controller::open(device, name.clone(), note) {
            Ok(controller) => {
                note(format!("I2C controller {name} ({:04x}): ready, {}-byte FIFOs", device.device, controller.tx_depth));
                found.push(controller);
            }
            Err(why) => note(format!("Serial controller {name} ({:04x}): not used, as {why}", device.device)),
        }
    }
    found
}


/// Places Genesis gave a controller's registers where they didn't show up
/// (so they aren't tried again on the next look).
static FAILED_PLACES: crate::sync::Mutex<Vec<u64>> = crate::sync::Mutex::new(Vec::new());

impl Controller {
    fn open(device: &pci::Device, name: String, note: &mut dyn FnMut(String)) -> Result<Controller, String> {
        let known = KNOWN.contains(&device.device);
        let raw = |d: &pci::Device| format!("BAR0 {:#010x} {:#010x}, power D{}", d.read(0x14), d.read(0x10), d.power_state().map_or(String::from("?"), |s| format!("{s}")));
        if known {
            let before = raw(device);
            device.power_on();
            device.enable_memory_and_dma();
            note(format!("Serial controller {name}: before switching on, {before}; after, {}", raw(device)));
        }
        // Where its registers are: where the firmware put them; or, if it
        // left them without an address (or that was one Genesis gave them
        // that didn't work), places to try giving them, as Windows and
        // Linux do.
        let given = device.bar(0).filter(|&bar| bar != 0 && !FAILED_PLACES.lock().contains(&bar));
        let places: Vec<(u64, bool)> = match given {
            Some(bar) => alloc::vec![(bar, false)],
            None if known => match device.bar_places(0, &pci::devices()) {
                Ok(places) => places.into_iter().filter(|p| !FAILED_PLACES.lock().contains(p)).take(4).map(|p| (p, true)).collect(),
                Err(why) => {
                    note(format!("Serial controller {name}: had no address for its registers, and couldn't be given one: {why}"));
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        if places.is_empty() {
            return Err(String::from("it has no registers (no address for them, even from the firmware)"));
        }
        if places.iter().any(|&(_, ours)| ours) {
            let list: Vec<String> = places.iter().map(|(place, _)| format!("{place:#x}")).collect();
            note(format!("Serial controller {name}: places to try for its registers, clear of every other device's: {}", list.join(", ")));
        }
        let mut why = String::new();
        for (bar, ours) in places {
            if ours {
                // Nothing else may answer there: checked with the
                // controller's own registers switched off.
                device.disable_memory();
                if pci::answers_at(bar) {
                    note(format!("Serial controller {name}: something else answers at {bar:#x}; not putting its registers there"));
                    FAILED_PLACES.lock().push(bar);
                    continue;
                }
                device.set_bar(0, bar);
                device.enable_memory_and_dma();
                note(format!("Serial controller {name}: had no address for its registers; gave it {bar:#x}"));
            }
            match Controller::bring_up(device, &name, bar, known, note) {
                Ok(controller) => return Ok(controller),
                Err(problem) => why = problem,
            }
            if !ours {
                break;
            }
            // Not there: forget the place, and try the next.
            FAILED_PLACES.lock().push(bar);
            device.disable_memory();
            device.set_bar(0, 0);
        }
        Err(why)
    }

    /// Wakes the controller at `bar` and checks it's there.
    fn bring_up(device: &pci::Device, name: &str, bar: u64, known: bool, note: &mut dyn FnMut(String)) -> Result<Controller, String> {
        let name = String::from(name);
        let registers = memory::map_device_memory(bar, 0x1000).ok_or("its registers couldn't be mapped")?;
        if known {
            // What Intel's registers say before anything is changed (for
            // the hardware report, should it not work).
            let private = |offset: u64| read32(registers + offset);
            note(format!(
                "Serial controller {name}: at {bar:#x}; clock {:#x}, resets {:#x}, clock gating {:#x}, idle {:#x}, kind {:#x}, controller {:#x}",
                private(CLOCK),
                private(RESETS),
                private(CLOCK_GATE),
                private(DEVICE_IDLE),
                private(CAPABILITIES),
                private(COMP_TYPE)
            ));
            // Out of its idle state (D0i3), if the firmware left it there.
            let idle = private(DEVICE_IDLE);
            if idle != u32::MAX && idle & (IDLE | IDLE_RESTORE) != 0 {
                write32(registers + DEVICE_IDLE, (idle & !IDLE) | IDLE_RESTORE);
                let until = milliseconds() + 20;
                while read32(registers + DEVICE_IDLE) & IDLE_BUSY != 0 && milliseconds() < until {
                    core::hint::spin_loop();
                }
                note(format!("Serial controller {name}: woke it from its idle state (now {:#x})", private(DEVICE_IDLE)));
            }
            // Intel's wrapper keeps the controller in reset until told; a
            // fresh reset also clears whatever the firmware left.
            write32(registers + RESETS, 0);
            scheduler::sleep(1);
            write32(registers + RESETS, 0b111);
            write32(registers + REMAP, bar as u32);
            write32(registers + REMAP + 4, (bar >> 32) as u32);
            scheduler::sleep(5);
            if read32(registers + COMP_TYPE) != DESIGNWARE {
                // Its clock may be gated off: force it on, and try again.
                write32(registers + CLOCK_GATE, CLOCK_FORCED_ON);
                scheduler::sleep(5);
                note(format!(
                    "Serial controller {name}: after the reset, resets {:#x} (0x7 if the registers listen), kind {:#x}; forced its clock on, now {:#x}",
                    private(RESETS),
                    private(COMP_TYPE),
                    private(CLOCK_GATE)
                ));
            }
            if read32(registers + COMP_TYPE) != DESIGNWARE && private(CLOCK) & 1 == 0 {
                // Its clock isn't running at all: start it, undivided.
                write32(registers + CLOCK, CLOCK_ON_UNDIVIDED);
                scheduler::sleep(5);
                note(format!("Serial controller {name}: its clock was off; turned it on (now {:#x}), kind now {:#x}", private(CLOCK), private(COMP_TYPE)));
            }
        }
        let kind = read32(registers + COMP_TYPE);
        if kind != DESIGNWARE {
            if known {
                // For the hardware report: where the other chipset devices'
                // registers are, its settings, and all of Intel's registers.
                let others: Vec<String> = pci::devices()
                    .iter()
                    .filter(|d| d.bus == 0 && (d.slot, d.function) != (device.slot, device.function))
                    .flat_map(|d| d.memory_bars().into_iter().map(move |a| format!("{:02x}.{} {a:#x}", d.slot, d.function)))
                    .collect();
                note(format!("Serial controller {name}: still nothing at {bar:#x}. Other devices' registers: {}", others.join(", ")));
                let dump = |range: core::ops::Range<u16>, read: &dyn Fn(u16) -> u32| range.step_by(4).map(|at| format!("{:08x}", read(at))).collect::<Vec<String>>().join(" ");
                note(format!("Serial controller {name}: its settings (0x00 on): {}", dump(0..0x40, &|at| device.read(at as u8))));
                note(format!("Serial controller {name}: its settings (0x80 on): {}", dump(0x80..0xB0, &|at| device.read(at as u8))));
                note(format!("Serial controller {name}: Intel's registers (0x200 on): {}", dump(0x200..0x300, &|at| read32(registers + at as u64))));
            }
            return Err(match kind {
                _ if !known => String::from("it isn't an I2C controller Genesis knows"),
                u32::MAX => format!("nothing answered at {bar:#x}"),
                _ => format!("it didn't come out of reset ({kind:#x})"),
            });
        }
        let parameters = read32(registers + COMP_PARAM_1);
        let mut controller = Controller {
            name,
            pci: *device,
            registers,
            tx_depth: (((parameters >> 16) & 0xFF) + 1).clamp(2, 256),
            rx_depth: (((parameters >> 8) & 0xFF) + 1).clamp(2, 256),
            target: None,
            fast: true,
        };
        controller.set_up()?;
        Ok(controller)
    }

    fn read(&self, register: u64) -> u32 {
        read32(self.registers + register)
    }

    fn write(&self, register: u64, value: u32) {
        write32(self.registers + register, value)
    }

    /// Turns the controller off, as changing most settings needs.
    fn disable(&mut self) -> Result<(), String> {
        self.write(ENABLE, 0);
        let until = milliseconds() + 50;
        while self.read(ENABLE_STATUS) & 1 != 0 {
            if milliseconds() > until {
                return Err(String::from("it wouldn't turn off"));
            }
            core::hint::spin_loop();
        }
        self.target = None;
        Ok(())
    }

    fn set_up(&mut self) -> Result<(), String> {
        self.disable()?;
        // The clock's high and low times. The controller's input clock is
        // 100 to 216 MHz depending on the chipset; these give 400 kHz at
        // 216 and slower, still well within the touchpad's needs, below.
        self.write(FS_SCL_HCNT, 190);
        self.write(FS_SCL_LCNT, 345);
        self.write(SS_SCL_HCNT, 920);
        self.write(SS_SCL_LCNT, 1240);
        // Hold data 300 ns after the clock falls (at 216 MHz; longer when
        // slower), where the controller can be told ("1.11a" and later).
        if self.read(COMP_VERSION) >= 0x3131_312A {
            self.write(SDA_HOLD, 65 | 1 << 16);
        }
        self.write(TX_TL, self.tx_depth / 2);
        self.write(RX_TL, 0);
        self.write(INTR_MASK, 0);
        self.write(CON, CON_SETTINGS | if self.fast { CON_FAST } else { CON_STANDARD });
        Ok(())
    }

    /// Starts the controller over (a fresh reset, for one whose bus got
    /// stuck), at fast or standard speed.
    pub fn restart(&mut self, fast: bool) -> Result<(), String> {
        if KNOWN.contains(&self.pci.device) {
            write32(self.registers + RESETS, 0);
            scheduler::sleep(1);
            write32(self.registers + RESETS, 0b111);
            scheduler::sleep(5);
        }
        self.fast = fast;
        self.set_up()
    }

    /// Talks to the device at `address`: sends `send`, then (restarting
    /// without letting go of the bus) reads `receive.len()` bytes.
    pub fn transfer(&mut self, address: u16, send: &[u8], receive: &mut [u8]) -> Result<(), Error> {
        if send.is_empty() && receive.is_empty() {
            return Ok(());
        }
        if self.target != Some(address) {
            self.disable().map_err(|_| Error::TimedOut)?;
            self.write(TAR, address as u32);
            self.write(ENABLE, 1);
            self.target = Some(address);
        }
        self.read(CLR_INTR);
        // Anything left from a transfer that was cut short.
        while self.read(RXFLR) > 0 {
            self.read(DATA_CMD);
        }
        let total = send.len() + receive.len();
        // About 50 µs a byte at the slowest clock; plenty more for a device
        // that holds the clock while it gets its answer ready.
        let deadline = milliseconds() + 50 + total as u64 / 10;
        let long = total > 16;
        let (mut issued, mut received) = (0, 0);
        while received < receive.len() || issued < total {
            let mut progress = false;
            // Commands, as long as there's room for them and for what the
            // reads will bring.
            while issued < total && self.read(TXFLR) < self.tx_depth {
                let reading = issued >= send.len();
                if reading && (issued - send.len() - received) as u32 >= self.rx_depth {
                    break;
                }
                let mut command = if reading { READ } else { send[issued] as u32 };
                if reading && issued == send.len() && !send.is_empty() {
                    command |= RESTART;
                }
                if issued + 1 == total {
                    command |= STOP;
                }
                self.write(DATA_CMD, command);
                issued += 1;
                progress = true;
            }
            while received < receive.len() && self.read(RXFLR) > 0 {
                receive[received] = self.read(DATA_CMD) as u8;
                received += 1;
                progress = true;
            }
            self.check_abort()?;
            if milliseconds() > deadline {
                return Err(Error::TimedOut);
            }
            if !progress {
                if long { scheduler::sleep(1) } else { core::hint::spin_loop() }
            }
        }
        // Wait for the stop, so the bus is free for the next transfer.
        let until = milliseconds() + 20;
        while self.read(RAW_INTR_STAT) & STOP_DETECTED == 0 && self.read(STATUS) & CONTROLLER_ACTIVE != 0 {
            self.check_abort()?;
            if milliseconds() > until {
                return Err(Error::TimedOut);
            }
            core::hint::spin_loop();
        }
        self.read(CLR_STOP_DET);
        self.check_abort()
    }

    fn check_abort(&mut self) -> Result<(), Error> {
        if self.read(RAW_INTR_STAT) & TX_ABORT == 0 {
            return Ok(());
        }
        let source = self.read(TX_ABRT_SOURCE);
        self.read(CLR_TX_ABRT);
        Err(match source {
            _ if source & 0b111 != 0 => Error::NoDevice,
            _ if source & (1 << 3) != 0 => Error::NotAcknowledged,
            _ if source & (1 << 12) != 0 => Error::LostBus,
            _ => Error::TimedOut,
        })
    }
}
