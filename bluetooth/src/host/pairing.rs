//! Pairing, and paired devices coming back. Nothing a device sends counts
//! until its connection is secure, which takes all of these:
//!
//! - it's the device the user is pairing, or one that's paired;
//! - it has shown it has the key. On classic this PC asks for that itself,
//!   on every connection, whoever made it: a device that isn't asked can
//!   say it's another (BIAS, CVE-2020-10135);
//! - it's encrypted, with a key of 16 bytes: both sides agree on the size
//!   before anything's checked, so someone in between can make it 1 (KNOB,
//!   CVE-2019-9506). And a device paired with P-256 has AES-CCM, or none.
//!
//! The old pairings (a PIN on classic; Low Energy's before Secure
//! Connections) are turned down: their keys can be found by listening.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Host, Output, State};
use crate::bond::Bond;
use crate::bytes::{Address, Reader};
use crate::devices::{Kind, Transport};
use crate::gatt::Service;
use crate::hci::{self, Advertisement, Event};
use crate::l2cap;
use crate::smp::{self, Action, Smp};

/// The most paired devices.
pub const MOST_BONDS: usize = 16;
/// How long a connection may take to be secure: with the user in it, and
/// without.
const PAIR_MS: u64 = 60_000;
const RETURN_MS: u64 = 10_000;
/// How long until a paired device that couldn't be connected to is tried
/// again, at first and at most.
const AGAIN_MS: u64 = 2_000;
const AGAIN_MOST_MS: u64 = 60_000;
/// How long ago a device that wants a connection may have been heard.
const HEARD_MS: u64 = 5_000;

/// Kinds of link key (volume 4, part E, 7.7.24).
const UNCHECKED_P192: u8 = 4;
const CHECKED_P192: u8 = 5;
const UNCHECKED_P256: u8 = 7;
const CHECKED_P256: u8 = 8;

const KEY_SIZE: u8 = 16;

/// The device being paired, for the user.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Pairing {
    pub address: Address,
    pub transport: Transport,
    pub name: String,
    pub kind: Kind,
    pub step: Step,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Step {
    Connecting,
    /// The user types this number on the device, then Enter; how many
    /// digits it says have been typed.
    Type { number: u32, typed: u8 },
    /// Does the device show this number? ([`Host::confirm`])
    Compare { number: u32 },
    /// It types, but can't take or show a number, so there's no telling
    /// whose it is: is that all right? ([`Host::confirm`])
    Unchecked,
    Finishing,
    Done,
    /// Why, for the user.
    Failed(String),
}

impl Step {
    pub fn over(&self) -> bool {
        matches!(self, Step::Done | Step::Failed(_))
    }
}

/// A paired device.
pub(super) struct Known {
    pub bond: Bond,
    /// It isn't tried again until then; how many times it's failed in a
    /// row.
    again: u64,
    failures: u32,
    /// When it was last heard asking for a connection, at which address.
    heard: Option<(u64, Address, bool)>,
    /// A classic one is called once when Bluetooth starts (after that, it
    /// calls).
    call: bool,
}

/// How far a connection is to being secure.
#[derive(Default)]
pub(super) struct Guard {
    began: u64,
    /// It's the device being paired.
    pairing: bool,
    /// Which paired device it is, by its own address.
    bond: Option<Address>,
    authenticated: bool,
    /// How it's encrypted: 0 not, 1 E0 (AES-CCM on Low Energy), 2 AES-CCM.
    mode: u8,
    /// A classic device being paired: what it can do, whether a number was
    /// shown to check it with, and the key made and its kind.
    capability: Option<u8>,
    shown: bool,
    key: Option<([u8; 16], u8)>,
    smp: Option<Smp>,
    pub secure: bool,
    /// What the pairing made, until the device is ready to use.
    made: Option<Bond>,
}

impl Guard {
    /// It's a device that may turn out to be secure.
    pub fn is_waiting(&self) -> bool {
        !self.secure && (self.pairing || self.bond.is_some())
    }
}

impl Host {
    /// Pairs with a device around (one that types or points). The user
    /// asked for it: nothing pairs by itself.
    pub fn pair(&mut self, address: Address, transport: Transport) -> bool {
        let Some(found) = self.around.find(address, transport).cloned() else { return false };
        if !found.kind.is_input() || self.pairing.as_ref().is_some_and(|p| !p.step.over()) {
            return false;
        }
        let full = self.known.len() >= MOST_BONDS && self.known(address, found.random, transport).is_none();
        let step = if full { Step::Failed("there are too many paired devices: forget one first".into()) } else { Step::Connecting };
        self.pairing = Some(Pairing { address, transport, name: found.name.clone(), kind: found.kind, step });
        if full {
            return true;
        }
        if !self.connect_to(address, transport, found.random, found.repetition, found.clock_offset) {
            self.pairing = None;
            return false;
        }
        true
    }

    /// The device being paired, or the last one, until
    /// [`Host::stop_pairing`].
    pub fn pairing(&self) -> Option<&Pairing> {
        self.pairing.as_ref()
    }

    /// The user's answer: the numbers are the same, or it's all right
    /// without a check.
    pub fn confirm(&mut self, yes: bool) {
        let Some(pairing) = &mut self.pairing else { return };
        if !matches!(pairing.step, Step::Compare { .. } | Step::Unchecked) {
            return;
        }
        if pairing.step == Step::Unchecked && yes {
            self.accepted_unchecked = true;
        }
        pairing.step = Step::Finishing;
        self.decide(yes);
        if !yes {
            self.pairing = None;
        }
    }

    /// Tells the device yes or no.
    fn decide(&mut self, yes: bool) {
        let Some(link) = self.links.iter_mut().find(|l| l.guard.pairing && l.ending.is_none()) else { return };
        let (handle, address) = (link.handle, link.address);
        if let Some(smp) = &mut link.guard.smp {
            smp.decide(yes);
            self.smp_moved(handle);
        } else if yes {
            self.command(hci::CONFIRMATION_REPLY, &address.0);
        } else {
            self.command(hci::CONFIRMATION_NEGATIVE_REPLY, &address.0);
            self.link_failed(handle, "the numbers didn't match");
        }
    }

    /// Ends the pairing that's going on, or puts away how the last one
    /// went.
    pub fn stop_pairing(&mut self) {
        let Some(pairing) = self.pairing.take() else { return };
        if pairing.step.over() {
            return;
        }
        self.stop_connecting(pairing.address, pairing.transport);
        if let Some(link) = self.links.iter_mut().find(|l| l.guard.pairing && l.ending.is_none()) {
            let handle = link.handle;
            if let Some(smp) = &mut link.guard.smp {
                smp.stop();
                self.smp_moved(handle);
            }
            self.end(handle);
        }
    }

    /// The paired devices, and whether each is connected.
    pub fn bonds(&self) -> Vec<(Bond, bool)> {
        self.known.iter().map(|k| (k.bond.clone(), self.is_connected(&k.bond))).collect()
    }

    /// Whether a device around is a paired one.
    pub fn is_paired(&self, address: Address, random: bool, transport: Transport) -> bool {
        self.known.iter().any(|k| k.bond.is(address, random, transport))
    }

    /// The devices paired before: they may come back from now on.
    pub fn set_bonds(&mut self, bonds: Vec<Bond>) {
        let now = self.now;
        self.known = bonds
            .into_iter()
            .take(MOST_BONDS)
            .map(|bond| Known { call: bond.transport == Transport::Classic, bond, again: now, failures: 0, heard: None })
            .collect();
        self.update_scan();
    }

    /// Forgets a paired device (it's for whoever keeps the bonds to forget
    /// it too).
    pub fn forget(&mut self, address: Address, transport: Transport) {
        let of = |bond: Option<Address>| bond == Some(address);
        if let Some(handle) = self.links.iter().find(|l| l.transport == transport && of(l.guard.bond)).map(|l| l.handle) {
            self.end(handle);
        }
        self.known.retain(|k| k.bond.address != address || k.bond.transport != transport);
        self.update_scan();
    }

    fn is_connected(&self, bond: &Bond) -> bool {
        self.links.iter().any(|l| l.transport == bond.transport && l.guard.bond == Some(bond.address) && l.guard.secure && l.ending.is_none())
    }

    /// There's a connection to it already, secure or not.
    fn has_link(&self, bond: &Bond) -> bool {
        self.links.iter().any(|l| l.transport == bond.transport && (l.guard.bond == Some(bond.address) || l.address == bond.address))
    }

    pub(super) fn known(&mut self, address: Address, random: bool, transport: Transport) -> Option<&mut Known> {
        self.known.iter_mut().find(|k| k.bond.is(address, random, transport))
    }

    /// Whether there are paired devices to listen for, of one kind.
    pub(super) fn awaits(&self, transport: Transport) -> bool {
        self.known.iter().any(|k| k.bond.transport == transport && !self.has_link(&k.bond))
    }

    /// A new connection: who it is, and the first step to its being
    /// secure.
    pub(super) fn guard(&mut self, handle: u16) {
        let now = self.now;
        let pairing = self.pairing.as_ref().filter(|p| p.step == Step::Connecting).map(|p| (p.address, p.transport));
        let ours = self.local.address;
        let Some(at) = self.links.iter().position(|l| l.handle == handle) else { return };
        let link = &self.links[at];
        let (address, random, transport) = (link.address, link.random, link.transport);
        let bond = self.known(address, random, transport).map(|k| k.bond.clone());
        let guard = &mut self.links[at].guard;
        guard.began = now;
        guard.pairing = pairing == Some((address, transport));
        if !guard.pairing {
            // (Neither one nor the other: it gets nothing but signalling.)
            let Some(bond) = &bond else { return };
            guard.bond = Some(bond.address);
        }
        let paired_before = !guard.pairing;
        match transport {
            Transport::Classic => self.command(hci::AUTHENTICATION_REQUESTED, &handle.to_le_bytes()),
            Transport::LowEnergy if paired_before => {
                if let Some(bond) = bond {
                    self.encrypt(handle, &bond.key);
                }
            }
            Transport::LowEnergy => {
                guard.smp = Some(Smp::start(now, (ours, false), (address, random)));
                self.smp_moved(handle);
            }
        }
    }

    /// Encrypts a Low Energy connection with a long-term key (Secure
    /// Connections' have no random number or diversifier of their own: 0).
    fn encrypt(&mut self, handle: u16, key: &[u8; 16]) {
        let mut parameters = Vec::from(handle.to_le_bytes());
        parameters.extend_from_slice(&[0; 10]);
        parameters.extend_from_slice(key);
        self.command(hci::LE_ENABLE_ENCRYPTION, &parameters);
    }

    /// A connection that can't be made secure is ended.
    pub(super) fn link_failed(&mut self, handle: u16, why: &str) {
        let Some(link) = self.link(handle) else { return };
        let guard = &link.guard;
        let (pairing, bond, transport) = (guard.pairing && (!guard.secure || guard.made.is_some()), guard.bond, link.transport);
        self.end(handle);
        if pairing {
            self.pairing_failed(why);
        } else if let Some(bond) = bond {
            self.log(format!("A paired device's connection was ended: {why}."));
            self.come_back_later(bond, transport);
        }
    }

    pub(super) fn pairing_failed(&mut self, why: &str) {
        if let Some(pairing) = &mut self.pairing
            && !pairing.step.over()
        {
            pairing.step = Step::Failed(why.into());
            self.log(format!("Pairing didn't work: {why}."));
        }
    }

    /// A paired device couldn't be connected to, or wasn't itself: longer
    /// each time until it's tried again.
    fn come_back_later(&mut self, address: Address, transport: Transport) {
        let now = self.now;
        if let Some(known) = self.known.iter_mut().find(|k| k.bond.address == address && k.bond.transport == transport) {
            known.again = now + (AGAIN_MS << known.failures.min(6)).min(AGAIN_MOST_MS);
            known.failures = known.failures.saturating_add(1);
            known.heard = None;
        }
    }

    /// Connecting to a device didn't work: whose it was.
    pub(super) fn not_connected(&mut self, address: Address, random: bool, transport: Transport, why: &str) {
        if self.pairing.as_ref().is_some_and(|p| p.address == address && p.transport == transport && p.step == Step::Connecting) {
            self.pairing_failed(why);
        } else if let Some(bond) = self.known(address, random, transport).map(|k| k.bond.address) {
            self.come_back_later(bond, transport);
        }
    }

    /// A connection ended before it was let go from here.
    pub(super) fn guard_ended(&mut self, guard: &Guard, transport: Transport, why: &str) {
        if guard.pairing && (!guard.secure || guard.made.is_some()) {
            self.pairing_failed(why);
        } else if let Some(bond) = guard.bond
            && !guard.secure
        {
            self.come_back_later(bond, transport);
        }
    }

    pub(super) fn pairing_tick(&mut self) {
        let now = self.now;
        for handle in self.links.iter().map(|l| l.handle).collect::<Vec<_>>() {
            let Some(link) = self.link(handle) else { continue };
            let guard = &mut link.guard;
            if let Some(smp) = &mut guard.smp {
                smp.tick(now);
            }
            let most = if guard.pairing { PAIR_MS } else { RETURN_MS };
            if (guard.pairing || guard.bond.is_some()) && !guard.secure && now - guard.began > most {
                self.link_failed(handle, "it took too long");
            } else {
                self.smp_moved(handle);
                self.hid_tick(handle);
            }
        }
        // A paired device to connect to, if nothing else is going on.
        if self.connecting.is_some() || self.discovery.is_some() || self.pairing.as_ref().is_some_and(|p| !p.step.over()) {
            return;
        }
        let wanted = self.known.iter().position(|k| {
            let asks = k.call || k.heard.is_some_and(|(at, ..)| now - at <= HEARD_MS);
            asks && now >= k.again && !self.has_link(&k.bond)
        });
        if let Some(at) = wanted {
            let known = &mut self.known[at];
            known.call = false;
            let (address, random) = known.heard.take().map_or((known.bond.address, known.bond.random), |(_, address, random)| (address, random));
            let transport = known.bond.transport;
            self.connect_to(address, transport, random, 1, 0);
        }
    }

    /// Paired Low Energy devices that want a connection advertise: 0 and 1
    /// are the kinds that can be connected to.
    pub(super) fn listened(&mut self, reports: &[Advertisement]) {
        let now = self.now;
        for report in reports.iter().filter(|r| r.kind <= 1) {
            if let Some(known) = self.known(report.address, report.random, Transport::LowEnergy) {
                known.heard = Some((now, report.address, report.random));
            }
        }
    }

    /// A classic device asks to connect: only paired ones may.
    pub(super) fn connection_asked(&mut self, address: Address, kind: u8) {
        let known = kind == 1 && self.has_room() && self.known(address, false, Transport::Classic).is_some();
        let mut parameters = address.0.to_vec();
        if known {
            self.accepting = Some((address, self.now));
            // This PC would be the central (0).
            parameters.push(0);
            self.command(hci::ACCEPT_CONNECTION, &parameters);
        } else {
            // "Unacceptable address".
            parameters.push(0x0F);
            self.command(hci::REJECT_CONNECTION, &parameters);
        }
    }

    /// Classic pairing and security: the controller does the exchanges
    /// themselves, and asks.
    pub(super) fn security_event(&mut self, event: &Event) {
        match *event {
            Event::LinkKeyRequest(address) => {
                let bond = self.classic_link(address).filter(|l| !l.guard.pairing).and_then(|l| l.guard.bond);
                let key = bond.and_then(|bond| self.known(bond, false, Transport::Classic)).map(|k| k.bond.key);
                match key {
                    Some(key) => self.command(hci::LINK_KEY_REPLY, &[&address.0[..], &key].concat()),
                    None => self.command(hci::LINK_KEY_NEGATIVE_REPLY, &address.0),
                }
            }
            // Only the device the user is pairing with may pair.
            Event::IoCapabilityRequest(address) => {
                if self.pairing_link(address).is_some() {
                    // No out-of-band data; a check that nobody's in between,
                    // and keys that are kept (5).
                    self.command(hci::IO_CAPABILITY_REPLY, &[&address.0[..], &[smp::DISPLAY_YES_NO, 0, 0x05]].concat());
                } else {
                    // "Pairing not allowed".
                    self.command(hci::IO_CAPABILITY_NEGATIVE_REPLY, &[&address.0[..], &[0x18]].concat());
                }
            }
            Event::IoCapability { address, capability, .. } => {
                if let Some(link) = self.pairing_link(address) {
                    link.guard.capability = Some(capability);
                }
            }
            Event::ConfirmationRequest { address, number } => match self.pairing_link(address) {
                // It shows numbers too, and takes a yes or no.
                Some(link) if link.guard.capability == Some(smp::DISPLAY_YES_NO) && number < 1_000_000 => {
                    link.guard.shown = true;
                    self.set_step(Step::Compare { number });
                }
                Some(_) => self.unchecked(),
                None => self.command(hci::CONFIRMATION_NEGATIVE_REPLY, &address.0),
            },
            Event::Passkey { address, number } => {
                if let Some(link) = self.pairing_link(address)
                    && number < 1_000_000
                {
                    link.guard.shown = true;
                    self.set_step(Step::Type { number, typed: 0 });
                }
            }
            Event::Keypress { address, kind } => {
                if self.pairing_link(address).is_some()
                    && let Some(Pairing { step: Step::Type { typed, .. }, .. }) = &mut self.pairing
                {
                    *typed = smp::typed(*typed, kind);
                }
            }
            // What this PC said it can't do, and the old pairing.
            Event::PasskeyRequest(address) => self.command(hci::PASSKEY_NEGATIVE_REPLY, &address.0),
            Event::OobRequest(address) => self.command(hci::OOB_NEGATIVE_REPLY, &address.0),
            Event::PinCodeRequest(address) => {
                self.command(hci::PIN_CODE_NEGATIVE_REPLY, &address.0);
                if let Some(handle) = self.classic_link(address).map(|l| l.handle) {
                    self.link_failed(handle, smp::Why::OldPairing.text());
                }
            }
            Event::PairingComplete { status, address } if status != 0 => {
                if let Some(handle) = self.pairing_link(address).map(|l| l.handle) {
                    let why = if status == 0x05 { "the number typed or shown wasn't the same" } else { hci::error_name(status) };
                    self.link_failed(handle, why);
                }
            }
            Event::LinkKey { address, key, kind } => {
                // (A key nobody asked for is no use, and isn't kept.)
                let Some(link) = self.pairing_link(address) else { return };
                let handle = link.handle;
                if matches!(kind, UNCHECKED_P192 | CHECKED_P192 | UNCHECKED_P256 | CHECKED_P256) {
                    link.guard.key = Some((key, kind));
                } else {
                    self.link_failed(handle, smp::Why::OldPairing.text());
                }
            }
            Event::Authenticated { status, handle } => {
                let Some(link) = self.link(handle).filter(|l| l.transport == Transport::Classic) else { return };
                if status != 0 {
                    return self.link_failed(handle, hci::error_name(status));
                }
                link.guard.authenticated = true;
                if link.guard.mode == 0 {
                    let [low, high] = handle.to_le_bytes();
                    self.command(hci::SET_CONNECTION_ENCRYPTION, &[low, high, 1]);
                } else {
                    self.command(hci::READ_ENCRYPTION_KEY_SIZE, &handle.to_le_bytes());
                }
            }
            Event::Encryption { status, handle, mode } => {
                let Some(link) = self.links.iter_mut().find(|l| l.handle == handle && l.ending.is_none()) else { return };
                if status != 0 {
                    return self.link_failed(handle, hci::error_name(status));
                }
                if mode == 0 {
                    return self.link_failed(handle, "its encryption was turned off");
                }
                link.guard.mode = mode;
                if link.transport == Transport::Classic {
                    // The size counts from here on; (before it's shown its
                    // key, there's no use asking).
                    link.guard.secure = false;
                    if link.guard.authenticated {
                        self.command(hci::READ_ENCRYPTION_KEY_SIZE, &handle.to_le_bytes());
                    }
                } else if let Some(smp) = &mut link.guard.smp {
                    smp.encrypted(&mut *self.random);
                    self.smp_moved(handle);
                } else if link.guard.bond.is_some() {
                    // Only this PC, the central, starts encryption, with the
                    // key it has: 16 bytes.
                    self.secured(handle);
                }
            }
            Event::KeyRefreshed { status, handle } => {
                let Some(link) = self.link(handle) else { return };
                if status != 0 {
                    self.link_failed(handle, hci::error_name(status));
                } else if link.transport == Transport::Classic && link.guard.authenticated {
                    self.command(hci::READ_ENCRYPTION_KEY_SIZE, &handle.to_le_bytes());
                }
            }
            // (For a device that'd be the central: there are none.)
            Event::LeKeyRequest { handle } => self.command(hci::LE_KEY_NEGATIVE_REPLY, &handle.to_le_bytes()),
            _ => {}
        }
    }

    /// The size of a classic connection's encryption key.
    pub(super) fn key_size(&mut self, status: u8, returned: &[u8]) {
        let mut r = Reader::new(returned.get(1..).unwrap_or(&[]));
        let (Some(handle), size) = (r.u16().map(|h| h & 0x0FFF), r.u8()) else { return };
        let Some(link) = self.link(handle).filter(|l| l.transport == Transport::Classic) else { return };
        let guard = &link.guard;
        if !guard.authenticated || guard.mode == 0 {
            return;
        }
        if status != 0 || size != Some(KEY_SIZE) {
            return self.link_failed(handle, smp::Why::ShortKey.text());
        }
        let (mode, bond, made) = (guard.mode, guard.bond, guard.key);
        let strong = match (bond, made) {
            (_, Some((_, kind))) => matches!(kind, UNCHECKED_P256 | CHECKED_P256),
            (Some(bond), None) => self.known(bond, false, Transport::Classic).is_none_or(|k| k.bond.strong),
            // Authenticated, encrypted, and no key was ever made: no.
            (None, None) => return self.link_failed(handle, "it made no key"),
        };
        if strong && mode != 2 {
            return self.link_failed(handle, "its encryption was weaker than its key");
        }
        self.secured(handle);
    }

    fn classic_link(&mut self, address: Address) -> Option<&mut super::Link> {
        self.links.iter_mut().find(|l| l.transport == Transport::Classic && l.address == address && l.ending.is_none())
    }

    fn pairing_link(&mut self, address: Address) -> Option<&mut super::Link> {
        self.classic_link(address).filter(|l| l.guard.pairing && !l.guard.secure)
    }

    fn set_step(&mut self, step: Step) {
        if let Some(pairing) = &mut self.pairing
            && !pairing.step.over()
        {
            pairing.step = step;
        }
    }

    /// The device can't be checked. A mouse is let in (it can point, not
    /// type); for one that says it types, the user decides.
    fn unchecked(&mut self) {
        if self.pairing.as_ref().is_some_and(|p| p.kind == Kind::Mouse) {
            self.set_step(Step::Finishing);
            self.decide(true);
        } else {
            self.set_step(Step::Unchecked);
        }
    }

    /// A packet on a Low Energy connection's security channel.
    pub(super) fn smp_received(&mut self, handle: u16, payload: &[u8]) {
        let Some(link) = self.links.iter_mut().find(|l| l.handle == handle && l.ending.is_none()) else { return };
        if let Some(smp) = &mut link.guard.smp {
            smp.received(payload, &mut *self.random);
        } else if payload.first() == Some(&0x01) {
            // It asks to pair, which is for this side to do: "not
            // supported".
            link.mux.send(l2cap::SECURITY, &[0x05, 0x05]);
        }
        self.smp_moved(handle);
    }

    /// Does what a Low Energy pairing wants done.
    fn smp_moved(&mut self, handle: u16) {
        while let Some(action) = self.link(handle).and_then(|l| l.guard.smp.as_mut()?.action()) {
            match action {
                Action::Send(packet) => {
                    if let Some(link) = self.link(handle) {
                        link.mux.send(l2cap::SECURITY, &packet);
                    }
                }
                Action::Type(number) => self.set_step(Step::Type { number, typed: 0 }),
                Action::Typed(digits) => {
                    if let Some(Pairing { step: Step::Type { typed, .. }, .. }) = &mut self.pairing {
                        *typed = digits;
                    }
                }
                Action::Compare(number) => self.set_step(Step::Compare { number }),
                Action::Unchecked => self.unchecked(),
                Action::Encrypt(key) => {
                    self.set_step(Step::Finishing);
                    self.encrypt(handle, &key);
                }
                Action::Failed(why) => {
                    // What it's told goes out before the connection ends.
                    self.link_out(handle);
                    self.link_failed(handle, why.text());
                }
                Action::Done(paired) => {
                    if let Some(link) = self.link(handle) {
                        let (mut address, mut random) = (link.address, link.random);
                        // One that changes its address says which is its
                        // own.
                        let identity = paired.identity.map(|(key, own, own_random)| {
                            if random && address.is_resolvable() {
                                (address, random) = (own, own_random);
                            }
                            key
                        });
                        link.guard.smp = None;
                        self.paired(handle, address, random, paired.key, paired.authenticated, false, identity);
                    }
                }
            }
        }
    }

    /// A connection is secure.
    fn secured(&mut self, handle: u16) {
        let Some(link) = self.link(handle) else { return };
        let (address, guard) = (link.address, &mut link.guard);
        if guard.secure {
            return;
        }
        if guard.pairing && guard.bond.is_none() {
            let Some((key, kind)) = guard.key else { return };
            // (A key can only be a checked one if there was a check.)
            let authenticated = guard.shown && matches!(kind, CHECKED_P192 | CHECKED_P256);
            let strong = matches!(kind, UNCHECKED_P256 | CHECKED_P256);
            return self.paired(handle, address, false, key, authenticated, strong, None);
        }
        guard.secure = true;
        // (Its encryption key changed, no more; but it may have asked for a
        // channel meanwhile.)
        if link.hid.is_some() {
            return self.channels_asked(handle);
        }
        let mut services = Vec::new();
        if let Some(bond) = guard.bond {
            let transport = link.transport;
            if let Some(known) = self.known.iter_mut().find(|k| k.bond.address == bond && k.bond.transport == transport) {
                (known.failures, known.heard) = (0, None);
                services = known.bond.services.clone();
            }
        }
        self.hid_start(handle, services);
    }

    /// Pairing worked: the device's keys are made. It's kept once it's
    /// ready to use.
    #[allow(clippy::too_many_arguments)]
    fn paired(&mut self, handle: u16, address: Address, random: bool, key: [u8; 16], authenticated: bool, strong: bool, identity: Option<[u8; 16]>) {
        let accepted = core::mem::take(&mut self.accepted_unchecked);
        let Some(pairing) = &mut self.pairing else { return self.end(handle) };
        let transport = pairing.transport;
        let bond = Bond {
            address,
            random,
            transport,
            name: pairing.name.clone(),
            kind: pairing.kind,
            key,
            authenticated,
            strong,
            may_type: authenticated || accepted,
            identity,
            services: Vec::new(),
        };
        pairing.step = Step::Finishing;
        self.log(format!("Paired with a {} ({}).", bond.kind.name().to_lowercase(), if authenticated { "checked with a number" } else { "unchecked" }));
        if let Some(link) = self.link(handle) {
            link.guard.bond = Some(address);
            link.guard.secure = true;
            link.guard.made = Some(bond);
        }
        self.hid_start(handle, Vec::new());
    }

    /// A device is ready to use; `services` are what it has, if that's news.
    pub(super) fn usable(&mut self, handle: u16, services: Option<Vec<Service>>) {
        let now = self.now;
        let Some(link) = self.link(handle) else { return };
        let (made, transport, address) = (link.guard.made.take(), link.transport, link.guard.bond);
        // From here on it's a paired device like any other.
        link.guard.pairing = false;
        let bond = match made {
            Some(bond) => {
                self.set_step(Step::Done);
                self.known.retain(|k| k.bond.address != bond.address || k.bond.transport != transport);
                self.known.push(Known { bond, again: now, failures: 0, heard: None, call: false });
                self.known.last_mut()
            }
            None => self.known.iter_mut().find(|k| Some(k.bond.address) == address && k.bond.transport == transport),
        };
        if let (Some(known), Some(services)) = (bond, services) {
            known.bond.services = services;
            let bond = known.bond.clone();
            self.output.push_back(Output::Keep(bond));
        }
        self.log("A paired device is connected.".into());
        self.update_scan();
    }

    /// Whether what's typed on a device is taken.
    pub(super) fn may_type(&mut self, handle: u16) -> bool {
        let Some(link) = self.link(handle) else { return false };
        let (secure, address, transport) = (link.guard.secure, link.guard.bond, link.transport);
        secure && self.known.iter().any(|k| Some(k.bond.address) == address && k.bond.transport == transport && k.bond.may_type)
    }

    /// Whether this PC listens for classic devices calling, and whether it
    /// should: only while a paired one could.
    pub(super) fn update_page_scan(&mut self) {
        let wanted = self.local.classic && self.awaits(Transport::Classic);
        if self.state == State::Ready && wanted != self.page_scan {
            self.page_scan = wanted;
            // Connectable (2), never discoverable (1).
            self.command(hci::WRITE_SCAN_ENABLE, &[if wanted { 2 } else { 0 }]);
        }
    }
}
