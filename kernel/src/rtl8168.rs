//! Realtek's gigabit Ethernet controllers, the RTL8111/8168 family: the
//! wired network in a great many laptops and desktop boards.
//!
//! As with the e1000, frames go through rings of 16-byte descriptors, each
//! pointing at a buffer. A descriptor belongs to the card while its OWN bit
//! is set: we set it to hand one over, and the card clears it when it has
//! sent the frame or put one in. We poll rather than take interrupts.
//!
//! Newer chips (the 8168G of 2013 and everything since) can be run by
//! firmware too ("out of band" management), keep incoming frames behind a
//! gate until told otherwise, and reach their PHY (the part that drives the
//! cable) through a different window, so they take more setting up. That
//! follows what Linux's r8169 driver does, less its power saving tweaks.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

use crate::{interrupts, memory, pci, scheduler};

// Registers.
const MAC0: u64 = 0x00;
const MAR0: u64 = 0x08;
const TX_DESC_LOW: u64 = 0x20;
const TX_DESC_HIGH: u64 = 0x24;
const CHIP_CMD: u64 = 0x37;
const TX_POLL: u64 = 0x38;
const INTR_MASK: u64 = 0x3C;
const INTR_STATUS: u64 = 0x3E;
const TX_CONFIG: u64 = 0x40;
const RX_CONFIG: u64 = 0x44;
const CFG9346: u64 = 0x50;
const PHYAR: u64 = 0x60;
const PHY_STATUS: u64 = 0x6C;
const PMCH: u64 = 0x6F;
const ERIDR: u64 = 0x70;
const ERIAR: u64 = 0x74;
const OCPDR: u64 = 0xB0;
const GPHY_OCP: u64 = 0xB8;
const MCU: u64 = 0xD3;
const RX_MAX_SIZE: u64 = 0xDA;
const CPLUS_CMD: u64 = 0xE0;
const INTR_MITIGATE: u64 = 0xE2;
const RX_DESC_LOW: u64 = 0xE4;
const RX_DESC_HIGH: u64 = 0xE8;
const MAX_TX_PACKET: u64 = 0xEC;
const MISC: u64 = 0xF0;

// CHIP_CMD bits.
const STOP_REQUEST: u8 = 1 << 7;
const RESET: u8 = 1 << 4;
const RX_ENABLE: u8 = 1 << 3;
const TX_ENABLE: u8 = 1 << 2;
/// TX_POLL: send what's in the normal priority ring.
const POLL_NORMAL: u8 = 1 << 6;
// CFG9346: lets the configuration registers be written.
const UNLOCK: u8 = 0xC0;
const LOCK: u8 = 0x00;
// RX_CONFIG: frames to us, and to everyone.
const ACCEPT_MY_ADDRESS: u32 = 1 << 1;
const ACCEPT_BROADCAST: u32 = 1 << 3;
// MISC and MCU bits on newer chips.
const RXDV_GATE: u32 = 1 << 19;
const LINK_LIST_READY: u32 = 1 << 24;
const NOW_IS_OOB: u8 = 1 << 7;
/// The busy/done flag of the indirect access registers (PHYAR, ERIAR,
/// OCPDR, GPHY_OCP).
const FLAG: u32 = 1 << 31;
// CPLUS_CMD: what may be kept of it (Linux's CPCMD_MASK), less VLAN tag
// stripping, so frames arrive whole.
const CPLUS_KEEP: u16 = 1 << 13 | 1 << 5 | 0b11;

// Descriptor bits.
const OWN: u32 = 1 << 31;
const END_OF_RING: u32 = 1 << 30;
const FIRST: u32 = 1 << 29;
const LAST: u32 = 1 << 28;
const RX_ERROR: u32 = 1 << 21;

// PHY registers and bits (standard MII).
const BMCR: u32 = 0;
const BMCR_RESET: u16 = 1 << 15;
const BMCR_AUTONEG: u16 = 1 << 12;
const BMCR_POWER_DOWN: u16 = 1 << 11;

/// Descriptors in each ring, and the size of each buffer (two per page).
/// More than a whole TCP window's worth of segments (64 KiB is 45), so a
/// burst from the other end fits even if the network thread is slow to
/// come round (TCP here keeps only what arrives in order, so one dropped
/// frame stalls a download until it's sent again). A ring is one page.
const COUNT: usize = 256;
const BUFFER: usize = 2048;

/// The Realtek chips this driver knows, by PCI device ID: the 8168 and
/// boards' variants of it, and Killer's E2500 and E2600, which are 8168s.
const DEVICES: [u16; 5] = [0x8168, 0x8161, 0x8162, 0x2502, 0x2600];

pub struct Rtl8168 {
    base: u64,
    pub mac: [u8; 6],
    /// The chip's version, from TX_CONFIG.
    pub chip: u16,
    /// An 8168G or later.
    newer: bool,
    rx_ring: u64,
    tx_ring: u64,
    rx_buffers: Vec<u64>,
    tx_buffers: Vec<u64>,
    rx_next: usize,
    tx_next: usize,
    pub errors: u64,
}

/// Whether `device` is a Realtek network chip this driver can run.
pub fn supports(device: &pci::Device) -> bool {
    device.vendor == 0x10EC && DEVICES.contains(&device.device)
}

/// Waits up to a few milliseconds for `done`.
fn wait(done: impl Fn() -> bool) -> bool {
    let until = interrupts::ticks() + 3 * interrupts::TIMER_HZ / 1000 + 1;
    while interrupts::ticks() < until {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    done()
}

fn valid(mac: &[u8; 6]) -> bool {
    *mac != [0; 6] && *mac != [0xFF; 6] && mac[0] & 1 == 0
}

impl Rtl8168 {
    fn read8(&self, register: u64) -> u8 {
        unsafe { ((self.base + register) as *const u8).read_volatile() }
    }
    fn write8(&self, register: u64, value: u8) {
        unsafe { ((self.base + register) as *mut u8).write_volatile(value) }
    }
    fn read16(&self, register: u64) -> u16 {
        unsafe { ((self.base + register) as *const u16).read_volatile() }
    }
    fn write16(&self, register: u64, value: u16) {
        unsafe { ((self.base + register) as *mut u16).write_volatile(value) }
    }
    fn read32(&self, register: u64) -> u32 {
        unsafe { ((self.base + register) as *const u32).read_volatile() }
    }
    fn write32(&self, register: u64, value: u32) {
        unsafe { ((self.base + register) as *mut u32).write_volatile(value) }
    }

    /// One of the MAC's own "OCP" registers (newer chips).
    fn mac_ocp_read(&self, register: u32) -> u16 {
        self.write32(OCPDR, register << 15);
        self.read32(OCPDR) as u16
    }
    fn mac_ocp_modify(&self, register: u32, clear: u16, set: u16) {
        let value = (self.mac_ocp_read(register) & !clear) | set;
        self.write32(OCPDR, FLAG | register << 15 | value as u32);
    }

    /// A register in the chip's "ERI" space, a word at a time.
    fn eri_read(&self, address: u32) -> u32 {
        self.write32(ERIAR, 0xF << 12 | address);
        wait(|| self.read32(ERIAR) & FLAG != 0);
        self.read32(ERIDR)
    }
    /// Writes the bytes of an ERI word that `bytes` picks (bit 0 the
    /// lowest byte).
    fn eri_write(&self, address: u32, bytes: u32, value: u32) {
        self.write32(ERIDR, value);
        self.write32(ERIAR, FLAG | bytes << 12 | address);
        wait(|| self.read32(ERIAR) & FLAG == 0);
    }

    /// A PHY register: through PHYAR on older chips, and on newer ones
    /// through the PHY's OCP window, where standard register `r` is at
    /// 0xA400 + 2r.
    fn phy_read(&self, register: u32) -> Option<u16> {
        let (port, command) = if self.newer { (GPHY_OCP, (0xA400 + register * 2) << 15) } else { (PHYAR, (register & 0x1F) << 16) };
        self.write32(port, command);
        wait(|| self.read32(port) & FLAG != 0).then(|| self.read32(port) as u16)
    }
    fn phy_write(&self, register: u32, value: u16) -> bool {
        let (port, command) = if self.newer { (GPHY_OCP, (0xA400 + register * 2) << 15) } else { (PHYAR, (register & 0x1F) << 16) };
        self.write32(port, FLAG | command | value as u32);
        wait(|| self.read32(port) & FLAG == 0)
    }

    pub fn init(device: &pci::Device) -> Result<Rtl8168, String> {
        device.power_on();
        device.enable_memory_and_dma();
        // Its registers are in the first memory range (the first is I/O ports).
        let registers = (0..6).find_map(|i| device.bar(i).filter(|&bar| bar != 0)).ok_or("it has no registers")?;
        let base = memory::map_device_memory(registers, 0x1000).ok_or("its registers couldn't be mapped")?;
        let memory_error = || String::from("there wasn't the memory for it");
        let mut card = Rtl8168 {
            base,
            mac: [0; 6],
            chip: 0,
            newer: false,
            rx_ring: memory::allocate_zeroed_frame().ok_or_else(memory_error)?,
            tx_ring: memory::allocate_zeroed_frame().ok_or_else(memory_error)?,
            rx_buffers: Vec::with_capacity(COUNT),
            tx_buffers: Vec::with_capacity(COUNT),
            rx_next: 0,
            tx_next: 0,
            errors: 0,
        };
        let chip = ((card.read32(TX_CONFIG) >> 20) & 0x7CF) as u16;
        if chip == 0x7CF {
            return Err(String::from("it isn't answering (its registers read all ones)"));
        }
        card.chip = chip;
        card.newer = chip >= 0x4C0;
        // The 8168E-VL and later ("evl" in Linux) handle FIFOs themselves.
        let evl_or_later = card.newer || matches!(chip, 0x2C8 | 0x480 | 0x481 | 0x488);

        card.write16(INTR_MASK, 0);
        card.write16(INTR_STATUS, 0xFFFF);
        if card.newer {
            // Take the chip from the firmware: hold incoming frames back,
            // stop, leave out-of-band mode, and let the MAC's shared FIFO
            // settle.
            card.write32(MISC, card.read32(MISC) | RXDV_GATE);
            card.write8(CHIP_CMD, card.read8(CHIP_CMD) & !(TX_ENABLE | RX_ENABLE));
            scheduler::sleep(1);
            card.write8(MCU, card.read8(MCU) & !NOW_IS_OOB);
            card.mac_ocp_modify(0xE8DE, 1 << 14, 0);
            wait(|| card.read32(MISC) & LINK_LIST_READY != 0);
            card.mac_ocp_modify(0xE8DE, 0, 1 << 15);
            wait(|| card.read32(MISC) & LINK_LIST_READY != 0);
            // The PLL on (8168G-2 and later).
            if !matches!(chip, 0x4C0 | 0x4C1 | 0x509) {
                card.write8(PMCH, card.read8(PMCH) | 0xC0);
            }
            scheduler::sleep(2);
        } else {
            card.write8(CHIP_CMD, card.read8(CHIP_CMD) | STOP_REQUEST);
            scheduler::sleep(1);
        }
        card.write8(CHIP_CMD, RESET);
        let until = interrupts::ticks() + 100 * interrupts::TIMER_HZ / 1000;
        while card.read8(CHIP_CMD) & RESET != 0 {
            if interrupts::ticks() > until {
                return Err(String::from("it didn't finish resetting"));
            }
            core::hint::spin_loop();
        }

        // Its address: in the MAC registers, or on newer chips perhaps only
        // in ERI space, from where it goes into the registers so the chip
        // knows which frames are ours.
        card.mac = core::array::from_fn(|i| card.read8(MAC0 + i as u64));
        if !valid(&card.mac) && evl_or_later {
            let [a, b, c, d] = card.eri_read(0xE0).to_le_bytes();
            let [e, f, _, _] = card.eri_read(0xE4).to_le_bytes();
            card.mac = [a, b, c, d, e, f];
            card.write8(CFG9346, UNLOCK);
            card.write32(MAC0 + 4, u32::from_le_bytes([e, f, 0, 0]));
            card.write32(MAC0, u32::from_le_bytes([a, b, c, d]));
            card.write8(CFG9346, LOCK);
        }
        if !valid(&card.mac) {
            return Err(format!("it has no address (it says {})", crate::net::mac_text(&card.mac)));
        }

        // The PHY: on, reset, and negotiating the speed with the other end.
        let control = card.phy_read(BMCR).ok_or("its PHY didn't answer")?;
        if control & BMCR_POWER_DOWN != 0 {
            card.phy_write(BMCR, control & !BMCR_POWER_DOWN);
        }
        card.phy_write(BMCR, BMCR_RESET | BMCR_AUTONEG);
        let until = interrupts::ticks() + 600 * interrupts::TIMER_HZ / 1000;
        while card.phy_read(BMCR).is_some_and(|c| c & BMCR_RESET != 0) && interrupts::ticks() < until {
            scheduler::sleep(5);
        }

        // Buffers, two to a page, and the rings describing them. The last
        // descriptor of each ring says so; receive descriptors start out
        // the card's, transmit ones ours.
        for _ in 0..COUNT / 2 {
            let page = memory::allocate_zeroed_frame().ok_or_else(memory_error)?;
            card.rx_buffers.extend([page, page + BUFFER as u64]);
            let page = memory::allocate_zeroed_frame().ok_or_else(memory_error)?;
            card.tx_buffers.extend([page, page + BUFFER as u64]);
        }
        for i in 0..COUNT {
            let end = if i == COUNT - 1 { END_OF_RING } else { 0 };
            card.set_descriptor(card.rx_ring, i, OWN | end | BUFFER as u32, card.rx_buffers[i]);
            card.set_descriptor(card.tx_ring, i, end, card.tx_buffers[i]);
        }

        // Start it.
        card.write8(CFG9346, UNLOCK);
        card.write8(MAX_TX_PACKET, if evl_or_later { 0x27 } else { 0x3B });
        if card.newer {
            // FIFO sizes and when to ask the other end to pause, as Linux
            // sets them for every chip since the 8168G; then reset the
            // packet filter, and open the gate.
            card.eri_write(0xC8, 0b1111, 0x08 << 16 | 0x02);
            card.eri_write(0xE8, 0b1111, 0x10 << 16 | 0x06);
            let (low, high) = if matches!(chip, 0x502 | 0x54A | 0x54B) { (0x2F, 0x5F) } else { (0x38, 0x48) };
            card.eri_write(0xCC, 0b0001, low);
            card.eri_write(0xD0, 0b0001, high);
            card.eri_write(0xDC, 0b1111, card.eri_read(0xDC) & !1);
            card.eri_write(0xDC, 0b1111, card.eri_read(0xDC) | 1);
            card.write32(MISC, card.read32(MISC) & !RXDV_GATE);
        }
        card.write16(CPLUS_CMD, card.read16(CPLUS_CMD) & CPLUS_KEEP);
        card.write16(INTR_MITIGATE, 0);
        card.write16(RX_MAX_SIZE, BUFFER as u16);
        // The high halves first, which some boards need.
        card.write32(TX_DESC_HIGH, (card.tx_ring >> 32) as u32);
        card.write32(TX_DESC_LOW, card.tx_ring as u32);
        card.write32(RX_DESC_HIGH, (card.rx_ring >> 32) as u32);
        card.write32(RX_DESC_LOW, card.rx_ring as u32);
        card.write8(CFG9346, LOCK);
        card.read8(CHIP_CMD);
        card.write8(CHIP_CMD, TX_ENABLE | RX_ENABLE);
        // Receiving: as much at a time as the bus allows, and the
        // interrupt and early-receive settings Linux uses for each family.
        let receive_settings: u32 = match chip {
            _ if card.newer => 1 << 15 | 1 << 14 | 1 << 11,
            0x3C0..=0x3CF | 0x2C8 | 0x480..=0x48F => 1 << 15 | 1 << 14,
            0x300 | 0x380 => 7 << 13,
            _ => 1 << 15,
        };
        card.write32(RX_CONFIG, receive_settings | 7 << 8 | ACCEPT_BROADCAST | ACCEPT_MY_ADDRESS);
        // Sending: unlimited DMA bursts, the standard gap between frames.
        card.write32(TX_CONFIG, 7 << 8 | 3 << 24 | if evl_or_later { 1 << 7 } else { 0 });
        card.write32(MAR0, 0);
        card.write32(MAR0 + 4, 0);
        Ok(card)
    }

    fn descriptor(ring: u64, index: usize) -> u64 {
        memory::phys_to_virt(ring) + index as u64 * 16
    }

    /// Sets a descriptor: its buffer, then its flags (OWN last).
    fn set_descriptor(&self, ring: u64, index: usize, flags: u32, buffer: u64) {
        let descriptor = Self::descriptor(ring, index);
        unsafe {
            ((descriptor + 8) as *mut u64).write_volatile(buffer);
            ((descriptor + 4) as *mut u32).write_volatile(0);
            fence(Ordering::SeqCst);
            (descriptor as *mut u32).write_volatile(flags);
        }
    }

    /// What the chip is, for people.
    pub fn name(&self) -> String {
        let family = match self.chip {
            0x541 => "RTL8111H",
            0x6C0 => "RTL8111K",
            0x4C0 | 0x4C1 | 0x509 | 0x5C8 => "RTL8111G",
            0x502 => "RTL8111EP",
            0x54A | 0x54B => "RTL8117",
            0x480..=0x48F => "RTL8111F",
            0x2C0..=0x2CF => "RTL8111E",
            0x280..=0x28F => "RTL8111D",
            0x3C0..=0x3CF => "RTL8111C",
            0x300 | 0x380 => "RTL8111B",
            _ => "RTL8111/8168",
        };
        format!("Realtek {family} Ethernet (chip {:#05x})", self.chip)
    }

    /// Whether the cable is in (the link is up).
    pub fn link_up(&self) -> bool {
        self.read8(PHY_STATUS) & 0x02 != 0
    }

    /// The link's speed, such as "1 Gb/s", if it's up.
    pub fn speed(&self) -> Option<&'static str> {
        let status = self.read8(PHY_STATUS);
        (status & 0x02 != 0).then_some(match status {
            _ if status & 0x10 != 0 => "1 Gb/s",
            _ if status & 0x08 != 0 => "100 Mb/s",
            _ => "10 Mb/s",
        })
    }

    /// Sends one Ethernet frame. Drops it if every slot is still busy.
    pub fn send(&mut self, frame: &[u8]) {
        let frame = &frame[..frame.len().min(BUFFER)];
        let descriptor = Self::descriptor(self.tx_ring, self.tx_next);
        if unsafe { (descriptor as *const u32).read_volatile() } & OWN != 0 {
            return; // the ring is full
        }
        let buffer = memory::phys_to_virt(self.tx_buffers[self.tx_next]) as *mut u8;
        // Short frames are padded to Ethernet's minimum of 60 bytes.
        let length = frame.len().max(60);
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buffer, frame.len());
            core::ptr::write_bytes(buffer.add(frame.len()), 0, length - frame.len());
        }
        let end = if self.tx_next == COUNT - 1 { END_OF_RING } else { 0 };
        self.set_descriptor(self.tx_ring, self.tx_next, OWN | end | FIRST | LAST | length as u32, self.tx_buffers[self.tx_next]);
        self.tx_next = (self.tx_next + 1) % COUNT;
        self.write8(TX_POLL, POLL_NORMAL);
    }

    /// The next frame that came in, if any.
    pub fn receive(&mut self) -> Option<Vec<u8>> {
        // We don't take interrupts, but some chips stall with them pending.
        self.write16(INTR_STATUS, 0xFFFF);
        loop {
            let index = self.rx_next;
            let descriptor = Self::descriptor(self.rx_ring, index);
            let status = unsafe { (descriptor as *const u32).read_volatile() };
            if status & OWN != 0 {
                return None;
            }
            fence(Ordering::SeqCst);
            // Whole frames only (a frame too big for one buffer is dropped),
            // less the 4-byte checksum at the end.
            let whole = status & (FIRST | LAST) == FIRST | LAST && status & RX_ERROR == 0;
            let length = ((status & 0x3FFF) as usize).saturating_sub(4).min(BUFFER);
            let frame = whole.then(|| {
                let buffer = memory::phys_to_virt(self.rx_buffers[index]) as *const u8;
                unsafe { core::slice::from_raw_parts(buffer, length) }.to_vec()
            });
            // Hand the slot back to the card.
            let end = if index == COUNT - 1 { END_OF_RING } else { 0 };
            self.set_descriptor(self.rx_ring, index, OWN | end | BUFFER as u32, self.rx_buffers[index]);
            self.rx_next = (index + 1) % COUNT;
            match frame {
                Some(frame) => return Some(frame),
                None => self.errors += 1,
            }
        }
    }
}
