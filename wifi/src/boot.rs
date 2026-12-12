//! Starting a card of Intel's AX210 family (the AX210, and the AX211 built
//! into Alder Lake and Raptor Lake laptops): what the driver lays out in
//! memory for the card to start from, and reading what the card sends back.
//! This is the part that doesn't touch hardware; the kernel's `wifi::card`
//! does the rest. The layouts are the ones Linux's iwlwifi uses (its
//! `iwl-context-info-gen3.h`, `fw/api/alive.h` and `pcie/internal.h`).
//!
//! The card fetches everything itself. The driver writes, in memory:
//!
//! - the firmware's sections, each in its own block;
//! - the "peripheral scratch" (`scratch`): settings, where the receive ring
//!   is, and the addresses of all the sections;
//! - the "context info" (`context_info`): where the scratch, the rings and
//!   a page for the card's own notes (`prph_info`) are;
//! - the receive rings: "free" descriptors (pages the card may fill), and
//!   "used" ones (which page it filled), and a word where it counts them;
//! - a command ring, for commands to the card (unused until there's more
//!   driver).
//!
//! Then it tells the card where the context info and the loader (the IML)
//! are, and starts it. When the firmware is running the card raises its
//! ALIVE interrupt; the driver hands it receive pages, and the firmware
//! sends its "alive" notification: its versions, and which variant of the
//! radio module (SKU) it found, which picks the radio settings (`pnvm`) to
//! give it next.

use alloc::vec::Vec;

pub const CONTEXT_INFO_SIZE: usize = 104;
pub const SCRATCH_SIZE: usize = 1660;
/// How many sections each part of the firmware may have.
pub const MAX_SECTIONS: usize = 64;

/// Settings in the scratch: receive pages are 4 KB, and the command ring's
/// descriptors are the 256-byte kind.
pub const CONTROL_FLAGS: u32 = RB_SIZE_4K | MTR_MODE | MTR_FORMAT_256B;
const RB_SIZE_4K: u32 = 1 << 16;
const MTR_MODE: u32 = 1 << 17;
const MTR_FORMAT_256B: u32 = 0xC_0000;

// Offsets in the scratch.
const SCRATCH_PNVM: usize = 16;
const SCRATCH_FREE_RBD: usize = 48;
const SCRATCH_UMAC: usize = 124;
const SCRATCH_LMAC: usize = SCRATCH_UMAC + MAX_SECTIONS * 8;
const SCRATCH_PAGING: usize = SCRATCH_LMAC + MAX_SECTIONS * 8;

/// Receive descriptors: a free one says which page (and its tag); a used
/// one says which tag the card filled.
pub const FREE_DESCRIPTOR_SIZE: usize = 16;
pub const USED_DESCRIPTOR_SIZE: usize = 32;
/// A command ring descriptor.
pub const COMMAND_DESCRIPTOR_SIZE: usize = 256;

/// Notifications, by (group, command).
pub const ALIVE: (u8, u8) = (0x0, 0x1);
pub const PNVM_DONE: (u8, u8) = (0xC, 0xFE);
/// The status an alive notification has when all went well.
pub const ALIVE_OK: u16 = 0xCAFE;

/// Where the driver put things (physical addresses, as the card sees them).
pub struct Layout {
    /// The card's `CSR_HW_REV`.
    pub hw_rev: u32,
    pub scratch: u64,
    /// A page: the card's notes in the first quarter, and spare indexes
    /// for rings that aren't used in the second half.
    pub info: u64,
    pub rx_free: u64,
    pub rx_used: u64,
    /// Where the card counts the pages it filled (a 16-bit index).
    pub rx_status: u64,
    pub rx_entries: usize,
    pub commands: u64,
    pub command_entries: usize,
}

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

/// The scratch, with the firmware's sections: the LMAC's, the UMAC's and
/// the paged ones, as addresses.
pub fn scratch(layout: &Layout, lmac: &[u64], umac: &[u64], paging: &[u64]) -> Result<Vec<u8>, &'static str> {
    if [lmac, umac, paging].iter().any(|part| part.len() > MAX_SECTIONS) {
        return Err("the firmware has more sections than the card takes");
    }
    let mut bytes = alloc::vec![0u8; SCRATCH_SIZE];
    // Its version: the card's ID, version 0, and its size in words.
    put(&mut bytes, 0, &(layout.hw_rev as u16).to_le_bytes());
    put(&mut bytes, 4, &((SCRATCH_SIZE / 4) as u16).to_le_bytes());
    put(&mut bytes, 8, &CONTROL_FLAGS.to_le_bytes());
    put(&mut bytes, SCRATCH_FREE_RBD, &layout.rx_free.to_le_bytes());
    for (start, addresses) in [(SCRATCH_UMAC, umac), (SCRATCH_LMAC, lmac), (SCRATCH_PAGING, paging)] {
        for (i, address) in addresses.iter().enumerate() {
            put(&mut bytes, start + i * 8, &address.to_le_bytes());
        }
    }
    Ok(bytes)
}

/// Says in the scratch where the radio settings are.
pub fn set_pnvm(scratch: &mut [u8], address: u64, size: u32) {
    put(scratch, SCRATCH_PNVM, &address.to_le_bytes());
    put(scratch, SCRATCH_PNVM + 8, &size.to_le_bytes());
}

pub fn context_info(layout: &Layout) -> [u8; CONTEXT_INFO_SIZE] {
    let mut bytes = [0u8; CONTEXT_INFO_SIZE];
    let log2 = |n: usize| n.trailing_zeros() as u16;
    put(&mut bytes, 8, &layout.info.to_le_bytes());
    // Where the card writes how far it got in the receive ring, and spare
    // indexes for the rings this doesn't use.
    put(&mut bytes, 16, &layout.rx_status.to_le_bytes());
    put(&mut bytes, 24, &(layout.info + 2048).to_le_bytes());
    put(&mut bytes, 32, &(layout.info + 3072).to_le_bytes());
    // The command ring (its size as log2 - 3) and the used receive ring.
    put(&mut bytes, 52, &layout.commands.to_le_bytes());
    put(&mut bytes, 60, &layout.rx_used.to_le_bytes());
    put(&mut bytes, 68, &(log2(layout.command_entries) - 3).to_le_bytes());
    put(&mut bytes, 70, &log2(layout.rx_entries).to_le_bytes());
    put(&mut bytes, 88, &layout.scratch.to_le_bytes());
    put(&mut bytes, 96, &(SCRATCH_SIZE as u32).to_le_bytes());
    bytes
}

/// A free receive descriptor: page `address`, tagged `tag` (not 0).
pub fn free_descriptor(tag: u16, address: u64) -> [u8; FREE_DESCRIPTOR_SIZE] {
    let mut bytes = [0u8; FREE_DESCRIPTOR_SIZE];
    put(&mut bytes, 0, &tag.to_le_bytes());
    put(&mut bytes, 8, &address.to_le_bytes());
    bytes
}

/// The tag in a used receive descriptor.
pub fn used_tag(descriptor: &[u8]) -> u16 {
    u16::from_le_bytes([descriptor[4], descriptor[5]])
}

/// Something the firmware sent.
#[derive(Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    pub group: u8,
    pub command: u8,
    pub sequence: u16,
    pub data: &'a [u8],
}

/// The packets in a receive page: each is a length word, a 4-byte header
/// and its data, and the next starts at a multiple of 64 bytes.
pub fn packets(page: &[u8]) -> Vec<Packet<'_>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + 8 <= page.len() {
        let word = u32::from_le_bytes([page[at], page[at + 1], page[at + 2], page[at + 3]]);
        if word == 0x5555_0000 {
            break;
        }
        // The header and data.
        let length = (word & 0x3FFF) as usize;
        if length < 4 || at + 4 + length > page.len() {
            break;
        }
        found.push(Packet {
            command: page[at + 4],
            group: page[at + 5],
            sequence: u16::from_le_bytes([page[at + 6], page[at + 7]]),
            data: &page[at + 8..at + 4 + length],
        });
        at += (4 + length).next_multiple_of(64);
    }
    found
}

/// What the firmware's alive notification says.
#[derive(Debug, PartialEq, Eq)]
pub struct Alive {
    pub status: u16,
    /// The radio is switched off (airplane mode, or a switch).
    pub radio_off: bool,
    pub lmac: (u32, u32),
    pub umac: (u32, u32),
    /// Which variant of the radio module it is (newer firmware says).
    pub sku: Option<[u32; 3]>,
    /// Where in the card's memory each processor logs an error.
    pub lmac_errors: u32,
    pub umac_errors: u32,
}

/// Reads an alive notification (versions 3 to 6: one or two LMACs, and
/// from version 5 the SKU).
pub fn alive(data: &[u8]) -> Option<Alive> {
    const LMAC: usize = 48;
    let word = |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let lmacs = match data.len() {
        116.. => 2,
        68.. => 1,
        _ => return None,
    };
    let umac = 4 + lmacs * LMAC;
    let sku = (lmacs == 2 && data.len() >= 128).then(|| [word(116), word(120), word(124)]);
    Some(Alive {
        status: u16::from_le_bytes([data[0], data[1]]),
        radio_off: data[2] & 1 != 0,
        lmac: (word(4), word(8)),
        umac: (word(umac), word(umac + 4)),
        sku,
        lmac_errors: word(4 + 16),
        umac_errors: word(umac + 8),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            hw_rev: 0x0000_0370,
            scratch: 0x1000,
            info: 0x2000,
            rx_free: 0x3000,
            rx_used: 0x4000,
            rx_status: 0x5000,
            rx_entries: 4096,
            commands: 0x6000,
            command_entries: 128,
        }
    }

    fn u64_at(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn lays_out_the_scratch() {
        let bytes = scratch(&layout(), &[0xA0, 0xA1], &[0xB0], &[0xC0, 0xC1, 0xC2]).unwrap();
        assert_eq!(bytes.len(), SCRATCH_SIZE);
        assert_eq!(&bytes[0..8], &[0x70, 0x03, 0, 0, 0x9F, 0x01, 0, 0]);
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 0xF_0000);
        assert_eq!(u64_at(&bytes, 48), 0x3000);
        // UMAC, then LMAC, then paging, 64 slots each.
        assert_eq!(u64_at(&bytes, 124), 0xB0);
        assert_eq!(u64_at(&bytes, 124 + 512), 0xA0);
        assert_eq!(u64_at(&bytes, 124 + 512 + 8), 0xA1);
        assert_eq!(u64_at(&bytes, 124 + 1024 + 16), 0xC2);
        assert!(scratch(&layout(), &[0; 65], &[], &[]).is_err());
        let mut bytes = bytes;
        set_pnvm(&mut bytes, 0x7000, 12188);
        assert_eq!(u64_at(&bytes, 16), 0x7000);
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 12188);
    }

    #[test]
    fn lays_out_the_context_info() {
        let bytes = context_info(&layout());
        assert_eq!(u64_at(&bytes, 8), 0x2000);
        assert_eq!(u64_at(&bytes, 16), 0x5000);
        assert_eq!(u64_at(&bytes, 24), 0x2800);
        assert_eq!(u64_at(&bytes, 32), 0x2C00);
        assert_eq!(u64_at(&bytes, 52), 0x6000);
        assert_eq!(u64_at(&bytes, 60), 0x4000);
        // 128 commands: 7 - 3; 4096 receive pages: 12.
        assert_eq!(&bytes[68..72], &[4, 0, 12, 0]);
        assert_eq!(u64_at(&bytes, 88), 0x1000);
        assert_eq!(u32::from_le_bytes(bytes[96..100].try_into().unwrap()), 1660);
    }

    #[test]
    fn reads_descriptors() {
        let free = free_descriptor(7, 0x1234_5000);
        assert_eq!(&free[..2], &[7, 0]);
        assert_eq!(u64_at(&free, 8), 0x1234_5000);
        let mut used = [0u8; USED_DESCRIPTOR_SIZE];
        used[4] = 9;
        assert_eq!(used_tag(&used), 9);
    }

    /// An alive notification (version 6) in a receive page, after another
    /// packet, as the firmware lays them out.
    #[test]
    fn reads_an_alive_notification() {
        let mut page = alloc::vec![0u8; 4096];
        // First: some notification, 10 bytes of data.
        page[0..4].copy_from_slice(&(4u32 + 10).to_le_bytes());
        page[4..8].copy_from_slice(&[0x55, 0x2, 0, 0x80]);
        // Then the alive one, at 64.
        let mut alive_data = alloc::vec![0u8; 144];
        alive_data[0..2].copy_from_slice(&ALIVE_OK.to_le_bytes());
        alive_data[2] = 1;
        alive_data[4..8].copy_from_slice(&89u32.to_le_bytes());
        alive_data[8..12].copy_from_slice(&0xA670_23B2u32.to_le_bytes());
        alive_data[20..24].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        alive_data[100..104].copy_from_slice(&0x5Au32.to_le_bytes());
        alive_data[108..112].copy_from_slice(&0x0040_1000u32.to_le_bytes());
        alive_data[116..120].copy_from_slice(&0x0006_10D1u32.to_le_bytes());
        alive_data[120..124].copy_from_slice(&3u32.to_le_bytes());
        page[64..68].copy_from_slice(&(4u32 + 144).to_le_bytes());
        page[68..72].copy_from_slice(&[ALIVE.1, ALIVE.0, 0, 0]);
        page[72..72 + 144].copy_from_slice(&alive_data);
        // And then nothing.
        page[256..260].copy_from_slice(&0x5555_0000u32.to_le_bytes());
        let found = packets(&page);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].group, found[0].command, found[0].data.len()), (0x2, 0x55, 10));
        assert_eq!((found[1].group, found[1].command), ALIVE);
        let alive = alive(found[1].data).unwrap();
        assert_eq!(alive.status, ALIVE_OK);
        assert!(alive.radio_off);
        assert_eq!(alive.lmac, (89, 0xA670_23B2));
        assert_eq!(alive.umac.0, 0x5A);
        assert_eq!(alive.sku, Some([0x0006_10D1, 3, 0]));
        assert_eq!((alive.lmac_errors, alive.umac_errors), (0x0040_0000, 0x0040_1000));
        // Too short to be one; and an empty page.
        assert_eq!(super::alive(&[0; 40]), None);
        assert!(packets(&[0u8; 4096]).is_empty());
    }
}
