//! Intel's gigabit Ethernet controllers (the 8254x "e1000" family): what
//! QEMU emulates by default, and a close relative of many real Intel
//! network chips.
//!
//! Frames go out through a ring of transmit descriptors and come in
//! through a ring of receive descriptors, each pointing at a buffer the
//! card reads or fills by DMA. We poll rather than take interrupts.

use alloc::vec::Vec;

use crate::{interrupts, memory, pci};

const CTRL: u64 = 0x0000;
const STATUS: u64 = 0x0008;
const EERD: u64 = 0x0014;
const IMC: u64 = 0x00D8;
const RCTL: u64 = 0x0100;
const TCTL: u64 = 0x0400;
const TIPG: u64 = 0x0410;
const RDBAL: u64 = 0x2800;
const RDBAH: u64 = 0x2804;
const RDLEN: u64 = 0x2808;
const RDH: u64 = 0x2810;
const RDT: u64 = 0x2818;
const TDBAL: u64 = 0x3800;
const TDBAH: u64 = 0x3804;
const TDLEN: u64 = 0x3808;
const TDH: u64 = 0x3810;
const TDT: u64 = 0x3818;
const MTA: u64 = 0x5200;
const RAL: u64 = 0x5400;
const RAH: u64 = 0x5404;

const CTRL_SLU: u32 = 1 << 6;
const CTRL_RST: u32 = 1 << 26;
const RCTL_EN: u32 = 1 << 1;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const CMD_EOP: u8 = 1 << 0;
const CMD_IFCS: u8 = 1 << 1;
const CMD_RS: u8 = 1 << 3;
const DONE: u8 = 1 << 0;

/// Descriptors in each ring, and the size of each buffer (two per page).
/// More than a whole TCP window's worth of segments (64 KiB is 45), so a
/// burst from the other end fits even if the network thread is slow to
/// come round (TCP here keeps only what arrives in order, so one dropped
/// frame stalls a download until it's sent again). A ring is one page.
const COUNT: usize = 256;
const BUFFER: usize = 2048;

/// The Intel network cards this driver knows: 82540EM (QEMU's default),
/// 82545EM, 82544GC, 82541PI, 82543GC.
const DEVICES: [u16; 6] = [0x100E, 0x100F, 0x1004, 0x1008, 0x107C, 0x1076];

pub struct E1000 {
    base: u64,
    pub mac: [u8; 6],
    rx_ring: u64,
    tx_ring: u64,
    rx_buffers: Vec<u64>,
    tx_buffers: Vec<u64>,
    rx_next: usize,
    tx_next: usize,
}

fn read(base: u64, register: u64) -> u32 {
    unsafe { ((base + register) as *const u32).read_volatile() }
}

fn write(base: u64, register: u64, value: u32) {
    unsafe { ((base + register) as *mut u32).write_volatile(value) }
}

/// Whether `device` is an Intel network card this driver can run.
pub fn supports(device: &pci::Device) -> bool {
    device.vendor == 0x8086 && DEVICES.contains(&device.device)
}

impl E1000 {
    pub fn init(device: &pci::Device) -> Option<E1000> {
        let registers = device.bar(0)?;
        device.enable_memory_and_dma();
        let base = memory::map_device_memory(registers, 128 * 1024)?;

        // Reset, then bring the link up.
        write(base, IMC, u32::MAX);
        write(base, CTRL, read(base, CTRL) | CTRL_RST);
        let until = interrupts::ticks() + 20;
        while read(base, CTRL) & CTRL_RST != 0 && interrupts::ticks() < until {
            core::hint::spin_loop();
        }
        write(base, IMC, u32::MAX);
        write(base, CTRL, read(base, CTRL) | CTRL_SLU);

        let mac = read_mac(base);
        for i in 0..128 {
            write(base, MTA + i * 4, 0);
        }

        // Receive buffers, two to a page, and the ring describing them.
        let rx_ring = memory::allocate_zeroed_frame()?;
        let tx_ring = memory::allocate_zeroed_frame()?;
        let mut rx_buffers = Vec::with_capacity(COUNT);
        let mut tx_buffers = Vec::with_capacity(COUNT);
        for _ in 0..COUNT / 2 {
            let page = memory::allocate_zeroed_frame()?;
            rx_buffers.extend([page, page + BUFFER as u64]);
            let page = memory::allocate_zeroed_frame()?;
            tx_buffers.extend([page, page + BUFFER as u64]);
        }
        for (i, &buffer) in rx_buffers.iter().enumerate() {
            let descriptor = memory::phys_to_virt(rx_ring) + i as u64 * 16;
            unsafe { (descriptor as *mut u64).write_volatile(buffer) };
        }
        for (i, &buffer) in tx_buffers.iter().enumerate() {
            let descriptor = memory::phys_to_virt(tx_ring) + i as u64 * 16;
            unsafe {
                (descriptor as *mut u64).write_volatile(buffer);
                // Marked done, so every slot starts free.
                ((descriptor + 12) as *mut u8).write_volatile(DONE);
            }
        }

        write(base, RDBAL, rx_ring as u32);
        write(base, RDBAH, (rx_ring >> 32) as u32);
        write(base, RDLEN, (COUNT * 16) as u32);
        write(base, RDH, 0);
        write(base, RDT, COUNT as u32 - 1);
        write(base, RCTL, RCTL_EN | RCTL_BAM | RCTL_SECRC);

        write(base, TDBAL, tx_ring as u32);
        write(base, TDBAH, (tx_ring >> 32) as u32);
        write(base, TDLEN, (COUNT * 16) as u32);
        write(base, TDH, 0);
        write(base, TDT, 0);
        write(base, TCTL, TCTL_EN | TCTL_PSP | 0x10 << 4 | 0x40 << 12);
        write(base, TIPG, 0x0060_200A);

        Some(E1000 { base, mac, rx_ring, tx_ring, rx_buffers, tx_buffers, rx_next: 0, tx_next: 0 })
    }

    /// Whether the cable is in (the link is up).
    pub fn link_up(&self) -> bool {
        read(self.base, STATUS) & 2 != 0
    }

    /// Sends one Ethernet frame. Drops it if every slot is still busy.
    pub fn send(&mut self, frame: &[u8]) {
        let frame = &frame[..frame.len().min(BUFFER)];
        let descriptor = memory::phys_to_virt(self.tx_ring) + self.tx_next as u64 * 16;
        unsafe {
            if ((descriptor + 12) as *const u8).read_volatile() & DONE == 0 {
                return; // the ring is full
            }
            let buffer = memory::phys_to_virt(self.tx_buffers[self.tx_next]) as *mut u8;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buffer, frame.len());
            // Short frames are padded to Ethernet's minimum of 60 bytes.
            let length = frame.len().max(60);
            core::ptr::write_bytes(buffer.add(frame.len()), 0, length - frame.len());
            ((descriptor + 8) as *mut u16).write_volatile(length as u16);
            ((descriptor + 11) as *mut u8).write_volatile(CMD_EOP | CMD_IFCS | CMD_RS);
            ((descriptor + 12) as *mut u8).write_volatile(0);
        }
        self.tx_next = (self.tx_next + 1) % COUNT;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write(self.base, TDT, self.tx_next as u32);
    }

    /// The next frame that came in, if any.
    pub fn receive(&mut self) -> Option<Vec<u8>> {
        let descriptor = memory::phys_to_virt(self.rx_ring) + self.rx_next as u64 * 16;
        let status = unsafe { ((descriptor + 12) as *const u8).read_volatile() };
        if status & DONE == 0 {
            return None;
        }
        let length = unsafe { ((descriptor + 8) as *const u16).read_volatile() } as usize;
        let buffer = memory::phys_to_virt(self.rx_buffers[self.rx_next]) as *const u8;
        let frame = unsafe { core::slice::from_raw_parts(buffer, length.min(BUFFER)) }.to_vec();
        unsafe { ((descriptor + 12) as *mut u8).write_volatile(0) };
        // Hand the slot back to the card.
        write(self.base, RDT, self.rx_next as u32);
        self.rx_next = (self.rx_next + 1) % COUNT;
        Some(frame)
    }
}

/// The card's address: from its receive address register, or failing
/// that its EEPROM.
fn read_mac(base: u64) -> [u8; 6] {
    let (low, high) = (read(base, RAL), read(base, RAH));
    if high & (1 << 31) != 0 && low != 0 {
        let l = low.to_le_bytes();
        let h = high.to_le_bytes();
        return [l[0], l[1], l[2], l[3], h[0], h[1]];
    }
    let mut mac = [0u8; 6];
    for word in 0..3u32 {
        write(base, EERD, word << 8 | 1);
        let until = interrupts::ticks() + 10;
        let mut value = 0;
        while interrupts::ticks() < until {
            value = read(base, EERD);
            if value & (1 << 4) != 0 {
                break;
            }
        }
        let data = (value >> 16) as u16;
        mac[word as usize * 2] = data as u8;
        mac[word as usize * 2 + 1] = (data >> 8) as u8;
    }
    // The card should answer to it from now on.
    write(base, RAL, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
    write(base, RAH, u32::from_le_bytes([mac[4], mac[5], 0, 0]) | 1 << 31);
    mac
}
