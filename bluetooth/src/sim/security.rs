//! Pairing and keys, as the simulated controller and its devices do them:
//! classic Secure Simple Pairing (whose exchanges are the controllers'; the
//! host only answers questions), and the answering side of Low Energy's
//! Security Manager, which is the device's.

use alloc::format;
use alloc::string::String;

use super::links::Connection;
use super::peer::Peer;
use super::{Sim, Trouble, address_at};
use crate::bytes::Address;
use crate::crypto::{self, KeyPair, reversed};
use crate::devices::Transport;

/// A classic connection's security.
#[derive(Default)]
pub(super) struct Security {
    /// The host asked for authentication, and hasn't heard how it went.
    asked: bool,
    /// What the host has been asked, and hasn't answered.
    question: Option<Question>,
    pairing: Option<Exchange>,
    pub authenticated: bool,
    pub mode: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Question {
    LinkKey,
    Pin,
    Capability,
    Confirmation,
}

/// A classic pairing: the number, whether it's typed on the device, and
/// who's said yes so far.
struct Exchange {
    number: u32,
    typing: bool,
    checked: bool,
    host_agrees: bool,
    device_agrees: bool,
}

/// The device's half of a Low Energy pairing.
#[derive(Default)]
pub(super) struct Responder {
    /// What the host asked with: its requirements, out-of-band flag, and
    /// input and output.
    their_io: [u8; 3],
    our_io: [u8; 3],
    pair: Option<KeyPair>,
    their_x: [u8; 32],
    our_x: [u8; 32],
    secret: [u8; 32],
    ours: [u8; 16],
    theirs: [u8; 16],
    /// A passkey is typed here; the host's promise in this round.
    typing: bool,
    round: u8,
    promise: Option<[u8; 16]>,
    passkey: Option<u32>,
    /// The number the device shows, and whether its user has said yes.
    pub shows: Option<u32>,
    agreed: bool,
    check: Option<[u8; 16]>,
    ends_checked: bool,
}

impl Sim {
    /// Random numbers, the same each run (xorshift: this is a simulation).
    fn random(&mut self) -> u64 {
        self.numbers ^= self.numbers << 13;
        self.numbers ^= self.numbers >> 7;
        self.numbers ^= self.numbers << 17;
        self.numbers
    }

    fn random_block<const N: usize>(&mut self) -> [u8; N] {
        core::array::from_fn(|_| (self.random() >> 24) as u8)
    }

    fn classic(&mut self, address: Address) -> Option<&mut Connection> {
        self.connections.iter_mut().find(|c| c.address == address && c.transport == Transport::Classic)
    }

    fn about(&mut self, after: u64, code: u8, before: &[u8], address: Address, rest: &[u8]) {
        self.event(after, code, &[before, &address.0, rest].concat());
    }

    /// The host answers a question it was asked.
    fn answers(&mut self, opcode: u16, address: Address, question: Question) -> bool {
        let asked = self.classic(address).is_some_and(|c| c.security.question.take_if(|q| *q == question).is_some());
        if !asked {
            self.violation(format!("command {opcode:#06x} answers a question that wasn't asked"));
        }
        self.complete(opcode, &[&[if asked { 0 } else { 0x02 }][..], &address.0].concat());
        asked
    }

    fn ask(&mut self, address: Address, question: Question) {
        if let Some(connection) = self.classic(address) {
            connection.security.question = Some(question);
        }
        match question {
            Question::LinkKey => self.about(10, 0x17, &[], address, &[]),
            Question::Pin => self.about(10, 0x16, &[], address, &[]),
            Question::Capability => self.about(10, 0x31, &[], address, &[]),
            Question::Confirmation => {}
        }
    }

    fn authentication_over(&mut self, address: Address, status: u8) {
        let Some(connection) = self.classic(address) else { return };
        connection.security.authenticated = status == 0;
        connection.security.pairing = None;
        if core::mem::take(&mut connection.security.asked) {
            let [low, high] = connection.handle.to_le_bytes();
            self.event(20, 0x06, &[status, low, high]);
        }
    }

    fn classic_pairing_failed(&mut self, address: Address, status: u8) {
        self.about(10, 0x36, &[status], address, &[]);
        self.authentication_over(address, status);
    }

    pub(super) fn security_command(&mut self, opcode: u16, p: &[u8]) {
        let handle = u16::from_le_bytes([p[0], p[1]]);
        let address = if p.len() >= 6 { address_at(p, 0) } else { Address::default() };
        match opcode {
            0x0411 => {
                let Some(connection) = self.connections.iter_mut().find(|c| c.handle == handle && c.transport == Transport::Classic) else {
                    return self.status(opcode, 0x02);
                };
                let address = connection.address;
                connection.security.asked = true;
                self.status(opcode, 0);
                self.ask(address, Question::LinkKey);
            }
            0x040B => {
                if !self.answers(opcode, address, Question::LinkKey) {
                    return;
                }
                let theirs = self.classic(address).and_then(|c| c.peer.device.key);
                let status = match theirs {
                    None => 0x06,
                    Some((key, _)) if key[..] == p[6..22] => 0,
                    Some(_) => 0x05,
                };
                self.authentication_over(address, status);
            }
            0x040C => {
                if self.answers(opcode, address, Question::LinkKey) {
                    let old = self.classic(address).is_some_and(|c| c.peer.device.trouble == Trouble::OldPairing);
                    self.ask(address, if old { Question::Pin } else { Question::Capability });
                }
            }
            0x040E => {
                if self.answers(opcode, address, Question::Pin) {
                    self.authentication_over(address, 0x06);
                }
            }
            0x042B => {
                if p[6] > 3 || p[7] != 0 || p[8] > 5 {
                    self.violation(format!("an IO capability answer of {:02x?}", &p[6..]));
                }
                if !self.simple_pairing {
                    self.violation("Simple Pairing without its mode on".into());
                }
                if self.answers(opcode, address, Question::Capability) {
                    self.exchange(address, p[6], p[8]);
                }
            }
            0x0434 => {
                if self.answers(opcode, address, Question::Capability) {
                    self.classic_pairing_failed(address, p[6]);
                }
            }
            0x042C | 0x042D => {
                if !self.answers(opcode, address, Question::Confirmation) {
                    return;
                }
                if opcode == 0x042D {
                    return self.classic_pairing_failed(address, 0x05);
                }
                if let Some(exchange) = self.classic(address).and_then(|c| c.security.pairing.as_mut()) {
                    exchange.host_agrees = true;
                }
                self.exchange_moved(address);
            }
            // Set Connection Encryption.
            0x0413 => {
                let Some(connection) = self.connections.iter_mut().find(|c| c.handle == handle && c.transport == Transport::Classic) else {
                    return self.status(opcode, 0x02);
                };
                if !connection.security.authenticated || p[2] != 1 {
                    self.violation("encryption asked for before authentication, or to be off".into());
                    return self.status(opcode, 0x0C);
                }
                let strong = connection.peer.device.key.is_some_and(|(_, kind)| kind >= 7) && connection.peer.device.trouble != Trouble::WeakerEncryption;
                connection.security.mode = if strong { 2 } else { 1 };
                connection.peer.encrypted = true;
                let mode = connection.security.mode;
                self.status(opcode, 0);
                self.event(20, 0x08, &[0, p[0], p[1], mode]);
            }
            0x1408 => {
                let Some(connection) = self.connections.iter().find(|c| c.handle == handle && c.security.mode != 0) else {
                    self.violation("the key size of a connection that isn't encrypted".into());
                    return self.complete(opcode, &[0x02, p[0], p[1], 0]);
                };
                let size = if let Trouble::ShortKey(size) = connection.peer.device.trouble { size } else { 16 };
                self.complete(opcode, &[0, p[0], p[1], size]);
            }
            // LE Enable Encryption.
            0x2019 => {
                if p[2..12].iter().any(|&byte| byte != 0) {
                    self.violation("a Secure Connections key's random number and diversifier are 0".into());
                }
                let Some(connection) = self.connections.iter_mut().find(|c| c.handle == handle && c.transport == Transport::LowEnergy) else {
                    return self.status(opcode, 0x02);
                };
                let theirs = connection.peer.device.key;
                let same = theirs.is_some_and(|(key, _)| key[..] == p[12..28]);
                connection.peer.encrypted = same;
                self.status(opcode, 0);
                match theirs {
                    None => self.event(30, 0x08, &[0x06, p[0], p[1], 0]),
                    Some(_) if same => self.event(30, 0x08, &[0, p[0], p[1], 1]),
                    // Different keys: the first encrypted packet is wrong.
                    Some(_) => self.end(handle, 0x3D),
                }
            }
            _ => {
                self.violation(format!("command {opcode:#06x} isn't expected"));
                self.complete(opcode, &[&[0][..], &address.0].concat());
            }
        }
    }

    /// Both sides have said what they can do: which way it goes (volume 3,
    /// part C, 5.2.2.6).
    fn exchange(&mut self, address: Address, host_io: u8, requirements: u8) {
        let number = (self.random() >> 16) as u32 % 1_000_000;
        let Some(connection) = self.classic(address) else { return };
        let io = connection.peer.device.io;
        self.about(20, 0x32, &[], address, &[io, 0, 0x04]);
        // A device only says yes by itself where there's nobody to ask.
        let (typing, checked) = match (host_io, io) {
            (0 | 1, 2) => (true, true),
            (1, 1) => (false, true),
            _ => (false, false),
        };
        if checked && requirements & 1 == 0 {
            self.violation("no check asked for, though there could be one".into());
        }
        let Some(connection) = self.classic(address) else { return };
        connection.security.pairing = Some(Exchange { number, typing, checked, host_agrees: typing, device_agrees: !checked });
        connection.shows = (checked && !typing).then_some(number);
        connection.typed = String::new();
        if typing {
            self.about(30, 0x3B, &[], address, &number.to_le_bytes());
        } else {
            connection.security.question = Some(Question::Confirmation);
            self.about(30, 0x33, &[], address, &number.to_le_bytes());
        }
    }

    /// Both have said yes: the key's made.
    fn exchange_moved(&mut self, address: Address) {
        let (key, strong_here) = (self.random_block::<16>(), self.secure_connections);
        let Some(connection) = self.classic(address) else { return };
        let Some(exchange) = connection.security.pairing.as_ref().filter(|e| e.host_agrees && e.device_agrees) else { return };
        let kind = match (connection.peer.device.strong && strong_here, exchange.checked) {
            (false, false) => 4,
            (false, true) => 5,
            (true, false) => 7,
            (true, true) => 8,
        };
        connection.peer.device.key = Some((key, kind));
        connection.shows = None;
        self.about(10, 0x36, &[0], address, &[]);
        self.about(15, 0x18, &[], address, &[&key[..], &[kind]].concat());
        self.authentication_over(address, 0);
    }

    /// The number the device shows, if it does.
    pub fn shows(&self, address: Address) -> Option<u32> {
        let connection = self.connections.iter().find(|c| c.address == address)?;
        connection.shows.or(connection.peer.pairing.shows)
    }

    /// The device's user says whether the numbers are the same.
    pub fn agree(&mut self, address: Address, yes: bool) {
        let Some(connection) = self.connections.iter_mut().find(|c| c.address == address) else { return };
        if connection.transport == Transport::LowEnergy {
            return connection.peer.agree(yes);
        }
        match &mut connection.security.pairing {
            Some(exchange) if yes => {
                exchange.device_agrees = true;
                self.exchange_moved(address);
            }
            Some(_) => self.classic_pairing_failed(address, 0x05),
            None => {}
        }
    }

    /// The device's user types a passkey (`\n` for Enter). Returns whether
    /// one was being asked for.
    pub(super) fn type_passkey(&mut self, address: Address, key: char) -> bool {
        let Some(connection) = self.connections.iter_mut().find(|c| c.address == address) else { return false };
        let typing = match connection.transport {
            Transport::Classic => connection.security.pairing.as_ref().is_some_and(|e| e.typing),
            Transport::LowEnergy => connection.peer.pairing.typing,
        };
        if !typing {
            return false;
        }
        if key.is_ascii_digit() {
            connection.typed.push(key);
        }
        let typed = connection.typed.parse::<u32>().unwrap_or(u32::MAX);
        if key == '\n' {
            connection.typed.clear();
        }
        match (connection.transport, key) {
            (Transport::LowEnergy, '\n') => connection.peer.typed_passkey(typed),
            (Transport::LowEnergy, _) => {}
            (Transport::Classic, '\n') => {
                self.about(0, 0x3C, &[], address, &[4]);
                let right = self.classic(address).and_then(|c| c.security.pairing.as_mut()).is_some_and(|e| {
                    e.device_agrees = e.number == typed;
                    e.device_agrees
                });
                if right { self.exchange_moved(address) } else { self.classic_pairing_failed(address, 0x05) }
            }
            (Transport::Classic, _) => self.about(0, 0x3C, &[], address, &[1]),
        }
        true
    }

    /// A device that changes its address does.
    pub fn change_address(&mut self, address: Address) -> Address {
        let mut random: [u8; 3] = self.random_block();
        // Most significant byte first; its top bits are 01.
        random[0] = random[0] & 0x3F | 0x40;
        let Some(device) = self.devices.iter_mut().find(|d| d.address == address) else { return address };
        let Some((key, _)) = device.identity else { return address };
        let [a, b, c] = crypto::ah(&key, random);
        device.address = Address([c, b, a, random[2], random[1], random[0]]);
        device.address
    }

    /// A device keeps the key it made.
    pub(super) fn keep_keys(&mut self) {
        for connection in &self.connections {
            if let Some(device) = self.devices.iter_mut().find(|d| d.address == connection.address && d.transport == connection.transport) {
                device.key = connection.peer.device.key;
            }
        }
    }
}

fn full(address: Address, random: bool) -> [u8; 7] {
    let mut bytes = [0u8; 7];
    bytes[0] = random as u8;
    bytes[1..].copy_from_slice(&address.big_endian());
    bytes
}

impl Peer {
    fn number(&mut self) -> [u8; 16] {
        core::array::from_fn(|_| {
            self.numbers ^= self.numbers << 13;
            self.numbers ^= self.numbers >> 7;
            self.numbers ^= self.numbers << 17;
            (self.numbers >> 24) as u8
        })
    }

    fn smp(&mut self, code: u8, data: &[u8]) {
        self.outgoing.push_back((0x0006, [&[code][..], data].concat()));
    }

    fn smp_failed(&mut self, why: u8) {
        self.pairing = Responder::default();
        self.smp(0x05, &[why]);
    }

    /// A Security Manager packet from the PC (volume 3, part H, 2.3.5.6
    /// and 3).
    pub(super) fn smp_received(&mut self, packet: &[u8]) {
        let (Some(&code), data) = (packet.first(), packet.get(1..).unwrap_or(&[])) else { return };
        let expected = match code {
            0x01 => 6,
            0x03 | 0x04 | 0x0D => 16,
            0x05 => 1,
            0x0C => 64,
            _ => return self.violation(format!("security packet {code:#x}")),
        };
        if data.len() != expected {
            return self.violation(format!("security packet {code:#x} with {} bytes", data.len()));
        }
        let trouble = self.device.trouble;
        if code == 0x05 {
            self.failed = Some(data[0]);
            self.pairing = Responder::default();
            return;
        }
        if trouble == Trouble::Silent {
            return;
        }
        let block = || reversed(data.try_into().unwrap_or(&[0; 16]));
        match code {
            0x01 => {
                if data[0] > 4 || data[1] != 0 || data[2] & 0x08 == 0 || data[3] != 16 || data[4] & !0x0F != 0 || data[5] & !0x0F != 0 {
                    self.violation(format!("a pairing request of {data:02x?}"));
                }
                self.pairing = Responder { their_io: [data[2], data[1], data[0]], typing: self.device.io == 2, ..Responder::default() };
                let requirements = if trouble == Trouble::OldPairing { 0x05 } else { 0x0D };
                let size = if let Trouble::ShortKey(size) = trouble { size } else { 16 };
                self.pairing.our_io = [requirements, 0, self.device.io];
                let identity = if self.device.identity.is_some() { data[5] & 0x02 } else { 0 };
                self.smp(0x02, &[self.device.io, 0, requirements, size, 0, identity]);
            }
            0x0C => self.smp_public_key(data),
            // (With a passkey: its promise, answered with ours once the
            // passkey's typed.)
            0x03 if self.pairing.typing => {
                self.pairing.promise = Some(block());
                self.smp_promise();
            }
            0x04 => {
                let p = &mut self.pairing;
                p.theirs = block();
                if p.typing {
                    let bit = 0x80 | (p.passkey.unwrap_or(0) >> p.round & 1) as u8;
                    if p.promise.take() != Some(crypto::f4(&p.their_x, &p.our_x, &p.theirs, bit)) {
                        return self.smp_failed(0x04);
                    }
                    p.round += 1;
                } else if p.our_io[2] != 3 && p.our_io[2] != 0 {
                    p.shows = Some(crypto::g2(&p.their_x, &p.our_x, &p.theirs, &p.ours));
                }
                let ours = if trouble == Trouble::WrongConfirm { [0x55; 16] } else { reversed(&p.ours) };
                self.smp(0x04, &ours);
            }
            0x0D => {
                self.pairing.check = Some(block());
                self.smp_check();
            }
            _ => self.violation(format!("security packet {code:#x} out of turn")),
        }
    }

    fn smp_public_key(&mut self, data: &[u8]) {
        let mut theirs = [0u8; 64];
        for i in 0..32 {
            theirs[i] = data[31 - i];
            theirs[32 + i] = data[63 - i];
        }
        let mut secret = [0u8; 32];
        secret[..16].copy_from_slice(&self.number());
        secret[16..].copy_from_slice(&self.number());
        if self.device.trouble == Trouble::DebugKey {
            // The specification's own (volume 3, part H, 2.3.5.6.1).
            secret = [
                0x3F, 0x49, 0xF6, 0xD4, 0xA3, 0xC5, 0x5F, 0x38, 0x74, 0xC9, 0xB3, 0xE3, 0xD2, 0x10, 0x3F, 0x50, 0x4A, 0xFF, 0x60, 0x7B, 0xEB, 0x40, 0xB7, 0x99, 0x58,
                0x99, 0xB8, 0xA6, 0xCD, 0x3C, 0x1A, 0xBD,
            ];
        }
        let Some(pair) = KeyPair::from_secret(secret) else { return self.smp_failed(0x08) };
        let Some(shared) = pair.shared(&theirs) else { return self.violation("a public key that isn't on the curve".into()) };
        let mut public = pair.public;
        match self.device.trouble {
            Trouble::OffCurveKey => public[63] ^= 1,
            Trouble::ReflectedKey => public = theirs,
            _ => {}
        }
        let ours = self.number();
        let p = &mut self.pairing;
        p.their_x = crypto::x_of(&theirs);
        p.our_x = crypto::x_of(&public);
        p.secret = shared;
        p.pair = Some(pair);
        p.ours = ours;
        let mut packet = [0u8; 64];
        for i in 0..32 {
            packet[i] = public[31 - i];
            packet[32 + i] = public[63 - i];
        }
        let typing = p.typing;
        self.smp(0x0C, &packet);
        if !typing {
            let promise = crypto::f4(&self.pairing.our_x, &self.pairing.their_x, &self.pairing.ours, 0);
            self.smp(0x03, &reversed(&promise));
        }
    }

    /// A round of the passkey: our promise.
    fn smp_promise(&mut self) {
        let ours = self.number();
        let p = &mut self.pairing;
        let (Some(passkey), Some(_)) = (p.passkey, p.promise) else { return };
        p.ours = ours;
        let promise = crypto::f4(&p.our_x, &p.their_x, &p.ours, 0x80 | (passkey >> p.round & 1) as u8);
        self.smp(0x03, &reversed(&promise));
    }

    fn typed_passkey(&mut self, passkey: u32) {
        self.pairing.passkey = Some(passkey);
        self.smp_promise();
    }

    fn agree(&mut self, yes: bool) {
        if yes {
            self.pairing.agreed = true;
            self.smp_check();
        } else {
            self.smp_failed(0x0C);
        }
    }

    /// The last checks, both ways, once the device's user has said yes (if
    /// there's anything to say it to).
    fn smp_check(&mut self) {
        let (central, us) = (full(self.controller, false), full(self.device.address, self.device.random));
        let p = &mut self.pairing;
        let Some(theirs) = p.check else { return };
        if p.ends_checked || (p.shows.is_some() && !p.agreed) {
            return;
        }
        let (check_key, long_term) = crypto::f5(&p.secret, &p.theirs, &p.ours, &central, &us);
        let passkey = if p.typing { (p.passkey.unwrap_or(0) as u128).to_be_bytes() } else { [0; 16] };
        if theirs != crypto::f6(&check_key, &p.theirs, &p.ours, &passkey, p.their_io, &central, &us) {
            return self.smp_failed(0x0B);
        }
        let mut ours = crypto::f6(&check_key, &p.ours, &p.theirs, &passkey, p.our_io, &us, &central);
        if self.device.trouble == Trouble::WrongCheck {
            ours[3] ^= 0x10;
        }
        p.ends_checked = true;
        p.shows = None;
        self.device.key = Some((reversed(&long_term), 0));
        self.smp(0x0D, &reversed(&ours));
    }

    /// The connection's encrypted: who it is, if it was just paired.
    pub(super) fn smp_encrypted(&mut self) {
        if core::mem::take(&mut self.pairing).ends_checked
            && let Some((key, address)) = self.device.identity
        {
            self.smp(0x08, &reversed(&key));
            self.smp(0x09, &[&[1][..], &address.0].concat());
        }
    }
}

/// The devices' user's side of typing.
impl Sim {
    /// Types on a device: the passkey, if one's asked for.
    pub fn press(&mut self, address: Address, text: &str) {
        for key in text.chars() {
            self.type_passkey(address, key);
        }
    }
}

/// What happened to a device while pairing: for tests.
impl Peer {
    pub fn told(&self) -> Option<u8> {
        self.failed
    }

    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }
}
