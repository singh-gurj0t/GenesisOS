//! The simulated devices as keyboards and mice: their report descriptors,
//! what they answer when asked about them (SDP on classic, attributes on
//! Low Energy), and typing and moving.

use alloc::format;
use alloc::vec::Vec;

use super::peer::Peer;
use super::{Sim, Trouble};
use crate::bytes::Address;
use crate::devices::Transport;

/// A keyboard with six slots (report 1) and volume keys (report 2).
pub(super) const KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01,
    0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06, 0x75, 0x08,
    0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0, 0x05, 0x0C, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x02, 0x15, 0x00, 0x25, 0x01, 0x75,
    0x01, 0x95, 0x02, 0x09, 0xE9, 0x09, 0xEA, 0x81, 0x02, 0x95, 0x06, 0x81, 0x01, 0xC0,
];
/// One with a bit for each key (report 1).
pub(super) const BITS_KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x19, 0x04,
    0x29, 0x73, 0x95, 0x70, 0x81, 0x02, 0xC0,
];
/// A mouse with 12-bit movements (its reports aren't numbered).
pub(super) const MOUSE: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02,
    0x95, 0x01, 0x75, 0x03, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0x01, 0xF8, 0x26, 0xFF, 0x07, 0x75, 0x0C, 0x95, 0x02, 0x81, 0x06, 0x09, 0x38,
    0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0xC0, 0xC0,
];

/// An attribute of a Low Energy device's.
pub(super) struct Attribute {
    handle: u16,
    kind: u16,
    value: Vec<u8>,
    /// Only over an encrypted connection.
    secret: bool,
}

/// A device's table of attributes: its name, HID, and its battery.
pub(super) fn attributes(descriptor: &[u8], id: u8, name: &str) -> Vec<Attribute> {
    let mut table: Vec<Attribute> = Vec::new();
    let mut add = |kind: u16, value: &[u8], secret: bool| {
        let handle = table.last().map_or(0, |a: &Attribute| a.handle) + 1;
        // (Numbers may have gaps.)
        let handle = if kind == 0x2800 { handle + 3 } else { handle };
        table.push(Attribute { handle, kind, value: value.to_vec(), secret });
    };
    let characteristic = |properties: u8, kind: u16| {
        let [low, high] = kind.to_le_bytes();
        // (Where the value is, is filled in below.)
        [properties, 0, 0, low, high]
    };
    add(0x2800, &[0x00, 0x18], false);
    add(0x2803, &characteristic(0x02, 0x2A00), false);
    add(0x2A00, name.as_bytes(), false);
    add(0x2800, &[0x12, 0x18], false);
    add(0x2803, &characteristic(0x02, 0x2A4A), false);
    add(0x2A4A, &[0x11, 0x01, 0, 0x02], true);
    add(0x2803, &characteristic(0x02, 0x2A4B), false);
    add(0x2A4B, descriptor, true);
    add(0x2803, &characteristic(0x12, 0x2A4D), false);
    add(0x2A4D, &[], true);
    add(0x2902, &[0, 0], true);
    add(0x2908, &[id, 1], true);
    // Its lights: an output report.
    add(0x2803, &characteristic(0x0E, 0x2A4D), false);
    add(0x2A4D, &[0], true);
    add(0x2908, &[id, 2], true);
    add(0x2803, &characteristic(0x04, 0x2A4C), false);
    add(0x2A4C, &[], true);
    add(0x2800, &[0x0F, 0x18], false);
    add(0x2803, &characteristic(0x12, 0x2A19), false);
    add(0x2A19, &[80], false);
    add(0x2902, &[0, 0], false);
    for i in 0..table.len() {
        if table[i].kind == 0x2803 {
            let [low, high] = (table[i].handle + 1).to_le_bytes();
            (table[i].value[1], table[i].value[2]) = (low, high);
        }
    }
    table
}

/// The key (and whether with Shift) for a character, on a US keyboard.
fn key_for(c: char) -> Option<(u8, bool)> {
    Some(match c {
        'a'..='z' => (c as u8 - b'a' + 0x04, false),
        'A'..='Z' => (c as u8 - b'A' + 0x04, true),
        '1'..='9' => (c as u8 - b'1' + 0x1E, false),
        '0' => (0x27, false),
        '\n' => (0x28, false),
        ' ' => (0x2C, false),
        '-' => (0x2D, false),
        ',' => (0x36, false),
        '.' => (0x37, false),
        '!' => (0x1E, true),
        _ => return None,
    })
}

/// How long a key's held.
const KEY_MS: u64 = 15;

impl Sim {
    /// Types on a device: the passkey, if one's asked for; or, once it's
    /// paired, whatever, sent when it's connected (which it asks to be).
    pub fn press(&mut self, address: Address, text: &str) {
        self.keep_keys();
        for key in text.chars() {
            if !self.type_passkey(address, key)
                && let Some(device) = self.devices.iter_mut().find(|d| d.address == address && d.types() && d.key.is_some())
            {
                device.waiting.push(key);
            }
        }
        if self.devices.iter().any(|d| d.address == address && !d.waiting.is_empty()) {
            self.knock(address);
        }
    }

    /// Moves a mouse (or its wheel), with these buttons down.
    pub fn move_mouse(&mut self, address: Address, dx: i16, dy: i16, wheel: i8, buttons: u8) {
        if let Some(peer) = self.peer(address) {
            peer.send_report(&mouse_report(dx, dy, wheel, buttons));
        }
    }

    /// What was typed while a device wasn't connected goes to it now.
    pub(super) fn give_typing(&mut self) {
        for connection in &mut self.connections {
            if let Some(device) = self.devices.iter_mut().find(|d| d.address == connection.address && d.transport == connection.transport) {
                connection.peer.typing.extend(device.waiting.drain(..));
            }
        }
    }
}

fn mouse_report(dx: i16, dy: i16, wheel: i8, buttons: u8) -> Vec<u8> {
    let (dx, dy) = (dx as u16 & 0xFFF, dy as u16 & 0xFFF);
    Vec::from([buttons, dx as u8, (dx >> 8) as u8 | (dy << 4) as u8, (dy >> 4) as u8, wheel as u8])
}

impl Peer {
    /// It's set up to send its reports.
    pub fn ready(&self) -> bool {
        let open = |psm| self.channels.iter().any(|c| c.psm == psm && c.open());
        match self.device.transport {
            Transport::Classic => self.encrypted && open(0x11) && open(0x13),
            Transport::LowEnergy => self.encrypted && self.reports_on,
        }
    }

    /// Sends an input report (without its number).
    pub fn send_report(&mut self, report: &[u8]) {
        let numbered = self.device.report_id != 0;
        match self.device.transport {
            Transport::Classic => {
                let Some(theirs) = self.channels.iter().find(|c| c.psm == 0x13 && c.open()).map(|c| c.theirs) else { return };
                let id = [self.device.report_id];
                self.outgoing.push_back((theirs, [&[0xA1][..], if numbered { &id } else { &[] }, report].concat()));
            }
            Transport::LowEnergy => {
                let handle = self.report_attribute().to_le_bytes();
                self.outgoing.push_back((4, [&[0x1B][..], &handle, report].concat()));
            }
        }
    }

    fn report_attribute(&self) -> u16 {
        self.attributes.iter().find(|a| a.kind == 0x2A4D).map_or(0, |a| a.handle)
    }

    fn keys_report(&self, down: Option<(u8, bool)>) -> Vec<u8> {
        let mut report = Vec::from([down.is_some_and(|(_, shift)| shift) as u8 * 2]);
        let key = down.map_or(0, |(key, _)| key);
        if self.device.descriptor == BITS_KEYBOARD {
            let mut bits = [0u8; 14];
            if key >= 4 {
                bits[(key as usize - 4) / 8] = 1 << ((key - 4) % 8);
            }
            report.extend_from_slice(&bits);
        } else {
            report.extend_from_slice(&[0, key, 0, 0, 0, 0, 0]);
        }
        report
    }

    pub(super) fn hid_tick(&mut self) {
        let since = self.now - self.began;
        if self.device.trouble == Trouble::TypesEarly && since < 500 {
            // As if everything were set up already.
            let report = self.keys_report(Some((4, false)));
            for cid in if self.device.transport == Transport::Classic { 0x40..0x44 } else { 4..5 } {
                let packet = if cid == 4 { [&[0x1B][..], &self.report_attribute().to_le_bytes(), &report].concat() } else { [&[0xA1, 1][..], &report].concat() };
                self.outgoing.push_back((cid, packet));
            }
        }
        // One that connected opens its channels, one after the other.
        if self.incoming && self.device.trouble != Trouble::Idle && self.device.transport == Transport::Classic && since > 20 {
            let has = |psm| self.channels.iter().find(|c| c.psm == psm).map(|c| c.open());
            match (has(0x11), has(0x13)) {
                (None, None) if !self.opened => {
                    self.opened = true;
                    self.open(0x11);
                }
                (Some(true), None) => self.open(0x13),
                _ => {}
            }
        }
        if self.ready() && self.now >= self.next_key {
            self.next_key = self.now + KEY_MS;
            if core::mem::take(&mut self.key_down) {
                let report = self.keys_report(None);
                self.send_report(&report);
            } else if let Some(key) = self.typing.pop_front().and_then(key_for) {
                self.key_down = true;
                let report = self.keys_report(Some(key));
                self.send_report(&report);
            }
        }
    }

    /// Data on an open classic channel.
    pub(super) fn channel_data(&mut self, psm: u16, theirs: u16, payload: &[u8]) {
        if !self.encrypted {
            self.violation(format!("data for service {psm:#x} before the connection's encrypted"));
        }
        match psm {
            0x01 => self.sdp_asked(theirs, payload),
            _ => self.violation(format!("{} bytes for service {psm:#x}", payload.len())),
        }
    }

    /// A Service Search Attribute request (volume 3, part B, 4.7.1), and
    /// its answer in pieces of 40 bytes.
    fn sdp_asked(&mut self, theirs: u16, p: &[u8]) {
        if self.device.trouble == Trouble::Idle {
            return;
        }
        let whole = p.len() >= 5 && p.len() == 5 + u16::from_be_bytes([p[3], p[4]]) as usize;
        if !whole || p[0] != 0x06 || p.get(5..18) != Some(&[0x35, 3, 0x19, 0x11, 0x24, 2, 0, 0x35, 3, 0x09, 0x02, 0x06, p[17]]) {
            return self.violation(format!("a service discovery request of {p:02x?}"));
        }
        let from = match p[17..] {
            [0] => 0,
            [2, low, high] => u16::from_le_bytes([low, high]) as usize,
            _ => return self.violation("a continuation that wasn't given".into()),
        };
        let d = &self.device.descriptor;
        let sized = |kind: u8, bytes: &[u8]| [&[kind << 3 | 6][..], &(bytes.len() as u16).to_be_bytes(), bytes].concat();
        let lists = if self.device.trouble == Trouble::NoDescriptor {
            sized(6, &[])
        } else {
            let descriptor = sized(6, &[&[0x08, 0x22][..], &sized(4, d)].concat());
            sized(6, &sized(6, &[&[0x09, 0x02, 0x06][..], &sized(6, &descriptor)].concat()))
        };
        let piece = &lists[from.min(lists.len())..(from + 40).min(lists.len())];
        let next = from + piece.len();
        let mut data = (piece.len() as u16).to_be_bytes().to_vec();
        data.extend_from_slice(piece);
        if next < lists.len() {
            data.push(2);
            data.extend_from_slice(&(next as u16).to_le_bytes());
        } else {
            data.push(0);
        }
        self.outgoing.push_back((theirs, [&[0x07, p[1], p[2]][..], &(data.len() as u16).to_be_bytes(), &data].concat()));
    }

    /// An Attribute Protocol packet (volume 3, part F, 3.4).
    pub(super) fn attributes_asked(&mut self, p: &[u8]) {
        let Some(&code) = p.first() else { return self.violation("an empty attribute packet".into()) };
        if self.device.trouble == Trouble::Idle {
            return;
        }
        if p.len() > self.att_mtu {
            self.violation(format!("an attribute packet of {} bytes, with {} the most", p.len(), self.att_mtu));
        }
        let word = |at: usize| u16::from_le_bytes([p.get(at).copied().unwrap_or(0), p.get(at + 1).copied().unwrap_or(0)]);
        let refuse = |at: u16, why: u8| {
            let [low, high] = at.to_le_bytes();
            Vec::from([0x01, code, low, high, why])
        };
        let (from, to) = (word(1), word(3));
        if matches!(code, 0x04 | 0x06 | 0x08 | 0x10) && (from == 0 || from > to) {
            self.violation(format!("attributes {from:#x} to {to:#x}"));
        }
        let most = self.att_mtu;
        let secure = self.encrypted;
        let mut answer = Vec::new();
        match (code, p.len()) {
            (0x02, 3) => {
                if core::mem::replace(&mut self.att_asked, true) {
                    self.violation("the size of packets was asked twice".into());
                }
                let ours = self.device.mtu.min(517) as u16;
                answer = [&[0x03][..], &ours.to_le_bytes()].concat();
                self.att_mtu = (ours.min(word(1)) as usize).max(23);
            }
            (0x04, 5) => {
                answer = Vec::from([0x05, 1]);
                for attribute in self.attributes.iter().filter(|a| (from..=to).contains(&a.handle)) {
                    if answer.len() + 4 > most {
                        break;
                    }
                    answer.extend_from_slice(&attribute.handle.to_le_bytes());
                    answer.extend_from_slice(&attribute.kind.to_le_bytes());
                }
                if answer.len() == 2 {
                    answer = refuse(from, 0x0A);
                }
            }
            (0x06, 9) => {
                answer = Vec::from([0x07]);
                for (i, attribute) in self.attributes.iter().enumerate() {
                    if (from..=to).contains(&attribute.handle) && attribute.kind == word(5) && attribute.value == p[7..9] && answer.len() + 4 <= most {
                        // Up to before the next service.
                        let next = self.attributes[i + 1..].iter().find(|a| a.kind == 0x2800).map_or(0xFFFF, |a| a.handle - 1);
                        answer.extend_from_slice(&attribute.handle.to_le_bytes());
                        answer.extend_from_slice(&next.to_le_bytes());
                    }
                }
                if answer.len() == 1 {
                    answer = refuse(from, 0x0A);
                }
            }
            (0x0A, 3) | (0x0C, 5) => {
                let offset = if code == 0x0C { word(3) as usize } else { 0 };
                answer = match self.attributes.iter().find(|a| a.handle == from) {
                    None => refuse(from, 0x01),
                    Some(a) if a.secret && !secure => refuse(from, 0x05),
                    Some(a) if offset > a.value.len() => refuse(from, 0x07),
                    Some(a) => {
                        let value = &a.value[offset..(offset + most - 1).min(a.value.len())];
                        [&[code + 1][..], value].concat()
                    }
                };
            }
            (0x12, 4..) => {
                answer = match self.attributes.iter_mut().find(|a| a.handle == from) {
                    None => refuse(from, 0x01),
                    Some(a) if a.secret && !secure => refuse(from, 0x05),
                    Some(a) if a.kind == 0x2902 && p.len() == 5 => {
                        a.value = p[3..].to_vec();
                        self.reports_on = p[3] == 1;
                        Vec::from([0x13])
                    }
                    Some(_) => refuse(from, 0x03),
                };
            }
            (0x1E, 1) => {}
            // (Errors and answers to what it asked.)
            (0x01, 5) | (0x03, 3) => self.answers.push((code, p[1..].to_vec())),
            _ => self.violation(format!("an attribute packet of {p:02x?}")),
        }
        if !answer.is_empty() {
            self.outgoing.push_back((4, answer));
        }
    }
}
