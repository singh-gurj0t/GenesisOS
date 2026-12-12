//! Which Intel Wi-Fi card a PC has, and which firmware file it runs.
//!
//! The PCI ID says roughly: the Wi-Fi built into Intel's chipsets (CNVi)
//! takes a radio module (Intel calls it a CRF) of more than one kind. The
//! card's own registers say exactly: `CSR_HW_REV` names its digital half
//! (the "MAC"), `CSR_HW_RF_ID` its radio. Firmware files are named after
//! the pair, the way Linux's iwlwifi names them (the files come from the
//! linux-firmware collection): `iwlwifi-so-a0-gf-a0-89.ucode` is for an
//! "So" MAC with a "Gf" radio (the AX211), API version 89.

use alloc::format;
use alloc::string::String;

/// Registers (offsets in the card's first memory area) that say what it is.
pub const CSR_HW_REV: u64 = 0x028;
pub const CSR_HW_RF_ID: u64 = 0x09C;

/// The newest firmware API version Genesis knows of for these chips (what
/// linux-firmware has), and the oldest worth looking for.
pub const NEWEST_API: u32 = 89;
pub const OLDEST_API: u32 = 72;

/// What the PCI ID says about an Intel Wi-Fi card, if it's one of the
/// Wi-Fi 6 or 6E ones.
pub fn name(device: u16) -> Option<&'static str> {
    Some(match device {
        // Built into the chipset (CNVi), with an AX211 or AX201 radio.
        0x51F0 | 0x51F1 | 0x54F0 | 0x7AF0 | 0x7A70 | 0x7E40 | 0x7F70 => "Intel Wi-Fi 6E AX211 (or Wi-Fi 6 AX201)",
        0x2725 => "Intel Wi-Fi 6E AX210",
        0x2726 => "Intel Wi-Fi 6E AX211 (discrete)",
        0x2729 => "Intel Wi-Fi 6 AX203",
        0x272B => "Intel Wi-Fi 7 BE200",
        0x43F0 | 0xA0F0 | 0x02F0 | 0x06F0 | 0x34F0 | 0x4DF0 | 0x3DF0 => "Intel Wi-Fi 6 AX201",
        0x2723 => "Intel Wi-Fi 6 AX200",
        _ => return None,
    })
}

/// What the registers say: the chip and radio, by name, and the firmware
/// file (without "-89.ucode"). `None` if the card didn't answer (it reads
/// as all ones or nothing) or is a kind Genesis doesn't know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    pub mac: &'static str,
    pub radio: &'static str,
    /// Such as "iwlwifi-so-a0-gf-a0".
    pub firmware: String,
    /// The MAC's and radio's type numbers, which the radio settings file
    /// names the chips it's for by.
    pub mac_type: u16,
    pub radio_type: u16,
}

/// The MAC's type and step from `CSR_HW_REV`, as Linux reads them.
fn mac(hw_rev: u32) -> (u32, u32) {
    ((hw_rev >> 4) & 0xFFF, (hw_rev >> 2) & 0x3)
}

pub fn identify(hw_rev: u32, rf_id: u32) -> Option<Chip> {
    if hw_rev == 0 || hw_rev == u32::MAX {
        return None;
    }
    let (kind, step) = mac(hw_rev);
    let step_name = ["a0", "b0", "c0", "d0"][step as usize];
    let (mac_name, mac_file) = match kind {
        0x37 => ("So (Alder Lake's and Raptor Lake's CNVi)", String::from("so-a0")),
        0x41 => ("Ty (AX210)", String::from("ty-a0")),
        0x44 => ("Ma (Meteor Lake's CNVi)", format!("ma-{step_name}")),
        0x33 => ("Qu", format!("Qu-{step_name}")),
        0x35 => ("QuZ", String::from("QuZ-a0")),
        _ => return None,
    };
    // The radio: its type, and whether it's the version with two of each
    // part (CDB: four antenna chains), which runs other firmware.
    let rf_kind = (rf_id >> 12) & 0xFFF;
    let cdb = rf_id >> 28 & 1 != 0;
    let (radio, radio_file) = match rf_kind {
        0x10D if cdb => ("Gf4 (Wi-Fi 6E, 4 chains)", "gf4-a0"),
        0x10D => ("Gf (Wi-Fi 6E)", "gf-a0"),
        0x10A | 0x10C => ("Hr (Wi-Fi 6)", "hr-b0"),
        // Not read yet: the CNVi radio module often reads as nothing until
        // the card is started, so the commonest one is assumed.
        0 if kind == 0x37 || kind == 0x44 => ("not known until the card starts (likely Gf)", "gf-a0"),
        _ => return None,
    };
    // (When the radio isn't known yet, it's taken to be a Gf, as above.)
    let radio_type = if rf_kind == 0 { 0x10D } else { rf_kind as u16 };
    Some(Chip { mac: mac_name, radio, firmware: format!("iwlwifi-{mac_file}-{radio_file}"), mac_type: kind as u16, radio_type })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_firmware() {
        // An AX211 on Alder Lake: So MAC, Gf radio.
        let chip = identify(0x0000_0370, 0x0010_D000).unwrap();
        assert_eq!(chip.firmware, "iwlwifi-so-a0-gf-a0");
        assert_eq!((chip.mac_type, chip.radio_type), (0x37, 0x10D));
        // Its four-chain version.
        assert_eq!(identify(0x0000_0370, 0x1010_D000).unwrap().firmware, "iwlwifi-so-a0-gf4-a0");
        // Meteor Lake's, step B0.
        assert_eq!(identify(0x0000_0444, 0x0010_D000).unwrap().firmware, "iwlwifi-ma-b0-gf-a0");
        // An AX210 card.
        assert_eq!(identify(0x0000_0410, 0x0010_D000).unwrap().firmware, "iwlwifi-ty-a0-gf-a0");
        // The radio not read yet.
        assert_eq!(identify(0x0000_0370, 0).unwrap().firmware, "iwlwifi-so-a0-gf-a0");
        // A card that didn't answer, or an unknown one.
        assert_eq!(identify(u32::MAX, u32::MAX), None);
        assert_eq!(identify(0x0000_0990, 0x0010_D000), None);
        assert_eq!(name(0x51F0), Some("Intel Wi-Fi 6E AX211 (or Wi-Fi 6 AX201)"));
        assert_eq!(name(0x1234), None);
    }
}