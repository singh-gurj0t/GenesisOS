//! Starting an Intel AX210-family Wi-Fi card (the AX211 built into Alder
//! Lake and Raptor Lake laptops) with its firmware, as far as the firmware
//! saying it's running and taking its radio settings; then stopping it
//! again, as there's no more driver to talk to it with yet.
//!
//! Only the `wifi start` command does this, never the boot: QEMU has no
//! such card to try it on, and the card reads and writes the computer's
//! memory by itself (DMA), so it's tried by hand, with every step written
//! down for the hardware report. It only ever reaches memory set aside for
//! it here, which stays set aside, and when it's stopped its access to
//! memory is switched off.
//!
//! The steps are those of Linux's iwlwifi (`iwl_trans_pcie_gen2_start_fw`
//! and what it calls); `genesis_wifi::boot` has the memory layouts. There
//! are no interrupts: this reads the card's registers, and the memory it
//! writes to, until things happen. Its interrupt line is switched off.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering::SeqCst, fence};

use genesis_wifi::boot::{self, Layout};
use genesis_wifi::firmware::{FRAGMENTED_PNVM, Firmware, Image, Part};
use genesis_wifi::pnvm;
use spin::Mutex;

use crate::memory::{self, PAGE_SIZE};
use crate::{interrupts, pci, scheduler};

// Registers (offsets in the card's first memory area).
const HW_IF_CONFIG: u64 = 0x000;
/// The same register: one of its bits starts the boot from the context info.
const CTXT_INFO_BOOT_CTRL: u64 = 0x000;
const INT_COALESCING: u64 = 0x004;
const INT: u64 = 0x008;
const INT_MASK: u64 = 0x00C;
const FH_INT_STATUS: u64 = 0x010;
const RESET: u64 = 0x020;
const GP_CNTRL: u64 = 0x024;
const HW_REV: u64 = 0x028;
const GIO: u64 = 0x03C;
const GP1_CLR: u64 = 0x05C;
const MBOX_SET: u64 = 0x088;
const HW_RF_ID: u64 = 0x09C;
const SHADOW_CTRL: u64 = 0x0A8;
const LTR_LAST_MSG: u64 = 0x0DC;
const GIO_CHICKEN: u64 = 0x100;
const CTXT_INFO_ADDR: u64 = 0x118;
const IML_DATA_ADDR: u64 = 0x120;
const IML_SIZE: u64 = 0x128;
const HPET_MEM: u64 = 0x240;
const LINK_PWR_MGMT: u64 = 0x250;
const PRPH_WADDR: u64 = 0x444;
const PRPH_RADDR: u64 = 0x448;
const PRPH_WDAT: u64 = 0x44C;
const PRPH_RDAT: u64 = 0x450;
/// How far the free receive ring is filled (queue 0).
const RX_FREE_INDEX: u64 = 0x1C80;
const MSIX_HW_INT_CAUSES: u64 = 0x2808;
const REGISTERS_SIZE: u64 = 0x4000;

// PCI command register bits.
const MEMORY_SPACE: u32 = 1 << 1;
const BUS_MASTER: u32 = 1 << 2;
const INTX_DISABLE: u32 = 1 << 10;

// Their bits.
const NIC_READY: u32 = 1 << 22;
const PREPARE: u32 = 1 << 27;
const HAP_WAKE_L1A: u32 = 1 << 19;
const AUTO_FUNC_BOOT_ENA: u32 = 1 << 1;
const OS_ALIVE: u32 = 1 << 5;
const SW_RESET: u32 = 1 << 7;
const MASTER_DISABLED: u32 = 1 << 8;
const STOP_MASTER: u32 = 1 << 9;
const LINK_PWR_MGMT_DISABLED: u32 = 1 << 31;
const MAC_CLOCK_READY: u32 = 1 << 0;
const INIT_DONE: u32 = 1 << 2;
const MAC_ACCESS_REQ: u32 = 1 << 3;
const GOING_TO_SLEEP: u32 = 1 << 4;
/// Set when the radio switch (or airplane mode) lets the radio on.
const RADIO_ALLOWED: u32 = 1 << 27;
const L0S_DISABLED: u32 = 1 << 1;
const L1A_NO_L0S_RX: u32 = 1 << 23;
const HPET_VALUE: u32 = 0xFFFF_0000;
const SW_BIT_RFKILL: u32 = 1 << 1;
const CMD_BLOCKED: u32 = 1 << 2;
const INT_ALIVE: u32 = 1 << 0;
const INT_SW_ERR: u32 = 1 << 25;
const INT_HW_ERR: u32 = 1 << 29;
const INT_FH_RX: u32 = 1 << 31;
const CAUSE_IML: u32 = 1 << 1;
const SHADOW_ALL: u32 = 0x800F_FFFF;
const COALESCING_DEFAULT: u8 = 0x40;

// Registers inside the card, reached through the PRPH window. The UMAC's
// are 0x300000 on, on these cards.
const UMAC: u32 = 0x30_0000;
const UREG_CHICK: u32 = UMAC + 0xA0_5C00;
const MSI_ENABLE: u32 = 1 << 24;
const UREG_DOORBELL: u32 = UMAC + 0xA0_5C04;
const DOORBELL_PNVM: u32 = 1 << 20;
const UREG_UCODE_LOAD_STATUS: u32 = UMAC + 0xA0_5C40;
const UREG_CPU_INIT_RUN: u32 = UMAC + 0xA0_5C44;
const RFH_GEN_STATUS: u32 = UMAC + 0xA0_7824;
const RFH_RXF_DMA_CFG: u32 = UMAC + 0xA0_7880;
const RXF_DMA_IDLE: u32 = 1 << 31;

/// The "So" MAC (the AX211's): the only one this is written for so far.
const SO: u32 = 0x37;
/// Receive ring slots (as Linux has for these cards), pages handed out at
/// a time, and command ring slots.
const RX_ENTRIES: usize = 4096;
const RX_PAGES: usize = 64;
const COMMAND_ENTRIES: usize = 128;

/// Waits up to `ms` milliseconds for `done`. Returns how long it took.
fn wait(ms: u64, mut done: impl FnMut() -> bool) -> Option<u64> {
    let start = interrupts::ticks();
    let until = start + ms * interrupts::TIMER_HZ / 1000 + 1;
    loop {
        if done() {
            return Some((interrupts::ticks() - start) * 1000 / interrupts::TIMER_HZ);
        }
        if interrupts::ticks() >= until {
            return None;
        }
        if ms > 50 {
            scheduler::sleep(1);
        } else {
            core::hint::spin_loop();
        }
    }
}

struct Card {
    base: u64,
}

impl Card {
    fn read(&self, offset: u64) -> u32 {
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    fn write(&self, offset: u64, value: u32) {
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) }
    }

    fn write8(&self, offset: u64, value: u8) {
        unsafe { ((self.base + offset) as *mut u8).write_volatile(value) }
    }

    fn write64(&self, offset: u64, value: u64) {
        self.write(offset, value as u32);
        self.write(offset + 4, (value >> 32) as u32);
    }

    fn set(&self, offset: u64, bits: u32) {
        self.write(offset, self.read(offset) | bits);
    }

    fn clear(&self, offset: u64, bits: u32) {
        self.write(offset, self.read(offset) & !bits);
    }

    fn poll(&self, offset: u64, mask: u32, want: u32, ms: u64) -> Option<u64> {
        wait(ms, || self.read(offset) & mask == want)
    }

    /// Runs `f` with the card held awake, which reaching its inside needs.
    fn awake<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        self.set(GP_CNTRL, MAC_ACCESS_REQ);
        let woke = self.poll(GP_CNTRL, MAC_CLOCK_READY | GOING_TO_SLEEP, MAC_CLOCK_READY, 15).is_some();
        let result = woke.then(f);
        self.clear(GP_CNTRL, MAC_ACCESS_REQ);
        result
    }

    fn write_prph(&self, address: u32, value: u32) -> bool {
        self.awake(|| {
            self.write(PRPH_WADDR, (address & 0xFF_FFFF) | 3 << 24);
            self.write(PRPH_WDAT, value);
        })
        .is_some()
    }

    fn read_prph(&self, address: u32) -> Option<u32> {
        self.awake(|| {
            self.write(PRPH_RADDR, (address & 0xFF_FFFF) | 3 << 24);
            self.read(PRPH_RDAT)
        })
    }

    /// Asks for the card (rather than Intel's management engine) to own
    /// it, the way Linux does. Returns how long it took.
    fn take_ownership(&self) -> Option<u64> {
        let ready = || {
            self.set(HW_IF_CONFIG, NIC_READY);
            let got = self.poll(HW_IF_CONFIG, NIC_READY, NIC_READY, 1);
            if got.is_some() {
                self.set(MBOX_SET, OS_ALIVE);
            }
            got
        };
        if let Some(ms) = ready() {
            return Some(ms);
        }
        self.set(LINK_PWR_MGMT, LINK_PWR_MGMT_DISABLED);
        scheduler::sleep(2);
        let start = interrupts::ticks();
        for _ in 0..10 {
            self.set(HW_IF_CONFIG, PREPARE);
            for _ in 0..150 {
                if ready().is_some() {
                    return Some((interrupts::ticks() - start) * 1000 / interrupts::TIMER_HZ);
                }
                scheduler::sleep(1);
            }
            scheduler::sleep(25);
        }
        None
    }

    fn reset(&self) {
        self.set(RESET, SW_RESET);
        scheduler::sleep(6);
    }

    /// Interrupts off, and any it raised forgotten.
    fn quiet(&self) {
        self.write(INT_MASK, 0);
        self.write(INT, u32::MAX);
        self.write(FH_INT_STATUS, u32::MAX);
    }
}

/// A block of memory the card reads or writes, in a row.
struct Block {
    address: u64,
    pages: u64,
}

impl Block {
    fn new(bytes: usize) -> Option<Block> {
        let pages = (bytes as u64).div_ceil(PAGE_SIZE).max(1);
        Some(Block { address: memory::allocate_contiguous(pages)?, pages })
    }

    fn holding(data: &[u8]) -> Option<Block> {
        let block = Block::new(data.len())?;
        block.fill(data);
        Some(block)
    }

    fn free(self) {
        memory::free_contiguous(self.address, self.pages);
    }

    fn bytes(&self) -> &'static mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(memory::phys_to_virt(self.address) as *mut u8, (self.pages * PAGE_SIZE) as usize) }
    }

    fn fill(&self, data: &[u8]) {
        let bytes = self.bytes();
        bytes[..data.len()].copy_from_slice(data);
        bytes[data.len()..].fill(0);
    }

    /// What the card wrote at `offset`, read as it is now.
    fn snapshot(&self, offset: usize, length: usize) -> Vec<u8> {
        let start = memory::phys_to_virt(self.address) as usize + offset;
        (0..length).map(|i| unsafe { ((start + i) as *const u8).read_volatile() }).collect()
    }
}

/// Everything set aside for the card. It's kept (and used again by the next
/// `wifi start`), never given back: the card may have been in the middle of
/// using it.
struct Memory {
    context: Block,
    scratch: Block,
    info: Block,
    rx_free: Block,
    rx_used: Block,
    rx_status: Block,
    rx_pages: Vec<Block>,
    commands: Block,
    iml: Block,
    /// The firmware's sections: LMAC, UMAC, paged.
    sections: [Vec<Block>; 3],
    /// Radio settings, and anything else given to it once alive.
    extra: Vec<Block>,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

fn set_aside(firmware: &Firmware, iml: &[u8]) -> Option<Memory> {
    let mut sections: [Vec<Block>; 3] = Default::default();
    for (i, part) in [Part::Lmac, Part::Umac, Part::Paging].into_iter().enumerate() {
        for section in firmware.sections.iter().filter(|s| s.image == Image::Runtime && s.part == part) {
            sections[i].push(Block::new(section.data.len())?);
        }
    }
    Some(Memory {
        context: Block::new(boot::CONTEXT_INFO_SIZE)?,
        scratch: Block::new(boot::SCRATCH_SIZE)?,
        info: Block::new(PAGE_SIZE as usize)?,
        rx_free: Block::new(RX_ENTRIES * boot::FREE_DESCRIPTOR_SIZE)?,
        rx_used: Block::new(RX_ENTRIES * boot::USED_DESCRIPTOR_SIZE)?,
        rx_status: Block::new(PAGE_SIZE as usize)?,
        rx_pages: (0..RX_PAGES).map(|_| Block::new(PAGE_SIZE as usize)).collect::<Option<_>>()?,
        commands: Block::new(COMMAND_ENTRIES * boot::COMMAND_DESCRIPTOR_SIZE)?,
        iml: Block::new(iml.len())?,
        sections,
        extra: Vec::new(),
    })
}

/// Puts the firmware and everything the card starts from in `memory`.
fn lay_out(memory: &Memory, firmware: &Firmware, iml: &[u8], hw_rev: u32) -> Result<(), &'static str> {
    let mut addresses: [Vec<u64>; 3] = Default::default();
    for (i, part) in [Part::Lmac, Part::Umac, Part::Paging].into_iter().enumerate() {
        let data: Vec<&[u8]> = firmware.sections.iter().filter(|s| s.image == Image::Runtime && s.part == part).map(|s| s.data).collect();
        if data.len() != memory.sections[i].len() || data.iter().zip(&memory.sections[i]).any(|(d, b)| d.len() as u64 > b.pages * PAGE_SIZE) {
            return Err("this firmware isn't the one the memory was set aside for (restart Genesis to try another)");
        }
        for (data, block) in data.iter().zip(&memory.sections[i]) {
            block.fill(data);
            addresses[i].push(block.address);
        }
    }
    if iml.len() as u64 > memory.iml.pages * PAGE_SIZE {
        return Err("this firmware's loader isn't the one the memory was set aside for (restart Genesis to try another)");
    }
    memory.iml.fill(iml);
    for block in [&memory.info, &memory.rx_free, &memory.rx_used, &memory.rx_status, &memory.commands] {
        block.fill(&[]);
    }
    let layout = Layout {
        hw_rev,
        scratch: memory.scratch.address,
        info: memory.info.address,
        rx_free: memory.rx_free.address,
        rx_used: memory.rx_used.address,
        rx_status: memory.rx_status.address,
        rx_entries: RX_ENTRIES,
        commands: memory.commands.address,
        command_entries: COMMAND_ENTRIES,
    };
    memory.scratch.fill(&boot::scratch(&layout, &addresses[0], &addresses[1], &addresses[2])?);
    memory.context.fill(&boot::context_info(&layout));
    Ok(())
}

/// For `memtest`: sets memory aside for `firmware` and lays it out as for
/// starting a card (touching no card), checks where everything went, and
/// gives the memory back.
pub fn check_layout(firmware: &Firmware) -> bool {
    let Some(iml) = firmware.iml else { return false };
    let Some(memory) = set_aside(firmware, iml) else { return false };
    let laid_out = lay_out(&memory, firmware, iml, 0x370).is_ok();
    let at = |bytes: &[u8], offset: usize| u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
    let scratch = memory.scratch.bytes();
    let context = memory.context.bytes();
    let first = |part: Part| firmware.sections.iter().find(|s| s.image == Image::Runtime && s.part == part).map(|s| s.data);
    let copied = [Part::Lmac, Part::Umac, Part::Paging]
        .iter()
        .zip(&memory.sections)
        .all(|(&part, blocks)| first(part).is_some_and(|data| blocks.first().is_some_and(|block| block.bytes()[..data.len()] == *data)));
    let ok = laid_out
        && copied
        && at(scratch, 124) == memory.sections[1][0].address
        && at(scratch, 124 + 512) == memory.sections[0][0].address
        && at(scratch, 124 + 1024) == memory.sections[2][0].address
        && at(scratch, 48) == memory.rx_free.address
        && at(context, 88) == memory.scratch.address
        && at(context, 60) == memory.rx_used.address
        && memory.iml.bytes()[..iml.len()] == *iml;
    let Memory { context, scratch, info, rx_free, rx_used, rx_status, rx_pages, commands, iml, sections, extra } = memory;
    for block in [context, scratch, info, rx_free, rx_used, rx_status, commands, iml].into_iter().chain(rx_pages).chain(sections.into_iter().flatten()).chain(extra) {
        block.free();
    }
    ok
}

/// Reads what the card has sent, and hands the pages back.
struct Receiver {
    /// The next used slot to read, and the next free slot to fill.
    read: usize,
    write: usize,
}

impl Receiver {
    /// Hands the card all the receive pages.
    fn start(card: &Card, memory: &Memory) -> Receiver {
        let free = memory.rx_free.bytes();
        for (i, page) in memory.rx_pages.iter().enumerate() {
            free[i * boot::FREE_DESCRIPTOR_SIZE..][..boot::FREE_DESCRIPTOR_SIZE].copy_from_slice(&boot::free_descriptor(i as u16 + 1, page.address));
        }
        fence(SeqCst);
        card.write(RX_FREE_INDEX, RX_PAGES as u32);
        Receiver { read: 0, write: RX_PAGES }
    }

    /// The packets the card has finished since last time, as (group,
    /// command, data).
    fn take(&mut self, card: &Card, memory: &Memory) -> Vec<(u8, u8, Vec<u8>)> {
        let status = memory.rx_status.snapshot(0, 2);
        let closed = u16::from_le_bytes([status[0], status[1]]) as usize & (RX_ENTRIES - 1);
        let mut found = Vec::new();
        while self.read != closed {
            let used = memory.rx_used.snapshot(self.read * boot::USED_DESCRIPTOR_SIZE, boot::USED_DESCRIPTOR_SIZE);
            let tag = boot::used_tag(&used) as usize;
            self.read = (self.read + 1) % RX_ENTRIES;
            let Some(page) = tag.checked_sub(1).and_then(|i| memory.rx_pages.get(i)) else { continue };
            let bytes = page.snapshot(0, PAGE_SIZE as usize);
            found.extend(boot::packets(&bytes).into_iter().map(|p| (p.group, p.command, p.data.to_vec())));
            // The page goes back on the free ring.
            let free = memory.rx_free.bytes();
            free[self.write * boot::FREE_DESCRIPTOR_SIZE..][..boot::FREE_DESCRIPTOR_SIZE].copy_from_slice(&boot::free_descriptor(tag as u16, page.address));
            self.write = (self.write + 1) % RX_ENTRIES;
            if self.write % 8 == 0 {
                fence(SeqCst);
                card.write(RX_FREE_INDEX, self.write as u32);
            }
        }
        found
    }

    /// Waits up to `ms` for a packet `wanted` (group, command), noting the
    /// others in `seen`. Returns its data and how long it took.
    fn wait_for(&mut self, card: &Card, memory: &Memory, wanted: (u8, u8), ms: u64, seen: &mut Vec<String>) -> Option<(Vec<u8>, u64)> {
        let mut result = None;
        let took = wait(ms, || {
            for (group, command, data) in self.take(card, memory) {
                if (group, command) == wanted && result.is_none() {
                    result = Some(data);
                } else {
                    seen.push(format!("{group:x}.{command:02x} ({} bytes)", data.len()));
                }
            }
            result.is_some() || card.read(INT) & (INT_SW_ERR | INT_HW_ERR) != 0
        });
        Some((result?, took?))
    }
}

/// What the card's registers and notes say, for when something goes wrong.
fn state(card: &Card, memory: &Memory) -> String {
    let info = memory.info.snapshot(0, 8);
    let word = |at: usize| u32::from_le_bytes([info[at], info[at + 1], info[at + 2], info[at + 3]]);
    let load = card.read_prph(UREG_UCODE_LOAD_STATUS).map_or(String::from("unreadable"), |v| format!("{v:#010x}"));
    format!(
        "interrupts {:#010x}, control {:#010x}, reset {:#010x}, causes {:#010x}, boot stage {:#010x}, IPC status {:#010x}, load status {load}",
        card.read(INT),
        card.read(GP_CNTRL),
        card.read(RESET),
        card.read(MSIX_HW_INT_CAUSES),
        word(0),
        word(4)
    )
}

/// Starts the card `device` with `firmware`, gives it its radio settings
/// from `settings` (a `.pnvm` file), and stops it again, saying in `log`
/// how each step went.
pub fn start(device: &pci::Device, firmware: &Firmware, settings: Option<&[u8]>, log: &mut Vec<String>) {
    let Some(iml) = firmware.iml else {
        log.push(String::from("The firmware has no loader (IML): it isn't for this kind of card."));
        return;
    };
    if device.power_state().is_some_and(|state| state != 0) {
        device.power_on();
    }
    let Some(bar) = device.bar(0).filter(|&bar| bar != 0) else {
        log.push(String::from("The card has no address for its registers."));
        return;
    };
    // Its registers on, and its interrupt line off (this doesn't use
    // interrupts). Its access to memory comes just before it's started.
    let command = device.read(0x04) & 0xFFFF & !BUS_MASTER;
    device.write(0x04, command | MEMORY_SPACE | INTX_DISABLE);
    let Some(base) = memory::map_device_memory(bar, REGISTERS_SIZE) else {
        log.push(String::from("Couldn't map the card's registers."));
        return;
    };
    let card = Card { base };
    let hw_rev = card.read(HW_REV);
    if hw_rev == u32::MAX {
        log.push(String::from("The card doesn't answer (its registers read as all ones)."));
        return;
    }
    if (hw_rev >> 4) & 0xFFF != SO {
        log.push(format!("Starting is only written for the AX211's chip (So) so far; this one is {hw_rev:#010x}."));
        return;
    }

    // 1. Owning it, after a reset.
    let Some(ms) = card.take_ownership() else {
        log.push(String::from("1. The card didn't let Genesis have it (it stayed not ready; Intel's management engine may hold it)."));
        return;
    };
    card.reset();
    if card.take_ownership().is_none() {
        log.push(String::from("1. The card was ready, but not after a reset."));
        return;
    }
    log.push(format!("1. The card is Genesis's (ready after {ms} ms, and again after a reset)."));
    card.quiet();
    let radio_allowed = card.read(GP_CNTRL) & RADIO_ALLOWED != 0;
    log.push(String::from(if radio_allowed {
        "   Its radio switch is on."
    } else {
        "   Its radio switch is off (airplane mode, or a switch): the firmware starts anyway, but won't transmit."
    }));
    card.write(GP1_CLR, SW_BIT_RFKILL);
    card.write(GP1_CLR, CMD_BLOCKED);
    card.write(INT, u32::MAX);

    // 2. Its basic functions on, and its clock running.
    card.set(GIO_CHICKEN, L1A_NO_L0S_RX);
    card.set(HPET_MEM, HPET_VALUE);
    card.set(HW_IF_CONFIG, HAP_WAKE_L1A);
    card.set(GIO, L0S_DISABLED);
    card.set(GP_CNTRL, INIT_DONE);
    let Some(ms) = card.poll(GP_CNTRL, MAC_CLOCK_READY, MAC_CLOCK_READY, 25) else {
        log.push(format!("2. Its clock didn't start (control {:#010x}).", card.read(GP_CNTRL)));
        stop(&card, device, log);
        return;
    };
    // Its interrupt causes the plain way (not MSI-X), which this reads.
    let chick = card.write_prph(UREG_CHICK, MSI_ENABLE);
    log.push(format!("2. Its clock is running (after {ms} ms){}.", if chick { "" } else { "; it didn't take the interrupt setting" }));

    // 3. The firmware and the rings in memory.
    let mut guard = MEMORY.lock();
    if guard.is_none() {
        *guard = set_aside(firmware, iml);
    }
    let Some(memory) = guard.as_mut() else {
        log.push(String::from("3. There isn't enough memory in a row for the firmware."));
        stop(&card, device, log);
        return;
    };
    if let Err(why) = lay_out(memory, firmware, iml, hw_rev) {
        log.push(format!("3. {why}."));
        stop(&card, device, log);
        return;
    }
    let count = |i: usize| memory.sections[i].len();
    log.push(format!(
        "3. The firmware is in memory: {} + {} + {} sections ({} KB), its {} KB loader, and the rings.",
        count(0),
        count(1),
        count(2),
        firmware.size(Image::Runtime) / 1024,
        iml.len() / 1024
    ));

    // 4. Off it goes: the context info's address, the loader's, and start.
    card.write8(INT_COALESCING, COALESCING_DEFAULT);
    card.set(SHADOW_CTRL, SHADOW_ALL);
    card.write(INT_MASK, INT_ALIVE | INT_FH_RX);
    device.write(0x04, (device.read(0x04) & 0xFFFF) | BUS_MASTER);
    fence(SeqCst);
    card.write64(CTXT_INFO_ADDR, memory.context.address);
    card.write64(IML_DATA_ADDR, memory.iml.address);
    card.write(IML_SIZE, iml.len() as u32);
    card.set(CTXT_INFO_BOOT_CTRL, AUTO_FUNC_BOOT_ENA);
    // This chip (built into the chipset) needs the processor and the card
    // kept busy while the loader runs: Linux reads a register until it's
    // done, or 100 ms.
    card.write(MSIX_HW_INT_CAUSES, CAUSE_IML);
    if !card.write_prph(UREG_CPU_INIT_RUN, 1) {
        log.push(format!("4. Couldn't tell the card to run ({}).", state(&card, memory)));
        stop(&card, device, log);
        return;
    }
    let start = interrupts::ticks();
    let mut loader = None;
    while interrupts::ticks() < start + 100 * interrupts::TIMER_HZ / 1000 {
        if card.read(MSIX_HW_INT_CAUSES) & CAUSE_IML != 0 {
            loader = Some((interrupts::ticks() - start) * 1000 / interrupts::TIMER_HZ);
            break;
        }
        card.read(LTR_LAST_MSG);
    }
    log.push(match loader {
        Some(ms) => format!("4. Started it; its loader finished after {ms} ms."),
        None => String::from("4. Started it; no sign its loader finished within 100 ms (Linux carries on too)."),
    });

    // 5. The firmware says it's running.
    let waited = wait(2000, || card.read(INT) & (INT_ALIVE | INT_SW_ERR | INT_HW_ERR) != 0);
    let int = card.read(INT);
    // (An error with ALIVE still counts as an error.)
    let Some(alive_ms) = waited.filter(|_| int & (INT_SW_ERR | INT_HW_ERR) == 0) else {
        let what = if int & INT_SW_ERR != 0 {
            "the firmware reported an error"
        } else if int & INT_HW_ERR != 0 {
            "the card reported a hardware error"
        } else {
            "the firmware didn't say it was running within 2 seconds"
        };
        log.push(format!("5. Not running: {what} ({}).", state(&card, memory)));
        stop(&card, device, log);
        return;
    };
    card.write(INT, INT_ALIVE);
    let mut receiver = Receiver::start(&card, memory);
    let mut seen = Vec::new();
    let Some((data, ms)) = receiver.wait_for(&card, memory, boot::ALIVE, 1000, &mut seen) else {
        log.push(format!(
            "5. The firmware is running (after {} ms), but its alive message didn't come ({}; other messages: {}).",
            alive_ms,
            state(&card, memory),
            if seen.is_empty() { String::from("none") } else { seen.join(", ") }
        ));
        stop(&card, device, log);
        return;
    };
    let rf_id = card.read(HW_RF_ID);
    let Some(alive) = boot::alive(&data) else {
        log.push(format!("5. The firmware is running, but its alive message ({} bytes) didn't read right.", data.len()));
        stop(&card, device, log);
        return;
    };
    let status = if alive.status == boot::ALIVE_OK { String::from("OK") } else { format!("{:#06x}, not OK", alive.status) };
    log.push(format!(
        "5. The firmware is running! Alive after {} ms, its message {ms} ms later: status {status}, LMAC {}.{:08x}, UMAC {}.{:08x}{}.",
        alive_ms,
        alive.lmac.0,
        alive.lmac.1,
        alive.umac.0,
        alive.umac.1,
        if alive.radio_off { ", radio switched off" } else { "" }
    ));
    log.push(format!(
        "   Chip {hw_rev:#010x}, radio {rf_id:#010x} (now it's running){}",
        alive.sku.map_or(String::new(), |sku| format!(", radio module variant (SKU) {:08x}-{:08x}-{:08x}", sku[0], sku[1], sku[2]))
    ));
    if !seen.is_empty() {
        log.push(format!("   It also sent: {}.", seen.join(", ")));
    }
    if alive.status != boot::ALIVE_OK {
        log.push(format!("   Its error logs are at {:#010x} and {:#010x} in the card.", alive.lmac_errors, alive.umac_errors));
        stop(&card, device, log);
        return;
    }

    // 6. Its radio settings.
    give_settings(&card, memory, firmware, &alive, hw_rev, rf_id, settings, &mut receiver, log);
    drop(guard);

    // 7. That's as far as Genesis goes yet.
    stop(&card, device, log);
}

/// Hands the firmware the block of radio settings for its SKU, and waits
/// for it to say it took them.
#[allow(clippy::too_many_arguments)]
fn give_settings(
    card: &Card,
    memory: &mut Memory,
    firmware: &Firmware,
    alive: &boot::Alive,
    hw_rev: u32,
    rf_id: u32,
    settings: Option<&[u8]>,
    receiver: &mut Receiver,
    log: &mut Vec<String>,
) {
    let Some(sku) = alive.sku.filter(|sku| *sku != [0; 3]) else {
        log.push(String::from("6. It didn't say which radio module it has, so it doesn't take radio settings."));
        return;
    };
    let Some(file) = settings else {
        log.push(String::from("6. The radio settings file (.pnvm) isn't on the boot drive."));
        return;
    };
    let blocks = match pnvm::parse(file) {
        Ok(blocks) => blocks,
        Err(why) => {
            log.push(format!("6. The radio settings file is there, but {why}."));
            return;
        }
    };
    let mac_type = ((hw_rev >> 4) & 0xFFF) as u16;
    let radio_type = ((rf_id >> 12) & 0xFFF) as u16;
    let Some(block) = pnvm::find(&blocks, sku, mac_type, (radio_type != 0).then_some(radio_type)) else {
        log.push(format!("6. The radio settings file has nothing for this SKU and radio ({} blocks, none of them).", blocks.len()));
        return;
    };
    let chunks: Vec<&[u8]> = block.sections.iter().map(|&(_, data)| data).collect();
    let size: usize = chunks.iter().map(|chunk| chunk.len()).sum();
    // In pieces (a table of their addresses), or in one block.
    let fragmented = firmware.has_capability(FRAGMENTED_PNVM);
    let address = if fragmented {
        let Some(table) = Block::new(boot::MAX_SECTIONS * 8) else { return log.push(String::from("6. No memory for the radio settings.")) };
        for (i, chunk) in chunks.iter().enumerate().take(boot::MAX_SECTIONS) {
            let Some(piece) = Block::holding(chunk) else { return log.push(String::from("6. No memory for the radio settings.")) };
            table.bytes()[i * 8..][..8].copy_from_slice(&piece.address.to_le_bytes());
            memory.extra.push(piece);
        }
        let address = table.address;
        memory.extra.push(table);
        address
    } else {
        if chunks.len() != 2 {
            log.push(format!("6. The radio settings come in {} pieces, and this firmware takes them as two.", chunks.len()));
            return;
        }
        let Some(whole) = Block::holding(&chunks.concat()) else { return log.push(String::from("6. No memory for the radio settings.")) };
        let address = whole.address;
        memory.extra.push(whole);
        address
    };
    boot::set_pnvm(memory.scratch.bytes(), address, size as u32);
    fence(SeqCst);
    if !card.write_prph(UREG_DOORBELL, DOORBELL_PNVM) {
        log.push(String::from("6. Couldn't ring the card's doorbell for its radio settings."));
        return;
    }
    let version = block.version.map_or(String::new(), |version| format!(" (version {version:08x})"));
    let mut seen = Vec::new();
    match receiver.wait_for(card, memory, boot::PNVM_DONE, 1000, &mut seen) {
        Some((data, ms)) => {
            let status = (data.len() >= 4).then(|| u32::from_le_bytes([data[0], data[1], data[2], data[3]]));
            log.push(format!(
                "6. It took its radio settings{version}: {size} bytes{}, confirmed after {ms} ms{}.",
                if fragmented { " in pieces" } else { "" },
                status.map_or(String::new(), |status| format!(", status {status:#x}"))
            ));
        }
        None => log.push(format!(
            "6. Gave it its radio settings{version}, but it didn't confirm within a second ({}; other messages: {}).",
            state(card, memory),
            if seen.is_empty() { String::from("none") } else { seen.join(", ") }
        )),
    }
}

/// Stops the card, resets it, and switches off its access to memory.
fn stop(card: &Card, device: &pci::Device, log: &mut Vec<String>) {
    card.quiet();
    // Receiving off, then all its memory access, then a reset.
    let receiving_stopped =
        card.write_prph(RFH_RXF_DMA_CFG, 0) && wait(5, || card.read_prph(RFH_GEN_STATUS).is_some_and(|v| v & RXF_DMA_IDLE != 0)).is_some();
    card.set(RESET, STOP_MASTER);
    let master_stopped = card.poll(RESET, MASTER_DISABLED, MASTER_DISABLED, 2).is_some();
    card.reset();
    card.clear(GP_CNTRL, INIT_DONE);
    card.reset();
    card.take_ownership();
    card.quiet();
    device.write(0x04, device.read(0x04) & 0xFFFF & !BUS_MASTER);
    log.push(format!(
        "7. Stopped the card again and switched off its access to memory{}.",
        match (receiving_stopped, master_stopped) {
            (true, true) => "",
            (false, true) => " (its receiving didn't say it had stopped)",
            (true, false) => " (it didn't say its memory access had stopped)",
            (false, false) => " (it didn't confirm its receiving or memory access had stopped)",
        }
    ));
}
