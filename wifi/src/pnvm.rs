//! Reading an Intel Wi-Fi card's radio settings (`.pnvm`): calibration and
//! regulatory settings the firmware takes in after it starts, on the
//! AX210 and later cards. The file is a list of TLVs (as in the firmware
//! file, but with no header), in blocks: one per variant of the radio
//! module (Intel's "SKU"). A block starts with its SKU, says which chips
//! it's for (a MAC type and a radio type, as `CSR_HW_REV` and
//! `CSR_HW_RF_ID` give them) and its version, then has the sections to
//! load. Once the firmware is running it says which SKU it's on, and the
//! driver hands it that block.

use alloc::vec::Vec;

// TLV types.
const SECTION: u32 = 19;
const HARDWARE: u32 = 58;
const VERSION: u32 = 62;
const SKU: u32 = 64;

#[derive(Debug, Default)]
pub struct Block<'a> {
    pub sku: [u32; 3],
    /// The (MAC type, radio type) pairs it's for.
    pub hardware: Vec<(u16, u16)>,
    pub version: Option<u32>,
    /// Where each goes, and what.
    pub sections: Vec<(u32, &'a [u8])>,
}

impl Block<'_> {
    /// Whether it's for this chip and radio.
    pub fn fits(&self, mac_type: u16, radio_type: u16) -> bool {
        self.hardware.contains(&(mac_type, radio_type))
    }

    /// How many bytes go into the card.
    pub fn size(&self) -> usize {
        self.sections.iter().map(|(_, data)| data.len()).sum()
    }
}

/// The block for the SKU the firmware found, on this chip and radio (when
/// the radio's type isn't known, any radio of a block for that SKU).
pub fn find<'a, 'b>(blocks: &'b [Block<'a>], sku: [u32; 3], mac_type: u16, radio_type: Option<u16>) -> Option<&'b Block<'a>> {
    blocks.iter().find(|block| {
        block.sku == sku
            && match radio_type {
                Some(radio_type) => block.fits(mac_type, radio_type),
                None => block.hardware.iter().any(|&(mac, _)| mac == mac_type),
            }
    })
}

pub fn parse(file: &[u8]) -> Result<Vec<Block<'_>>, &'static str> {
    let word = |data: &[u8], at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let mut blocks: Vec<Block> = Vec::new();
    let mut at = 0;
    while at + 8 <= file.len() {
        let (kind, length) = (word(file, at), word(file, at + 4) as usize);
        let data = file.get(at + 8..at + 8 + length).ok_or("an entry runs past the end of the file")?;
        if kind == SKU {
            if data.len() < 12 {
                return Err("a block's SKU is too short");
            }
            blocks.push(Block { sku: [word(data, 0), word(data, 4), word(data, 8)], ..Block::default() });
        } else if let Some(block) = blocks.last_mut() {
            // (Anything before the first block isn't part of one.)
            match kind {
                HARDWARE if data.len() >= 4 => {
                    block.hardware.push((u16::from_le_bytes([data[0], data[1]]), u16::from_le_bytes([data[2], data[3]])));
                }
                VERSION if data.len() >= 4 => block.version = Some(word(data, 0)),
                SECTION if data.len() >= 4 => block.sections.push((word(data, 0), &data[4..])),
                SECTION => return Err("a section is too short to say where it goes"),
                _ => {}
            }
        }
        at += 8 + length.div_ceil(4) * 4;
    }
    if blocks.is_empty() {
        return Err("it isn't an Intel Wi-Fi radio settings file");
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::tests::{downloaded, entry};

    #[test]
    fn reads_blocks() {
        let mut file = Vec::new();
        for sku in [1u32, 2] {
            entry(&mut file, SKU, &[sku as u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            entry(&mut file, HARDWARE, &[0x37, 0x00, 0x0D, 0x01, 0, 0, 0, 0]);
            entry(&mut file, VERSION, &0x9B0C_876Bu32.to_le_bytes());
            entry(&mut file, SECTION, &[0xAD, 0xDE, 0xFE, 0xCA, 1, 2, 3]);
        }
        let blocks = parse(&file).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].sku, [2, 0, 0]);
        assert_eq!(blocks[0].hardware, [(0x37, 0x10D)]);
        assert_eq!(blocks[0].version, Some(0x9B0C_876B));
        assert_eq!(blocks[0].sections, [(0xCAFE_DEAD, &[1u8, 2, 3][..])]);
        assert!(blocks[0].fits(0x37, 0x10D));
        assert!(!blocks[0].fits(0x41, 0x10D));
        assert_eq!(blocks[0].size(), 3);
        assert_eq!(find(&blocks, [2, 0, 0], 0x37, Some(0x10D)).map(|b| b.sku[0]), Some(2));
        assert_eq!(find(&blocks, [2, 0, 0], 0x37, None).map(|b| b.sku[0]), Some(2));
        assert!(find(&blocks, [3, 0, 0], 0x37, Some(0x10D)).is_none());
        assert!(find(&blocks, [1, 0, 0], 0x41, Some(0x10D)).is_none());
        assert!(parse(&file[..file.len() - 2]).is_err());
        assert!(parse(&[0u8; 16]).is_err());
    }

    /// The AX211's real radio settings, when they've been downloaded.
    #[test]
    fn reads_the_ax211_settings() {
        let Some(file) = downloaded("iwlwifi-so-a0-gf-a0.pnvm") else { return };
        let blocks = parse(&file).unwrap();
        assert_eq!(blocks.len(), 4);
        // Every block is for an So chip (or its 0x43 sibling) with a Gf
        // radio, and has a signature block and its settings.
        for block in &blocks {
            assert!(block.fits(0x37, 0x10D), "{:?}", block.hardware);
            assert_eq!(block.sections.len(), 2);
            assert_eq!(block.sections[0].1.len(), 1656);
            assert!(block.version.is_some());
        }
    }
}
