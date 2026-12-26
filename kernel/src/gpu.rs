//! The driver for Intel's own graphics (Gen12, Xe-LP: Tiger Lake to Raptor
//! Lake), the Victus's Alder Lake-P UHD Graphics among them. Its
//! hardware-free half is `gpu/` (genesis-gpu), tested against a simulated
//! GPU; this is the part that touches the chip: finding it on PCI, mapping
//! its registers and GGTT, memory it can reach, and the `gpu` command.
//!
//! It stays out of the way: at boot Genesis only reads the chip's PCI
//! configuration (for the hardware report). Its registers are read when
//! `gpu` is typed, and only `gpu blit` and `gpu render` give its engines
//! work. The NVIDIA card some laptops also have is never touched.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;

use genesis_gpu::writes::{self, Command};
use genesis_gpu::{Hardware, blit, engine, ggtt, ids, info, regs};

use crate::sync::Mutex;
use crate::{console, cpu, memory, pci, scheduler};

/// How much of BAR0 holds the registers used (the rest of its first half
/// is unused).
const REGISTERS: u64 = 2 << 20;
/// The GGTT's entries: the second half of BAR0.
const GGTT_ENTRIES: u64 = 8 << 20;

/// What `gpu`, `gpu blit` and `gpu render` found last, for the hardware
/// report.
static LAST: Mutex<[Vec<String>; 3]> = Mutex::new([const { Vec::new() }; 3]);
/// The pages the blitter was given, kept until restart.
static SETUP: Mutex<Option<blit::Setup>> = Mutex::new(None);
/// One user of the chip at a time.
static CHIP: Mutex<()> = Mutex::new(());

/// The integrated graphics, if it's Intel's (it's on the first bus).
fn find() -> Option<pci::Device> {
    pci::devices().into_iter().find(|d| d.vendor == 0x8086 && d.class == 0x03 && d.bus == 0)
}

fn pci_facts(device: &pci::Device) -> info::Pci {
    let bdsm = (device.read(regs::PCI_BDSM_HIGH) as u64) << 32 | (device.read(regs::PCI_BDSM_LOW) & regs::BDSM_MASK) as u64;
    info::Pci {
        device: device.device,
        revision: device.read(0x08) as u8,
        command: device.read(0x04) as u16,
        bar0: device.bar(0).unwrap_or(0),
        bar2: device.bar(2).unwrap_or(0),
        gmch_control: device.read(regs::PCI_GMCH_CONTROL) as u16,
        bdsm,
    }
}

/// The chip's registers and GGTT, mapped uncached, and the memory it
/// reaches.
struct Chip {
    registers: u64,
    /// What it's for, which says what may be written.
    command: Command,
    /// The registers that weren't written, as they aren't that command's.
    refused: Vec<u32>,
}

impl Chip {
    fn map(bar0: u64, command: Command) -> Option<Chip> {
        let registers = memory::map_device_memory(bar0, REGISTERS)?;
        memory::map_device_memory(bar0 + ggtt::ENTRIES_IN_BAR0, GGTT_ENTRIES)?;
        Some(Chip { registers, command, refused: Vec::new() })
    }

    /// A line for each register that wasn't written: a mistake of this
    /// driver's, caught.
    fn refusals(&self) -> Vec<String> {
        let line = |register: &u32| format!("Genesis's own mistake: register {register:#x} isn't one this command writes, so it wasn't written");
        self.refused.iter().map(line).collect()
    }
}

impl Hardware for Chip {
    fn read(&mut self, offset: u32) -> u32 {
        debug_assert!((offset as u64) < REGISTERS);
        unsafe { ((self.registers + offset as u64) as *const u32).read_volatile() }
    }

    fn write(&mut self, offset: u32, value: u32) {
        if !writes::allowed(self.command, offset) {
            if !self.refused.contains(&offset) {
                self.refused.push(offset);
            }
            return;
        }
        unsafe { ((self.registers + offset as u64) as *mut u32).write_volatile(value) }
    }

    fn read_ggtt(&mut self, index: u32) -> u64 {
        let at = ggtt::ENTRIES_IN_BAR0 + index as u64 * 8;
        assert!(at < ggtt::ENTRIES_IN_BAR0 + GGTT_ENTRIES);
        unsafe { ((self.registers + at) as *const u64).read_volatile() }
    }

    fn write_ggtt(&mut self, index: u32, entry: u64) {
        let at = ggtt::ENTRIES_IN_BAR0 + index as u64 * 8;
        assert!(at < ggtt::ENTRIES_IN_BAR0 + GGTT_ENTRIES);
        unsafe { ((self.registers + at) as *mut u64).write_volatile(entry) }
    }

    fn micros(&mut self) -> u64 {
        cpu::cycles() / cpu::cycle_counter_mhz()
    }

    fn allocate(&mut self, pages: usize) -> Option<u64> {
        memory::allocate_contiguous(pages as u64)
    }

    fn free(&mut self, address: u64, pages: usize) {
        memory::free_contiguous(address, pages as u64);
    }

    fn read_memory(&mut self, address: u64) -> u32 {
        unsafe { (memory::phys_to_virt(address) as *const u32).read_volatile() }
    }

    fn write_memory(&mut self, address: u64, value: u32) {
        unsafe { (memory::phys_to_virt(address) as *mut u32).write_volatile(value) }
    }

    fn flush(&mut self, address: u64, bytes: usize) {
        let start = memory::phys_to_virt(address) & !63;
        let end = memory::phys_to_virt(address) + bytes as u64;
        for line in (start..end).step_by(64) {
            unsafe { asm!("clflush [{}]", in(reg) line, options(nostack, preserves_flags)) };
        }
        unsafe { asm!("mfence", options(nostack, preserves_flags)) };
    }

    fn rest(&mut self, micros: u64) {
        match micros / 1000 {
            0 => self.delay(micros),
            millis => scheduler::sleep(millis),
        }
    }
}

/// The chip and what its PCI ID says, or why there's nothing to do.
fn chip() -> Result<(pci::Device, ids::Platform), String> {
    let Some(device) = find() else {
        let others: Vec<String> = pci::devices().iter().filter(|d| d.class == 0x03).map(|d| format!("{:04x}:{:04x}", d.vendor, d.device)).collect();
        return Err(match others.is_empty() {
            true => String::from("No Intel graphics here, and no other display controller."),
            false => format!("No Intel graphics here (the display controller is {}). The GPU driver is for Intel's.", others.join(", ")),
        });
    };
    match ids::lookup(device.device) {
        Some(platform) => Ok((device, platform)),
        None => Err(format!(
            "Intel graphics 8086:{:04x}, which the GPU driver doesn't know yet (it knows Gen12, Xe-LP: Tiger Lake to Raptor Lake).",
            device.device
        )),
    }
}

/// What the hardware report says: the PCI configuration (all that's read
/// at boot), and what `gpu` and `gpu blit` found if they ran.
pub fn describe() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let mut lines = info::identity(&pci_facts(&device), &platform);
    let last = LAST.lock();
    if last[0].is_empty() {
        lines.push(String::from("Its registers haven't been read: type 'gpu' (and 'report' to save this again)."));
    }
    lines.extend(last.iter().flatten().cloned());
    lines
}

/// The chip's registers, mapped, after checking the firmware left them
/// switched on.
fn open(facts: &info::Pci, command: Command, lines: &mut Vec<String>) -> Option<Chip> {
    if !facts.decodes_memory() || facts.bar0 == 0 {
        lines.push(String::from("Its registers are switched off (memory decoding is off, or BAR0 has no address): not touching it."));
        return None;
    }
    let chip = Chip::map(facts.bar0, command);
    if chip.is_none() {
        lines.push(String::from("Couldn't map its registers."));
    }
    chip
}

/// `gpu`: stage 1. Reads what the chip is, waking it meanwhile.
pub fn probe() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    let facts = pci_facts(&device);
    let mut lines = info::identity(&facts, &platform);
    let Some(mut hw) = open(&facts, Command::Read, &mut lines) else { return lines };
    let screen = console::screen_memory().map(|(address, width, height, stride)| info::Screen {
        address,
        width: width as u32,
        height: height as u32,
        pitch: stride as u32 * 4,
    });
    let mut found = info::read(&mut hw, &facts, &platform, screen);
    found.extend(hw.refusals());
    LAST.lock()[0] = found.clone();
    lines.extend(found);
    lines
}

/// `gpu blit`: stage 2. Runs a test on the blitter.
pub fn blit() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    let facts = pci_facts(&device);
    let mut lines = vec![format!("{}'s graphics: trying its blitter with a 64 x 64 test picture.", platform.name)];
    let Some(mut hw) = open(&facts, Command::Blit, &mut lines) else { return lines };
    let_it_reach_memory(&device, &facts, &mut lines);
    let mut setup = SETUP.lock();
    let outcome = blit::run(&mut hw, room(&facts), *setup);
    *setup = outcome.setup;
    lines.extend(outcome.lines);
    lines.extend(hw.refusals());
    lines.push(String::from(if outcome.drew { "The blitter works." } else { "The blitter test failed: the lines above say how far it got." }));
    LAST.lock()[1] = lines.clone();
    lines
}

/// The GPU reads and writes memory itself, so it needs this, as i915 sets
/// it.
fn let_it_reach_memory(device: &pci::Device, facts: &info::Pci, lines: &mut Vec<String>) {
    if !facts.bus_master() {
        device.enable_memory_and_dma();
        lines.push(String::from("Turned its bus mastering on (the firmware had left it off)."));
    }
}

/// Where in the GGTT the driver's own pages may go: above the aperture
/// (256 MiB on most) and stolen memory.
fn room(facts: &info::Pci) -> ggtt::Room {
    let size = ggtt::size(facts.gmch_control);
    let from = (512u64 << 20).min(size / 2).max(ggtt::stolen_size(facts.gmch_control));
    ggtt::Room { from, size }
}

/// `gpu render`: the render engine and the blitter, set up as they'd run
/// programs' work, each with a small batch, one that never ends (which it
/// has to be reset out of), and the small one again.
pub fn render() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    let facts = pci_facts(&device);
    let mut lines = vec![format!("{}'s graphics: trying its render engine and its blitter.", platform.name)];
    let Some(mut hw) = open(&facts, Command::Engines, &mut lines) else { return lines };
    let_it_reach_memory(&device, &facts, &mut lines);
    let good = engine::try_out(&mut hw, room(&facts), &mut lines);
    lines.extend(hw.refusals());
    lines.push(String::from(if good { "Both engines work, and come back from work that never ends." } else { "The test failed: the lines above say how far it got." }));
    LAST.lock()[2] = lines.clone();
    lines
}
