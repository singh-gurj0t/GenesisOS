//! The driver for Intel's own graphics (Gen12, Xe-LP: Tiger Lake to Raptor
//! Lake), the Victus's Alder Lake-P UHD Graphics among them. Its
//! hardware-free half is `gpu/` (genesis-gpu), tested against a simulated
//! GPU; this is the part that touches the chip: finding it on PCI, mapping
//! its registers and GGTT, memory it can reach, and the `gpu` command.
//!
//! It stays out of the way: at boot Genesis only reads the chip's PCI
//! configuration (for the hardware report). Its registers are read when
//! `gpu` is typed (which also asks the processor's power controller how long
//! memory takes to answer; `power` reads one: how long it slept), only `gpu blit`
//! and `gpu render` give its engines work, only `gpu flip` and `gpu screen
//! on` (see [`screen`]) change what the display shows: where in memory it
//! finds its picture, and nothing else about it; and only `gpu sleep on` has
//! it sleep between jobs. The NVIDIA card some laptops also have is never
//! touched.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Relaxed, SeqCst}};

use genesis_gpu::sim::Ram;
use genesis_gpu::writes::{self, Command};
use genesis_gpu::{Hardware, blit, engine, ggtt, ids, info, panel, regs, sleep, vbt};

use crate::gui::surface::Surface;
use crate::sync::Mutex;
use crate::{apic, console, cpu, interrupts, memory, pci, scheduler};

pub mod screen;

/// How much of BAR0 holds the registers used (the rest of its first half
/// is unused).
const REGISTERS: u64 = 2 << 20;
/// The GGTT's entries: the second half of BAR0.
const GGTT_ENTRIES: u64 = 8 << 20;

/// What `gpu`, `gpu blit`, `gpu render`, `gpu flip` and `gpu sleep on` (or
/// `off`) found last, for the hardware report.
static LAST: Mutex<[Vec<String>; 5]> = Mutex::new([const { Vec::new() }; 5]);
/// The pages the blitter was given, kept until restart.
static SETUP: Mutex<Option<blit::Setup>> = Mutex::new(None);
/// One user of the chip at a time.
static CHIP: Mutex<()> = Mutex::new(());
/// The desktop has the chip, to show its frames.
static SHOWING: AtomicBool = AtomicBool::new(false);

/// The GT's sleep between jobs, once it was turned on, and whether it was.
static SLEEP: Mutex<Option<sleep::Sleep>> = Mutex::new(None);
static SLEEPS: AtomicBool = AtomicBool::new(false);

/// For [`interrupted`]: where the registers are mapped, while the chip
/// interrupts (0 otherwise); that it did; and the thread waiting for that.
static INTERRUPTING: AtomicU64 = AtomicU64::new(0);
static CAME: AtomicBool = AtomicBool::new(false);
static WAITER: AtomicUsize = AtomicUsize::new(NOBODY);
const NOBODY: usize = usize::MAX;
/// How often it did, since it last began to.
static INTERRUPTED: AtomicU32 = AtomicU32::new(0);

/// For [`give_screen_back`]: the display's register for where its picture
/// is, mapped, while that isn't the firmware's (0 otherwise), and where the
/// firmware's is.
static SHOWN_AT: AtomicU64 = AtomicU64::new(0);
static FIRMWARE_AT: AtomicU32 = AtomicU32::new(0);
/// It has been, for good: no more flips.
static GIVEN_BACK: AtomicBool = AtomicBool::new(false);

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
    /// Its interrupts come by message.
    message: Option<Message>,
}

impl Chip {
    fn map(bar0: u64, command: Command) -> Option<Chip> {
        let registers = memory::map_device_memory(bar0, REGISTERS)?;
        memory::map_device_memory(bar0 + ggtt::ENTRIES_IN_BAR0, GGTT_ENTRIES)?;
        Some(Chip { registers, command, refused: Vec::new(), message: None })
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
        if offset == regs::PLANE_A_SURFACE && GIVEN_BACK.load(Relaxed) {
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

    fn sleeps(&self) -> bool {
        SLEEPS.load(Relaxed)
    }

    fn wait_interrupt(&mut self, micros: u64) -> bool {
        if self.message.is_none() {
            self.rest(micros);
            return false;
        }
        wait_interrupted(micros)
    }
}

/// The chip's interrupts sent to this core, until dropped.
struct Message {
    device: pci::Device,
    before: pci::Interrupting,
}

impl Message {
    /// Has `device`, whose registers are mapped at `registers`, interrupt by
    /// message. `None` if it can't.
    fn new(device: pci::Device, registers: u64) -> Option<Message> {
        let address = apic::message_address(apic::local_apic_id())?;
        CAME.store(false, Relaxed);
        INTERRUPTED.store(0, Relaxed);
        INTERRUPTING.store(registers, Relaxed);
        match device.interrupt_by_message(address, interrupts::GPU_VECTOR as u16) {
            Some(before) => Some(Message { device, before }),
            None => {
                INTERRUPTING.store(0, Relaxed);
                None
            }
        }
    }
}

impl Drop for Message {
    fn drop(&mut self) {
        self.device.interrupt_as_before(&self.before);
        INTERRUPTING.store(0, Relaxed);
    }
}

/// The chip interrupted (called with interrupts off): turns all its
/// interrupts off, as i915's handler does first, and wakes who waits for
/// one, who finds out what it was for and turns them on again.
pub fn interrupted() {
    let registers = INTERRUPTING.load(Relaxed);
    if registers != 0 {
        unsafe { ((registers + regs::INTERRUPTS as u64) as *mut u32).write_volatile(0) };
    }
    INTERRUPTED.fetch_add(1, Relaxed);
    // (In this order as the waiter sees it: it says that it waits, then
    // looks whether this came.)
    CAME.store(true, SeqCst);
    let waiter = WAITER.load(SeqCst);
    if waiter != NOBODY {
        scheduler::wake(waiter);
    }
}

/// Waits for [`interrupted`], for up to `micros` microseconds (and up to two
/// ticks more). Whether it came, now or since the last time.
fn wait_interrupted(micros: u64) -> bool {
    let until = interrupts::ticks() + (micros * interrupts::TIMER_HZ).div_ceil(1_000_000) + 1;
    WAITER.store(scheduler::current(), SeqCst);
    let came = loop {
        if CAME.swap(false, SeqCst) {
            break true;
        }
        if interrupts::ticks() >= until {
            break false;
        }
        scheduler::block_for(Some(until));
    };
    WAITER.store(NOBODY, Relaxed);
    came
}

/// Has the display show the firmware's screen again at once, if the GPU had
/// it show another picture, and go on showing it: for a crash, and before
/// the power goes. Takes no locks.
pub fn give_screen_back() {
    GIVEN_BACK.store(true, Relaxed);
    let register = SHOWN_AT.load(Relaxed);
    if register != 0 {
        unsafe { (register as *mut u32).write_volatile(FIRMWARE_AT.load(Relaxed)) };
    }
}

/// The computer's memory, as the simulated chip and the driver reach it.
pub struct Memory;

impl Ram for Memory {
    fn gpu_read(&mut self, address: u64, _: bool) -> u32 {
        self.read(address)
    }
    fn gpu_write(&mut self, address: u64, value: u32, _: bool) {
        self.write(address, value);
    }
    fn read(&mut self, address: u64) -> u32 {
        unsafe { (memory::phys_to_virt(address) as *const u32).read_volatile() }
    }
    fn write(&mut self, address: u64, value: u32) {
        unsafe { (memory::phys_to_virt(address) as *mut u32).write_volatile(value) }
    }
    // (The simulated chip is the processor, so nothing is out of its sight.)
    fn flush(&mut self, _: u64, _: usize) {}
    fn allocate(&mut self, pages: usize) -> Option<u64> {
        memory::allocate_contiguous(pages as u64)
    }
    fn free(&mut self, address: u64, pages: usize) {
        memory::free_contiguous(address, pages as u64);
    }
    fn micros(&mut self) -> u64 {
        cpu::cycles() / cpu::cycle_counter_mhz()
    }
    fn rest(&mut self, micros: u64) {
        match micros / 1000 {
            0 => {
                let until = self.micros() + micros;
                while self.micros() < until {
                    core::hint::spin_loop();
                }
            }
            millis => scheduler::sleep(millis),
        }
    }
    // (So that the handler runs, if not for the simulated chip: that notes
    // what it sent.)
    fn interrupt(&mut self) {
        apic::interrupt_core(apic::local_apic_id(), interrupts::GPU_VECTOR);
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
    lines.extend(screen::ended());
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

/// Why the chip can't be had now, if it can't.
fn busy() -> Option<String> {
    SHOWING.load(Relaxed).then(|| String::from("The GPU shows the desktop now, and does nothing else: 'gpu screen' says how that goes, 'gpu screen off' ends it."))
}

/// Where the firmware set the screen up.
fn firmware_screen() -> Option<info::Screen> {
    let (address, width, height, stride) = console::screen_memory()?;
    Some(info::Screen { address, width: width as u32, height: height as u32, pitch: stride as u32 * 4 })
}

/// So many bytes the firmware left in memory, for [`vbt`].
fn firmware_memory(address: u64, bytes: usize) -> Option<Vec<u8>> {
    let virt = memory::map_device_memory(address, bytes as u64)?;
    Some((0..bytes as u64).map(|n| unsafe { ((virt + n) as *const u8).read_volatile() }).collect())
}

/// `gpu`: stage 1. Reads what the chip is, waking it meanwhile, and what the
/// display allows.
pub fn probe() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    if let Some(busy) = busy() {
        return vec![busy];
    }
    let facts = pci_facts(&device);
    let mut lines = info::identity(&facts, &platform);
    let Some(mut hw) = open(&facts, Command::Read, &mut lines) else { return lines };
    let mut found = info::read(&mut hw, &facts, &platform, firmware_screen());
    let vbt = vbt::find(device.read(regs::PCI_ASLS), firmware_memory);
    found.extend(panel::report(&mut hw, &platform, &vbt));
    found.extend(hw.refusals());
    LAST.lock()[0] = found.clone();
    lines.extend(found);
    lines
}

/// `gpu sleep on` and `gpu sleep off`: has the GT sleep between jobs (RC6),
/// and has it as the firmware left it again.
pub fn set_sleep(on: bool) -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    if let Some(busy) = busy() {
        return vec![busy];
    }
    let mut sleeps = SLEEP.lock();
    if on == sleeps.is_some() {
        return vec![String::from(if on { "It sleeps between jobs already ('gpu sleep' says how much)." } else { "It's as the firmware left it already." })];
    }
    let facts = pci_facts(&device);
    let mut lines = vec![format!("{}'s graphics: {}.", platform.name, if on { "having it sleep between jobs (RC6)" } else { "putting its sleep back as the firmware left it" })];
    let Some(mut hw) = open(&facts, Command::Sleep, &mut lines) else { return lines };
    *sleeps = match sleeps.take() {
        None => sleep::turn_on(&mut hw, &platform, &mut lines),
        Some(sleep) => sleep.turn_off(&mut hw, &mut lines),
    };
    SLEEPS.store(sleeps.is_some(), Relaxed);
    lines.extend(hw.refusals());
    lines.push(String::from(match (on, sleeps.is_some()) {
        (true, true) => "It sleeps between jobs from now on, till 'gpu sleep off' or a restart.",
        (true, false) => "It isn't on: the lines above say why.",
        (false, false) => "It's as the firmware left it.",
        (false, true) => "It couldn't be put back: the lines above say why.",
    }));
    LAST.lock()[4] = lines.clone();
    lines
}

/// `gpu sleep`: how much of the last second it slept. (The counter always
/// answers, so whoever else uses the chip doesn't matter.)
pub fn say_sleep() -> Vec<String> {
    if let Err(why) = chip() {
        return vec![why];
    }
    let before = slept();
    scheduler::sleep(1000);
    vec![before.and_then(|before| slept_since(&before)).unwrap_or_else(|| String::from("Its registers are switched off: not touching it."))]
}

/// The GT's counter of its sleep at one moment.
pub struct Slept {
    count: u32,
    micros: u64,
}

/// That now, for `power`. `None` without a chip the driver knows, or if it
/// doesn't answer. Wakes nothing and writes nothing.
pub fn slept() -> Option<Slept> {
    let (device, _) = chip().ok()?;
    let mut hw = open(&pci_facts(&device), Command::Read, &mut Vec::new())?;
    let count = sleep::count(&mut hw);
    (count != u32::MAX).then(|| Slept { count, micros: hw.micros() })
}

/// How much of the time since `before` it slept, in words.
pub fn slept_since(before: &Slept) -> Option<String> {
    let now = slept()?;
    Some(sleep::line(SLEEPS.load(Relaxed), sleep::slept(before.count, now.count), now.micros.saturating_sub(before.micros)))
}

/// `gpu blit`: stage 2. Runs a test on the blitter.
pub fn blit() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    if let Some(busy) = busy() {
        return vec![busy];
    }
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
    if let Some(busy) = busy() {
        return vec![busy];
    }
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

/// `gpu flip`: stage 3 for a second or two. The desktop's picture, with a white
/// line going down it, copied by the blitter and shown by page flips; then
/// the firmware's screen again.
pub fn flip() -> Vec<String> {
    let (device, platform) = match chip() {
        Ok(found) => found,
        Err(why) => return vec![why],
    };
    let _only = CHIP.lock();
    if let Some(busy) = busy() {
        return vec![busy];
    }
    let facts = pci_facts(&device);
    let mut lines = vec![format!("{}'s graphics: showing pictures by its blitter and page flips.", platform.name)];
    let Some(mut hw) = open(&facts, Command::Screen, &mut lines) else { return lines };
    let Some(screen) = firmware_screen() else { return lines };
    let_it_reach_memory(&device, &facts, &mut lines);
    let pages = (screen.pitch as u64 * screen.height as u64).div_ceil(4096);
    let Some(picture) = memory::allocate_contiguous(pages) else {
        lines.push(format!("No {} KiB of memory in a row for a picture", pages * 4));
        return lines;
    };
    let mut copy = unsafe { Surface::from_raw(memory::phys_to_virt(picture) as *mut u32, screen.width as usize, screen.height as usize, screen.pitch as usize / 4) };
    copy.blit(&console::screen_surface(), 0, 0);
    hw.message = Message::new(device, hw.registers);
    can_give_back(&mut hw);
    let by_message = hw.message.is_some();
    let good = genesis_gpu::screen::try_out(&mut hw, room(&facts), &facts, &screen, picture, by_message, &mut lines);
    SHOWN_AT.store(0, Relaxed);
    lines.extend(hw.refusals());
    lines.push(format!("The processor was interrupted {} times", INTERRUPTED.load(Relaxed)));
    if good {
        memory::free_contiguous(picture, pages);
    }
    lines.push(String::from(if good { "Page flips work." } else { "The test failed: the lines above say how far it got." }));
    LAST.lock()[3] = lines.clone();
    lines
}

/// From here on [`give_screen_back`] goes back to what the display shows
/// now, the firmware's screen. (The register is one that's always on.)
fn can_give_back(hw: &mut Chip) {
    FIRMWARE_AT.store(hw.read(regs::PLANE_A_SURFACE), Relaxed);
    SHOWN_AT.store(hw.registers + regs::PLANE_A_SURFACE as u64, Relaxed);
}
