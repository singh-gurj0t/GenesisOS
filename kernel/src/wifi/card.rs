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
//! and what it calls); `genesis_wifi::boot` has the memory layouts. While
//! it starts, this reads the card's registers, and the memory it writes
//! to, until things happen. Once it's running it interrupts by a message
//! (MSI), the plain way (not MSI-X), as iwlwifi's non-MSI-X path has it;
//! but Wi-Fi's thread goes on looking by the clock until those interrupts
//! have proved themselves (see `Running::listened`).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst, fence};

use genesis_wifi::boot::{self, Layout};
use genesis_wifi::firmware::{FRAGMENTED_PNVM, Firmware, Image, Part};
use genesis_wifi::pnvm;
use genesis_wifi::ieee80211::{self, Address, Cipher, Network, Security};
use genesis_wifi::regulatory::{self, Rules};
use genesis_wifi::{scan, setup, tx};
use genesis_wifi::transport::{self, NOTIFICATION, Received};

use crate::memory::{self, PAGE_SIZE};
use crate::sync::Mutex;

mod join;
pub use join::Joined;
use crate::{apic, interrupts, pci, scheduler};

// Registers (offsets in the card's first memory area).
const HW_IF_CONFIG: u64 = 0x000;
/// The same register: one of its bits starts the boot from the context info.
const CTXT_INFO_BOOT_CTRL: u64 = 0x000;
const INT_COALESCING: u64 = 0x004;
/// The second byte of INT_COALESCING: the periodic interrupt.
const INT_PERIODIC: u64 = 0x005;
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
/// Reading the card's own memory: an address, then words from it.
const MEM_RADDR: u64 = 0x40C;
const MEM_RDAT: u64 = 0x41C;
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
const INT_WAKEUP: u32 = 1 << 1;
const INT_RESET_DONE: u32 = 1 << 2;
const INT_SW_RX: u32 = 1 << 3;
const INT_RF_KILL: u32 = 1 << 7;
const INT_SW_ERR: u32 = 1 << 25;
const INT_FH_TX: u32 = 1 << 27;
const INT_RX_PERIODIC: u32 = 1 << 28;
const INT_HW_ERR: u32 = 1 << 29;
const INT_FH_RX: u32 = 1 << 31;
/// What it may interrupt for while running: iwlwifi's CSR_INI_SET_MASK.
const RUNNING_CAUSES: u32 =
    INT_FH_RX | INT_HW_ERR | INT_FH_TX | INT_SW_ERR | INT_RF_KILL | INT_SW_RX | INT_WAKEUP | INT_RESET_DONE | INT_ALIVE | INT_RX_PERIODIC;
/// Its errors: never acknowledged here, as `Driver::failed` reads them.
const INT_ERRORS: u32 = INT_SW_ERR | INT_HW_ERR;
/// FH_INT_STATUS's receive bits (high priority, channels 1 and 0) and send
/// bits (channels 1 and 0), which INT's FH_RX and FH_TX gather.
const FH_RX_CAUSES: u32 = 1 << 30 | 1 << 17 | 1 << 16;
const FH_TX_CAUSES: u32 = 1 << 1 | 1 << 0;
/// The periodic interrupt off, and on at 255 x 32 us (about 8 ms).
const PERIODIC_OFF: u8 = 0x00;
const PERIODIC_8MS: u8 = 0xFF;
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
/// The biggest command (with its header) this sends.
const MAX_COMMAND: usize = 8192;
/// A frame received over the air.
const RX_MPDU: (u8, u8) = (0, 0xC1);
/// Each send queue slot: the frame's command (and header) at its start,
/// its body from `BODY_AT`.
const SLOT: usize = 2048;
const BODY_AT: usize = 128;

/// While the card interrupts: its registers' address, for the interrupt
/// handler (0 while it doesn't).
static REGISTERS: AtomicU64 = AtomicU64::new(0);
/// How many times it has interrupted (since Genesis started).
static HEARD: AtomicU32 = AtomicU32::new(0);
/// Of the looks that found frames since it last started, how many came
/// with an interrupt (for `wifi`); and whether it's interrupting now.
static ANNOUNCED: AtomicU32 = AtomicU32::new(0);
static INTERRUPTING: AtomicBool = AtomicBool::new(false);
/// Why it doesn't interrupt, if it tried and couldn't (for `wifi`).
static NOT_INTERRUPTING: crate::sync::Mutex<Option<&'static str>> = crate::sync::Mutex::new(None);
/// Frames once came that no interrupt announced: from then on the card is
/// looked at by the clock, until Genesis is started again.
static GAVE_UP: AtomicBool = AtomicBool::new(false);
/// Looks that found frames, each announced by an interrupt, before the
/// card is trusted to say when it has some.
pub const TRUST_AFTER: u32 = 20;
/// How long a frame's interrupt may come after the frame is seen, in
/// milliseconds: the card gathers them for 2 ms (INT_COALESCING), and one
/// can come before the card says the frame's written, which the periodic
/// interrupt 8 ms later then announces (as iwlwifi's comment has it).
const ANNOUNCED_WITHIN: u64 = 10;

/// The card interrupted (called with interrupts off): its interrupts off,
/// as iwlwifi's `iwl_pcie_isr` turns them off, until the thread has seen to
/// what it raised (`Running::heard`, `Running::listened`).
pub fn interrupted() {
    HEARD.fetch_add(1, SeqCst);
    let base = REGISTERS.load(SeqCst);
    if base != 0 {
        unsafe { ((base + INT_MASK) as *mut u32).write_volatile(0) };
    }
}

/// How the card tells Wi-Fi's thread it has something, for `wifi`.
pub fn hearing() -> Option<String> {
    let heard = HEARD.load(SeqCst);
    if GAVE_UP.load(SeqCst) {
        return Some(format!(
            "Interrupts: not trusted any more: frames came that no interrupt announced, so the card is looked at by the clock, as before (until Genesis restarts; {heard} interrupts heard)."
        ));
    }
    if let Some(why) = *NOT_INTERRUPTING.lock() {
        return Some(format!("Interrupts: none ({why}), so the card is looked at by the clock, as before."));
    }
    if !INTERRUPTING.load(SeqCst) {
        return None;
    }
    let announced = ANNOUNCED.load(SeqCst);
    Some(if announced >= TRUST_AFTER {
        format!("Interrupts: by message (MSI), proved ({TRUST_AFTER} lots of frames in a row each came with one): when it's quiet, the card is looked at when it interrupts, or every 100 ms ({heard} heard).")
    } else {
        format!("Interrupts: by message (MSI), on trial: {announced} of {TRUST_AFTER} lots of frames have come with one, so the card is still looked at by the clock too ({heard} heard).")
    })
}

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

#[derive(Clone, Copy)]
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

    /// `words` words of the card's own memory from `address`.
    fn read_memory(&self, address: u32, words: usize) -> Option<Vec<u32>> {
        self.awake(|| {
            self.write(MEM_RADDR, address);
            (0..words).map(|_| self.read(MEM_RDAT)).collect()
        })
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
    /// A command being sent, and its first 20 bytes (which the card may
    /// write back to): commands go one at a time, each answered before the
    /// next.
    command: Block,
    first_piece: Block,
    iml: Block,
    /// The firmware's sections: LMAC, UMAC, paged.
    sections: [Vec<Block>; 3],
    /// Radio settings, and anything else given to it once alive.
    extra: Mutex<Vec<Block>>,
}

/// Set aside once, and kept for good (see `Memory`): the running card
/// uses it for as long as Wi-Fi is on.
static MEMORY: Mutex<Option<&'static Memory>> = Mutex::new(None);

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
        command: Block::new(MAX_COMMAND)?,
        first_piece: Block::new(transport::FIRST_PIECE)?,
        iml: Block::new(iml.len())?,
        sections,
        extra: Mutex::new(Vec::new()),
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
    let Memory { context, scratch, info, rx_free, rx_used, rx_status, rx_pages, commands, command, first_piece, iml, sections, extra } = memory;
    for block in [context, scratch, info, rx_free, rx_used, rx_status, commands, command, first_piece, iml]
        .into_iter()
        .chain(rx_pages)
        .chain(sections.into_iter().flatten())
        .chain(extra.into_inner())
    {
        block.free();
    }
    ok
}

/// Something the firmware sent: an answer to a command (with its
/// sequence), or a notification.
struct Message {
    group: u8,
    command: u8,
    sequence: u16,
    data: Vec<u8>,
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

    /// The packets the card has finished since last time.
    fn take(&mut self, card: &Card, memory: &Memory) -> Vec<Message> {
        let status = memory.rx_status.snapshot(0, 2);
        let closed = u16::from_le_bytes([status[0], status[1]]) as usize & (RX_ENTRIES - 1);
        let mut found = Vec::new();
        while self.read != closed {
            let used = memory.rx_used.snapshot(self.read * boot::USED_DESCRIPTOR_SIZE, boot::USED_DESCRIPTOR_SIZE);
            let tag = boot::used_tag(&used) as usize;
            self.read = (self.read + 1) % RX_ENTRIES;
            let Some(page) = tag.checked_sub(1).and_then(|i| memory.rx_pages.get(i)) else { continue };
            let bytes = page.snapshot(0, PAGE_SIZE as usize);
            found.extend(boot::packets(&bytes).into_iter().map(|p| Message { group: p.group, command: p.command, sequence: p.sequence, data: p.data.to_vec() }));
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
            for message in self.take(card, memory) {
                if (message.group, message.command) == wanted && result.is_none() {
                    result = Some(message.data);
                } else {
                    seen.push(format!("{:x}.{:02x} ({} bytes)", message.group, message.command, message.data.len()));
                }
            }
            result.is_some() || card.read(INT) & (INT_SW_ERR | INT_HW_ERR) != 0
        });
        Some((result?, took?))
    }
}

/// A queue of frames to send (see `genesis_wifi::tx`): descriptors, the
/// copies of each command's first 20 bytes, the table of lengths, and a
/// buffer per slot.
struct TxQueue {
    /// The firmware's number for it, and the TID it's for.
    id: u16,
    tid: u8,
    entries: usize,
    descriptors: Block,
    first: Block,
    byte_counts: Block,
    buffers: Block,
    /// Frames put in, and done with (16-bit counts).
    written: u16,
    read: u16,
}

impl TxQueue {
    fn free(&self) -> usize {
        self.entries - self.written.wrapping_sub(self.read) as usize
    }

    fn release(self) {
        for block in [self.descriptors, self.first, self.byte_counts, self.buffers] {
            block.free();
        }
    }
}

/// A running card: commands to its firmware, and what comes back.
struct Driver {
    card: Card,
    memory: &'static Memory,
    device: pci::Device,
    receiver: Receiver,
    /// Commands sent so far (the ring's 16-bit count).
    written: u16,
    /// Messages that came while waiting for something else.
    waiting: Vec<Message>,
    /// Frames received over the air, for whoever's collecting them.
    frames: Vec<Received>,
    collecting: bool,
    /// Where the firmware logs an error: the LMAC's and the UMAC's tables.
    error_tables: (u32, u32),
    /// Messages taken from the card so far.
    taken: u64,
    /// While it interrupts: how it did before, and the look under way.
    interrupts: Option<Interrupts>,
    /// Send queues.
    queues: Vec<TxQueue>,
    /// The association ID, once associated.
    aid: u16,
    /// How the last frames sent went (newest last).
    sent: Vec<tx::Sent>,
    /// The card's reports on frames sent, since joining: acknowledged by
    /// the other end, and not.
    acked: u32,
    unacked: u32,
    /// The country the firmware said it learned (MCC_CHUB_UPDATE: its code
    /// and source), for asking for its rules.
    country_learned: Option<(u16, u8)>,
}

impl Driver {
    /// Takes what the card sent: frames to `frames` (while collecting),
    /// the rest to `waiting`.
    fn pump(&mut self) {
        let messages = self.receiver.take(&self.card, self.memory);
        self.taken += messages.len() as u64;
        for message in messages {
            // How a frame went: its queue's slots up to there are free.
            if message.group <= 1 && message.command == tx::TX_COMMAND && message.sequence & NOTIFICATION == 0 {
                if let Some(sent) = tx::sent(&message.data) {
                    if let Some(queue) = self.queues.iter_mut().find(|q| q.id == sent.queue) {
                        queue.read = sent.done_to;
                    }
                    if self.sent.len() >= 32 {
                        self.sent.remove(0);
                    }
                    if sent.acknowledged() {
                        self.acked += 1;
                    } else {
                        self.unacked += 1;
                    }
                    self.sent.push(sent);
                }
                continue;
            }
            if message.group <= 1 && message.command == regulatory::COUNTRY_LEARNED && message.sequence & NOTIFICATION != 0 {
                self.country_learned = regulatory::country_learned(&message.data);
                continue;
            }
            if (message.group, message.command) == RX_MPDU {
                if self.collecting
                    && self.frames.len() < 2048
                    && let Some(frame) = transport::received(&message.data)
                {
                    self.frames.push(frame);
                }
            } else if self.waiting.len() < 256 {
                self.waiting.push(message);
            }
        }
    }

    fn failed(&self) -> bool {
        self.card.read(INT) & (INT_SW_ERR | INT_HW_ERR) != 0
    }

    /// Has the card interrupt by a message (MSI) to this core, for what
    /// iwlwifi has it interrupt for while running. What came before is
    /// taken first, so every frame from now on is one an interrupt should
    /// announce.
    fn take_interrupts(&mut self, log: &mut Vec<String>) {
        *NOT_INTERRUPTING.lock() = None;
        ANNOUNCED.store(0, SeqCst);
        if GAVE_UP.load(SeqCst) {
            log.push(String::from("   Interrupts: not used (frames came before that no interrupt announced); the card is looked at by the clock."));
            return;
        }
        let Some(address) = apic::message_address(apic::local_apic_id()) else {
            *NOT_INTERRUPTING.lock() = Some("this core's APIC ID doesn't fit in a message");
            return;
        };
        self.card.write(INT_MASK, 0);
        self.card.write(INT, !INT_ERRORS);
        self.card.write(FH_INT_STATUS, FH_RX_CAUSES | FH_TX_CAUSES);
        self.pump();
        REGISTERS.store(self.card.base, SeqCst);
        let Some(before) = self.device.interrupt_by_message(address, interrupts::WIFI_VECTOR as u16) else {
            REGISTERS.store(0, SeqCst);
            *NOT_INTERRUPTING.lock() = Some("the card can't interrupt by a message (MSI)");
            log.push(String::from("   Interrupts: the card can't interrupt by a message (MSI), so it's looked at by the clock."));
            return;
        };
        let heard = HEARD.load(SeqCst);
        self.interrupts = Some(Interrupts { before, since: heard, start: heard, taken: self.taken, announced: 0 });
        INTERRUPTING.store(true, SeqCst);
        self.card.write(INT_MASK, RUNNING_CAUSES);
        log.push(format!(
            "   Interrupts: by message (MSI, vector {}); it's looked at by the clock too until {TRUST_AFTER} lots of frames have each come with one.",
            interrupts::WIFI_VECTOR
        ));
    }

    /// Switches its interrupts off, as they were before.
    fn drop_interrupts(&mut self) {
        if let Some(interrupts) = self.interrupts.take() {
            self.card.write(INT_MASK, 0);
            REGISTERS.store(0, SeqCst);
            self.device.interrupt_as_before(&interrupts.before);
            INTERRUPTING.store(false, SeqCst);
        }
    }

    /// Sends a command (group, ID) and waits for its answer.
    fn command(&mut self, id: (u8, u8), payload: &[u8]) -> Result<Vec<u8>, String> {
        self.command_v(id, 0, payload)
    }

    /// Like `command`, with a version in its header.
    fn command_v(&mut self, (group, id): (u8, u8), version: u8, payload: &[u8]) -> Result<Vec<u8>, String> {
        let name = format!("command {group:x}.{id:02x}");
        if self.failed() {
            return Err(format!("{name} wasn't sent: the firmware had already stopped ({})", self.error_report()));
        }
        let sequence = self.written & 0xFF;
        let bytes = transport::command_version(group, id, version, sequence, payload);
        if bytes.len() > MAX_COMMAND {
            return Err(format!("{name} is too big ({} bytes)", bytes.len()));
        }
        let first = bytes.len().min(transport::FIRST_PIECE);
        self.memory.command.bytes()[..bytes.len()].copy_from_slice(&bytes);
        self.memory.first_piece.bytes()[..first].copy_from_slice(&bytes[..first]);
        let mut pieces = alloc::vec![(self.memory.first_piece.address, first as u16)];
        if bytes.len() > first {
            pieces.push((self.memory.command.address + first as u64, (bytes.len() - first) as u16));
        }
        let slot = (self.written as usize) % COMMAND_ENTRIES;
        self.memory.commands.bytes()[slot * transport::TFD_SIZE..][..transport::TFD_SIZE].copy_from_slice(&transport::tfd(&pieces));
        fence(SeqCst);
        self.written = self.written.wrapping_add(1);
        self.card.write(transport::WRITE_POINTER, self.written as u32);
        // Its answer carries the same sequence (and isn't a notification);
        // or the firmware turns it away with an error naming it.
        let mut answer = None;
        let mut turned_away = None;
        let took = wait(2000, || {
            self.pump();
            // (REPLY_ERROR is 0x02 of the legacy group; other groups' 0x02
            // are answers, NVM_GET_INFO's among them.)
            let refused = |m: &Message| m.group <= 1 && m.command == setup::REPLY_ERROR;
            let answer_to_us = |m: &Message| m.sequence & NOTIFICATION == 0 && (m.sequence >> 8) & 0x1F == 0 && m.sequence & 0xFF == sequence;
            if let Some(i) = self.waiting.iter().position(|m| answer_to_us(m) && !refused(m)) {
                answer = Some(self.waiting.remove(i).data);
            }
            let refusal = |m: &Message| m.group <= 1 && m.command == setup::REPLY_ERROR && setup::reply_error(&m.data).is_some_and(|(_, _, seq)| seq & 0xFF == sequence);
            if let Some(i) = self.waiting.iter().position(refusal) {
                turned_away = setup::reply_error(&self.waiting.remove(i).data);
            }
            answer.is_some() || turned_away.is_some() || self.failed()
        });
        if let Some((error, _, _)) = turned_away {
            return Err(format!("{name} was turned away (error {error:#x})"));
        }
        match (answer, took) {
            (Some(answer), Some(_)) => Ok(answer),
            _ if self.failed() => Err(format!("{name} stopped the firmware ({})", self.error_report())),
            _ => Err(format!("{name} got no answer within 2 seconds (it sent: {})", self.seen())),
        }
    }

    /// Adds a send queue of `entries` for station `station`'s `tid`.
    fn add_queue(&mut self, station: u8, tid: u8, entries: usize) -> Result<(), String> {
        let blocks = (|| Some((Block::new(entries * transport::TFD_SIZE)?, Block::new(entries * 64)?, Block::new(tx::BYTE_COUNTS_SIZE)?, Block::new(entries * SLOT)?)))();
        let Some((descriptors, first, byte_counts, buffers)) = blocks else {
            return Err(String::from("no memory for a send queue"));
        };
        let command = tx::queue_add(station, tid, entries, byte_counts.address, descriptors.address);
        let answer = self.command(tx::QUEUE_CONFIG, &command);
        let configured = match &answer {
            Ok(answer) => tx::queue_answer(answer).ok_or_else(|| format!("the firmware turned the queue down ({answer:02x?})")),
            Err(why) => Err(why.clone()),
        };
        match configured {
            Ok((id, start)) => {
                self.queues.push(TxQueue { id, tid, entries, descriptors, first, byte_counts, buffers, written: start, read: start });
                Ok(())
            }
            Err(why) => {
                // The card may have been told about this memory after all
                // (an answer this didn't understand): it's kept, never
                // reused.
                core::mem::forget((descriptors, first, byte_counts, buffers));
                Err(why)
            }
        }
    }

    /// Sends `frame` (an 802.11 frame) on the queue for `tid`: with `rate`
    /// (or the firmware's rate control), encrypted or not.
    fn send(&mut self, tid: u8, frame: &[u8], rate: Option<u32>, encrypt: bool) -> Result<(), String> {
        self.pump();
        let Some(queue) = self.queues.iter_mut().find(|q| q.tid == tid) else {
            return Err(format!("no send queue for TID {tid}"));
        };
        if queue.free() < 2 {
            return Err(String::from("the send queue is full"));
        }
        let slot = queue.written as usize & (queue.entries - 1);
        let laid = tx::lay_out(frame, queue.id, slot as u16, rate, encrypt);
        let body = &frame[laid.body_at..];
        if body.len() > SLOT - BODY_AT {
            return Err(String::from("a frame too big to send"));
        }
        let buffer = &mut queue.buffers.bytes()[slot * SLOT..][..SLOT];
        buffer[..laid.command.len()].copy_from_slice(&laid.command);
        buffer[BODY_AT..BODY_AT + body.len()].copy_from_slice(body);
        queue.first.bytes()[slot * 64..][..transport::FIRST_PIECE].copy_from_slice(&laid.command[..transport::FIRST_PIECE]);
        let base = queue.buffers.address + (slot * SLOT) as u64;
        let mut pieces = alloc::vec![(queue.first.address + (slot * 64) as u64, transport::FIRST_PIECE as u16), (base + transport::FIRST_PIECE as u64, laid.second as u16)];
        if !body.is_empty() {
            pieces.push((base + BODY_AT as u64, body.len() as u16));
        }
        queue.descriptors.bytes()[slot * transport::TFD_SIZE..][..transport::TFD_SIZE].copy_from_slice(&transport::tfd(&pieces));
        queue.byte_counts.bytes()[slot * 2..][..2].copy_from_slice(&tx::byte_count(laid.length, pieces.len()).to_le_bytes());
        fence(SeqCst);
        queue.written = queue.written.wrapping_add(1);
        self.card.write(transport::WRITE_POINTER, queue.written as u32 | (queue.id as u32) << 16);
        Ok(())
    }

    /// Takes the send queues away again (the station going).
    fn remove_queues(&mut self, station: u8) {
        let _ = self.command(tx::TX_FLUSH, &tx::flush(station));
        for queue in core::mem::take(&mut self.queues) {
            match self.command(tx::QUEUE_CONFIG, &tx::queue_remove(station, queue.tid)) {
                Ok(_) => queue.release(),
                // The card may still use it: it's kept (and never reused).
                Err(_) => core::mem::forget(queue),
            }
        }
    }

    /// Waits up to `ms` for a notification (group, ID).
    fn notification(&mut self, wanted: (u8, u8), ms: u64) -> Option<Vec<u8>> {
        let mut found = None;
        wait(ms, || {
            self.pump();
            let matches = |m: &Message| m.command == wanted.1 && (m.group == wanted.0 || (wanted.0 == 0 && m.group == 1));
            if let Some(i) = self.waiting.iter().position(matches) {
                found = Some(self.waiting.remove(i).data);
            }
            found.is_some() || self.failed()
        });
        found
    }

    /// What's waiting, briefly, with sequences (leaving it there).
    fn seen(&self) -> String {
        let seen: Vec<String> = self.waiting.iter().map(|m| format!("{:x}.{:02x} #{:04x} ({} bytes)", m.group, m.command, m.sequence, m.data.len())).collect();
        if seen.is_empty() { String::from("nothing") } else { seen.join(", ") }
    }

    /// What's waiting that nobody asked for, briefly.
    fn others(&mut self) -> String {
        let seen: Vec<String> = self.waiting.drain(..).map(|m| format!("{:x}.{:02x} ({} bytes)", m.group, m.command, m.data.len())).collect();
        if seen.is_empty() { String::from("nothing else") } else { seen.join(", ") }
    }

    /// The firmware's error logs, when it has stopped: the error IDs and
    /// what goes with them (Linux's `iwl_dump_*_error_log` reads the same).
    fn error_report(&self) -> String {
        let (lmac, umac) = self.error_tables;
        let table = |address: u32, words: usize| -> String {
            if address == 0 {
                return String::from("none");
            }
            match self.card.read_memory(address, words) {
                Some(words) => words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "),
                None => String::from("unreadable"),
            }
        };
        format!(
            "{}; UMAC error log (valid, error, blink1, blink2, ilink1, ilink2, data1-3, major, minor, fp, sp, command header): {}; LMAC error log: {}",
            state(&self.card, self.memory),
            table(umac, 14),
            table(lmac, 12)
        )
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
pub fn start(device: &pci::Device, firmware: &Firmware, settings: Option<&[u8]>, log: &mut Vec<String>) -> Option<Running> {
    let Some(iml) = firmware.iml else {
        log.push(String::from("The firmware has no loader (IML): it isn't for this kind of card."));
        return None;
    };
    if device.power_state().is_some_and(|state| state != 0) {
        device.power_on();
    }
    let Some(bar) = device.bar(0).filter(|&bar| bar != 0) else {
        log.push(String::from("The card has no address for its registers."));
        return None;
    };
    // Its registers on, and its interrupt line off (this doesn't use
    // interrupts). Its access to memory comes just before it's started.
    let command = device.read(0x04) & 0xFFFF & !BUS_MASTER;
    device.write(0x04, command | MEMORY_SPACE | INTX_DISABLE);
    let Some(base) = memory::map_device_memory(bar, REGISTERS_SIZE) else {
        log.push(String::from("Couldn't map the card's registers."));
        return None;
    };
    let card = Card { base };
    let hw_rev = card.read(HW_REV);
    if hw_rev == u32::MAX {
        log.push(String::from("The card doesn't answer (its registers read as all ones)."));
        return None;
    }
    if (hw_rev >> 4) & 0xFFF != SO {
        log.push(format!("Starting is only written for the AX211's chip (So) so far; this one is {hw_rev:#010x}."));
        return None;
    }

    // 1. Owning it, after a reset.
    let Some(ms) = card.take_ownership() else {
        log.push(String::from("1. The card didn't let Genesis have it (it stayed not ready; Intel's management engine may hold it)."));
        return None;
    };
    card.reset();
    if card.take_ownership().is_none() {
        log.push(String::from("1. The card was ready, but not after a reset."));
        return None;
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
        return None;
    };
    // Its interrupt causes the plain way (not MSI-X), which this reads.
    let chick = card.write_prph(UREG_CHICK, MSI_ENABLE);
    log.push(format!("2. Its clock is running (after {ms} ms){}.", if chick { "" } else { "; it didn't take the interrupt setting" }));

    // 3. The firmware and the rings in memory.
    let memory = {
        let mut kept = MEMORY.lock();
        if kept.is_none() {
            *kept = set_aside(firmware, iml).map(|memory| &*Box::leak(Box::new(memory)));
        }
        *kept
    };
    let Some(memory) = memory else {
        log.push(String::from("3. There isn't enough memory in a row for the firmware."));
        stop(&card, device, log);
        return None;
    };
    if let Err(why) = lay_out(memory, firmware, iml, hw_rev) {
        log.push(format!("3. {why}."));
        stop(&card, device, log);
        return None;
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
    card.write(INT_MASK, INT_ALIVE | INT_FH_RX | INT_SW_ERR | INT_HW_ERR);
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
        return None;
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
        return None;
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
        return None;
    };
    let rf_id = card.read(HW_RF_ID);
    let Some(alive) = boot::alive(&data) else {
        log.push(format!("5. The firmware is running, but its alive message ({} bytes) didn't read right.", data.len()));
        stop(&card, device, log);
        return None;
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
        return None;
    }

    // 6. Its radio settings.
    if !give_settings(&card, memory, firmware, &alive, hw_rev, rf_id, settings, &mut receiver, log) {
        stop(&card, device, log);
        return None;
    }

    // 7 and 8. Set up as a station, ready to scan and join.
    let subsystem = (device.read(0x2C) >> 16) as u16;
    let mut driver = Driver {
        card,
        memory,
        device: device.clone(),
        receiver,
        written: 0,
        waiting: Vec::new(),
        frames: Vec::new(),
        collecting: false,
        error_tables: (alive.lmac_errors, alive.umac_errors),
        taken: 0,
        interrupts: None,
        queues: Vec::new(),
        aid: 0,
        sent: Vec::new(),
        acked: 0,
        unacked: 0,
        country_learned: None,
    };
    // (Firmware with this capability answers MCC_UPDATE with version 4.)
    let wide_answer = firmware.has_capability(MCC_UPDATE_11AX);
    match set_up(&mut driver, subsystem, wide_answer, log) {
        Some((own, rules)) => {
            driver.take_interrupts(log);
            Some(Running { driver, own, rules, wide_answer })
        }
        None => {
            stop(&card, device, log);
            None
        }
    }
}

/// Hands the firmware the block of radio settings for its SKU, and waits
/// for it to say it took them.
#[allow(clippy::too_many_arguments)]
fn give_settings(
    card: &Card,
    memory: &Memory,
    firmware: &Firmware,
    alive: &boot::Alive,
    hw_rev: u32,
    rf_id: u32,
    settings: Option<&[u8]>,
    receiver: &mut Receiver,
    log: &mut Vec<String>,
) -> bool {
    let Some(sku) = alive.sku.filter(|sku| *sku != [0; 3]) else {
        log.push(String::from("6. It didn't say which radio module it has, so it doesn't take radio settings."));
        return false;
    };
    let Some(file) = settings else {
        log.push(String::from("6. The radio settings file (.pnvm) isn't on the boot drive."));
        return false;
    };
    let blocks = match pnvm::parse(file) {
        Ok(blocks) => blocks,
        Err(why) => {
            log.push(format!("6. The radio settings file is there, but {why}."));
            return false;
        }
    };
    let mac_type = ((hw_rev >> 4) & 0xFFF) as u16;
    let radio_type = ((rf_id >> 12) & 0xFFF) as u16;
    let Some(block) = pnvm::find(&blocks, sku, mac_type, (radio_type != 0).then_some(radio_type)) else {
        log.push(format!("6. The radio settings file has nothing for this SKU and radio ({} blocks, none of them).", blocks.len()));
        return false;
    };
    let chunks: Vec<&[u8]> = block.sections.iter().map(|&(_, data)| data).collect();
    let size: usize = chunks.iter().map(|chunk| chunk.len()).sum();
    // In pieces (a table of their addresses), or in one block.
    let fragmented = firmware.has_capability(FRAGMENTED_PNVM);
    let address = if fragmented {
        let Some(table) = Block::new(boot::MAX_SECTIONS * 8) else { { log.push(String::from("6. No memory for the radio settings.")); return false; } };
        for (i, chunk) in chunks.iter().enumerate().take(boot::MAX_SECTIONS) {
            let Some(piece) = Block::holding(chunk) else { { log.push(String::from("6. No memory for the radio settings.")); return false; } };
            table.bytes()[i * 8..][..8].copy_from_slice(&piece.address.to_le_bytes());
            memory.extra.lock().push(piece);
        }
        let address = table.address;
        memory.extra.lock().push(table);
        address
    } else {
        if chunks.len() != 2 {
            log.push(format!("6. The radio settings come in {} pieces, and this firmware takes them as two.", chunks.len()));
            return false;
        }
        let Some(whole) = Block::holding(&chunks.concat()) else { { log.push(String::from("6. No memory for the radio settings.")); return false; } };
        let address = whole.address;
        memory.extra.lock().push(whole);
        address
    };
    boot::set_pnvm(memory.scratch.bytes(), address, size as u32);
    fence(SeqCst);
    if !card.write_prph(UREG_DOORBELL, DOORBELL_PNVM) {
        log.push(String::from("6. Couldn't ring the card's doorbell for its radio settings."));
        return false;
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
            true
        }
        None => {
            log.push(format!(
                "6. Gave it its radio settings{version}, but it didn't confirm within a second ({}; other messages: {}).",
                state(card, memory),
                if seen.is_empty() { String::from("none") } else { seen.join(", ") }
            ));
            false
        }
    }
}

/// Steps 7 and 8: the firmware finishes starting (and says what the card
/// has), then it's set up as a station, ready to scan. Returns the card's
/// address.
fn set_up(driver: &mut Driver, subsystem: u16, wide_answer: bool, log: &mut Vec<String>) -> Option<(Address, Option<Rules>)> {
    // 7. Its own setup, then what its NVM says.
    let begun = driver
        .command(setup::INIT_EXTENDED_CONFIG, &setup::init_extended_config())
        .and_then(|_| driver.command(setup::NVM_ACCESS_COMPLETE, &[0; 4]));
    if let Err(why) = begun {
        log.push(format!("7. Setting the firmware up: {why}."));
        return None;
    }
    if driver.notification((0, setup::INIT_COMPLETE), 2000).is_none() {
        let what = if driver.failed() { driver.error_report() } else { driver.others() };
        log.push(format!("7. The firmware didn't say it had finished starting ({what})."));
        return None;
    }
    let answer = match driver.command(setup::NVM_GET_INFO, &[0; 4]) {
        Ok(answer) => answer,
        Err(why) => {
            log.push(format!("7. The firmware finished starting, but asking what the card has: {why}."));
            return None;
        }
    };
    let Some(info) = setup::nvm_info(&answer) else {
        log.push(format!("7. The firmware finished starting, but its answer about the card ({} bytes) didn't read right.", answer.len()));
        return None;
    };
    let card = driver.card;
    let own = setup::address((card.read(0x388), card.read(0x38C)), (card.read(0x380), card.read(0x384)));
    let bands = match (info.band_24, info.band_5) {
        (true, true) => "2.4 and 5 GHz",
        (true, false) => "2.4 GHz only",
        (false, true) => "5 GHz only",
        (false, false) => "no bands it says",
    };
    let address: Vec<String> = own.iter().map(|b| format!("{b:02x}")).collect();
    log.push(format!(
        "7. The firmware finished starting. The card's address is {}; {bands}{}; antennas {:#x} to send, {:#x} to listen; {}.",
        address.join(":"),
        if info.wifi_6 { ", Wi-Fi 6" } else { "" },
        info.tx_antennas,
        info.rx_antennas,
        if info.lar { "it picks the country's rules itself" } else { "fixed country rules" }
    ));

    // 8. Station mode: the antennas (both, as its firmware and NVM allow),
    // Bluetooth sharing, the SoC's timing (the long-latency kind on HP's
    // laptops), temperature, power saving off; the country; the scan
    // configuration; a MAC and a link.
    let antennas = match info.tx_antennas & 0x3 {
        0 => 0x3,
        antennas => antennas,
    };
    let listen = match info.rx_antennas & 0x3 {
        0 => 0x3,
        antennas => antennas,
    };
    let long_latency = subsystem == 0x0094;
    let soc = if long_latency { setup::soc_config(true, 12_000) } else { setup::soc_config(false, 0) };
    let steps: [(&str, (u8, u8), Vec<u8>); 5] = [
        ("the antennas", setup::TX_ANTENNAS, setup::tx_antennas(antennas).to_vec()),
        ("sharing with Bluetooth", setup::BT_CONFIG, setup::bt_config().to_vec()),
        ("the chip's timing", setup::SOC_CONFIG, soc.to_vec()),
        ("temperature handling", setup::TEMPERATURE_THRESHOLDS, setup::temperature_thresholds().to_vec()),
        // (The card's own power saving on, as iwlwifi has it unless told
        // to stay awake: it powers down what it isn't using. Dozing while
        // in a network is the MAC's, set once joined.)
        ("power saving", setup::POWER_TABLE, setup::power_table(true).to_vec()),
    ];
    for (what, id, payload) in steps {
        if let Err(why) = driver.command(id, &payload) {
            log.push(format!("8. Setting up {what}: {why}."));
            return None;
        }
    }
    // The country: "the world" to start with; the firmware narrows it down
    // from what it hears. Its answer lists what each channel allows.
    let mut country = String::from("set by the card");
    let mut rules = None;
    if info.lar {
        match driver.command(scan::MCC_UPDATE, &scan::mcc_update()) {
            Ok(answer) => match scan::mcc_answer(&answer) {
                Some((status, code)) if status <= 1 => {
                    country = if code == [0, 0] || code == *b"00" || code == *b"ZZ" {
                        String::from("the world's rules")
                    } else {
                        format!("{}'s rules", String::from_utf8_lossy(&code))
                    };
                    rules = regulatory::rules(&answer, wide_answer);
                }
                Some((status, _)) => {
                    log.push(format!("8. Setting the country's rules: the firmware said no (status {status})."));
                    return None;
                }
                None => {
                    log.push(format!("8. Setting the country's rules: its answer ({} bytes) didn't read right.", answer.len()));
                    return None;
                }
            },
            Err(why) => {
                log.push(format!("8. Setting the country's rules: {why}."));
                return None;
            }
        }
    }
    let rest: [(&str, (u8, u8), Vec<u8>); 3] = [
        ("scanning", scan::SCAN_CONFIG, scan::scan_config(antennas, listen).to_vec()),
        ("its MAC", scan::MAC_CONFIG, scan::mac_config(&own).to_vec()),
        ("its link", scan::LINK_CONFIG, scan::link_config(&own).to_vec()),
    ];
    for (what, id, payload) in rest {
        if let Err(why) = driver.command(id, &payload) {
            log.push(format!("8. Setting up {what}: {why}."));
            return None;
        }
    }
    log.push(format!("8. Set up as a station ({country}{}).", if long_latency { ", the long-latency crystal" } else { "" }));
    log.push(match &rules {
        Some(rules) => format!("   {}.", rules.summary()),
        None => String::from("   No channel list from the firmware: probing on 2.4 GHz's 1 to 11 only, listening elsewhere, joining at 20 MHz."),
    });
    Some((own, rules))
}

/// The firmware capability saying MCC_UPDATE's answer is version 4.
const MCC_UPDATE_11AX: u32 = 89;

/// While the card interrupts: how it did before (to put back), and the
/// looks: how many times it had interrupted when the last one and this one
/// began, the messages taken before this one, and how many of the looks
/// that found frames each came with an interrupt.
struct Interrupts {
    before: pci::Interrupting,
    since: u32,
    start: u32,
    taken: u64,
    announced: u32,
}

/// A card that's running, set up as a station: Wi-Fi's thread keeps it.
pub struct Running {
    driver: Driver,
    own: Address,
    /// The country's rules the firmware gave (if it did).
    rules: Option<Rules>,
    wide_answer: bool,
}

impl Running {
    /// Scans for networks, saying how it went in `log`.
    pub fn scan(&mut self, log: &mut Vec<String>) -> Vec<Found> {
        scan_for_networks(&mut self.driver, &self.own, self.rules.as_ref(), log)
    }

    /// If the firmware has learned the country (from what it heard), asks
    /// for that country's rules, as Linux does, saying so in `log`.
    pub fn country_update(&mut self, log: &mut Vec<String>) {
        self.driver.pump();
        let Some((code, source)) = self.driver.country_learned.take() else { return };
        let name = String::from_utf8_lossy(&[(code >> 8) as u8, code as u8]).into_owned();
        match self.driver.command(scan::MCC_UPDATE, &regulatory::mcc_update(code, source)) {
            Ok(answer) => match regulatory::rules(&answer, self.wide_answer).filter(|r| r.status <= 1) {
                Some(rules) => {
                    log.push(format!("   The card learned the country ({name}): {}.", rules.summary()));
                    self.rules = Some(rules);
                }
                None => log.push(format!("   The card learned the country ({name}), but its rules' answer ({} bytes) didn't read right.", answer.len())),
            },
            Err(why) => log.push(format!("   The card learned the country ({name}), but asking for its rules: {why}.")),
        }
    }

    /// Whether the firmware has stopped (an error it reported).
    pub fn failed(&self) -> bool {
        self.driver.failed()
    }

    /// The firmware's error logs, after it's stopped.
    pub fn error_report(&self) -> String {
        self.driver.error_report()
    }

    /// Stops the card (it can be started again), its interrupts off first.
    pub fn stop(mut self, log: &mut Vec<String>) {
        self.driver.drop_interrupts();
        stop(&self.driver.card, &self.driver.device, log);
    }

    /// Before a look at the card: what it raised, acknowledged (all but its
    /// errors, which `failed` reads), as iwlwifi's `iwl_pcie_irq_handler`
    /// does: INT, then FH_INT_STATUS's receive and send bits; and the
    /// periodic interrupt as a one-shot, 8 ms after real frames, for any
    /// the card hadn't yet said were written when it interrupted.
    pub fn heard(&mut self) {
        let driver = &mut self.driver;
        let Some(interrupts) = driver.interrupts.as_mut() else { return };
        interrupts.since = interrupts.start;
        interrupts.start = HEARD.load(SeqCst);
        interrupts.taken = driver.taken;
        let card = driver.card;
        let raised = card.read(INT);
        if raised == u32::MAX {
            return;
        }
        card.write(INT, (raised | !RUNNING_CAUSES) & !INT_ERRORS);
        if raised & (INT_FH_RX | INT_SW_RX) != 0 {
            card.write(FH_INT_STATUS, FH_RX_CAUSES);
        }
        if raised & INT_RX_PERIODIC != 0 || raised & (INT_FH_RX | INT_SW_RX) != 0 {
            card.write8(INT_PERIODIC, PERIODIC_OFF);
            if raised & (INT_FH_RX | INT_SW_RX) != 0 {
                card.write8(INT_PERIODIC, PERIODIC_8MS);
            }
        }
        if raised & INT_FH_TX != 0 {
            card.write(FH_INT_STATUS, FH_TX_CAUSES);
        }
    }

    /// After a look: its interrupts on again (the handler turned them off),
    /// and whether the frames it found came with one: an interrupt since
    /// the last look began, or within `ANNOUNCED_WITHIN` ms. One that came
    /// without gives up on them for good. Says so when they've proved
    /// themselves, or been given up on.
    pub fn listened(&mut self) -> Option<String> {
        let driver = &mut self.driver;
        let interrupts = driver.interrupts.as_mut()?;
        driver.card.write(INT_MASK, RUNNING_CAUSES);
        if driver.taken == interrupts.taken {
            return None;
        }
        let since = interrupts.since;
        let announced = HEARD.load(SeqCst) != since || wait(ANNOUNCED_WITHIN, || HEARD.load(SeqCst) != since).is_some();
        if announced {
            interrupts.announced = interrupts.announced.saturating_add(1);
            ANNOUNCED.store(interrupts.announced, SeqCst);
            return (interrupts.announced == TRUST_AFTER).then(|| {
                format!("   Interrupts proved themselves: {TRUST_AFTER} lots of frames in a row each came with one, so when it's quiet the card is looked at every 100 ms, or when it interrupts.")
            });
        }
        let after = interrupts.announced;
        GAVE_UP.store(true, SeqCst);
        driver.drop_interrupts();
        Some(format!(
            "   Interrupts given up on: frames came that no interrupt announced (after {after} lots that did), so the card is looked at by the clock from now on (every 10 ms when quiet in a network)."
        ))
    }

    /// How long Wi-Fi's thread may leave the card when it's quiet (ms):
    /// `by_clock` until its interrupts have proved themselves, then 100.
    pub fn patience(&self, by_clock: u64) -> u64 {
        match &self.driver.interrupts {
            Some(interrupts) if interrupts.announced >= TRUST_AFTER => 100,
            _ => by_clock,
        }
    }

    /// Its interrupts switched off and set up again, from nothing raised
    /// (leaving a network): what they've proved so far stands.
    pub fn interrupts_again(&mut self) {
        let driver = &mut self.driver;
        if driver.interrupts.is_none() {
            return;
        }
        let card = driver.card;
        card.write(INT_MASK, 0);
        card.write8(INT_PERIODIC, PERIODIC_OFF);
        card.write(INT, !INT_ERRORS);
        card.write(FH_INT_STATUS, FH_RX_CAUSES | FH_TX_CAUSES);
        driver.pump();
        if let Some(interrupts) = driver.interrupts.as_mut() {
            let heard = HEARD.load(SeqCst);
            (interrupts.since, interrupts.start, interrupts.taken) = (heard, heard, driver.taken);
        }
        card.write(INT_MASK, RUNNING_CAUSES);
    }
}

/// A network the scan found: what its router announced, and how strongly
/// it was heard (dBm).
#[derive(Clone)]
pub struct Found {
    pub network: Network,
    pub signal: i8,
}

/// Scans the channels the country's rules allow (`own` is the card's
/// address), probing only where they let us, saying what it found in `log`.
fn scan_for_networks(driver: &mut Driver, own: &Address, rules: Option<&Rules>, log: &mut Vec<String>) -> Vec<Found> {
    let channels = match rules {
        Some(rules) if !rules.scan_channels().is_empty() => rules.scan_channels(),
        _ => scan::channels(),
    };
    driver.frames.clear();
    driver.collecting = true;
    let started = interrupts::ticks();
    if let Err(why) = driver.command(scan::SCAN_REQUEST, &scan::scan_request(own, &channels)) {
        log.push(format!("9. The scan didn't start: {why}."));
        return Vec::new();
    }
    // Done when the firmware says so (Linux gives it 30 seconds).
    let done = driver.notification((0, scan::SCAN_COMPLETE), 20_000);
    driver.collecting = false;
    let ms = (interrupts::ticks() - started) * 1000 / interrupts::TIMER_HZ;
    let heard = driver.frames.len();
    // One entry per router (its strongest), from beacons and probe answers.
    let mut found: Vec<Found> = Vec::new();
    for frame in driver.frames.drain(..) {
        let Some(network) = ieee80211::network(&frame.frame) else { continue };
        let signal = frame.signal.unwrap_or(-100);
        match found.iter_mut().find(|f| f.network.bssid == network.bssid) {
            Some(known) if known.signal < signal => known.signal = signal,
            Some(_) => {}
            None => found.push(Found { network, signal }),
        }
    }
    found.sort_by_key(|f| -(f.signal as i32));
    let how = match done.as_deref().and_then(scan::scan_complete) {
        Some((_, 1)) => String::from("the scan finished"),
        Some((_, status)) => format!("the scan ended (status {status})"),
        None if driver.failed() => format!("the firmware stopped during the scan ({})", driver.error_report()),
        None => format!("the scan didn't say it finished within 20 seconds ({})", driver.others()),
    };
    // Names, not the routers' addresses: the report may be shared.
    let mut names: Vec<String> = Vec::new();
    for f in &found {
        let name = if f.network.ssid.is_empty() { String::from("(hidden)") } else { f.network.name() };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let probed = channels.iter().filter(|&&(_, _, probe)| probe).count();
    log.push(format!(
        "9. Scanned {} channels ({probed} probed, the rest listened on) in {ms} ms ({how}): heard {heard} frames, {} routers, {} networks{}",
        channels.len(),
        found.len(),
        names.len(),
        if names.is_empty() { String::from(".") } else { format!(": {}.", names.join(", ")) }
    ));
    for f in &found {
        let band = if f.network.channel > 14 { "5 GHz" } else { "2.4 GHz" };
        let name = if f.network.ssid.is_empty() { String::from("(hidden)") } else { f.network.name() };
        // (A TKIP group cipher is a WPA/WPA2 mixed-mode router.)
        let group = if f.network.group_cipher == Cipher::Tkip && f.network.security != Security::Open { " (group frames TKIP)" } else { "" };
        // What it runs: Wi-Fi 5 or 4, and how wide.
        let kind = if f.network.vht.is_some() && f.network.channel > 14 {
            format!(", Wi-Fi 5 ({} MHz)", f.network.router_width().mhz())
        } else if f.network.ht_in_use().is_some() {
            format!(", Wi-Fi 4 ({} MHz)", f.network.router_width().mhz())
        } else {
            String::new()
        };
        let radar = if rules.is_some_and(|r| r.channel(f.network.channel).is_some_and(|c| c.radar())) { ", a radar channel" } else { "" };
        log.push(format!("   {name}: channel {} ({band}{radar}), {}{group}{kind}, {} dBm", f.network.channel, f.network.security.name(), f.signal));
    }
    found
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
        "   Then stopped the card and switched off its access to memory{}.",
        match (receiving_stopped, master_stopped) {
            (true, true) => "",
            (false, true) => " (its receiving didn't say it had stopped)",
            (true, false) => " (it didn't say its memory access had stopped)",
            (false, false) => " (it didn't confirm its receiving or memory access had stopped)",
        }
    ));
}
