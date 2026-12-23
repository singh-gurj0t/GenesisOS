//! The country's rules for the radio, as the firmware gives them (Linux's
//! iwlwifi `iwl-nvm-parse.c`: `iwl_parse_nvm_mcc_info`,
//! `iwl_nvm_get_regdom_bw_flags`, `iwl_get_reg_capa`; `fw/api/nvm-reg.h`).
//!
//! With location-aware regulatory (LAR), the firmware keeps the rules
//! itself: MCC_UPDATE's answer names the country whose rules are in force
//! and lists every channel the card has, each with flags: whether it may
//! be used at all, whether we may start sending on it (probe requests) or
//! only answer a router heard there, whether it needs radar detection
//! (DFS), and how wide a channel may be built on it. Genesis scans only
//! the channels allowed, probes only where it may, and never joins a
//! channel that isn't allowed; on a radar or listen-only channel it joins
//! only a router it heard there (the router does the radar detection, and
//! a channel switch it announces makes Genesis leave).
//!
//! The firmware can learn the country later (from what it hears), and
//! then says so (MCC_CHUB_UPDATE): the rules are asked for again with
//! that country.

use alloc::string::String;
use alloc::vec::Vec;

use crate::scan::{BAND_5GHZ, BAND_24GHZ};

/// MCC_CHUB_UPDATE: the firmware learned the country (legacy group).
pub const COUNTRY_LEARNED: u8 = 0xC9;

/// A channel's flags.
pub const VALID: u16 = 1 << 0;
pub const ACTIVE: u16 = 1 << 3;
pub const RADAR: u16 = 1 << 4;
pub const INDOOR_ONLY: u16 = 1 << 5;
pub const MHZ_40: u16 = 1 << 9;
pub const MHZ_80: u16 = 1 << 10;

/// The whole domain's capability bits in answers of version 6 and 7
/// (`iwl_reg_capa_flags_v2`): 80 and 40 MHz allowed.
const CAPA_80MHZ: u32 = 1 << 4;
const CAPA_40MHZ: u32 = 1 << 8;

/// The channels in the order the firmware lists them, on cards with the
/// shorter list (39 channels) and on the AX210 family (the longer one: 51,
/// then 6 GHz's, which Genesis doesn't use).
const SHORT_LIST: [u8; 39] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 149,
    153, 157, 161, 165,
];
const LONG_LIST: [u8; 51] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80, 84, 88, 92, 96, 100, 104, 108, 112, 116, 120, 124,
    128, 132, 136, 140, 144, 149, 153, 157, 161, 165, 169, 173, 177, 181,
];

/// One channel and its flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub number: u8,
    pub band: u8,
    pub flags: u16,
}

impl Channel {
    pub fn allowed(&self) -> bool {
        self.flags & VALID != 0
    }

    /// Whether we may start sending on it (probe for routers): allowed,
    /// active scanning allowed, and no radar detection needed.
    pub fn may_probe(&self) -> bool {
        self.allowed() && self.flags & ACTIVE != 0 && self.flags & RADAR == 0
    }

    pub fn radar(&self) -> bool {
        self.flags & RADAR != 0
    }
}

/// How wide a channel Genesis builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Width {
    Mhz20,
    Mhz40,
    Mhz80,
}

impl Width {
    pub fn mhz(self) -> u32 {
        match self {
            Width::Mhz20 => 20,
            Width::Mhz40 => 40,
            Width::Mhz80 => 80,
        }
    }
}

/// The rules in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    /// The answer's status (0 new rules, 1 the same as before).
    pub status: u32,
    /// The country (two letters; "ZZ" or "00" for the world's rules).
    pub country: [u8; 2],
    /// The whole domain's capability bits.
    pub capabilities: u32,
    /// 2.4 and 5 GHz channels (6 GHz ones are left out).
    pub channels: Vec<Channel>,
}

/// Reads MCC_UPDATE's answer: version 4 (`wide`, for firmware with the
/// MCC_UPDATE_11AX capability) or 3.
pub fn rules(answer: &[u8], wide: bool) -> Option<Rules> {
    let word = |at: usize| answer.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let status = word(0)?;
    let mcc = u16::from_le_bytes([*answer.get(4)?, *answer.get(5)?]);
    let (capabilities, count, first) = if wide {
        (u16::from_le_bytes([*answer.get(6)?, *answer.get(7)?]) as u32, word(16)? as usize, 20)
    } else {
        (*answer.get(6)? as u32, word(12)? as usize, 16)
    };
    if count == 0 || answer.len() < first + 4 * count {
        return None;
    }
    let list: &[u8] = if count <= SHORT_LIST.len() { &SHORT_LIST } else { &LONG_LIST };
    let channels = (0..count.min(list.len()))
        .map(|i| Channel {
            number: list[i],
            band: if i < 14 { BAND_24GHZ } else { BAND_5GHZ },
            flags: word(first + 4 * i).unwrap_or(0) as u16,
        })
        .collect();
    Some(Rules { status, country: [(mcc >> 8) as u8, mcc as u8], capabilities, channels })
}

/// MCC_UPDATE for the country the firmware learned (from MCC_CHUB_UPDATE:
/// its country code and source).
pub fn country_learned(data: &[u8]) -> Option<(u16, u8)> {
    (data.len() >= 3).then(|| (u16::from_le_bytes([data[0], data[1]]), data[2]))
}

/// MCC_UPDATE asking for `country`'s rules, from `source`.
pub fn mcc_update(country: u16, source: u8) -> [u8; 28] {
    let mut bytes = [0u8; 28];
    bytes[..2].copy_from_slice(&country.to_le_bytes());
    bytes[2] = source;
    bytes
}

/// The 80 MHz block a 5 GHz channel is in: its centre channel.
fn block_80(channel: u8) -> Option<u8> {
    [(36, 42), (52, 58), (100, 106), (116, 122), (132, 138), (149, 155), (165, 171)]
        .iter()
        .find(|&&(first, _)| (first..first + 16).contains(&channel))
        .map(|&(_, centre)| centre)
}

/// The 40 MHz pair a 5 GHz channel is in (the pairs start at 36, 44, ...,
/// 149, 157, ...): its centre channel.
fn pair_40(channel: u8) -> u8 {
    let base = if channel >= 149 { 149 } else { 36 };
    let offset = channel.saturating_sub(base) / 8 * 8;
    base + offset + 2
}

/// The channels a block of `width` centred on `centre` covers.
fn covered(centre: u8, width: Width) -> impl Iterator<Item = u8> {
    let half = (width.mhz() / 10) as u8; // in channel numbers (5 MHz each), less one 20 MHz half
    let first = centre.wrapping_sub(half).wrapping_add(2);
    (0..width.mhz() / 20).map(move |i| first.wrapping_add(4 * i as u8))
}

impl Rules {
    /// The world's rules (no country learned).
    pub fn world(&self) -> bool {
        matches!(&self.country, b"ZZ" | b"00" | [0, 0])
    }

    pub fn country_name(&self) -> String {
        if self.world() { String::from("the world's") } else { String::from_utf8_lossy(&self.country).into_owned() }
    }

    pub fn channel(&self, number: u8) -> Option<Channel> {
        let band = if number <= 14 { BAND_24GHZ } else { BAND_5GHZ };
        self.channels.iter().copied().find(|c| c.number == number && c.band == band)
    }

    /// Whether Genesis may use `number` at all.
    pub fn allowed(&self, number: u8) -> bool {
        self.channel(number).is_some_and(|c| c.allowed())
    }

    /// The channels to scan (allowed ones), each with whether to probe
    /// there (or only listen).
    pub fn scan_channels(&self) -> Vec<(u8, u8, bool)> {
        self.channels.iter().filter(|c| c.allowed()).map(|c| (c.number, c.band, c.may_probe())).collect()
    }

    /// The widest channel Genesis may build around primary channel
    /// `number` (5 GHz only: 2.4 GHz stays at 20 MHz), up to `wanted`:
    /// every 20 MHz piece allowed and allowing the width, and the domain
    /// allowing it (version 6 answers' bits).
    pub fn widest(&self, number: u8, wanted: Width) -> Width {
        if number <= 14 || !self.allowed(number) {
            return Width::Mhz20;
        }
        let fits = |centre: u8, width: Width, flag: u16| covered(centre, width).all(|n| self.channel(n).is_some_and(|c| c.allowed() && c.flags & flag != 0));
        if wanted >= Width::Mhz80
            && self.capabilities & CAPA_80MHZ != 0
            && let Some(centre) = block_80(number)
            && fits(centre, Width::Mhz80, MHZ_80)
        {
            return Width::Mhz80;
        }
        if wanted >= Width::Mhz40 && self.capabilities & CAPA_40MHZ != 0 && fits(pair_40(number), Width::Mhz40, MHZ_40) {
            return Width::Mhz40;
        }
        Width::Mhz20
    }

    /// A line for the report: the country, then each band's allowed
    /// channels, marking those needing radar detection (r) and those only
    /// listened on (l).
    pub fn summary(&self) -> String {
        let band = |band: u8| {
            let list: Vec<String> = self
                .channels
                .iter()
                .filter(|c| c.band == band && c.allowed())
                .map(|c| {
                    let mark = if c.radar() { "r" } else if !c.may_probe() { "l" } else { "" };
                    alloc::format!("{}{mark}", c.number)
                })
                .collect();
            if list.is_empty() { String::from("none") } else { list.join(" ") }
        };
        alloc::format!(
            "{} rules: 2.4 GHz {}; 5 GHz {} (r: radar detection, l: listen only){}{}",
            self.country_name(),
            band(BAND_24GHZ),
            band(BAND_5GHZ),
            if self.capabilities & CAPA_40MHZ != 0 { "; 40 MHz" } else { "" },
            if self.capabilities & CAPA_80MHZ != 0 { ", 80 MHz" } else { "" },
        )
    }
}

/// The channel position field of a PHY context (Linux's
/// `iwl_mvm_get_ctrl_pos`): where the primary 20 MHz channel sits in a
/// wider one centred on `centre` (0 for 20 MHz).
pub fn control_position(primary: u8, centre: u8) -> u8 {
    let offset = (primary as i32 - centre as i32) * 5;
    if offset == 0 {
        return 0;
    }
    let steps = ((offset.abs() - 10) / 20) as u8;
    let mut position = (steps & 0x3) | ((steps & 0x4) << 1);
    if offset > 0 {
        position |= 0x4;
    }
    position
}

/// The centre channel of the `width` block around 5 GHz `primary` (for 40
/// MHz, the pair the router's secondary channel offset gives: `above` if
/// the second channel is above the primary).
pub fn centre(primary: u8, width: Width, above: bool) -> u8 {
    match width {
        Width::Mhz20 => primary,
        Width::Mhz40 => {
            if above {
                primary + 2
            } else {
                primary - 2
            }
        }
        Width::Mhz80 => block_80(primary).unwrap_or(primary),
    }
}

/// The PHY context's width field.
pub fn phy_width(width: Width) -> u8 {
    match width {
        Width::Mhz20 => 0,
        Width::Mhz40 => 1,
        Width::Mhz80 => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer of version 4 for "IN" with the long list: 2.4 GHz 1-13
    /// allowed and active; 5 GHz 36-64 (52-64 radar), 100-140 radar,
    /// 149-165 active; 36-48 listen-only; 80 and 40 MHz allowed.
    fn answer() -> Vec<u8> {
        let mut bytes = alloc::vec![0u8; 20];
        bytes[4..6].copy_from_slice(&0x494Eu16.to_le_bytes());
        bytes[6..8].copy_from_slice(&((CAPA_80MHZ | CAPA_40MHZ) as u16).to_le_bytes());
        bytes[16..20].copy_from_slice(&110u32.to_le_bytes());
        for i in 0..110 {
            let number = if i < 51 { LONG_LIST[i] } else { 0 };
            let wide = MHZ_40 | MHZ_80;
            let flags: u16 = match (i, number) {
                (0..=12, _) => VALID | ACTIVE,
                (13, _) => 0,
                (_, 36..=48) => VALID | wide,
                (_, 52..=64) => VALID | RADAR | wide,
                (_, 100..=140) => VALID | RADAR | wide,
                (_, 149..=165) => VALID | ACTIVE | wide,
                _ => 0,
            };
            bytes.extend_from_slice(&(flags as u32).to_le_bytes());
        }
        bytes
    }

    #[test]
    fn reads_the_rules() {
        let rules = rules(&answer(), true).unwrap();
        assert_eq!((rules.status, &rules.country), (0, b"IN"));
        assert_eq!(rules.channels.len(), 51);
        assert!(!rules.world());
        assert!(rules.allowed(1) && rules.allowed(13) && !rules.allowed(14));
        assert!(rules.allowed(36) && rules.allowed(140) && !rules.allowed(144) && !rules.allowed(169));
        assert!(!rules.channel(44).unwrap().may_probe());
        assert!(!rules.channel(52).unwrap().may_probe() && rules.channel(52).unwrap().radar());
        assert!(rules.channel(149).unwrap().may_probe());
        let scan = rules.scan_channels();
        assert_eq!(scan.len(), 13 + 4 + 4 + 11 + 5);
        assert_eq!(scan[0], (1, BAND_24GHZ, true));
        assert_eq!(scan[13], (36, BAND_5GHZ, false));
        assert_eq!(rules.summary(), "IN rules: 2.4 GHz 1 2 3 4 5 6 7 8 9 10 11 12 13; 5 GHz 36l 40l 44l 48l 52r 56r 60r 64r 100r 104r 108r 112r 116r 120r 124r 128r 132r 136r 140r 149 153 157 161 165 (r: radar detection, l: listen only); 40 MHz, 80 MHz");
        // Too short, or no channels.
        assert!(super::rules(&answer()[..100], true).is_none());
        let mut none = answer();
        none[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert!(super::rules(&none, true).is_none());
    }

    #[test]
    fn the_older_layout() {
        // Version 3: one capability byte, the count at 12, channels at 16;
        // the shorter list.
        let mut bytes = alloc::vec![0u8; 16];
        bytes[0] = 1;
        bytes[4..6].copy_from_slice(&0x5A5Au16.to_le_bytes());
        bytes[12..16].copy_from_slice(&39u32.to_le_bytes());
        for i in 0..39 {
            bytes.extend_from_slice(&(if i == 38 { VALID as u32 } else { 0 }).to_le_bytes());
        }
        let rules = rules(&bytes, false).unwrap();
        assert!(rules.world());
        assert_eq!(rules.channels.len(), 39);
        assert!(rules.allowed(165) && !rules.allowed(36));
    }

    #[test]
    fn widths() {
        let rules = rules(&answer(), true).unwrap();
        assert_eq!(rules.widest(6, Width::Mhz80), Width::Mhz20);
        assert_eq!(rules.widest(44, Width::Mhz80), Width::Mhz80);
        assert_eq!(rules.widest(44, Width::Mhz40), Width::Mhz40);
        // 132-144 has 144 not allowed: 80 MHz no, 40 (132+136) yes; 140's
        // pair (140+144) no.
        assert_eq!(rules.widest(132, Width::Mhz80), Width::Mhz40);
        assert_eq!(rules.widest(140, Width::Mhz80), Width::Mhz20);
        // 165 is alone (169 isn't allowed).
        assert_eq!(rules.widest(165, Width::Mhz80), Width::Mhz20);
        assert_eq!(rules.widest(161, Width::Mhz80), Width::Mhz80);
        // The domain not allowing 80 MHz.
        let mut narrow = rules.clone();
        narrow.capabilities = CAPA_40MHZ;
        assert_eq!(narrow.widest(44, Width::Mhz80), Width::Mhz40);
        narrow.capabilities = 0;
        assert_eq!(narrow.widest(44, Width::Mhz80), Width::Mhz20);
    }

    #[test]
    fn channel_positions() {
        // Linux's values: 80 MHz on 36-48 (centre 42).
        assert_eq!(control_position(36, 42), 0x1);
        assert_eq!(control_position(40, 42), 0x0);
        assert_eq!(control_position(44, 42), 0x4);
        assert_eq!(control_position(48, 42), 0x5);
        // 40 MHz: 36 with 40 above, 40 with 36 below.
        assert_eq!((centre(36, Width::Mhz40, true), control_position(36, 38)), (38, 0x0));
        assert_eq!((centre(40, Width::Mhz40, false), control_position(40, 38)), (38, 0x4));
        assert_eq!(centre(157, Width::Mhz80, true), 155);
        assert_eq!(control_position(44, 44), 0);
        assert_eq!(pair_40(48), 46);
        assert_eq!(pair_40(153), 151);
        assert_eq!(covered(42, Width::Mhz80).collect::<Vec<_>>(), [36, 40, 44, 48]);
        assert_eq!(covered(38, Width::Mhz40).collect::<Vec<_>>(), [36, 40]);
        assert_eq!(covered(44, Width::Mhz20).collect::<Vec<_>>(), [44]);
        let learned = country_learned(&[0x4E, 0x49, 4, 0]).unwrap();
        assert_eq!(learned, (0x494E, 4));
        assert_eq!(&mcc_update(learned.0, learned.1)[..4], &[0x4E, 0x49, 4, 0]);
    }
}
