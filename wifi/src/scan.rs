//! Scanning for networks with an AX210-family card's firmware, and what it
//! needs set up first (Linux's iwlwifi `mvm/scan.c`, `fw/api/scan.h`,
//! `fw/api/mac-cfg.h`, `fw/api/nvm-reg.h`, for the versions the AX211's
//! firmware 89 asks for: scan request 17, scan configuration 5, MAC and
//! link configuration 2):
//!
//! - the regulatory domain, "ZZ" (the world) to start with, which the
//!   firmware then narrows down itself (LAR) from what it hears;
//! - the scan configuration: which antennas;
//! - a MAC (this card's address, as a station) and a link for it;
//! - the scan request: the channels, how long to listen on each, and the
//!   probe request to send (a wildcard one: "who's there?").
//!
//! Routers' beacons and probe responses then come in as received frames,
//! and the firmware says when it's done.

use alloc::vec::Vec;

use crate::ieee80211::Address;

/// Commands (group, ID).
pub const MCC_UPDATE: (u8, u8) = (0, 0xC8);
pub const SCAN_CONFIG: (u8, u8) = (0, 0x0C);
pub const SCAN_REQUEST: (u8, u8) = (0, 0x0D);
pub const SCAN_ABORT: (u8, u8) = (0, 0x0E);
pub const MAC_CONFIG: (u8, u8) = (3, 0x08);
pub const LINK_CONFIG: (u8, u8) = (3, 0x09);
/// Notifications.
pub const SCAN_COMPLETE: u8 = 0x0F;
pub const SCAN_ITERATION_COMPLETE: u8 = 0xB5;

/// Bands as the firmware numbers them.
pub const BAND_5GHZ: u8 = 0;
pub const BAND_24GHZ: u8 = 1;

/// The channels scanned when the firmware gave no country's rules (see
/// `regulatory::Rules::scan_channels` for when it did): 2.4 GHz's 1 to 13,
/// and 5 GHz's, each with whether to probe there. Only 1 to 11 are probed
/// (they're allowed everywhere); the rest are listened on.
pub fn channels() -> Vec<(u8, u8, bool)> {
    let mut list: Vec<(u8, u8, bool)> = (1..=13).map(|c| (c, BAND_24GHZ, c <= 11)).collect();
    let five = [36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 149, 153, 157, 161, 165];
    list.extend(five.iter().map(|&c| (c, BAND_5GHZ, false)));
    list
}

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

/// MCC_UPDATE_CMD: the regulatory domain "ZZ", asking for the current one.
pub fn mcc_update() -> [u8; 28] {
    let mut bytes = [0u8; 28];
    put(&mut bytes, 0, &0x5A5Au16.to_le_bytes());
    bytes[2] = 0x10; // MCC_SOURCE_GET_CURRENT
    bytes
}

/// What MCC_UPDATE's answer says: its status, and the country code in
/// effect (two letters).
pub fn mcc_answer(answer: &[u8]) -> Option<(u32, [u8; 2])> {
    if answer.len() < 6 {
        return None;
    }
    let status = u32::from_le_bytes(answer[..4].try_into().unwrap());
    let mcc = u16::from_le_bytes([answer[4], answer[5]]);
    Some((status, [(mcc >> 8) as u8, mcc as u8]))
}

/// SCAN_CFG_CMD version 5: the antennas to send and listen with.
pub fn scan_config(tx_antennas: u32, rx_antennas: u32) -> [u8; 12] {
    let mut bytes = [0u8; 12];
    put(&mut bytes, 4, &tx_antennas.to_le_bytes());
    put(&mut bytes, 8, &rx_antennas.to_le_bytes());
    bytes
}

/// MAC_CONFIG_CMD version 2: adding MAC 0, a station (not yet associated)
/// with address `own`, taking group frames and beacons.
pub fn mac_config(own: &Address) -> [u8; 52] {
    let mut bytes = [0u8; 52];
    put(&mut bytes, 4, &1u32.to_le_bytes()); // add
    put(&mut bytes, 8, &5u32.to_le_bytes()); // a BSS station
    put(&mut bytes, 12, own);
    put(&mut bytes, 20, &0x0Cu32.to_le_bytes()); // group frames, beacons
    bytes
}

/// LINK_CONFIG_CMD: adding link 0, for MAC 0, not yet on a channel.
pub fn link_config(own: &Address) -> [u8; 208] {
    let mut bytes = [0u8; 208];
    put(&mut bytes, 0, &1u32.to_le_bytes()); // add
    put(&mut bytes, 12, &u32::MAX.to_le_bytes()); // no PHY context
    put(&mut bytes, 16, own);
    bytes
}

/// The probe request the firmware sends on each channel (a wildcard one),
/// and where its parts are: (header, 2.4 GHz elements, 5 GHz elements,
/// common elements) as (offset, length).
fn probe_request(own: &Address) -> (Vec<u8>, [(u16, u16); 4]) {
    let mut frame = alloc::vec![0x40, 0, 0, 0];
    frame.extend_from_slice(&[0xFF; 6]);
    frame.extend_from_slice(own);
    frame.extend_from_slice(&[0xFF; 6]);
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&[0, 0]); // SSID: any
    let header = (0, frame.len() as u16);
    // 2.4 GHz: rates 1, 2, 5.5, 11, 6, 9, 12, 18; 24, 36, 48, 54 Mb/s; and
    // the channel (the firmware fills it in).
    let start = frame.len();
    frame.extend_from_slice(&[0x01, 8, 0x02, 0x04, 0x0B, 0x16, 0x0C, 0x12, 0x18, 0x24]);
    frame.extend_from_slice(&[0x32, 4, 0x30, 0x48, 0x60, 0x6C]);
    frame.extend_from_slice(&[0x03, 1, 0]);
    let low = (start as u16, (frame.len() - start) as u16);
    // 5 GHz: OFDM rates only.
    let start = frame.len();
    frame.extend_from_slice(&[0x01, 8, 0x0C, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6C]);
    let high = (start as u16, (frame.len() - start) as u16);
    // Common: a transmit power report (Microsoft's TPC element), which the
    // firmware fills in.
    let start = frame.len();
    frame.extend_from_slice(&[0xDD, 7, 0x00, 0x50, 0xF2, 0x08, 0, 0, 0]);
    let common = (start as u16, (frame.len() - start) as u16);
    (frame, [header, low, high, common])
}

/// The size of SCAN_REQ_UMAC version 17.
pub const SCAN_REQUEST_SIZE: usize = 1940;

/// SCAN_REQ_UMAC version 17: a scan of `channels` (channel, band, and
/// whether to probe there with a wildcard probe request, or only listen),
/// `uid` 0; all of it passive if no channel is probed.
pub fn scan_request(own: &Address, channels: &[(u8, u8, bool)]) -> Vec<u8> {
    let mut bytes = alloc::vec![0u8; SCAN_REQUEST_SIZE];
    let active = channels.iter().any(|&(_, _, probe)| probe);
    // uid, priority.
    put(&mut bytes, 4, &6u32.to_le_bytes());
    // General parameters: pass all frames on, adaptive dwell; forced
    // passive if passive.
    let flags: u16 = if active { 0x0082 } else { 0x0882 };
    put(&mut bytes, 8, &flags.to_le_bytes());
    bytes[11] = 0; // link 0
    bytes[12] = 10; // active dwell, both bands (ms)
    bytes[13] = 10;
    bytes[14] = 2; // adaptive dwell defaults: 2.4 GHz, 5 GHz, social
    bytes[15] = 8;
    bytes[16] = 10;
    put(&mut bytes, 18, &300u16.to_le_bytes()); // adaptive dwell budget
    put(&mut bytes, 36, &6u32.to_le_bytes()); // priority
    bytes[40] = 110; // passive dwell, both bands (ms)
    bytes[41] = 110;
    // Channel parameters: in order, then each channel.
    let channels = &channels[..channels.len().min(67)];
    bytes[44] = 0x20;
    bytes[45] = channels.len() as u8;
    bytes[46] = 10;
    bytes[47] = 2;
    for (i, &(channel, band, probe)) in channels.iter().enumerate() {
        let at = 48 + 8 * i;
        // Probe with SSID 0 (the wildcard) where allowed; the band in bits
        // 30 and 31.
        let flags = (band as u32) << 30 | if probe { 1 } else { 0 };
        put(&mut bytes, at, &flags.to_le_bytes());
        bytes[at + 4] = channel;
        bytes[at + 6] = 1; // once
    }
    // Periodic parameters: one iteration.
    bytes[586] = 1;
    // Probe parameters: the probe request's parts, then the frame.
    let (frame, parts) = probe_request(own);
    let (common_at, common_length) = parts[3];
    let six = parts[2].0 + parts[2].1;
    let layout = [parts[0], parts[1], parts[2], (six, 0), (common_at, common_length)];
    for (i, (offset, length)) in layout.iter().enumerate() {
        put(&mut bytes, 596 + 4 * i, &offset.to_le_bytes());
        put(&mut bytes, 598 + 4 * i, &length.to_le_bytes());
    }
    put(&mut bytes, 616, &frame);
    bytes
}

/// What SCAN_COMPLETE_UMAC says: its uid, and status (1 done, 2 aborted).
pub fn scan_complete(data: &[u8]) -> Option<(u32, u8)> {
    (data.len() >= 8).then(|| (u32::from_le_bytes(data[..4].try_into().unwrap()), data[6]))
}

/// SCAN_ABORT_UMAC for `uid`.
pub fn scan_abort(uid: u32) -> [u8; 8] {
    let mut bytes = [0u8; 8];
    put(&mut bytes, 0, &uid.to_le_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Address = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn the_scan_request() {
        let list: Vec<(u8, u8, bool)> = channels().iter().map(|&(c, b, _)| (c, b, true)).collect();
        assert_eq!(list.len(), 38);
        let bytes = scan_request(&US, &list);
        assert_eq!(bytes.len(), 1940);
        assert_eq!((u32_at(&bytes, 0), u32_at(&bytes, 4)), (0, 6));
        assert_eq!(u16_at(&bytes, 8), 0x0082);
        assert_eq!(u16_at(&bytes, 18), 300);
        assert_eq!(u32_at(&bytes, 36), 6);
        assert_eq!(&bytes[40..42], &[110, 110]);
        assert_eq!(&bytes[44..48], &[0x20, 38, 10, 2]);
        // Channel 1 (2.4 GHz) first, channel 36 (5 GHz) fourteenth.
        assert_eq!((u32_at(&bytes, 48), bytes[52], bytes[54]), (0x4000_0001, 1, 1));
        assert_eq!((u32_at(&bytes, 48 + 8 * 13), bytes[52 + 8 * 13]), (0x0000_0001, 36));
        assert_eq!(bytes[586], 1);
        // The probe request: its header (26 bytes with the SSID), then the
        // bands' elements, then the common ones; 6 GHz's empty.
        assert_eq!((u16_at(&bytes, 596), u16_at(&bytes, 598)), (0, 26));
        assert_eq!((u16_at(&bytes, 600), u16_at(&bytes, 602)), (26, 19));
        assert_eq!((u16_at(&bytes, 604), u16_at(&bytes, 606)), (45, 10));
        assert_eq!((u16_at(&bytes, 608), u16_at(&bytes, 610)), (55, 0));
        assert_eq!((u16_at(&bytes, 612), u16_at(&bytes, 614)), (55, 9));
        assert_eq!(&bytes[616..618], &[0x40, 0]);
        assert_eq!(&bytes[626..632], &US);
        assert_eq!(&bytes[640..642], &[0, 0]);
        assert_eq!(bytes[616 + 55], 0xDD);
        // Nothing after the frame: no directed SSIDs, short SSIDs or BSSIDs.
        assert!(bytes[616 + 64..].iter().all(|&b| b == 0));
        // Passive: forced passive, no probes.
        let quiet: Vec<(u8, u8, bool)> = list.iter().map(|&(c, b, _)| (c, b, false)).collect();
        let passive = scan_request(&US, &quiet);
        assert_eq!(u16_at(&passive, 8), 0x0882);
        assert_eq!(u32_at(&passive, 48), 0x4000_0000);
        // Without the country's rules: probing on 1 to 11 only.
        let fallback = scan_request(&US, &channels());
        assert_eq!(u16_at(&fallback, 8), 0x0082);
        assert_eq!((u32_at(&fallback, 48 + 8 * 10), u32_at(&fallback, 48 + 8 * 11)), (0x4000_0001, 0x4000_0000));
        assert_eq!(u32_at(&fallback, 48 + 8 * 13), 0);
    }

    #[test]
    fn setup_commands() {
        let mcc = mcc_update();
        assert_eq!(&mcc[..4], &[0x5A, 0x5A, 0x10, 0]);
        let mut answer = [0u8; 8];
        answer[4..6].copy_from_slice(&0x494Eu16.to_le_bytes()); // "IN"
        assert_eq!(mcc_answer(&answer), Some((0, *b"IN")));
        assert_eq!(scan_config(3, 3), [0, 0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0]);
        let mac = mac_config(&US);
        assert_eq!((u32_at(&mac, 4), u32_at(&mac, 8), u32_at(&mac, 20)), (1, 5, 0x0C));
        assert_eq!(&mac[12..18], &US);
        let link = link_config(&US);
        assert_eq!((u32_at(&link, 0), u32_at(&link, 8), u32_at(&link, 12)), (1, 0, u32::MAX));
        assert_eq!(&link[16..22], &US);
        let mut done = [0u8; 16];
        done[6] = 1;
        assert_eq!(scan_complete(&done), Some((0, 1)));
    }
}
