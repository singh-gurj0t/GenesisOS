//! Talking to a running AX210-family card (Linux's iwlwifi: `pcie/tx-gen2.c`,
//! `pcie/rx.c`, `fw/api/cmdhdr.h`, `fw/api/rx.h`): commands to its firmware,
//! and what it sends back, laid out as the card wants them.
//!
//! - A command is a wide header (its ID, group, sequence and length) and its
//!   bytes. It goes in a slot of the command ring (queue 0): a descriptor
//!   (TFD) saying where its pieces are, the first 20 bytes in a buffer of
//!   their own (the card may write back to it), the rest straight from the
//!   command. Writing the new count of commands to a register sends it.
//! - The firmware answers on the receive ring with a packet carrying the
//!   same sequence; notifications have the sequence's top bit set.
//! - Frames received over the air (beacons, data...) come as
//!   `REPLY_RX_MPDU_CMD` packets: a 64-byte descriptor (length, status,
//!   signal strength, channel), then the 802.11 frame.

use alloc::vec::Vec;

/// The register a command's slot count goes to (with the queue in the top
/// half: 0 here).
pub const WRITE_POINTER: u64 = 0x460;
/// A ring descriptor's size, and the first piece's.
pub const TFD_SIZE: usize = 256;
pub const FIRST_PIECE: usize = 20;
/// The sequence bit marking a notification (not an answer).
pub const NOTIFICATION: u16 = 0x8000;

/// A command for the firmware, with its wide header. Commands of group 0
/// go as group 1 (the same commands, in the long form).
pub fn command(group: u8, id: u8, sequence: u16, payload: &[u8]) -> Vec<u8> {
    command_version(group, id, 0, sequence, payload)
}

/// Like [`command`], with a version in the header (a few commands say
/// which layout they are that way).
pub fn command_version(group: u8, id: u8, version: u8, sequence: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + payload.len());
    bytes.extend_from_slice(&[id, if group == 0 { 1 } else { group }]);
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&[0, version]);
    bytes.extend_from_slice(payload);
    bytes
}

/// A ring descriptor for `pieces` (physical address, length), at most 25.
pub fn tfd(pieces: &[(u64, u16)]) -> [u8; TFD_SIZE] {
    let mut bytes = [0u8; TFD_SIZE];
    let count = pieces.len().min(25);
    bytes[..2].copy_from_slice(&(count as u16).to_le_bytes());
    for (i, &(address, length)) in pieces.iter().take(count).enumerate() {
        let at = 2 + 10 * i;
        bytes[at..at + 2].copy_from_slice(&length.to_le_bytes());
        bytes[at + 2..at + 10].copy_from_slice(&address.to_le_bytes());
    }
    bytes
}

/// The answer's status, for commands that answer with just one (a 32-bit
/// word: 0 is success).
pub fn status(answer: &[u8]) -> Option<u32> {
    (answer.len() == 4).then(|| u32::from_le_bytes(answer.try_into().unwrap()))
}

/// A frame the card received.
#[derive(Debug, PartialEq, Eq)]
pub struct Received {
    /// The 802.11 frame, without the card's padding or its checksum.
    pub frame: Vec<u8>,
    /// Signal strength in dBm (the stronger antenna's), if measured.
    pub signal: Option<i8>,
    pub channel: u8,
    /// The descriptor's status word (decryption and the like).
    pub status: u32,
}

/// How a protected frame the card received may be used, from its status
/// word, deciding as Linux's iwlwifi does (`iwl_mvm_rx_crypto`): the
/// length of the security header to skip, or `None` to drop it. For CCMP
/// (and GCMP) only the MIC check counts; for TKIP the ICV and, on these
/// cards, the Michael check. A frame the card found no key for (it came
/// before the group key, say) can't be used.
pub fn decrypted(status: u32) -> Option<usize> {
    const ICV_OK: u32 = 1 << 5;
    const MIC_OK: u32 = 1 << 6;
    match status >> 8 & 0x7 {
        2 | 5 => (status & MIC_OK != 0).then_some(8),
        3 => (status & ICV_OK != 0 && status & MIC_OK != 0).then_some(8),
        _ => None,
    }
}

/// An 802.11 header's length.
pub fn header_length(frame: &[u8]) -> usize {
    let (Some(&control), Some(&flags)) = (frame.first(), frame.get(1)) else { return 0 };
    match control & 0x0C {
        0x00 => 24,                                // management
        0x04 => if control & 0xF0 >= 0xB0 { 16 } else { 10 }, // control (roughly)
        _ => {
            let mut length = 24;
            if flags & 0b11 == 0b11 {
                length += 6; // four addresses
            }
            if control & 0x80 != 0 {
                length += 2; // QoS
            }
            if flags & 0x80 != 0 && control & 0x80 != 0 {
                length += 4; // HT control
            }
            length
        }
    }
}

/// Reads a `REPLY_RX_MPDU_CMD` packet's data.
pub fn received(data: &[u8]) -> Option<Received> {
    const DESCRIPTOR: usize = 64;
    if data.len() < DESCRIPTOR {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let length = u16::from_le_bytes([data[0], data[1]]) as usize;
    let (flags1, flags2) = (data[2], data[3]);
    let status = word(12);
    // A bad checksum, or the card's buffer overran.
    if status & 0b11 != 0b11 {
        return None;
    }
    let padded = flags2 & 0x20 != 0;
    let checksum = ((flags1 & 0xF0) >> 4) as usize * 2;
    let available = data.len() - DESCRIPTOR;
    let mut frame = data[DESCRIPTOR..DESCRIPTOR + length.min(available)].to_vec();
    if padded {
        // Two bytes after the header (and its security header, if any).
        let protected = frame.get(1).is_some_and(|&f| f & 0x40 != 0);
        let at = header_length(&frame) + if protected { 8 } else { 0 };
        if at + 2 <= frame.len() {
            frame.drain(at..at + 2);
        }
    }
    frame.truncate(frame.len().saturating_sub(checksum));
    let energy = |e: u8| (e != 0).then_some(-(e.min(127) as i8));
    let signal = match (energy(data[40]), energy(data[41])) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    Some(Received { frame, signal, channel: data[42], status })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_and_descriptors() {
        let bytes = command(0, 0x98, 5, &[1, 0, 0, 0]);
        assert_eq!(bytes, [0x98, 1, 5, 0, 4, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(command(0xC, 2, 0x7F, &[])[..2], [2, 0xC]);
        let tfd = tfd(&[(0x1000, 20), (0x1_2345_6014, 300)]);
        assert_eq!(&tfd[..2], &[2, 0]);
        assert_eq!(&tfd[2..4], &[20, 0]);
        assert_eq!(u64::from_le_bytes(tfd[4..12].try_into().unwrap()), 0x1000);
        assert_eq!(u16::from_le_bytes([tfd[12], tfd[13]]), 300);
        assert_eq!(u64::from_le_bytes(tfd[14..22].try_into().unwrap()), 0x1_2345_6014);
        assert_eq!(status(&[0, 0, 0, 0]), Some(0));
        assert_eq!(status(&[0; 8]), None);
    }

    #[test]
    fn reads_received_frames() {
        // A beacon (24-byte header, then 12 bytes of body), padded with two
        // bytes after its header, with a 4-byte checksum after it.
        let mut beacon = alloc::vec![0x80, 0, 0, 0];
        beacon.extend_from_slice(&[0xFF; 6]);
        beacon.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        beacon.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        beacon.extend_from_slice(&[0, 0]);
        let body: Vec<u8> = (0..12).collect();
        let mut data = alloc::vec![0u8; 64];
        let on_air = 24 + 2 + 12 + 4;
        data[0..2].copy_from_slice(&(on_air as u16).to_le_bytes());
        data[2] = 2 << 4; // a 4-byte checksum
        data[3] = 12 | 0x20; // header 12 words, padded
        data[12..16].copy_from_slice(&3u32.to_le_bytes());
        data[40] = 52;
        data[41] = 61;
        data[42] = 6;
        data.extend_from_slice(&beacon);
        data.extend_from_slice(&[0xEE, 0xEE]);
        data.extend_from_slice(&body);
        data.extend_from_slice(&[0xCC; 4]);
        let got = received(&data).unwrap();
        assert_eq!(got.frame, [beacon.clone(), body].concat());
        assert_eq!((got.signal, got.channel), (Some(-52), 6));
        // A bad checksum, and too short.
        data[12] = 2;
        assert_eq!(received(&data), None);
        assert_eq!(received(&[0; 40]), None);
        assert_eq!(header_length(&[0x88, 0x02]), 26);
        assert_eq!(header_length(&[0x08, 0x03]), 30);
    }

    #[test]
    fn decrypted_as_linux_decides() {
        // CCMP: the MIC check alone counts (not the "decrypted" bit).
        assert_eq!(decrypted(0x0200 | 1 << 6), Some(8));
        assert_eq!(decrypted(0x0200 | 1 << 6 | 1 << 11), Some(8));
        assert_eq!(decrypted(0x0200 | 1 << 11), None);
        // GCMP, likewise.
        assert_eq!(decrypted(0x0500 | 1 << 6), Some(8));
        // TKIP: the ICV and the Michael check.
        assert_eq!(decrypted(0x0300 | 1 << 5 | 1 << 6), Some(8));
        assert_eq!(decrypted(0x0300 | 1 << 5), None);
        assert_eq!(decrypted(0x0300 | 1 << 6), None);
        // No key for it, WEP, or unknown.
        assert_eq!(decrypted(0x0000 | 1 << 6), None);
        assert_eq!(decrypted(0x0100 | 1 << 5), None);
        assert_eq!(decrypted(0x0700 | 1 << 6), None);
    }
}
