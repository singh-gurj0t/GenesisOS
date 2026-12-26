//! The far side of a connection: what a simulated device does on it, from
//! L2CAP up. It too checks what it's sent.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::Device;
use super::hid::{self, Attribute};
use super::security::Responder;
use crate::bytes::Address;
use crate::devices::Transport;

/// A channel opened on a classic connection, by either side.
pub(super) struct Channel {
    pub psm: u16,
    /// Its number on the device's side, and on the PC's (0 while asking).
    pub ours: u16,
    pub theirs: u16,
    /// The settings each side sent were agreed to.
    pub we_settled: bool,
    pub they_settled: bool,
    pub most: usize,
}

impl Channel {
    pub fn open(&self) -> bool {
        self.we_settled && self.they_settled
    }
}

pub struct Peer {
    pub device: Device,
    /// The PC's address.
    pub(super) controller: Address,
    pub(super) now: u64,
    pub(super) began: u64,
    /// The device made the connection.
    pub(super) incoming: bool,
    pub(super) opened: bool,
    /// Being typed; a key's down; when the next goes.
    pub(super) typing: VecDeque<char>,
    pub(super) key_down: bool,
    pub(super) next_key: u64,
    /// Low Energy: its attributes, the longest packet, whether the PC has
    /// asked about that, and has asked for reports.
    pub(super) attributes: Vec<Attribute>,
    pub(super) att_mtu: usize,
    pub(super) att_asked: bool,
    pub(super) reports_on: bool,
    pub(super) violations: Vec<String>,
    pub(super) outgoing: VecDeque<(u16, Vec<u8>)>,
    pub(super) channels: Vec<Channel>,
    next_cid: u16,
    next_id: u8,
    /// Answers that came to what it asked: signalling codes and data.
    pub answers: Vec<(u8, Vec<u8>)>,
    /// The timing the PC gave the connection.
    pub timing: Option<(u16, u16, u16, u16)>,
    /// It ends the connection, for this reason.
    pub(super) over: Option<u8>,
    asked_timing: bool,
    pub(super) numbers: u64,
    pub(super) pairing: Responder,
    /// Why the PC ended a pairing.
    pub(super) failed: Option<u8>,
    pub(super) encrypted: bool,
    noticed: bool,
}

fn word(p: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([p.get(at).copied().unwrap_or(0), p.get(at + 1).copied().unwrap_or(0)])
}

fn words(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

impl Peer {
    pub(super) fn new(device: Device, controller: Address, incoming: bool, now: u64) -> Peer {
        let attributes = if device.transport == Transport::LowEnergy { hid::attributes(&device.descriptor, device.report_id, &device.name) } else { Vec::new() };
        Peer {
            device,
            controller,
            now,
            began: now,
            incoming,
            opened: false,
            typing: VecDeque::new(),
            key_down: false,
            next_key: 0,
            attributes,
            att_mtu: 23,
            att_asked: false,
            reports_on: false,
            violations: Vec::new(),
            outgoing: VecDeque::new(),
            channels: Vec::new(),
            next_cid: 0x0070,
            next_id: 0,
            answers: Vec::new(),
            timing: None,
            over: None,
            asked_timing: false,
            numbers: 0xD1B5_4A32_D192_ED03 ^ now << 7,
            pairing: Responder::default(),
            failed: None,
            encrypted: false,
            noticed: false,
        }
    }

    pub(super) fn violation(&mut self, what: String) {
        if self.violations.len() < 100 {
            self.violations.push(what);
        }
    }

    pub(super) fn tick(&mut self, now: u64) {
        self.now = now;
        let since = now - self.began;
        if self.encrypted && !core::mem::replace(&mut self.noticed, true) && self.device.transport == Transport::LowEnergy {
            self.smp_encrypted();
        }
        // Low Energy devices ask for the timing they'd like after a while.
        if self.device.transport == Transport::LowEnergy && !self.asked_timing && since > 300 {
            self.asked_timing = true;
            // 11.25 to 15 ms, a latency of 20, 3 s.
            self.signal(0x12, &words(&[9, 12, 20, 300]));
        }
        self.hid_tick();
    }

    /// A whole L2CAP packet from the PC.
    pub(super) fn received(&mut self, cid: u16, payload: &[u8]) {
        match (cid, self.device.transport) {
            (0x0001, Transport::Classic) => {
                let mut rest = payload;
                while rest.len() >= 4 {
                    let length = word(rest, 2) as usize;
                    let Some(data) = rest.get(4..4 + length) else { break };
                    self.signalled(rest[0], rest[1], data);
                    rest = &rest[4 + length..];
                }
                if !rest.is_empty() {
                    self.violation(format!("a signalling packet with {} bytes too many", rest.len()));
                }
            }
            (0x0005, Transport::LowEnergy) => {
                if payload.len() < 4 || payload.len() != 4 + word(payload, 2) as usize {
                    return self.violation("a Low Energy signalling packet isn't one command".into());
                }
                self.signalled(payload[0], payload[1], &payload[4..]);
            }
            (0x0004, Transport::LowEnergy) => self.attributes_asked(payload),
            (0x0006, Transport::LowEnergy) => self.smp_received(payload),
            (0x0040.., Transport::Classic) => {
                let Some(channel) = self.channels.iter().find(|c| c.ours == cid) else {
                    return self.violation(format!("data on channel {cid:#x}, which isn't open"));
                };
                let (psm, open, most, theirs) = (channel.psm, channel.open(), channel.most, channel.theirs);
                if !open {
                    return self.violation(format!("data on channel {cid:#x} before it's set up"));
                }
                if payload.len() > most {
                    return self.violation(format!("{} bytes on a channel that takes {most}", payload.len()));
                }
                self.channel_data(psm, theirs, payload);
            }
            _ => self.violation(format!("data on channel {cid:#x}")),
        }
    }

    fn answer(&mut self, code: u8, id: u8, data: &[u8]) {
        let mut packet = alloc::vec![code, id];
        packet.extend_from_slice(&(data.len() as u16).to_le_bytes());
        packet.extend_from_slice(data);
        let cid = if self.device.transport == Transport::Classic { 1 } else { 5 };
        self.outgoing.push_back((cid, packet));
    }

    /// Asks something, with a number of its own.
    pub fn signal(&mut self, code: u8, data: &[u8]) {
        self.next_id = self.next_id % 255 + 1;
        self.answer(code, self.next_id, data);
    }

    /// Asks for a channel to a service of the PC's.
    pub fn open(&mut self, psm: u16) {
        self.next_cid += 1;
        let ours = self.next_cid;
        self.channels.push(Channel { psm, ours, theirs: 0, we_settled: false, they_settled: false, most: self.device.mtu });
        self.signal(0x02, &words(&[psm, ours]));
    }

    fn settle(&mut self, theirs: u16) {
        // What it takes; and an option nobody knows, that may be ignored.
        let mut data = words(&[theirs, 0]);
        data.extend_from_slice(&[0x01, 2]);
        data.extend_from_slice(&(self.device.mtu as u16).to_le_bytes());
        data.extend_from_slice(&[0xFA, 1, 0]);
        self.signal(0x04, &data);
    }

    fn signalled(&mut self, code: u8, id: u8, data: &[u8]) {
        if id == 0 {
            self.violation("a signalling command numbered 0".into());
        }
        let least = [(0x02, 4), (0x03, 8), (0x04, 4), (0x05, 6), (0x06, 4), (0x07, 4), (0x0B, 4), (0x13, 2)];
        if let Some((_, least)) = least.iter().find(|(c, _)| *c == code)
            && data.len() < *least
        {
            return self.violation(format!("signalling command {code:#x} with {} bytes", data.len()));
        }
        match code {
            0x02 => {
                let (psm, theirs) = (word(data, 0), word(data, 2));
                if psm & 0x0101 != 1 || theirs < 0x40 || self.channels.iter().any(|c| c.theirs == theirs) {
                    self.violation(format!("a channel asked for with service {psm:#x}, number {theirs:#x}"));
                }
                if !self.device.services.contains(&psm) {
                    return self.answer(0x03, id, &words(&[0, theirs, 2, 0]));
                }
                self.next_cid += 1;
                let ours = self.next_cid;
                self.channels.push(Channel { psm, ours, theirs, we_settled: false, they_settled: false, most: self.device.mtu });
                // "Wait" first, as many devices do.
                self.answer(0x03, id, &words(&[ours, theirs, 1, 0]));
                self.answer(0x03, id, &words(&[ours, theirs, 0, 0]));
                self.settle(theirs);
            }
            0x03 => {
                let (theirs, ours, result) = (word(data, 0), word(data, 2), word(data, 4));
                let Some(at) = self.channels.iter().position(|c| c.ours == ours) else {
                    return self.violation(format!("an answer about channel {ours:#x}, which wasn't asked for"));
                };
                self.answers.push((code, data.to_vec()));
                match result {
                    0 => {
                        self.channels[at].theirs = theirs;
                        self.settle(theirs);
                    }
                    1 => {}
                    _ => drop(self.channels.remove(at)),
                }
            }
            0x04 => {
                let (ours, flags) = (word(data, 0), word(data, 2));
                let Some(at) = self.channels.iter().position(|c| c.ours == ours && c.theirs != 0) else {
                    return self.violation(format!("settings for channel {ours:#x}, which isn't one"));
                };
                let mut rest = &data[4..];
                while let [kind, length, more @ ..] = rest {
                    let Some(value) = more.get(..*length as usize) else {
                        self.violation("a channel setting is cut short".into());
                        break;
                    };
                    if *kind != 0x01 || value.len() != 2 || word(value, 0) < 48 {
                        self.violation(format!("channel setting {kind:#x} {value:02x?}"));
                    }
                    rest = &more[value.len()..];
                }
                if flags != 0 {
                    self.violation("channel settings to be continued".into());
                }
                self.channels[at].they_settled = true;
                let theirs = self.channels[at].theirs;
                self.answer(0x05, id, &words(&[theirs, 0, 0]));
            }
            0x05 => {
                let (ours, result) = (word(data, 0), word(data, 4));
                match self.channels.iter_mut().find(|c| c.ours == ours) {
                    Some(channel) if result == 0 => channel.we_settled = true,
                    _ => self.violation(format!("settings of channel {ours:#x} answered with {result}")),
                }
            }
            0x06 => {
                let (ours, theirs) = (word(data, 0), word(data, 2));
                match self.channels.iter().position(|c| c.ours == ours && c.theirs == theirs) {
                    Some(at) => {
                        self.channels.remove(at);
                        self.answer(0x07, id, &words(&[ours, theirs]));
                    }
                    None => self.violation(format!("channel {ours:#x} closed, which isn't open")),
                }
            }
            0x01 | 0x07 | 0x09 | 0x0B | 0x13 => self.answers.push((code, data.to_vec())),
            0x0A => self.answer(0x0B, id, &words(&[word(data, 0), 1])),
            _ => self.violation(format!("signalling command {code:#x}")),
        }
    }
}
