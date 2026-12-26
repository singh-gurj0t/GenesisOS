//! Connections: made and ended, and the data on them. The controller has
//! room for so many data packets of so many bytes, and says when it has
//! sent some; no more are given to it than that.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec::Vec;

use super::hid::Hid;
use super::pairing::Guard;
use super::{Host, Output, State};
use crate::bytes::{Address, Reader};
use crate::devices::Transport;
use crate::hci;
use crate::l2cap::{self, Happened, Mux};

/// The most connections at once.
const MOST_LINKS: usize = 7;
/// How long a Low Energy device has to be heard and answer; and, in case
/// the controller says nothing, a classic one (it gives up itself after
/// about 5 seconds), and a connection being ended.
const LE_CONNECT_MS: u64 = 10_000;
const CLASSIC_CONNECT_MS: u64 = 20_000;
const END_MS: u64 = 5_000;
/// The most data packets waiting on a connection: a device that takes
/// none for so long is let go.
const MOST_WAITING: usize = 256;
/// Data that comes before its connection is made waits this long, this many
/// packets of it.
const EARLY_MS: u64 = 100;
const MOST_EARLY: usize = 8;

/// Data packets a controller has room for, of one kind.
#[derive(Clone, Copy, Default)]
pub(super) struct Pool {
    pub size: usize,
    pub total: usize,
    free: usize,
}

impl Pool {
    pub fn new(size: u16, total: u16) -> Pool {
        Pool { size: size as usize, total: total as usize, free: total as usize }
    }
}

pub(super) struct Link {
    pub handle: u16,
    pub transport: Transport,
    pub address: Address,
    pub random: bool,
    pub mux: Mux,
    /// This PC made the connection.
    pub called: bool,
    pub guard: Guard,
    pub hid: Option<Hid>,
    /// Data packets waiting for room in the controller, and how many it
    /// has now.
    waiting: VecDeque<Vec<u8>>,
    in_flight: usize,
    /// It's being ended, since then.
    pub ending: Option<u64>,
}

/// A connection being made.
pub(super) struct Connecting {
    pub address: Address,
    pub transport: Transport,
    pub random: bool,
    since: u64,
    cancelled: bool,
}

impl Host {
    /// Connects to a device around, without pairing: nothing it sends is
    /// taken but what keeps the connection going.
    pub fn connect(&mut self, address: Address, transport: Transport) -> bool {
        let found = self.around.find(address, transport);
        let (random, repetition, clock) = found.map_or((false, 1, 0), |f| (f.random, f.repetition, f.clock_offset));
        self.connect_to(address, transport, random, repetition, clock)
    }

    pub(super) fn connect_to(&mut self, address: Address, transport: Transport, random: bool, repetition: u8, clock: u16) -> bool {
        let able = if transport == Transport::Classic { self.local.classic } else { self.local.low_energy };
        if self.state != State::Ready || !able || self.connecting.is_some() || self.links.len() >= MOST_LINKS || self.links.iter().any(|l| l.address == address && l.transport == transport) {
            return false;
        }
        self.stop_discovering();
        self.connecting = Some(Connecting { address, transport, random, since: self.now, cancelled: false });
        self.update_scan();
        let mut parameters = Vec::new();
        if transport == Transport::Classic {
            // Every data packet type (0xCC18: DM and DH of 1, 3, 5 slots),
            // and it may be the central if it wants.
            parameters.extend_from_slice(&address.0);
            parameters.extend_from_slice(&[0x18, 0xCC, repetition, 0]);
            parameters.extend_from_slice(&super::discovery::clock_offset(clock));
            parameters.push(1);
            self.command(hci::CREATE_CONNECTION, &parameters);
        } else {
            // Listening all the time (60 ms of 60), for this device; from
            // our own address; an interval of 30 to 50 ms (keyboards and
            // mice ask for what they need), a timeout of 4 s.
            for word in [0x60u16, 0x60] {
                parameters.extend_from_slice(&word.to_le_bytes());
            }
            parameters.extend_from_slice(&[0, random as u8]);
            parameters.extend_from_slice(&address.0);
            parameters.push(0);
            for word in [24u16, 40, 0, 400, 0, 0] {
                parameters.extend_from_slice(&word.to_le_bytes());
            }
            self.command(hci::LE_CREATE_CONNECTION, &parameters);
        }
        true
    }

    pub(super) fn has_room(&self) -> bool {
        self.links.len() < MOST_LINKS
    }

    /// Gives up connecting to a device.
    pub(super) fn stop_connecting(&mut self, address: Address, transport: Transport) {
        if let Some(connecting) = &mut self.connecting
            && (connecting.address, connecting.transport) == (address, transport)
            && !connecting.cancelled
        {
            connecting.cancelled = true;
            match transport {
                Transport::Classic => self.command(hci::CREATE_CONNECTION_CANCEL, &address.0),
                Transport::LowEnergy => self.command(hci::LE_CREATE_CONNECTION_CANCEL, &[]),
            }
        }
    }

    /// Who's connected.
    pub fn connected(&self) -> Vec<(Address, Transport)> {
        self.links.iter().filter(|l| l.ending.is_none()).map(|l| (l.address, l.transport)).collect()
    }

    pub fn disconnect(&mut self, address: Address, transport: Transport) {
        if let Some(handle) = self.links.iter().find(|l| l.address == address && l.transport == transport).map(|l| l.handle) {
            self.end(handle);
        }
    }

    pub(super) fn link(&mut self, handle: u16) -> Option<&mut Link> {
        self.links.iter_mut().find(|l| l.handle == handle && l.ending.is_none())
    }

    /// Ends a connection ("the user ended it").
    pub(super) fn end(&mut self, handle: u16) {
        let now = self.now;
        self.let_go(handle);
        let Some(link) = self.link(handle) else { return };
        link.ending = Some(now);
        let [low, high] = handle.to_le_bytes();
        self.command(hci::DISCONNECT, &[low, high, 0x13]);
    }

    pub(super) fn links_tick(&mut self) {
        let now = self.now;
        if let Some(connecting) = &self.connecting {
            let (address, transport, waited) = (connecting.address, connecting.transport, now - connecting.since);
            let most = if transport == Transport::Classic { CLASSIC_CONNECT_MS } else { LE_CONNECT_MS };
            if waited > most + END_MS {
                self.connect_failed(0x04);
            } else if waited > most {
                self.stop_connecting(address, transport);
            }
        }
        if self.accepting.is_some_and(|(_, since)| now - since > CLASSIC_CONNECT_MS) {
            self.accepting = None;
        }
        for link in &mut self.links {
            link.mux.tick(now);
        }
        for handle in self.links.iter().map(|l| l.handle).collect::<Vec<_>>() {
            self.link_moved(handle);
        }
        let stuck = |l: &Link| l.ending.is_some_and(|since| now - since > END_MS);
        for handle in self.links.iter().filter(|l| stuck(l)).map(|l| l.handle).collect::<Vec<_>>() {
            self.disconnected(handle, 0x16);
        }
    }

    /// The connection being made won't be.
    pub(super) fn connect_failed(&mut self, status: u8) {
        if let Some(connecting) = self.connecting.take() {
            let kind = if connecting.transport == Transport::Classic { "classic" } else { "Low Energy" };
            // (One cancelled from here hadn't answered.)
            let status = if connecting.cancelled { 0x04 } else { status };
            self.log(format!("Connecting to a {kind} device didn't work: {} ({status:#04x}).", hci::error_name(status)));
            self.not_connected(connecting.address, connecting.random, connecting.transport, hci::error_name(status));
        }
        self.update_scan();
    }

    /// The controller made a connection, or couldn't. Only the one asked
    /// for is kept.
    pub(super) fn connection_made(&mut self, status: u8, handle: u16, address: Address, transport: Transport, central: bool) {
        // (A Low Energy one that failed doesn't say whose it was.)
        let anyone = status != 0 && transport == Transport::LowEnergy;
        let expected = self.connecting.as_ref().is_some_and(|c| c.transport == transport && (c.address == address || anyone));
        let accepted = transport == Transport::Classic && self.accepting.is_some_and(|(a, _)| a == address);
        if accepted {
            self.accepting = None;
        }
        if status != 0 {
            if expected && !accepted {
                self.connect_failed(status);
            }
            return;
        }
        // (A handle in use again: the old connection is gone.)
        if self.links.iter().any(|l| l.handle == handle) {
            self.disconnected(handle, 0x08);
        }
        if !(expected || accepted) || !central || self.links.len() >= MOST_LINKS {
            let [low, high] = handle.to_le_bytes();
            return self.command(hci::DISCONNECT, &[low, high, 0x13]);
        }
        let random = match self.connecting.take_if(|_| expected) {
            Some(connecting) => connecting.random,
            None => false,
        };
        let mux = Mux::new(transport == Transport::LowEnergy, super::SERVICES, self.now);
        self.links.push(Link { handle, transport, address, random, mux, called: !accepted, guard: Guard::default(), hid: None, waiting: VecDeque::new(), in_flight: 0, ending: None });
        self.guard(handle);
        self.update_scan();
        let now = self.now;
        for (since, packet) in core::mem::take(&mut self.early) {
            if now - since <= EARLY_MS && Reader::new(&packet).u16().is_some_and(|head| head & 0x0FFF == handle) {
                self.data(&packet);
            }
        }
    }

    /// A connection ended.
    pub(super) fn disconnected(&mut self, handle: u16, reason: u8) {
        self.let_go(handle);
        let Some(at) = self.links.iter().position(|l| l.handle == handle) else { return };
        let link = self.links.remove(at);
        // What it hadn't sent of this connection's, it has room for again.
        self.pool(link.transport).give_back(link.in_flight);
        if link.ending.is_none() {
            self.log(format!("A connection ended: {} ({reason:#04x}).", hci::error_name(reason)));
            self.guard_ended(&link.guard, link.transport, hci::error_name(reason));
        }
        self.update_scan();
        self.send_data();
    }

    fn pool(&mut self, transport: Transport) -> &mut Pool {
        // (A controller may share the classic ones.)
        if transport == Transport::LowEnergy && self.le_pool.total != 0 { &mut self.le_pool } else { &mut self.classic_pool }
    }

    /// What's down on a device that's going is let go.
    pub(super) fn let_go(&mut self, handle: u16) {
        let down = self.link(handle).and_then(|l| l.hid.as_mut()).map(Hid::let_go);
        for changed in down.unwrap_or_default() {
            // (Even if it may not type any more: it was just forgotten.)
            if let Some(report) = changed.keys {
                self.output.push_back(Output::Keys { device: handle, report });
            }
            if let Some(movement) = changed.movement {
                self.output.push_back(Output::Moved(movement));
            }
        }
    }

    /// The controller sent some data packets.
    pub(super) fn sent(&mut self, counts: &[(u16, u16)]) {
        for &(handle, count) in counts {
            let Some(link) = self.links.iter_mut().find(|l| l.handle == handle) else { continue };
            let count = (count as usize).min(link.in_flight);
            link.in_flight -= count;
            let transport = link.transport;
            self.pool(transport).give_back(count);
        }
        self.send_data();
    }

    /// A data packet from the controller: a handle with flags, a length, a
    /// piece of an L2CAP packet.
    pub fn data(&mut self, packet: &[u8]) {
        if self.state != State::Ready {
            return;
        }
        let mut r = Reader::new(packet);
        let (Some(head), Some(length)) = (r.u16(), r.u16()) else { return };
        // (Bits 14 and 15 mark broadcasts, which nothing here uses.)
        if r.rest().len() != length as usize || head >> 14 != 0 {
            return;
        }
        if !self.links.iter().any(|l| l.handle == head & 0x0FFF) {
            let now = self.now;
            self.early.retain(|(since, _)| now - since <= EARLY_MS);
            if self.early.len() < MOST_EARLY {
                self.early.push((now, packet.to_vec()));
            }
            return;
        }
        let Some(link) = self.link(head & 0x0FFF) else { return };
        link.mux.received(head >> 12 & 3 != 1, r.rest());
        self.link_moved(head & 0x0FFF);
    }

    /// Deals with what happened on a connection, and sends what it has to.
    pub(super) fn link_moved(&mut self, handle: u16) {
        while let Some(happened) = self.link(handle).and_then(|link| link.mux.happened()) {
            self.happened(handle, happened);
        }
        self.link_out(handle);
    }

    /// Sends what a connection has to.
    pub(super) fn link_out(&mut self, handle: u16) {
        let Some(link) = self.links.iter_mut().find(|l| l.handle == handle && l.ending.is_none()) else { return };
        let low_energy = link.transport == Transport::LowEnergy;
        let size = if low_energy && self.le_pool.total != 0 { self.le_pool.size } else { self.classic_pool.size };
        while let Some((cid, payload)) = link.mux.outgoing() {
            link.waiting.extend(l2cap::pieces(handle, low_energy, cid, &payload, size));
        }
        if link.waiting.len() > MOST_WAITING {
            self.log("A device took no data for too long.".into());
            return self.end(handle);
        }
        self.send_data();
    }

    /// Gives the controller what it has room for, a packet from each
    /// connection in turn.
    fn send_data(&mut self) {
        let mut turn = 0;
        while self.links.iter().any(|l| !l.waiting.is_empty() && l.ending.is_none()) && turn < 1000 {
            let at = turn % self.links.len();
            turn += 1;
            let Some(link) = self.links.get(at).filter(|l| l.ending.is_none()) else { continue };
            let transport = link.transport;
            if self.pool(transport).free == 0 {
                // (The other kind may have room.)
                if self.classic_pool.free == 0 && self.le_pool.free == 0 {
                    return;
                }
                continue;
            }
            let Some(packet) = self.links[at].waiting.pop_front() else { continue };
            self.links[at].in_flight += 1;
            self.pool(transport).free -= 1;
            self.output.push_back(Output::Data(packet));
        }
    }

    fn happened(&mut self, handle: u16, happened: Happened) {
        match happened {
            Happened::Asked { cid, psm } => self.channel_asked(handle, cid, psm),
            Happened::Opened { cid, psm } => self.channel_opened(handle, cid, psm),
            Happened::Closed { cid, .. } => self.channel_closed(handle, cid),
            Happened::Timing { least, most, latency, timeout } => {
                let mut parameters = Vec::from(handle.to_le_bytes());
                for word in [least, most, latency, timeout, 0, 0] {
                    parameters.extend_from_slice(&word.to_le_bytes());
                }
                self.command(hci::LE_CONNECTION_UPDATE, &parameters);
            }
            Happened::Data { cid: l2cap::SECURITY, payload } => self.smp_received(handle, &payload),
            Happened::Data { cid, payload } => self.channel_data(handle, cid, &payload),
        }
    }
}

impl Pool {
    fn give_back(&mut self, count: usize) {
        self.free = (self.free + count).min(self.total);
    }
}
