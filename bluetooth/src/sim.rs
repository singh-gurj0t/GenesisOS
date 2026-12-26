//! A simulated Bluetooth controller, with simulated devices around it: for
//! the tests, and for trying Bluetooth where there's none (`bluetooth
//! simulate`, in QEMU).
//!
//! It's written from the specification (Core 5.4: volume 4, part E for the
//! controller), not from [`crate::host`]: it checks each command's length
//! and values, that it comes when it's allowed, and that it's only sent
//! what the controller has room for; whatever's wrong is noted in
//! [`Sim::violations`], and the tests want none. It sends only the events
//! that were asked for.

mod hid;
mod links;
mod peer;
mod security;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::bytes::Address;
use crate::devices::Transport;

use links::{Connection, Paging};
pub use peer::Peer;

/// What the controller sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    Event(Vec<u8>),
    Data(Vec<u8>),
}

/// How a device misbehaves.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Trouble {
    #[default]
    None,
    /// It only knows the pairings from before Secure Simple Pairing (a
    /// PIN), or Secure Connections.
    OldPairing,
    /// It wants a key of so many bytes (or someone in between made it so).
    ShortKey(u8),
    /// Its public key isn't on the curve; is the PC's own, sent back; is
    /// the one whose private half everyone knows.
    OffCurveKey,
    ReflectedKey,
    DebugKey,
    /// Its random number isn't the one it promised; its last check is
    /// wrong.
    WrongConfirm,
    WrongCheck,
    /// It never answers when asked to pair.
    Silent,
    /// Paired with P-256, it says it only knows the older encryption.
    WeakerEncryption,
    /// It sends key presses as soon as it's connected.
    TypesEarly,
    /// It doesn't say what its reports look like.
    NoDescriptor,
    /// Paired or back, it does nothing more: answers no questions, opens no
    /// channels.
    Idle,
}

/// A simulated device.
#[derive(Clone, Debug)]
pub struct Device {
    pub address: Address,
    pub random: bool,
    pub transport: Transport,
    pub name: String,
    /// A classic device's class, or a Low Energy one's appearance.
    pub class: u32,
    pub signal: i8,
    /// It says its name in its inquiry response (or scan response); if
    /// not, it must be asked.
    pub says_name: bool,
    /// It can be found, and connected to.
    pub visible: bool,
    pub answers: bool,
    /// The services it has channels for (classic), the most it takes in a
    /// packet on one, and how big the pieces are its packets come in.
    pub services: Vec<u16>,
    pub mtu: usize,
    pub piece: usize,
    /// What it can do to be checked: 0 show a number, 1 that and take a yes
    /// or no, 2 take a number, 3 nothing.
    pub io: u8,
    /// It has P-256 and AES-CCM (classic).
    pub strong: bool,
    /// The key it has for this PC, and which kind (classic).
    pub key: Option<([u8; 16], u8)>,
    /// It changes its address: its identity key and own address.
    pub identity: Option<([u8; 16], Address)>,
    pub trouble: Trouble,
    /// Its report descriptor, and the number of its first report (0 if
    /// they aren't numbered).
    pub descriptor: Vec<u8>,
    pub report_id: u8,
    /// What's been typed on it, not sent yet.
    pub waiting: String,
}

impl Device {
    fn new(address: &str, transport: Transport, name: &str, class: u32, signal: i8) -> Device {
        Device {
            address: Address::parse(address).unwrap_or_default(),
            random: transport == Transport::LowEnergy,
            transport,
            name: name.into(),
            class,
            signal,
            says_name: true,
            visible: true,
            answers: true,
            services: alloc::vec![0x0001, 0x0011, 0x0013],
            mtu: 185,
            piece: 27,
            io: if class >> 6 & 3 == 1 { 2 } else { 3 },
            strong: false,
            key: None,
            identity: None,
            trouble: Trouble::None,
            descriptor: hid::KEYBOARD.to_vec(),
            report_id: 1,
            waiting: String::new(),
        }
    }

    /// A classic keyboard that types a passkey.
    pub fn classic_keyboard() -> Device {
        Device::new("02:22:33:44:55:01", Transport::Classic, "Pocket Keyboard", 0x002540, -48)
    }

    /// A Low Energy mouse.
    pub fn mouse() -> Device {
        let device = Device::new("c2:22:33:44:55:02", Transport::LowEnergy, "Travel Mouse", 0x03C2, -55);
        Device { descriptor: hid::MOUSE.to_vec(), report_id: 0, ..device }
    }

    /// Whether it has keys.
    pub fn types(&self) -> bool {
        self.descriptor != hid::MOUSE
    }

    /// A Low Energy keyboard that changes its address.
    pub fn private_keyboard() -> Device {
        let key = [0xEC, 0x02, 0x34, 0xA3, 0x57, 0xC8, 0xAD, 0x05, 0x34, 0x10, 0x10, 0xA6, 0x0A, 0x39, 0x7D, 0x9B];
        // (An address made with that key: the specification's sample.)
        let device = Device::new("70:81:94:0d:fb:aa", Transport::LowEnergy, "Slim Keyboard", 0x03C1, -60);
        Device { io: 2, descriptor: hid::BITS_KEYBOARD.to_vec(), identity: Some((key, Address::parse("c2:22:33:44:55:03").unwrap_or_default())), ..device }
    }

    /// Something Genesis can't use, which must be asked its name.
    pub fn phone() -> Device {
        Device { says_name: false, ..Device::new("02:22:33:44:55:04", Transport::Classic, "Example Phone", 0x5A020C, -70) }
    }

    /// The data records it sends about itself: in its advertisements and
    /// (`answer`) its answers to scans, or its inquiry response.
    fn records(&self, answer: bool) -> Vec<u8> {
        let mut data = Vec::new();
        let mut record = |kind: u8, value: &[u8]| {
            data.push(value.len() as u8 + 1);
            data.push(kind);
            data.extend_from_slice(value);
        };
        if self.transport == Transport::Classic || !answer {
            if self.transport == Transport::LowEnergy {
                // General discoverable, no classic.
                record(0x01, &[0x06]);
                if self.class >> 6 == 0x0F {
                    record(0x03, &0x1812u16.to_le_bytes());
                }
                record(0x19, &(self.class as u16).to_le_bytes());
            } else if (self.class >> 8) & 0x1F == 5 {
                record(0x03, &0x1124u16.to_le_bytes());
            }
        }
        if self.says_name && (self.transport == Transport::Classic || answer) {
            record(0x09, self.name.as_bytes());
        }
        data
    }
}

/// The Low Energy scan's settings.
#[derive(Clone, Copy, Default)]
struct Scan {
    set: bool,
    active: bool,
    random: bool,
    on: bool,
    filter: bool,
}

/// How often a Low Energy device advertises, in milliseconds.
const ADVERTISE_MS: u64 = 100;

pub struct Sim {
    now: u64,
    to_host: VecDeque<(u64, Packet)>,
    /// What the host did that the specification doesn't allow.
    pub violations: Vec<String>,
    pub devices: Vec<Device>,
    /// It answers nothing any more.
    pub dead: bool,
    address: Address,
    reset: bool,
    event_mask: u64,
    le_event_mask: u64,
    inquiry_mode: u8,
    simple_pairing: bool,
    secure_connections: bool,
    le_host: bool,
    page_scan: bool,
    /// When the inquiry ends, and which devices it has yet to hear.
    inquiry: Option<(u64, Vec<Address>)>,
    /// The name being asked for.
    naming: Option<Address>,
    scan: Scan,
    random_address: Option<Address>,
    /// Devices reported since the scan began (when it filters repeats).
    reported: Vec<Address>,
    next_advertisement: u64,
    connections: Vec<Connection>,
    paging: Option<Paging>,
    /// Devices asking to connect.
    knocking: Vec<Address>,
    /// How many connections there have been: their handles.
    handles: u16,
    numbers: u64,
}

impl Sim {
    pub fn new(devices: Vec<Device>) -> Sim {
        Sim {
            now: 0,
            to_host: VecDeque::new(),
            violations: Vec::new(),
            devices,
            dead: false,
            address: Address::parse("02:00:5e:00:53:01").unwrap_or_default(),
            reset: false,
            event_mask: 0,
            le_event_mask: 0,
            inquiry_mode: 0,
            simple_pairing: false,
            secure_connections: false,
            le_host: false,
            page_scan: false,
            inquiry: None,
            naming: None,
            scan: Scan::default(),
            random_address: None,
            reported: Vec::new(),
            next_advertisement: 0,
            connections: Vec::new(),
            paging: None,
            knocking: Vec::new(),
            handles: 0,
            numbers: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// The devices `bluetooth simulate` has around: a mouse, keyboards that
    /// are checked in each way there is (a number to type, one to compare,
    /// none), and a phone.
    pub fn demo() -> Sim {
        let compares = Device { io: 1, ..Device::private_keyboard() };
        let unchecked = Device { address: Address([0x05, 0x55, 0x44, 0x33, 0x22, 0x02]), name: "Example Keypad".into(), signal: -64, io: 3, ..Device::classic_keyboard() };
        Sim::new(alloc::vec![Device::classic_keyboard(), Device::mouse(), compares, unchecked, Device::phone()])
    }

    fn violation(&mut self, what: String) {
        if self.violations.len() < 100 {
            self.violations.push(what);
        }
    }

    /// The next packet for the host, if one's due.
    pub fn take(&mut self) -> Option<Packet> {
        let due = self.to_host.iter().position(|(at, _)| *at <= self.now)?;
        self.to_host.remove(due).map(|(_, packet)| packet)
    }

    fn send(&mut self, after: u64, packet: Packet) {
        if !self.dead {
            self.to_host.push_back((self.now + after, packet));
        }
    }

    /// An event, if the host asked for its kind.
    fn event(&mut self, after: u64, code: u8, parameters: &[u8]) {
        // Command Complete, Command Status and Number Of Completed Packets
        // can't be masked.
        if !matches!(code, 0x0E | 0x0F | 0x13) && self.event_mask >> (code - 1) & 1 == 0 {
            return;
        }
        let mut packet = alloc::vec![code, parameters.len() as u8];
        packet.extend_from_slice(parameters);
        self.send(after, Packet::Event(packet));
    }

    /// A Low Energy event.
    fn le_event(&mut self, after: u64, code: u8, parameters: &[u8]) {
        if self.le_event_mask >> (code - 1) & 1 != 0 {
            let mut all = alloc::vec![code];
            all.extend_from_slice(parameters);
            self.event(after, 0x3E, &all);
        }
    }

    fn complete(&mut self, opcode: u16, returned: &[u8]) {
        let mut parameters = alloc::vec![1];
        parameters.extend_from_slice(&opcode.to_le_bytes());
        parameters.extend_from_slice(returned);
        self.event(0, 0x0E, &parameters);
    }

    fn status(&mut self, opcode: u16, status: u8) {
        let [low, high] = opcode.to_le_bytes();
        self.event(0, 0x0F, &[status, 1, low, high]);
    }

    /// A command packet from the host.
    pub fn command(&mut self, packet: &[u8]) {
        if self.dead {
            return;
        }
        let [low, high, length, parameters @ ..] = packet else { return self.violation(format!("a command of {} bytes", packet.len())) };
        let opcode = u16::from_le_bytes([*low, *high]);
        if *length as usize != parameters.len() {
            self.violation(format!("command {opcode:#06x} says {length} bytes and has {}", parameters.len()));
        }
        // One at a time: it only ever says it takes one more.
        if self.to_host.iter().any(|(_, p)| matches!(p, Packet::Event(e) if matches!(e.first(), Some(0x0E | 0x0F)))) {
            self.violation(format!("command {opcode:#06x} before the last was answered"));
        }
        if !self.reset && opcode != 0x0C03 {
            self.violation(format!("command {opcode:#06x} before a reset"));
        }
        let Some(expected) = parameter_length(opcode) else {
            self.violation(format!("command {opcode:#06x} isn't one the simulated controller knows"));
            return self.status(opcode, 0x01);
        };
        if parameters.len() != expected {
            self.violation(format!("command {opcode:#06x} has {} bytes of parameters, not {expected}", parameters.len()));
            return self.complete(opcode, &[0x12]);
        }
        self.carry_out(opcode, parameters);
    }

    fn carry_out(&mut self, opcode: u16, p: &[u8]) {
        match opcode {
            // Reset: everything as it was at power-on. (0x1FFFFFFFFFFF is
            // the event mask's default; Low Energy's 0x1F.)
            0x0C03 => {
                let (devices, violations, now) = (core::mem::take(&mut self.devices), core::mem::take(&mut self.violations), self.now);
                *self = Sim { now, violations, reset: true, event_mask: 0x1FFF_FFFF_FFFF, le_event_mask: 0x1F, ..Sim::new(devices) };
                self.complete(opcode, &[0]);
            }
            0x1001 => self.complete(opcode, &[0, 12, 0x01, 0x00, 12, 0xF1, 0x05, 0x01, 0x00]),
            0x1009 => {
                let mut returned = alloc::vec![0];
                returned.extend_from_slice(&self.address.0);
                self.complete(opcode, &returned);
            }
            // Features: RSSI with inquiry results (30), Low Energy (38),
            // extended inquiry (48), Simple Pairing (51), more pages (63).
            0x1003 => {
                let features = 1u64 << 30 | 1 << 38 | 1 << 48 | 1 << 51 | 1 << 63;
                let mut returned = alloc::vec![0];
                returned.extend_from_slice(&features.to_le_bytes());
                self.complete(opcode, &returned);
            }
            0x1004 => {
                if p[0] > 2 {
                    return self.complete(opcode, &[0x12]);
                }
                let features = if p[0] == 2 { 1u64 << 8 } else { 0 };
                let mut returned = alloc::vec![0, p[0], 2];
                returned.extend_from_slice(&features.to_le_bytes());
                self.complete(opcode, &returned);
            }
            // Room for 4 data packets of 1021 bytes; Low Energy, 3 of 27.
            0x1005 => self.complete(opcode, &[0, 0xFD, 0x03, 64, 4, 0, 0, 0]),
            0x2002 => self.complete(opcode, &[0, 27, 0, 3]),
            0x0C01 => {
                self.event_mask = u64_of(p);
                if self.event_mask >> 62 != 0 {
                    self.violation("the event mask has reserved bits set".into());
                }
                self.complete(opcode, &[0]);
            }
            0x2001 => {
                self.le_event_mask = u64_of(p);
                self.complete(opcode, &[0]);
            }
            0x0C56 => {
                self.simple_pairing = p[0] == 1;
                self.complete(opcode, &[0]);
            }
            0x0C7A => {
                self.secure_connections = p[0] == 1;
                self.complete(opcode, &[0]);
            }
            0x0C6D => {
                if p[1] != 0 {
                    self.violation("Simultaneous LE Host is reserved, and must be 0".into());
                }
                self.le_host = p[0] == 1;
                self.complete(opcode, &[0]);
            }
            0x0C45 => {
                self.inquiry_mode = p[0];
                self.complete(opcode, &[if p[0] > 2 { 0x12 } else { 0 }]);
            }
            0x0C1A => {
                if p[0] & 1 != 0 {
                    self.violation("the PC was made discoverable".into());
                }
                self.page_scan = p[0] & 2 != 0;
                self.complete(opcode, &[0]);
            }
            0x080F | 0x0C13 | 0x0C24 => self.complete(opcode, &[0]),
            0x0401 => self.inquire(p),
            0x0402 => {
                let going = self.inquiry.take().is_some();
                // (Nothing more comes from it.)
                self.to_host.retain(|(_, packet)| !matches!(packet, Packet::Event(e) if matches!(e.first(), Some(0x01 | 0x02 | 0x22 | 0x2F))));
                self.complete(opcode, &[if going { 0 } else { 0x0C }]);
            }
            0x0419 => {
                if self.naming.is_some() || self.inquiry.is_some() {
                    return self.status(opcode, 0x0C);
                }
                let address = address_at(p, 0);
                self.status(opcode, 0);
                let name = self.devices.iter().find(|d| d.address == address && d.transport == Transport::Classic).map(|d| d.name.clone());
                self.naming = Some(address);
                match name {
                    Some(name) => {
                        let mut parameters = alloc::vec![0];
                        parameters.extend_from_slice(&address.0);
                        let mut field = [0u8; 248];
                        field[..name.len().min(248)].copy_from_slice(&name.as_bytes()[..name.len().min(248)]);
                        parameters.extend_from_slice(&field);
                        self.event(80, 0x07, &parameters);
                    }
                    // A page timeout, after five seconds.
                    None => {
                        let mut parameters = alloc::vec![0x04];
                        parameters.extend_from_slice(&address.0);
                        parameters.extend_from_slice(&[0; 248]);
                        self.event(5120, 0x07, &parameters);
                    }
                }
            }
            0x041A => {
                let mut returned = alloc::vec![if self.naming.take().is_some() { 0 } else { 0x02 }];
                returned.extend_from_slice(p);
                self.to_host.retain(|(_, packet)| !matches!(packet, Packet::Event(e) if e.first() == Some(&0x07)));
                self.complete(opcode, &returned);
            }
            0x2005 => {
                let address = address_at(p, 0);
                let ones = address.0.iter().map(|b| b.count_ones()).sum::<u32>() - (address.0[5] >> 6).count_ones();
                if self.scan.on {
                    self.violation("the random address changed while scanning".into());
                    return self.complete(opcode, &[0x0C]);
                }
                // Top bits 10 aren't any kind of random address, and the
                // random part can't be all 0 or all 1 (volume 6, part B,
                // 1.3.2).
                if address.0[5] >> 6 == 0b10 || ones == 0 || ones == 46 {
                    self.violation(format!("{address} isn't a random address"));
                }
                self.random_address = Some(address);
                self.complete(opcode, &[0]);
            }
            0x200B => {
                let (interval, window) = (u16::from_le_bytes([p[1], p[2]]), u16::from_le_bytes([p[3], p[4]]));
                if self.scan.on {
                    self.violation("the scan's settings changed while scanning".into());
                    return self.complete(opcode, &[0x0C]);
                }
                if p[0] > 1 || !(4..=0x4000).contains(&interval) || !(4..=interval).contains(&window) || p[5] > 3 || p[6] > 3 {
                    self.violation(format!("scan parameters {p:02x?}"));
                    return self.complete(opcode, &[0x12]);
                }
                self.scan = Scan { set: true, active: p[0] == 1, random: p[5] == 1, on: false, filter: false };
                self.complete(opcode, &[0]);
            }
            0x200C => {
                if p[0] > 1 || p[1] > 1 || (p[0] == 1 && !self.scan.set) {
                    self.violation(format!("scan enable {p:02x?}"));
                }
                if p[0] == 1 && self.scan.random && self.random_address.is_none() {
                    self.violation("a scan from a random address that wasn't set".into());
                    return self.complete(opcode, &[0x12]);
                }
                if p[0] == 1 && self.scan.active && !self.scan.random {
                    self.violation("an active scan gives the PC's own address away".into());
                }
                self.scan.on = p[0] == 1;
                self.scan.filter = p[1] == 1;
                self.reported.clear();
                self.next_advertisement = self.now + 20;
                self.complete(opcode, &[0]);
            }
            0x040B | 0x040C | 0x040E | 0x0411 | 0x0413 | 0x042B..=0x0434 | 0x1408 | 0x2019 | 0x201B => self.security_command(opcode, p),
            _ => self.link_command(opcode, p),
        }
    }

    fn inquire(&mut self, p: &[u8]) {
        let lap = u32::from_le_bytes([p[0], p[1], p[2], 0]);
        if !(0x9E8B00..=0x9E8B3F).contains(&lap) || !(1..=0x30).contains(&p[3]) {
            self.violation(format!("inquiry parameters {p:02x?}"));
            return self.status(0x0401, 0x12);
        }
        if self.inquiry.is_some() {
            self.violation("an inquiry during an inquiry".into());
            return self.status(0x0401, 0x0C);
        }
        self.status(0x0401, 0);
        let around: Vec<Device> = self.devices.iter().filter(|d| d.transport == Transport::Classic && d.visible).cloned().collect();
        self.inquiry = Some((self.now + p[3] as u64 * 1280, around.iter().map(|d| d.address).collect()));
        for (i, device) in around.iter().enumerate() {
            let after = 300 + i as u64 * 450;
            let class = device.class.to_le_bytes();
            let mut result = alloc::vec![1];
            result.extend_from_slice(&device.address.0);
            result.extend_from_slice(&[1, 0]);
            if self.inquiry_mode == 0 {
                result.push(0);
            }
            result.extend_from_slice(&class[..3]);
            result.extend_from_slice(&[0x34, 0x12]);
            if self.inquiry_mode > 0 {
                result.push(device.signal as u8);
            }
            let records = device.records(false);
            if self.inquiry_mode == 2 && !records.is_empty() {
                result.extend_from_slice(&records);
                result.resize(1 + 14 + 240, 0);
                self.event(after, 0x2F, &result);
            } else {
                self.event(after, if self.inquiry_mode == 0 { 0x02 } else { 0x22 }, &result);
            }
        }
    }

    /// The time, in milliseconds.
    pub fn tick(&mut self, now: u64) {
        self.now = self.now.max(now);
        if self.inquiry.as_ref().is_some_and(|(until, _)| self.now >= *until) {
            self.inquiry = None;
            self.event(0, 0x01, &[0]);
        }
        if self.naming.is_some() && !self.to_host.iter().any(|(_, packet)| matches!(packet, Packet::Event(e) if e.first() == Some(&0x07))) {
            self.naming = None;
        }
        if self.scan.on && self.now >= self.next_advertisement {
            self.next_advertisement = self.now + ADVERTISE_MS;
            self.advertise();
        }
        self.links_tick();
    }

    fn advertise(&mut self) {
        // (One that's connected to doesn't advertise.)
        let around: Vec<Device> = self.devices.iter().filter(|d| d.transport == Transport::LowEnergy && d.visible && !self.connected(d.address)).cloned().collect();
        for device in around {
            if self.scan.filter {
                if self.reported.contains(&device.address) {
                    continue;
                }
                self.reported.push(device.address);
            }
            // Its advertisement (connectable), and its answer to an active
            // scan.
            for (kind, answer) in [(0u8, false), (4, true)] {
                if answer && !self.scan.active {
                    continue;
                }
                let data = device.records(answer);
                let mut report = alloc::vec![1, kind, device.random as u8];
                report.extend_from_slice(&device.address.0);
                report.push(data.len() as u8);
                report.extend_from_slice(&data);
                report.push(device.signal as u8);
                self.le_event(0, 0x02, &report);
            }
        }
    }
}

/// How long each command's parameters are (volume 4, part E, 7).
fn parameter_length(opcode: u16) -> Option<usize> {
    Some(match opcode {
        0x0C03 | 0x1001 | 0x1003 | 0x1005 | 0x1009 | 0x2002 | 0x0402 | 0x200E => 0,
        0x1004 | 0x0C1A | 0x0C45 | 0x0C56 | 0x0C7A => 1,
        0x080F | 0x0C6D | 0x200C | 0x0411 | 0x1408 | 0x201B => 2,
        0x0406 | 0x0C24 | 0x0413 => 3,
        0x0401 => 5,
        0x0408 | 0x041A | 0x2005 | 0x040C | 0x040E | 0x042C | 0x042D | 0x042F | 0x0433 => 6,
        0x0409 | 0x040A | 0x200B | 0x0434 => 7,
        0x0C01 | 0x2001 => 8,
        0x0419 => 10,
        0x042B => 9,
        0x0405 => 13,
        0x040B => 22,
        0x2019 => 28,
        0x2013 => 14,
        0x200D => 25,
        0x0C13 => 248,
        _ => return None,
    })
}

fn u64_of(p: &[u8]) -> u64 {
    p.iter().take(8).rev().fold(0, |value, &byte| value << 8 | byte as u64)
}

fn address_at(p: &[u8], at: usize) -> Address {
    p.get(at..at + 6).and_then(|bytes| bytes.try_into().ok()).map(Address).unwrap_or_default()
}
