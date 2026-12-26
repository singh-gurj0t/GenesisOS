//! The simulated controller's connections: made and ended by commands (or
//! by a device), data in both directions, room for so many packets.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::peer::Peer;
use super::security::Security;
use super::{Device, Packet, Sim, address_at};
use crate::bytes::Address;
use crate::devices::Transport;

/// Room for data: packets, and bytes in each (what the controller tells
/// the host).
const CLASSIC_ROOM: (usize, usize) = (4, 1021);
const LE_ROOM: (usize, usize) = (3, 27);
/// How long sending one takes.
const SEND_MS: u64 = 5;

pub(super) struct Connection {
    pub handle: u16,
    pub address: Address,
    pub transport: Transport,
    /// Packets from the host that aren't sent yet, and when the next is.
    buffered: VecDeque<Vec<u8>>,
    next_sent: u64,
    /// The L2CAP packet being put together.
    partial: Vec<u8>,
    pub security: Security,
    /// The number the device shows, and what's been typed of one.
    pub shows: Option<u32>,
    pub typed: String,
    pub peer: Peer,
}

/// A connection being made: to whom, and when it is, or fails.
pub(super) struct Paging {
    pub address: Address,
    pub random: bool,
    pub transport: Transport,
    pub until: u64,
}

fn word(p: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([p.get(at).copied().unwrap_or(0), p.get(at + 1).copied().unwrap_or(0)])
}

impl Sim {
    /// The connection to a device.
    pub(super) fn connection(&mut self, address: Address, transport: Transport) -> Option<&mut Connection> {
        self.connections.iter_mut().find(|c| c.address == address && c.transport == transport)
    }

    /// The far side of a connection: what the device does.
    pub fn peer(&mut self, address: Address) -> Option<&mut Peer> {
        self.connections.iter_mut().find(|c| c.address == address).map(|c| &mut c.peer)
    }

    pub fn connected(&self, address: Address) -> bool {
        self.connections.iter().any(|c| c.address == address)
    }

    fn device(&self, address: Address, transport: Transport) -> Option<&Device> {
        self.devices.iter().find(|d| d.address == address && d.transport == transport)
    }

    pub(super) fn link_command(&mut self, opcode: u16, p: &[u8]) {
        match opcode {
            // Create Connection.
            0x0405 => {
                let address = address_at(p, 0);
                if word(p, 6) & 0x0018 == 0 || p[8] > 2 || p[9] != 0 || p[12] > 1 {
                    self.violation(format!("connection parameters {p:02x?}"));
                }
                if self.inquiry.is_some() {
                    self.violation("a connection asked for during an inquiry".into());
                    return self.status(opcode, 0x0C);
                }
                if self.paging.is_some() {
                    return self.status(opcode, 0x0C);
                }
                if self.connection(address, Transport::Classic).is_some() {
                    return self.status(opcode, 0x0B);
                }
                self.status(opcode, 0);
                let there = self.device(address, Transport::Classic).is_some_and(|d| d.answers);
                let until = self.now + if there { 400 } else { 5120 };
                self.paging = Some(Paging { address, random: false, transport: Transport::Classic, until });
            }
            0x0408 => {
                let address = address_at(p, 0);
                let paging = self.paging.take_if(|p| p.transport == Transport::Classic && p.address == address).is_some();
                let mut returned = alloc::vec![if paging { 0 } else { 0x02 }];
                returned.extend_from_slice(&address.0);
                self.complete(opcode, &returned);
                if paging {
                    self.classic_connected(0x02, 0, address);
                }
            }
            0x0406 => {
                let handle = word(p, 0);
                if !matches!(p[2], 0x05 | 0x13 | 0x14 | 0x15 | 0x1A | 0x29 | 0x3B) {
                    self.violation(format!("a connection ended for the reason {:#04x}", p[2]));
                }
                if !self.connections.iter().any(|c| c.handle == handle) {
                    return self.status(opcode, 0x02);
                }
                self.status(opcode, 0);
                self.end(handle, 0x16);
            }
            // Accept, and Reject, Connection Request.
            0x0409 | 0x040A => {
                let address = address_at(p, 0);
                let Some(at) = self.knocking.iter().position(|a| *a == address) else {
                    self.violation(format!("command {opcode:#06x} for a connection that wasn't asked for"));
                    return self.status(opcode, 0x02);
                };
                self.knocking.remove(at);
                self.status(opcode, 0);
                if opcode == 0x040A {
                    if !(0x0D..=0x0F).contains(&p[6]) {
                        self.violation(format!("a connection rejected for the reason {:#04x}", p[6]));
                    }
                    return self.classic_connected(p[6], 0, address);
                }
                self.connect(address, Transport::Classic, true);
            }
            // LE Create Connection.
            0x200D => {
                let (interval, window) = (word(p, 0), word(p, 2));
                let (least, most, latency, timeout) = (word(p, 13), word(p, 15), word(p, 17), word(p, 19));
                if !(4..=0x4000).contains(&interval) || !(4..=interval).contains(&window) || p[4] > 1 || p[5] > 3 || p[12] > 3 {
                    self.violation(format!("Low Energy connection parameters {p:02x?}"));
                }
                self.check_timing(least, most, latency, timeout);
                if self.paging.is_some() {
                    return self.status(opcode, 0x0C);
                }
                let address = address_at(p, 6);
                if self.connection(address, Transport::LowEnergy).is_some() {
                    return self.status(opcode, 0x0B);
                }
                self.status(opcode, 0);
                self.paging = Some(Paging { address, random: p[5] & 1 == 1, transport: Transport::LowEnergy, until: self.now + 60 });
            }
            0x200E => {
                let paging = self.paging.take_if(|p| p.transport == Transport::LowEnergy);
                self.complete(opcode, &[if paging.is_some() { 0 } else { 0x0C }]);
                if paging.is_some() {
                    self.le_connected(0x02, 0, Address::default(), false);
                }
            }
            // LE Connection Update.
            0x2013 => {
                let handle = word(p, 0);
                self.check_timing(word(p, 2), word(p, 4), word(p, 6), word(p, 8));
                let Some(connection) = self.connections.iter_mut().find(|c| c.handle == handle && c.transport == Transport::LowEnergy) else {
                    return self.status(opcode, 0x02);
                };
                connection.peer.timing = Some((word(p, 2), word(p, 4), word(p, 6), word(p, 8)));
                self.status(opcode, 0);
                let mut parameters = alloc::vec![0];
                for value in [handle, word(p, 4), word(p, 6), word(p, 8)] {
                    parameters.extend_from_slice(&value.to_le_bytes());
                }
                self.le_event(40, 0x03, &parameters);
            }
            _ => self.status(opcode, 0x01),
        }
    }

    /// Volume 4, part E, 7.8.12.
    fn check_timing(&mut self, least: u16, most: u16, latency: u16, timeout: u16) {
        let long_enough = timeout as u32 * 10 * 4 > (1 + latency as u32) * most as u32 * 5 * 2;
        if !(6..=3200).contains(&least) || !(least..=3200).contains(&most) || latency > 499 || !(10..=3200).contains(&timeout) || !long_enough {
            self.violation(format!("connection timing {least} to {most}, latency {latency}, timeout {timeout}"));
        }
    }

    fn classic_connected(&mut self, status: u8, handle: u16, address: Address) {
        let mut parameters = alloc::vec![status];
        parameters.extend_from_slice(&handle.to_le_bytes());
        parameters.extend_from_slice(&address.0);
        parameters.extend_from_slice(&[1, 0]);
        self.event(0, 0x03, &parameters);
    }

    fn le_connected(&mut self, status: u8, handle: u16, address: Address, random: bool) {
        let mut parameters = alloc::vec![status];
        parameters.extend_from_slice(&handle.to_le_bytes());
        parameters.extend_from_slice(&[0, random as u8]);
        parameters.extend_from_slice(&address.0);
        for value in [40u16, 0, 400] {
            parameters.extend_from_slice(&value.to_le_bytes());
        }
        parameters.push(1);
        self.le_event(0, 0x01, &parameters);
    }

    /// The connection is made. `incoming`: the device asked for it.
    fn connect(&mut self, address: Address, transport: Transport, incoming: bool) {
        let Some(device) = self.device(address, transport).cloned() else { return };
        self.handles += 1;
        let handle = self.handles + if transport == Transport::Classic { 0x0100 } else { 0x0E00 };
        let random = device.random;
        self.connections.push(Connection {
            handle,
            address,
            transport,
            buffered: VecDeque::new(),
            next_sent: 0,
            partial: Vec::new(),
            security: Security::default(),
            shows: None,
            typed: String::new(),
            peer: Peer::new(device, self.address, incoming, self.now),
        });
        match transport {
            Transport::Classic => self.classic_connected(0, handle, address),
            Transport::LowEnergy => self.le_connected(0, handle, address, random),
        }
    }

    /// Ends a connection: `reason` is what the host hears.
    pub(super) fn end(&mut self, handle: u16, reason: u8) {
        self.keep_keys();
        if let Some(at) = self.connections.iter().position(|c| c.handle == handle) {
            let connection = self.connections.remove(at);
            self.violations.extend(connection.peer.violations);
            let [low, high] = handle.to_le_bytes();
            self.event(20, 0x05, &[0, low, high, reason]);
        }
    }

    /// The device goes out of reach, or is switched off.
    pub fn leave(&mut self, address: Address) {
        for device in self.devices.iter_mut().filter(|d| d.address == address) {
            (device.visible, device.answers) = (false, false);
        }
        if let Some(handle) = self.connections.iter().find(|c| c.address == address).map(|c| c.handle) {
            self.end(handle, 0x08);
        }
    }

    /// A classic device asks to connect, if this PC listens for that.
    pub fn knock(&mut self, address: Address) -> bool {
        let Some(class) = self.device(address, Transport::Classic).map(|d| d.class) else { return false };
        if !self.page_scan || self.knocking.contains(&address) || self.connected(address) {
            return false;
        }
        self.knocking.push(address);
        let mut parameters = address.0.to_vec();
        parameters.extend_from_slice(&class.to_le_bytes()[..3]);
        parameters.push(1);
        self.event(0, 0x04, &parameters);
        true
    }

    /// A data packet from the host.
    pub fn data(&mut self, packet: &[u8]) {
        if self.dead {
            return;
        }
        let (head, length) = (word(packet, 0), word(packet, 2) as usize);
        let piece = packet.get(4..).unwrap_or(&[]);
        let (handle, flags) = (head & 0x0FFF, head >> 12);
        let Some(at) = self.connections.iter().position(|c| c.handle == handle) else {
            // (One just ended: the host may not have heard yet.)
            let over = self.to_host.iter().any(|(_, p)| matches!(p, Packet::Event(e) if e.first() == Some(&0x05) && word(e, 3) == handle));
            if !over {
                self.violation(format!("data for connection {handle:#x}, which isn't one"));
            }
            return;
        };
        let transport = self.connections[at].transport;
        let (room, size) = if transport == Transport::Classic { CLASSIC_ROOM } else { LE_ROOM };
        let used: usize = self.connections.iter().filter(|c| c.transport == transport).map(|c| c.buffered.len()).sum();
        let mut wrong: Option<String> = None;
        if length != piece.len() || piece.is_empty() {
            wrong = Some(format!("a data packet says {length} bytes and has {}", piece.len()));
        } else if piece.len() > size {
            wrong = Some(format!("a data packet of {length} bytes: the controller takes {size}"));
        } else if used >= room {
            wrong = Some(format!("a data packet more than the {room} there's room for"));
        }
        let first = if transport == Transport::Classic { matches!(flags, 0b00 | 0b10) } else { flags == 0b00 };
        let connection = &mut self.connections[at];
        if !first && flags != 0b01 {
            wrong = Some(format!("a data packet with the flags {flags:#b}"));
        } else if first == connection.partway() && wrong.is_none() {
            wrong = Some("a data packet that isn't the next piece".into());
        }
        if let Some(wrong) = wrong {
            return self.violation(wrong);
        }
        let start = connection.buffered.is_empty();
        if start {
            connection.next_sent = self.now + SEND_MS;
        }
        connection.buffered.push_back(packet.to_vec());
    }

    pub(super) fn links_tick(&mut self) {
        if let Some(paging) = &self.paging
            && self.now >= paging.until
        {
            let (address, random, transport) = (paging.address, paging.random, paging.transport);
            let there = self.device(address, transport).is_some_and(|d| d.answers && d.random == random);
            if there {
                self.paging = None;
                self.connect(address, transport, false);
            } else if transport == Transport::Classic {
                self.paging = None;
                self.classic_connected(0x04, 0, address);
            }
            // (Low Energy waits for the device until it's cancelled.)
        }
        for at in 0..self.connections.len() {
            self.link_tick(at);
        }
        self.keep_keys();
        self.give_typing();
        let over: Vec<(u16, u8)> = self.connections.iter().filter_map(|c| c.peer.over.map(|reason| (c.handle, reason))).collect();
        for (handle, reason) in over {
            self.end(handle, reason);
        }
    }

    fn link_tick(&mut self, at: usize) {
        let now = self.now;
        let connection = &mut self.connections[at];
        let (handle, transport) = (connection.handle, connection.transport);
        if now >= connection.next_sent
            && let Some(packet) = connection.buffered.pop_front()
        {
            connection.next_sent = now + SEND_MS;
            connection.partial.extend_from_slice(&packet[4..]);
            if !unfinished(&connection.partial) {
                let whole = core::mem::take(&mut connection.partial);
                connection.peer.received(word(&whole, 2), &whole[4..]);
            }
            let [low, high] = handle.to_le_bytes();
            self.event(0, 0x13, &[1, low, high, 1, 0]);
        }
        let connection = &mut self.connections[at];
        connection.peer.tick(now);
        let size = connection.peer.device.piece;
        let mut packets = Vec::new();
        while let Some((cid, payload)) = connection.peer.outgoing.pop_front() {
            let mut whole = (payload.len() as u16).to_le_bytes().to_vec();
            whole.extend_from_slice(&cid.to_le_bytes());
            whole.extend_from_slice(&payload);
            for (i, piece) in whole.chunks(size).enumerate() {
                // (To the host, the first piece's flags are 10 for both.)
                let flags = if i == 0 { 0b10 } else { 0b01 };
                let mut packet = (handle | flags << 12).to_le_bytes().to_vec();
                packet.extend_from_slice(&(piece.len() as u16).to_le_bytes());
                packet.extend_from_slice(piece);
                packets.push(packet);
            }
        }
        let violations = core::mem::take(&mut connection.peer.violations);
        for what in violations {
            self.violation(format!("{transport:?}: {what}"));
        }
        for packet in packets {
            self.send(0, Packet::Data(packet));
        }
    }
}

impl Connection {
    /// The host is partway through an L2CAP packet (counting what isn't
    /// sent yet).
    fn partway(&self) -> bool {
        let mut bytes = self.partial.clone();
        for packet in &self.buffered {
            bytes.extend_from_slice(&packet[4..]);
        }
        unfinished(&bytes)
    }
}

/// Whether the last L2CAP packet in `bytes` isn't whole.
fn unfinished(bytes: &[u8]) -> bool {
    let mut rest = bytes;
    while rest.len() >= 4 {
        let whole = 4 + word(rest, 0) as usize;
        if rest.len() < whole {
            return true;
        }
        rest = &rest[whole..];
    }
    !rest.is_empty()
}
