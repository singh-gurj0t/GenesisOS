//! Sending frames with an AX210-family card (Linux's iwlwifi:
//! `pcie/tx-gen2.c`, `fw/api/tx.h`, `fw/api/datapath.h`, `fw/api/rs.h`, for
//! this firmware's versions: queue configuration 3, TX command 10, its
//! answer 7, rate control configuration 4, rates in format 2).
//!
//! - A queue is a ring of descriptors (TFDs) the driver allocates, with a
//!   table of each frame's length, and a station and TID (traffic class)
//!   it's for; the firmware says which queue number it got. Management
//!   frames go on TID 15's queue, data on TID 0's.
//! - Each frame is a TX command (its length, flags, rate) with the 802.11
//!   header inside it, then the body: the descriptor points at the
//!   command's first 20 bytes (a copy the card may write back to), the rest
//!   of it with the header, and the body.
//! - The firmware answers each frame with how it went, and how far the
//!   queue's been read (so the slots can be used again).

use alloc::vec::Vec;

/// Commands (group, ID).
pub const QUEUE_CONFIG: (u8, u8) = (5, 0x17);
pub const TLC_CONFIG: (u8, u8) = (5, 0x0F);
pub const TX_FLUSH: (u8, u8) = (0, 0x1E);
/// A frame's TX command, and the firmware's answer to it.
pub const TX_COMMAND: u8 = 0x1C;

/// TIDs: management frames, and (non-QoS) data.
pub const MANAGEMENT_TID: u8 = 15;
pub const DATA_TID: u8 = 0;

/// TX command flags: the rate is the one given; no encryption.
pub const FLAG_HOST_RATE: u16 = 1 << 0;
pub const FLAG_NO_ENCRYPTION: u16 = 1 << 1;

/// Rates (format 2) on antenna B, which Linux starts management frames on:
/// 6 Mb/s OFDM (5 GHz) and 1 Mb/s CCK (2.4 GHz).
pub const RATE_6M: u32 = 0x8100;
pub const RATE_1M: u32 = 0x8000;

/// The byte-count table: 1024 two-byte entries, 256-byte aligned.
pub const BYTE_COUNTS_SIZE: usize = 2048;
/// Where the 802.11 header goes in a frame's command buffer: after the
/// 4-byte packet header and the 28-byte TX command.
pub const HEADER_AT: usize = 32;

fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}

/// SCD_QUEUE_CONFIG_CMD version 3, adding a queue of `entries` (a power of
/// two, 128 to 1024) for station `station`'s `tid`.
pub fn queue_add(station: u8, tid: u8, entries: usize, byte_counts: u64, descriptors: u64) -> [u8; 36] {
    let mut bytes = [0u8; 36];
    put(&mut bytes, 4, &(1u32 << station).to_le_bytes());
    bytes[8] = tid;
    put(&mut bytes, 16, &(entries.trailing_zeros() - 3).to_le_bytes());
    put(&mut bytes, 20, &byte_counts.to_le_bytes());
    put(&mut bytes, 28, &descriptors.to_le_bytes());
    bytes
}

/// SCD_QUEUE_CONFIG_CMD removing station `station`'s queue for `tid`.
pub fn queue_remove(station: u8, tid: u8) -> [u8; 36] {
    let mut bytes = [0u8; 36];
    put(&mut bytes, 0, &1u32.to_le_bytes());
    put(&mut bytes, 4, &(1u32 << station).to_le_bytes());
    put(&mut bytes, 8, &(tid as u32).to_le_bytes());
    bytes
}

/// The queue configuration's answer (8 bytes): the queue number, and
/// where its write pointer starts. (Its flags aren't a failure: the AX211's
/// firmware sets 1, "enabled", on a queue it made, and Linux never looks.)
pub fn queue_answer(answer: &[u8]) -> Option<(u16, u16)> {
    (answer.len() == 8).then(|| (u16::from_le_bytes([answer[0], answer[1]]), u16::from_le_bytes([answer[4], answer[5]])))
}

/// TXPATH_FLUSH: everything queued for `station` dropped.
pub fn flush(station: u8) -> [u8; 8] {
    let mut bytes = [0u8; 8];
    put(&mut bytes, 0, &(station as u32).to_le_bytes());
    put(&mut bytes, 4, &0xFFFFu16.to_le_bytes());
    bytes
}

/// A frame laid out for the card: the command buffer (packet header, TX
/// command, the 802.11 header, padding) and where the body starts in the
/// frame.
pub struct Laid {
    pub command: Vec<u8>,
    /// How many bytes of `command` from byte 20 the second piece takes.
    pub second: usize,
    pub body_at: usize,
    /// The TX command's length (for the byte-count table).
    pub length: u16,
}

/// Lays out `frame` (an 802.11 frame) to send on queue `queue`, slot
/// `slot`: with `rate` (or the firmware's rate control if `None`), and
/// unencrypted if `encrypt` is false.
pub fn lay_out(frame: &[u8], queue: u16, slot: u16, rate: Option<u32>, encrypt: bool) -> Laid {
    let header = crate::transport::header_length(frame).min(frame.len());
    let sequence = (queue & 0x1F) << 8 | (slot & 0xFF);
    let mut command = alloc::vec![0u8; HEADER_AT + header + 2];
    command[0] = TX_COMMAND;
    put(&mut command, 2, &sequence.to_le_bytes());
    let length = frame.len() as u16;
    put(&mut command, 4, &length.to_le_bytes());
    let mut flags = 0;
    if rate.is_some() {
        flags |= FLAG_HOST_RATE;
    }
    if !encrypt {
        flags |= FLAG_NO_ENCRYPTION;
    }
    put(&mut command, 6, &flags.to_le_bytes());
    // The header's size (in 2-byte words), and padding after it when it
    // isn't a multiple of 4.
    let padded = header % 4 == 2;
    let assist = ((header / 2) as u32) << 8 | if padded { 1 << 13 } else { 0 };
    put(&mut command, 8, &assist.to_le_bytes());
    put(&mut command, 20, &rate.unwrap_or(0).to_le_bytes());
    put(&mut command, HEADER_AT, &frame[..header]);
    let second = (12 + header).next_multiple_of(4);
    command.truncate(20 + second);
    Laid { command, second, body_at: header, length }
}

/// A byte-count table entry: the frame's length, and how many 64-byte
/// chunks of its descriptor the card fetches (less one).
pub fn byte_count(length: u16, pieces: usize) -> u16 {
    let chunks = (2 + 10 * pieces).div_ceil(64) - 1;
    (length & 0x3FFF) | (chunks as u16) << 14
}

/// How a frame went (the TX command's answer, version 7).
#[derive(Debug, PartialEq, Eq)]
pub struct Sent {
    /// 0x01 and 0x02 are acknowledged; 0x82/0x83 got no acknowledgement.
    pub status: u8,
    pub retries: u8,
    pub queue: u16,
    /// Every slot before this one is done with.
    pub done_to: u16,
}

impl Sent {
    pub fn acknowledged(&self) -> bool {
        matches!(self.status, 0x01 | 0x02)
    }
}

pub fn sent(data: &[u8]) -> Option<Sent> {
    (data.len() >= 48).then(|| Sent {
        status: data[40],
        retries: data[3],
        queue: u16::from_le_bytes([data[36], data[37]]),
        done_to: u16::from_le_bytes([data[44], data[45]]),
    })
}

/// The legacy rates a router's rate elements (in 500 kb/s) give, as rate
/// control's bitmap: bits 0 to 3 for 1, 2, 5.5 and 11 Mb/s, 4 to 11 for 6
/// to 54.
pub fn legacy_rates(rates: &[u8]) -> u16 {
    const RATES: [u8; 12] = [2, 4, 11, 22, 12, 18, 24, 36, 48, 72, 96, 108];
    let mut bitmap = 0;
    for rate in rates {
        if let Some(bit) = RATES.iter().position(|&r| r == rate & 0x7F) {
            bitmap |= 1 << bit;
        }
    }
    bitmap
}

/// TLC_MNG_CONFIG_CMD version 4: rate control for station `station`,
/// legacy rates (non-HT) at 20 MHz, with `antennas`.
pub fn tlc_config(station: u8, rates: u16, antennas: u8) -> [u8; 28] {
    let mut bytes = [0u8; 28];
    bytes[0] = station;
    bytes[6] = antennas;
    put(&mut bytes, 10, &rates.to_le_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queues() {
        let add = queue_add(0, MANAGEMENT_TID, 128, 0x1000, 0x2000_0000);
        assert_eq!(u32::from_le_bytes(add[0..4].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(add[4..8].try_into().unwrap()), 1);
        assert_eq!((add[8], u32::from_le_bytes(add[16..20].try_into().unwrap())), (15, 4));
        assert_eq!(u64::from_le_bytes(add[20..28].try_into().unwrap()), 0x1000);
        assert_eq!(u64::from_le_bytes(add[28..36].try_into().unwrap()), 0x2000_0000);
        assert_eq!(queue_add(0, 0, 256, 0, 0)[16], 5);
        assert_eq!(queue_answer(&[3, 0, 0, 0, 0x10, 0, 0, 0]), Some((3, 0x10)));
        // What the laptop's card answered: queue 1, flags 1 (enabled).
        assert_eq!(queue_answer(&[1, 0, 1, 0, 0, 0, 0, 0]), Some((1, 0)));
        assert_eq!(queue_answer(&[1, 0, 1, 0]), None);
        assert_eq!(&queue_remove(0, 15)[..12], &[1, 0, 0, 0, 1, 0, 0, 0, 15, 0, 0, 0]);
    }

    #[test]
    fn frames() {
        // An authentication frame: a 24-byte header and 6 bytes of body.
        let frame = crate::ieee80211::authentication(&[2, 0, 0, 0, 0, 2], &[2, 0, 0, 0, 0, 1]);
        let laid = lay_out(&frame, 3, 7, Some(RATE_6M), false);
        assert_eq!(&laid.command[..4], &[0x1C, 0, 7, 3]);
        assert_eq!(u16::from_le_bytes([laid.command[4], laid.command[5]]), 30);
        assert_eq!(u16::from_le_bytes([laid.command[6], laid.command[7]]), 3);
        assert_eq!(u32::from_le_bytes(laid.command[8..12].try_into().unwrap()), 0x0C00);
        assert_eq!(u32::from_le_bytes(laid.command[20..24].try_into().unwrap()), 0x8100);
        assert_eq!(&laid.command[32..56], &frame[..24]);
        // The second piece: command bytes 20 to 31 and the header.
        assert_eq!((laid.second, laid.body_at, laid.command.len()), (36, 24, 56));
        // A QoS data frame's 26-byte header is padded to 28.
        let mut qos = alloc::vec![0x88, 0x01, 0, 0];
        qos.extend_from_slice(&[0; 22]);
        qos.extend_from_slice(&[1, 2, 3]);
        let laid = lay_out(&qos, 4, 0, None, true);
        assert_eq!(u32::from_le_bytes(laid.command[8..12].try_into().unwrap()), 0x2D00);
        assert_eq!(u16::from_le_bytes([laid.command[6], laid.command[7]]), 0);
        assert_eq!((laid.second, laid.body_at), (40, 26));
        assert_eq!(byte_count(30, 3), 30);
        assert_eq!(byte_count(1500, 7), 1500 | 1 << 14);
    }

    #[test]
    fn answers_and_rates() {
        let mut data = [0u8; 48];
        data[3] = 2;
        data[36] = 3;
        data[40] = 0x01;
        data[44] = 8;
        assert_eq!(sent(&data), Some(Sent { status: 1, retries: 2, queue: 3, done_to: 8 }));
        assert!(sent(&data).unwrap().acknowledged());
        // b/g rates, the basic ones marked.
        assert_eq!(legacy_rates(&[0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6C]), 0x0FFF);
        assert_eq!(legacy_rates(&[0x8C, 0x12, 0x98, 0x24, 0xB0, 0x48, 0x60, 0x6C]), 0x0FF0);
        let tlc = tlc_config(0, 0x0FF0, 3);
        assert_eq!((tlc[0], tlc[6], u16::from_le_bytes([tlc[10], tlc[11]])), (0, 3, 0x0FF0));
    }
}
