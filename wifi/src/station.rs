//! The firmware's side of joining a network as a station (Linux's iwlwifi
//! with the MLD commands: `mvm/mld-mac80211.c`, `mvm/link.c`,
//! `mvm/mld-sta.c`, `mvm/mld-key.c`, `mvm/phy-ctxt.c`, `mvm/time-event.c`,
//! for the versions the AX211's firmware 89 takes):
//!
//! 1. A PHY context on the router's channel, the link pointed at it and
//!    made active.
//! 2. The router as station 0, and its rate control.
//! 3. Time on the channel while authenticating and associating (session
//!    protection).
//! 4. Once associated: the MAC and link told so.
//! 5. After WPA2's handshake: the keys.
//!
//! Everything is for MAC 0, link 0, PHY 0 and station 0.

use crate::ieee80211::{Cipher, HtCapabilities, Vht};

/// Commands (group, ID).
pub const PHY_CONTEXT: (u8, u8) = (0, 0x08);
pub const RLC_CONFIG: (u8, u8) = (5, 0x08);
pub const STA_CONFIG: (u8, u8) = (3, 0x0A);
pub const STA_REMOVE: (u8, u8) = (3, 0x0C);
pub const SESSION_PROTECTION: (u8, u8) = (3, 0x05);
pub const SEC_KEY: (u8, u8) = (5, 0x18);
pub const MCAST_FILTER: (u8, u8) = (0, 0xD0);
pub const MAC_POWER: (u8, u8) = (0, 0xA9);
/// Notifications.
pub const MISSED_BEACONS: u8 = 0xA2;

pub const ADD: u32 = 1;
pub const MODIFY: u32 = 2;
pub const REMOVE: u32 = 3;

/// RLC_CONFIG_CMD is sent as version 2 (in its header).
pub const RLC_VERSION: u8 = 2;

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    put(bytes, at, &value.to_le_bytes());
}

/// PHY_CONTEXT_CMD version 4: PHY 0 on `channel` (`band` as the firmware
/// numbers them), `width` wide (0 for 20 MHz, 1 for 40, 2 for 80) with the
/// primary channel at `position` in it (see
/// `regulatory::control_position`). (The radio is LMAC 0 on both bands: the
/// AX211's firmware has no CDB.)
pub fn phy_context(action: u32, channel: u8, band: u8, width: u8, position: u8) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    put32(&mut bytes, 4, action);
    put32(&mut bytes, 8, channel as u32);
    bytes[12] = band;
    bytes[13] = width;
    bytes[14] = position;
    bytes
}

/// RLC_CONFIG_CMD version 2: PHY 0 listens with both antennas (A and B),
/// one chain idle and one active.
pub fn rlc_config() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    put32(&mut bytes, 4, 0x3 << 1 | 1 << 10 | 1 << 12);
    bytes
}

/// What LINK_CONFIG_CMD MODIFY says about the network.
pub struct LinkInfo {
    pub active: bool,
    pub phy: u32,
    pub short_preamble: bool,
    pub short_slot: bool,
    /// Beacon interval and DTIM period (in beacons).
    pub beacon_interval: u16,
    pub dtim_period: u8,
    /// The rates control frames are answered with, as a CCK and an OFDM
    /// bitmap (see `tx::basic_rates`).
    pub basic_rates: (u32, u32),
    /// Protection flags (`protection`).
    pub protection: u32,
}

/// LINK_CONFIG's protection flag for HT protection.
const HT_PROTECTION: u32 = 1 << 1;

/// The link's protection flags, as Linux's
/// `iwl_mvm_set_fw_protection_flags`: HT protection when the router's HT
/// operation says stations without HT are around (modes 1 and 3), or some
/// that only do 20 MHz (mode 2) while we're wider.
pub fn protection(mode: Option<u8>, wide: bool) -> u32 {
    match mode {
        Some(1 | 3) => HT_PROTECTION,
        Some(2) if wide => HT_PROTECTION,
        _ => 0,
    }
}

// LINK_CONFIG modify mask bits.
pub const LINK_ACTIVE: u32 = 0x01;
pub const LINK_RATES: u32 = 0x02;
pub const LINK_AFTER_ASSOC: u32 = 0xDE;

/// LINK_CONFIG_CMD MODIFY for link 0 (as Linux, every field filled; the
/// mask says which apply).
pub fn link_modify(own: &[u8; 6], mask: u32, info: &LinkInfo) -> [u8; 208] {
    let mut bytes = [0u8; 208];
    put32(&mut bytes, 0, MODIFY);
    put32(&mut bytes, 12, info.phy);
    put(&mut bytes, 16, own);
    put32(&mut bytes, 24, mask);
    put32(&mut bytes, 28, info.active as u32);
    // The rates control frames are answered with.
    put32(&mut bytes, 36, info.basic_rates.0);
    put32(&mut bytes, 40, info.basic_rates.1);
    put32(&mut bytes, 44, info.short_preamble as u32);
    put32(&mut bytes, 48, info.short_slot as u32);
    put32(&mut bytes, 52, info.protection);
    // No QoS: every access class with the defaults (CW 15 to 1023, AIFS
    // 2), each to its FIFO (BK, BE, VI, VO).
    for (i, fifo) in [0x02u8, 0x04, 0x08, 0x10].iter().enumerate() {
        let at = 60 + 8 * i;
        put(&mut bytes, at, &15u16.to_le_bytes());
        put(&mut bytes, at + 2, &1023u16.to_le_bytes());
        bytes[at + 4] = 2;
        bytes[at + 5] = *fifo;
    }
    let interval = info.beacon_interval as u32;
    put32(&mut bytes, 136, interval);
    put32(&mut bytes, 140, interval * info.dtim_period.max(1) as u32);
    bytes
}

/// STA_CONFIG_CMD (version 1, 96 bytes): station 0, the router
/// (`router`), on link 0; associated with `aid` (or not yet, with 0);
/// `mfp` until it's authorized, as Linux does. With `ht` (the router's HT
/// capabilities), as iwlwifi's mld-sta.c: MIMO if it takes two streams
/// (protected if its power save is dynamic), and its A-MPDU spacing and
/// size; with `vht` too (joined as Wi-Fi 5), two streams if its VHT MCS
/// map has them, and its VHT A-MPDU size.
pub fn sta_config(router: &[u8; 6], aid: u16, mfp: bool, ht: Option<HtCapabilities>, vht: Option<Vht>) -> [u8; 96] {
    let mut bytes = [0u8; 96];
    put(&mut bytes, 8, router);
    put(&mut bytes, 16, router);
    put32(&mut bytes, 28, aid as u32);
    put32(&mut bytes, 36, mfp as u32);
    if let Some(ht) = ht {
        let two = match vht {
            Some(vht) => vht.highest_mcs(2).is_some() && (ht.info >> 2) & 3 != 0,
            None => ht.two_streams(),
        };
        put32(&mut bytes, 40, two as u32);
        put32(&mut bytes, 44, (two && (ht.info >> 2) & 3 == 1) as u32);
        put32(&mut bytes, 56, ((ht.ampdu >> 2) & 7) as u32);
        let size = match vht {
            Some(vht) => (vht.info >> 23) & 7,
            None => (ht.ampdu & 3) as u32,
        };
        put32(&mut bytes, 60, size);
    }
    bytes
}

/// STA_REMOVE_CMD: station 0.
pub fn sta_remove() -> [u8; 4] {
    [0; 4]
}

/// SESSION_PROTECTION_CMD version 2: time on the channel for link 0 while
/// joining (900 ms, as Linux), or that time given back.
pub fn session_protection(action: u32) -> [u8; 24] {
    let mut bytes = [0u8; 24];
    put32(&mut bytes, 4, action);
    if action == ADD {
        put32(&mut bytes, 12, 878);
    }
    bytes
}

/// MAC_CONFIG_CMD MODIFY: MAC 0, associated (with `aid`) or not;
/// `authorized` once WPA2's handshake is done.
pub fn mac_modify(own: &[u8; 6], aid: Option<u16>, authorized: bool) -> [u8; 52] {
    let mut bytes = [0u8; 52];
    put32(&mut bytes, 4, MODIFY);
    put32(&mut bytes, 8, 5);
    put(&mut bytes, 12, own);
    // Group frames, and beacons until associated.
    put32(&mut bytes, 20, if aid.is_some() { 0x04 } else { 0x0C });
    put32(&mut bytes, 32, 1);
    if let Some(aid) = aid {
        bytes[36] = 1;
        put(&mut bytes, 40, &(aid & 0x7FF).to_le_bytes());
        if !authorized {
            // Ahead of Bluetooth until the handshake's done.
            put(&mut bytes, 44, &0x20u16.to_le_bytes());
        }
    }
    bytes
}

/// MCAST_FILTER_CMD: every multicast frame from `bssid` let through.
pub fn mcast_filter(bssid: &[u8; 6]) -> [u8; 12] {
    let mut bytes = [0u8; 12];
    bytes[3] = 1;
    put(&mut bytes, 4, bssid);
    bytes
}

/// MAC_PM_POWER_TABLE (version 2's layout): MAC 0, keep-alive 25 s, power
/// saving allowed; with `manage`, the card dozes between beacons once
/// nothing's been sent or received for 100 ms (the router keeps what comes
/// for it meanwhile), as iwlwifi's default "balanced" scheme has it once
/// joined: no skipping of DTIMs, no U-APSD (iwlwifi leaves both off for
/// networks).
pub fn mac_power(manage: bool) -> [u8; 40] {
    const SAVE: u16 = 1 << 0;
    const MANAGE: u16 = 1 << 1;
    const IDLE_US: u32 = 100_000;
    let mut bytes = [0u8; 40];
    put(&mut bytes, 4, &(SAVE | if manage { MANAGE } else { 0 }).to_le_bytes());
    put(&mut bytes, 6, &25u16.to_le_bytes());
    if manage {
        put32(&mut bytes, 8, IDLE_US);
        put32(&mut bytes, 12, IDLE_US);
    }
    bytes
}

// SEC_KEY_CMD key flags.
const CCMP: u32 = 0x02;
const TKIP: u32 = 0x03;
const MULTICAST: u32 = 0x40;

/// SEC_KEY_CMD version 1: a key for station 0, pairwise (index 0) or
/// group (`index`), with `cipher`; or that key removed (with the same
/// flags it was added with, as Linux does).
///
/// A TKIP key comes as 802.11 lays it out: the temporal key, then the
/// authenticator's Michael keys for sending and for receiving. We're the
/// receiver of the router's sending, so (as wpa_supplicant swaps them for
/// Linux) the card gets the key with the two swapped, the router's sending
/// key as ours to receive with, and the router's receiving key as ours to
/// send with.
pub fn sec_key(action: u32, index: u8, group: bool, cipher: Cipher, key: &[u8]) -> [u8; 80] {
    let mut bytes = [0u8; 80];
    put32(&mut bytes, 0, action);
    put32(&mut bytes, 4, 1);
    put32(&mut bytes, 8, index as u32);
    let kind = match cipher {
        Cipher::Ccmp => CCMP,
        Cipher::Tkip => TKIP,
    };
    put32(&mut bytes, 12, kind | if group { MULTICAST } else { 0 });
    if action == ADD {
        match cipher {
            Cipher::Tkip if key.len() >= 32 => {
                put(&mut bytes, 16, &key[..16]);
                put(&mut bytes, 32, &key[24..32]);
                put(&mut bytes, 40, &key[16..24]);
                // Michael: to receive with, then to send with.
                put(&mut bytes, 48, &key[16..24]);
                put(&mut bytes, 56, &key[24..32]);
            }
            _ => {
                let length = key.len().min(32);
                put(&mut bytes, 16, &key[..length]);
            }
        }
    }
    bytes
}

/// MISSED_BEACONS_NOTIFICATION: (missed since anything was heard, missed
/// in a row).
pub fn missed_beacons(data: &[u8]) -> Option<(u32, u32)> {
    let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    (data.len() >= 12).then(|| (word(4), word(8)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTER: [u8; 6] = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
    const US: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn channel_and_link() {
        // Linux's bytes for channel 11 (2.4 GHz) and 44 (5 GHz).
        assert_eq!(&phy_context(ADD, 11, 1, 0, 0)[..16], &[0, 0, 0, 0, 1, 0, 0, 0, 11, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(&phy_context(ADD, 44, 0, 0, 0)[..16], &[0, 0, 0, 0, 1, 0, 0, 0, 44, 0, 0, 0, 0, 0, 0, 0]);
        // 80 MHz on 36-48 with 44 the primary: width 2, position 0x4 (just
        // above the centre).
        assert_eq!(&phy_context(ADD, 44, 0, 2, 0x4)[8..16], &[44, 0, 0, 0, 0, 2, 0x4, 0]);
        assert_eq!(u32_at(&rlc_config(), 4), 0x1406);
        let info = LinkInfo { active: true, phy: 0, short_preamble: true, short_slot: true, beacon_interval: 100, dtim_period: 3, basic_rates: (0x0F, 0x15), protection: protection(Some(3), false) };
        let link = link_modify(&US, LINK_AFTER_ASSOC, &info);
        assert_eq!((u32_at(&link, 0), u32_at(&link, 12), u32_at(&link, 24), u32_at(&link, 28)), (MODIFY, 0, 0xDE, 1));
        assert_eq!(&link[16..22], &US);
        assert_eq!((u32_at(&link, 36), u32_at(&link, 40), u32_at(&link, 52)), (0x0F, 0x15, 2));
        assert_eq!((protection(None, true), protection(Some(0), true), protection(Some(2), false), protection(Some(2), true)), (0, 0, 0, 2));
        assert_eq!((u32_at(&link, 136), u32_at(&link, 140)), (100, 300));
        // Best effort: CW 15 to 1023, AIFS 2, its FIFO.
        assert_eq!(&link[68..74], &[15, 0, 0xFF, 3, 2, 0x04]);
    }

    #[test]
    fn power_saving() {
        // As before: allowed, not managed, keep-alive 25 s.
        let plain = mac_power(false);
        assert_eq!((u16::from_le_bytes([plain[4], plain[5]]), u16::from_le_bytes([plain[6], plain[7]]), u32_at(&plain, 8)), (1, 25, 0));
        // Managed: both flags, iwlwifi's 100 ms timeouts, nothing else.
        let managed = mac_power(true);
        assert_eq!((u16::from_le_bytes([managed[4], managed[5]]), u32_at(&managed, 8), u32_at(&managed, 12)), (3, 100_000, 100_000));
        assert!(managed[16..].iter().all(|&b| b == 0));
    }

    #[test]
    fn station_and_keys() {
        let sta = sta_config(&ROUTER, 0, true, None, None);
        assert_eq!((u32_at(&sta, 0), u32_at(&sta, 4), u32_at(&sta, 24), u32_at(&sta, 36)), (0, 0, 0, 1));
        assert_eq!(&sta[8..14], &ROUTER);
        assert_eq!(&sta[16..22], &ROUTER);
        assert_eq!(u32_at(&sta_config(&ROUTER, 5, false, None, None), 28), 5);
        let ht = crate::ieee80211::HtCapabilities { info: 0x012D, ampdu: 0x17, rx_mcs: [0xFF, 0xFF] };
        let sta = sta_config(&ROUTER, 5, false, Some(ht), None);
        assert_eq!((u32_at(&sta, 40), u32_at(&sta, 44), u32_at(&sta, 56), u32_at(&sta, 60)), (1, 0, 5, 3));
        // Wi-Fi 5: two streams from its VHT map, its VHT A-MPDU size (7).
        let vht = Vht { info: 0x0F8001B2, rx_mcs: 0xFFFA, width: 1 };
        let sta = sta_config(&ROUTER, 5, false, Some(ht), Some(vht));
        assert_eq!((u32_at(&sta, 40), u32_at(&sta, 56), u32_at(&sta, 60)), (1, 5, 7));
        let one = Vht { rx_mcs: 0xFFFE, ..vht };
        assert_eq!(u32_at(&sta_config(&ROUTER, 5, false, Some(ht), Some(one)), 40), 0);
        // Linux's bytes for the session protection.
        assert_eq!(session_protection(ADD), [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0x6E, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mac = mac_modify(&US, Some(0x801), false);
        assert_eq!((u32_at(&mac, 4), u32_at(&mac, 20), mac[36], u16::from_le_bytes([mac[40], mac[41]]), mac[44]), (MODIFY, 0x04, 1, 1, 0x20));
        assert_eq!(mac_modify(&US, Some(1), true)[44], 0);
        assert_eq!(u32_at(&mac_modify(&US, None, false), 20), 0x0C);
        let pairwise = sec_key(ADD, 0, false, Cipher::Ccmp, &[7; 16]);
        assert_eq!((u32_at(&pairwise, 4), u32_at(&pairwise, 8), u32_at(&pairwise, 12)), (1, 0, 0x02));
        assert_eq!(&pairwise[16..32], &[7; 16]);
        assert!(pairwise[32..].iter().all(|&b| b == 0));
        let group = sec_key(ADD, 1, true, Cipher::Ccmp, &[9; 16]);
        assert_eq!((u32_at(&group, 8), u32_at(&group, 12)), (1, 0x42));
        // A TKIP group key as 802.11 gives it: the temporal key (1s), the
        // router's Michael key for sending (2s), then for receiving (3s).
        let tkip: Vec<u8> = [[1u8; 16].as_slice(), &[2; 8], &[3; 8]].concat();
        let group = sec_key(ADD, 2, true, Cipher::Tkip, &tkip);
        assert_eq!((u32_at(&group, 8), u32_at(&group, 12)), (2, 0x43));
        // As Linux lays out what wpa_supplicant gives it: the Michael keys
        // swapped, and ours to receive with is the router's for sending.
        assert_eq!(&group[16..32], &[1; 16]);
        assert_eq!(&group[32..48], [[3u8; 8], [2; 8]].concat().as_slice());
        assert_eq!(&group[48..56], &[2; 8]);
        assert_eq!(&group[56..64], &[3; 8]);
        assert!(group[64..].iter().all(|&b| b == 0));
        let removed = sec_key(REMOVE, 2, true, Cipher::Tkip, &[]);
        assert_eq!((u32_at(&removed, 0), u32_at(&removed, 12)), (REMOVE, 0x43));
        assert!(removed[16..].iter().all(|&b| b == 0));
        assert_eq!(&mcast_filter(&ROUTER)[3..10], &[1, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
        let mut missed = [0u8; 20];
        missed[4] = 7;
        missed[8] = 20;
        assert_eq!(missed_beacons(&missed), Some((7, 20)));
    }
}
