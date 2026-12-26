//! L2CAP (Core 5.4, volume 3, part A): channels over one connection.
//! Packets come in pieces the size of the controller's buffers and are put
//! back together; each starts with its length and its channel. Some
//! channels are fixed (signalling; on Low Energy, attributes and
//! security); on classic, others are opened by signalling, for a service
//! (its PSM), and both sides say what they take before they're used.
//!
//! [`Mux`] is one connection's side of it, with no I/O: pieces go in,
//! packets to send ([`Mux::outgoing`]) and what happened ([`Mux::happened`])
//! come out. It decides nothing about who may open what: a device asking
//! for a channel is only passed on ([`Happened::Asked`]).

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::bytes::Reader;

/// Fixed channels.
pub const SIGNALLING: u16 = 0x0001;
pub const ATTRIBUTES: u16 = 0x0004;
pub const LE_SIGNALLING: u16 = 0x0005;
pub const SECURITY: u16 = 0x0006;
/// The first channel number for opened ones.
const FIRST_DYNAMIC: u16 = 0x0040;

/// Services: service discovery, and HID's two channels.
pub const SDP: u16 = 0x0001;
pub const HID_CONTROL: u16 = 0x0011;
pub const HID_INTERRUPT: u16 = 0x0013;

/// The biggest payload Genesis takes on a channel (what it tells devices),
/// and the smallest a device must take on a classic one.
pub const OUR_MTU: u16 = 1024;
const LEAST_MTU: u16 = 48;
/// What a device takes if it doesn't say.
const DEFAULT_MTU: u16 = 672;
/// The most a device may send in one Low Energy packet (more than any
/// attribute value and its header).
const LE_MOST: usize = 600;

/// The most channels opened on one connection, and packets waiting to be
/// sent (a device asking faster than we answer gets no more answers).
const MOST_CHANNELS: usize = 8;
const MOST_WAITING: usize = 32;
/// How long a device has to answer a request, and to finish setting a
/// channel up.
const ANSWER_MS: u64 = 10_000;
/// How many times a channel's settings may go back and forth.
const MOST_ROUNDS: u8 = 6;

// Signalling commands.
const REJECT: u8 = 0x01;
const CONNECT: u8 = 0x02;
const CONNECTED: u8 = 0x03;
const CONFIGURE: u8 = 0x04;
const CONFIGURED: u8 = 0x05;
const DISCONNECT: u8 = 0x06;
const DISCONNECTED: u8 = 0x07;
const ECHO: u8 = 0x08;
const ECHOED: u8 = 0x09;
const INFORMATION: u8 = 0x0A;
const INFORMED: u8 = 0x0B;
const PARAMETERS: u8 = 0x12;
const PARAMETERS_ANSWER: u8 = 0x13;
const CREDIT_CONNECT: u8 = 0x14;
const CREDIT_CONNECTED: u8 = 0x15;

/// Why a channel a device asks for isn't opened.
const NO_SUCH_SERVICE: u16 = 2;
pub const SECURITY_BLOCK: u16 = 3;
const NO_ROOM: u16 = 4;
const BAD_CHANNEL: u16 = 6;
const CHANNEL_TAKEN: u16 = 7;

/// Splits an L2CAP packet for channel `cid` into the data packets a
/// controller takes, `most` bytes each at most: a connection handle with
/// flags (2 the first piece on classic, 0 on Low Energy; 1 the others), the
/// piece's length, the piece.
pub fn pieces(handle: u16, low_energy: bool, cid: u16, payload: &[u8], most: usize) -> Vec<Vec<u8>> {
    let mut whole = Vec::with_capacity(4 + payload.len());
    whole.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    whole.extend_from_slice(&cid.to_le_bytes());
    whole.extend_from_slice(payload);
    let first: u16 = if low_energy { 0b00 } else { 0b10 };
    whole
        .chunks(most.max(1))
        .enumerate()
        .map(|(i, piece)| {
            let flags = if i == 0 { first } else { 0b01 };
            let mut packet = Vec::with_capacity(4 + piece.len());
            packet.extend_from_slice(&(handle & 0x0FFF | flags << 12).to_le_bytes());
            packet.extend_from_slice(&(piece.len() as u16).to_le_bytes());
            packet.extend_from_slice(piece);
            packet
        })
        .collect()
}

/// Puts packets back together from their pieces.
#[derive(Default)]
struct Assembler {
    partial: Vec<u8>,
    /// How long the packet will be, header and all, once that's known.
    whole: usize,
    active: bool,
}

impl Assembler {
    /// Adds a piece; the channel and payload of the packet it finished, if
    /// it did. A packet longer than `most`, more bytes than it said, or a
    /// piece of nothing are dropped.
    fn add(&mut self, first: bool, piece: &[u8], most: usize) -> Option<(u16, Vec<u8>)> {
        if first {
            // (One that was never finished is given up.)
            self.partial.clear();
            self.whole = 0;
            self.active = true;
        }
        if !self.active {
            return None;
        }
        if self.partial.len() + piece.len() > 4 + most {
            self.active = false;
            self.partial = Vec::new();
            return None;
        }
        self.partial.extend_from_slice(piece);
        let mut r = Reader::new(&self.partial);
        let length = r.u16()? as usize;
        if self.whole == 0 {
            self.whole = 4 + length;
        }
        if self.partial.len() < self.whole {
            self.active = self.whole <= 4 + most;
            return None;
        }
        self.active = false;
        let cid = r.u16()?;
        (r.rest().len() == length).then(|| (cid, r.rest().to_vec()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// The device asked for it; whoever decides hasn't yet. (And whether
    /// it's been told to wait.)
    Asked { id: u8, waiting: bool },
    /// We asked for it.
    Asking { id: u8 },
    /// Both sides say what they take.
    Settling { ours: bool, theirs: bool, id: u8, rounds: u8 },
    Open,
    /// We asked to close it.
    Closing,
}

struct Channel {
    psm: u16,
    /// Its number on our side, and on theirs.
    local: u16,
    remote: u16,
    stage: Stage,
    since: u64,
    /// The most the device takes in a packet, and what we said we do.
    their_mtu: u16,
    our_mtu: u16,
}

/// What happened on a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Happened {
    /// The device asks to open channel `cid` for service `psm`: it's to be
    /// [`Mux::accept`]ed, [`Mux::refuse`]d or [`Mux::hold`].
    Asked { cid: u16, psm: u16 },
    Opened { cid: u16, psm: u16 },
    /// A channel closed, or the one asked for didn't open.
    Closed { cid: u16, psm: u16 },
    /// A packet on a fixed channel, or on an open one.
    Data { cid: u16, payload: Vec<u8> },
    /// A Low Energy device asks for other timing: intervals (in units of
    /// 1.25 ms), latency, timeout (in units of 10 ms). It's been checked,
    /// and told yes.
    Timing { least: u16, most: u16, latency: u16, timeout: u16 },
}

pub struct Mux {
    low_energy: bool,
    now: u64,
    assembler: Assembler,
    channels: Vec<Channel>,
    next_cid: u16,
    next_id: u8,
    /// The services devices may ask for channels to.
    services: &'static [u16],
    outgoing: VecDeque<(u16, Vec<u8>)>,
    happened: VecDeque<Happened>,
}

impl Mux {
    pub fn new(low_energy: bool, services: &'static [u16], now: u64) -> Mux {
        Mux {
            low_energy,
            now,
            assembler: Assembler::default(),
            channels: Vec::new(),
            next_cid: FIRST_DYNAMIC,
            next_id: 1,
            services,
            outgoing: VecDeque::new(),
            happened: VecDeque::new(),
        }
    }

    /// The next packet to send: its channel (on the device's side) and
    /// payload.
    pub fn outgoing(&mut self) -> Option<(u16, Vec<u8>)> {
        self.outgoing.pop_front()
    }

    pub fn happened(&mut self) -> Option<Happened> {
        self.happened.pop_front()
    }

    pub fn tick(&mut self, now: u64) {
        self.now = now;
        while let Some(at) = self.channels.iter().position(|c| !matches!(c.stage, Stage::Open | Stage::Asked { .. }) && now.saturating_sub(c.since) > ANSWER_MS) {
            self.gone(at);
        }
    }

    /// A piece of a packet from the device.
    pub fn received(&mut self, first: bool, piece: &[u8]) {
        let most = if self.low_energy { LE_MOST } else { OUR_MTU as usize };
        let Some((cid, payload)) = self.assembler.add(first, piece, most) else { return };
        match cid {
            SIGNALLING if !self.low_energy => {
                // Several commands may come in one packet.
                let mut r = Reader::new(&payload);
                while !r.is_empty() {
                    let (Some(code), Some(id), Some(length)) = (r.u8(), r.u8(), r.u16()) else { break };
                    let Some(data) = r.take(length as usize) else { break };
                    self.signal(code, id, data);
                }
            }
            LE_SIGNALLING if self.low_energy => {
                let mut r = Reader::new(&payload);
                if let (Some(code), Some(id), Some(length)) = (r.u8(), r.u8(), r.u16())
                    && r.rest().len() == length as usize
                {
                    self.le_signal(code, id, r.rest());
                }
            }
            ATTRIBUTES | SECURITY if self.low_energy => self.happened.push_back(Happened::Data { cid, payload }),
            cid if cid >= FIRST_DYNAMIC => {
                let open = self.channels.iter().any(|c| c.local == cid && c.stage == Stage::Open && payload.len() <= c.our_mtu as usize);
                if open {
                    self.happened.push_back(Happened::Data { cid, payload });
                }
            }
            _ => {}
        }
    }

    /// Sends `payload` on a fixed channel, or an open one of ours. Whether
    /// it could be.
    pub fn send(&mut self, cid: u16, payload: &[u8]) -> bool {
        let remote = if cid < FIRST_DYNAMIC {
            cid
        } else {
            match self.channels.iter().find(|c| c.local == cid && c.stage == Stage::Open) {
                Some(channel) if payload.len() <= channel.their_mtu as usize => channel.remote,
                _ => return false,
            }
        };
        self.outgoing.push_back((remote, payload.to_vec()));
        true
    }

    /// Asks the device for a channel to service `psm`; its number, if
    /// there's room for one.
    pub fn open(&mut self, psm: u16) -> Option<u16> {
        if self.low_energy || self.channels.len() >= MOST_CHANNELS {
            return None;
        }
        let (local, id) = (self.new_cid(), self.new_id());
        self.channels.push(Channel {
            psm,
            local,
            remote: 0,
            stage: Stage::Asking { id },
            since: self.now,
            their_mtu: DEFAULT_MTU,
            our_mtu: OUR_MTU,
        });
        self.command(CONNECT, id, &[psm, local]);
        Some(local)
    }

    /// Lets the device have the channel it asked for.
    pub fn accept(&mut self, cid: u16) {
        let now = self.now;
        let Some(channel) = self.channels.iter_mut().find(|c| c.local == cid) else { return };
        let Stage::Asked { id, .. } = channel.stage else { return };
        channel.since = now;
        let remote = channel.remote;
        self.command(CONNECTED, id, &[cid, remote, 0, 0]);
        self.settle(cid);
    }

    /// Tells the device to wait: it's being checked who it is.
    pub fn hold(&mut self, cid: u16) {
        let Some(channel) = self.channels.iter_mut().find(|c| c.local == cid) else { return };
        if let Stage::Asked { id, waiting: false } = channel.stage {
            channel.stage = Stage::Asked { id, waiting: true };
            let remote = channel.remote;
            // Pending (1), as it's being authenticated (1).
            self.command(CONNECTED, id, &[cid, remote, 1, 1]);
        }
    }

    pub fn refuse(&mut self, cid: u16, why: u16) {
        let Some(at) = self.channels.iter().position(|c| c.local == cid) else { return };
        if let Stage::Asked { id, .. } = self.channels[at].stage {
            let remote = self.channels[at].remote;
            self.channels.remove(at);
            self.command(CONNECTED, id, &[0, remote, why, 0]);
        }
    }

    /// Closes a channel.
    pub fn close(&mut self, cid: u16) {
        let (id, now) = (self.new_id(), self.now);
        let Some(channel) = self.channels.iter_mut().find(|c| c.local == cid) else { return };
        if matches!(channel.stage, Stage::Open | Stage::Settling { .. }) {
            channel.stage = Stage::Closing;
            channel.since = now;
            let remote = channel.remote;
            self.command(DISCONNECT, id, &[remote, cid]);
        }
    }

    /// The channels the device asked for that are waiting for an answer.
    pub fn asked(&self) -> Vec<(u16, u16)> {
        self.channels.iter().filter(|c| matches!(c.stage, Stage::Asked { .. })).map(|c| (c.local, c.psm)).collect()
    }

    fn new_cid(&mut self) -> u16 {
        loop {
            let cid = self.next_cid;
            self.next_cid = if cid == 0xFFFF { FIRST_DYNAMIC } else { cid + 1 };
            if !self.channels.iter().any(|c| c.local == cid) {
                return cid;
            }
        }
    }

    /// 1 to 255: 0 isn't one.
    fn new_id(&mut self) -> u8 {
        let id = self.next_id;
        self.next_id = if id == 0xFF { 1 } else { id + 1 };
        id
    }

    fn command_bytes(&mut self, code: u8, id: u8, data: &[u8]) {
        if self.outgoing.len() >= MOST_WAITING {
            return;
        }
        let mut packet = Vec::with_capacity(4 + data.len());
        packet.extend_from_slice(&[code, id]);
        packet.extend_from_slice(&(data.len() as u16).to_le_bytes());
        packet.extend_from_slice(data);
        self.outgoing.push_back((if self.low_energy { LE_SIGNALLING } else { SIGNALLING }, packet));
    }

    /// A signalling command whose data is 16-bit numbers.
    fn command(&mut self, code: u8, id: u8, words: &[u16]) {
        let data: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.command_bytes(code, id, &data);
    }

    /// Channel `at` is no more.
    fn gone(&mut self, at: usize) {
        let channel = self.channels.remove(at);
        self.happened.push_back(Happened::Closed { cid: channel.local, psm: channel.psm });
    }

    /// Says what we take on channel `cid` (its MTU; the rest is as usual).
    fn settle(&mut self, cid: u16) {
        let id = self.new_id();
        let Some(channel) = self.channels.iter_mut().find(|c| c.local == cid) else { return };
        channel.stage = match channel.stage {
            Stage::Settling { theirs, rounds, .. } => Stage::Settling { ours: false, theirs, id, rounds: rounds + 1 },
            _ => Stage::Settling { ours: false, theirs: false, id, rounds: 0 },
        };
        let (remote, [low, high]) = (channel.remote.to_le_bytes(), channel.our_mtu.to_le_bytes());
        self.command_bytes(CONFIGURE, id, &[remote[0], remote[1], 0, 0, 0x01, 2, low, high]);
    }

    /// Open, once both sides have settled.
    fn settled(&mut self, cid: u16) {
        let Some(channel) = self.channels.iter_mut().find(|c| c.local == cid) else { return };
        if matches!(channel.stage, Stage::Settling { ours: true, theirs: true, .. }) {
            channel.stage = Stage::Open;
            let psm = channel.psm;
            self.happened.push_back(Happened::Opened { cid, psm });
        }
    }

    /// A classic signalling command. (One whose data is too short is left
    /// unanswered: the device's own timers end what it was doing.)
    fn signal(&mut self, code: u8, id: u8, data: &[u8]) {
        let mut r = Reader::new(data);
        match code {
            REJECT => {
                // What we asked for with that number isn't known there.
                let refused = |c: &Channel| matches!(c.stage, Stage::Asking { id: asked } | Stage::Settling { id: asked, ours: false, .. } if asked == id);
                if let Some(at) = self.channels.iter().position(refused) {
                    self.gone(at);
                }
            }
            CONNECT => {
                let (Some(psm), Some(remote)) = (r.u16(), r.u16()) else { return };
                self.asked_for(id, psm, remote);
            }
            CONNECTED => {
                let (Some(remote), Some(local), Some(result)) = (r.u16(), r.u16(), r.u16()) else { return };
                let taken = self.channels.iter().any(|c| c.remote == remote);
                let now = self.now;
                let Some(at) = self.channels.iter().position(|c| c.local == local && c.stage == Stage::Asking { id }) else { return };
                match result {
                    0 if remote >= FIRST_DYNAMIC && !taken => {
                        self.channels[at].remote = remote;
                        self.channels[at].since = now;
                        self.settle(local);
                    }
                    // It'll say more later.
                    1 => {}
                    _ => self.gone(at),
                }
            }
            CONFIGURE => {
                let (Some(local), Some(flags)) = (r.u16(), r.u16()) else { return };
                self.told(id, local, flags & 1 != 0, r.rest());
            }
            CONFIGURED => {
                let (Some(local), Some(_flags), Some(result)) = (r.u16(), r.u16(), r.u16()) else { return };
                self.agreed(id, local, result, r.rest());
            }
            DISCONNECT => {
                let (Some(local), Some(remote)) = (r.u16(), r.u16()) else { return };
                match self.channels.iter().position(|c| c.local == local) {
                    Some(at) if self.channels[at].remote == remote => {
                        self.command(DISCONNECTED, id, &[local, remote]);
                        self.gone(at);
                    }
                    Some(_) => {}
                    None => self.no_such_channel(id, local, remote),
                }
            }
            DISCONNECTED => {
                let (Some(remote), Some(local)) = (r.u16(), r.u16()) else { return };
                if let Some(at) = self.channels.iter().position(|c| c.local == local && c.remote == remote && c.stage == Stage::Closing) {
                    self.gone(at);
                }
            }
            ECHO => self.command_bytes(ECHOED, id, data.get(..data.len().min(LEAST_MTU as usize - 4)).unwrap_or(&[])),
            INFORMATION => {
                let Some(kind) = r.u16() else { return };
                let [low, high] = kind.to_le_bytes();
                match kind {
                    // Extended features: fixed channels (bit 7).
                    2 => self.command_bytes(INFORMED, id, &[low, high, 0, 0, 0x80, 0, 0, 0]),
                    // The fixed channels: signalling (bit 1).
                    3 => self.command_bytes(INFORMED, id, &[low, high, 0, 0, 0x02, 0, 0, 0, 0, 0, 0, 0]),
                    // Not supported.
                    _ => self.command_bytes(INFORMED, id, &[low, high, 1, 0]),
                }
            }
            ECHOED | INFORMED | PARAMETERS_ANSWER | CREDIT_CONNECTED => {}
            // Not understood.
            _ => self.command(REJECT, id, &[0]),
        }
    }

    fn no_such_channel(&mut self, id: u8, local: u16, remote: u16) {
        self.command(REJECT, id, &[2, local, remote]);
    }

    /// The device asks for a channel to `psm`.
    fn asked_for(&mut self, id: u8, psm: u16, remote: u16) {
        let refusal = if !self.services.contains(&psm) {
            Some(NO_SUCH_SERVICE)
        } else if remote < FIRST_DYNAMIC {
            Some(BAD_CHANNEL)
        } else if self.channels.iter().any(|c| c.remote == remote) {
            Some(CHANNEL_TAKEN)
        } else if self.channels.len() >= MOST_CHANNELS || self.channels.iter().any(|c| c.psm == psm) {
            // (One of each is all HID uses.)
            Some(NO_ROOM)
        } else {
            None
        };
        if let Some(why) = refusal {
            return self.command(CONNECTED, id, &[0, remote, why, 0]);
        }
        let local = self.new_cid();
        self.channels.push(Channel {
            psm,
            local,
            remote,
            stage: Stage::Asked { id, waiting: false },
            since: self.now,
            their_mtu: DEFAULT_MTU,
            our_mtu: OUR_MTU,
        });
        self.happened.push_back(Happened::Asked { cid: local, psm });
    }

    /// The device says what it takes on a channel: options, each a type
    /// (with a bit for "ignore it if you don't know it"), a length, a value.
    fn told(&mut self, id: u8, local: u16, more: bool, options: &[u8]) {
        let Some(at) = self.channels.iter().position(|c| c.local == local) else { return self.no_such_channel(id, local, 0) };
        if !matches!(self.channels[at].stage, Stage::Settling { .. } | Stage::Open) {
            return self.no_such_channel(id, local, self.channels[at].remote);
        }
        let mut mtu = None;
        let mut unknown = Vec::new();
        let mut basic = true;
        let mut r = Reader::new(options);
        while let (Some(kind), Some(length)) = (r.u8(), r.u8()) {
            let Some(value) = r.take(length as usize) else { break };
            match kind & 0x7F {
                0x01 => mtu = Reader::new(value).u16(),
                // The retransmission mode: only the basic one (0).
                0x04 => basic = value.first() == Some(&0),
                // Flush timeout, quality of service, checksum: as it likes.
                0x02 | 0x03 | 0x05 => {}
                _ if kind & 0x80 != 0 => {}
                other => unknown.push(other),
            }
        }
        let small = mtu.is_some_and(|mtu| mtu < LEAST_MTU);
        // The answer: success (0), "not that" with what would do (1), or
        // "what's that?" with the types (3).
        let (result, answer): (u16, Vec<u8>) = if !unknown.is_empty() {
            (3, unknown)
        } else if small || !basic {
            let mut answer = Vec::new();
            if small {
                answer.extend_from_slice(&[0x01, 2, LEAST_MTU as u8, 0]);
            }
            if !basic {
                answer.extend_from_slice(&[0x04, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            }
            (1, answer)
        } else {
            (0, Vec::new())
        };
        let channel = &mut self.channels[at];
        if result == 0 {
            channel.their_mtu = mtu.unwrap_or(channel.their_mtu);
        }
        let mut data = Vec::with_capacity(6 + answer.len());
        data.extend_from_slice(&channel.remote.to_le_bytes());
        data.extend_from_slice(&(more as u16).to_le_bytes());
        data.extend_from_slice(&result.to_le_bytes());
        data.extend_from_slice(&answer);
        let mut tired = false;
        if let Stage::Settling { theirs, rounds, .. } = &mut channel.stage {
            *theirs = result == 0 && !more;
            if result != 0 || more {
                *rounds += 1;
            }
            tired = *rounds > MOST_ROUNDS;
        }
        self.command_bytes(CONFIGURED, id, &data);
        if tired {
            self.close(local);
        } else {
            self.settled(local);
        }
    }

    /// The device answers what we said we take.
    fn agreed(&mut self, asked: u8, local: u16, result: u16, options: &[u8]) {
        let Some(at) = self.channels.iter().position(|c| c.local == local) else { return };
        let Stage::Settling { ours, id, rounds, .. } = &mut self.channels[at].stage else { return };
        if *id != asked || *ours {
            return;
        }
        match result {
            0 => {
                *ours = true;
                self.settled(local);
            }
            // It wants a smaller one: what it says, if that's allowed.
            1 if *rounds < MOST_ROUNDS => {
                let mut r = Reader::new(options);
                let mut wanted = None;
                while let (Some(kind), Some(length)) = (r.u8(), r.u8()) {
                    let Some(value) = r.take(length as usize) else { break };
                    if kind & 0x7F == 0x01 {
                        wanted = Reader::new(value).u16();
                    }
                }
                self.channels[at].our_mtu = wanted.unwrap_or(DEFAULT_MTU).clamp(LEAST_MTU, OUR_MTU);
                self.settle(local);
            }
            // It'll say more later.
            4 => {}
            _ => self.close(local),
        }
    }

    /// A Low Energy signalling command.
    fn le_signal(&mut self, code: u8, id: u8, data: &[u8]) {
        let mut r = Reader::new(data);
        match code {
            PARAMETERS => {
                let (Some(least), Some(most), Some(latency), Some(timeout)) = (r.u16(), r.u16(), r.u16(), r.u16()) else { return };
                let good = timing_allowed(least, most, latency, timeout);
                self.command(PARAMETERS_ANSWER, id, &[!good as u16]);
                if good {
                    self.happened.push_back(Happened::Timing { least, most, latency, timeout });
                }
            }
            // A channel with credits: no service has one (2).
            CREDIT_CONNECT => self.command(CREDIT_CONNECTED, id, &[0, 0, 0, 0, NO_SUCH_SERVICE]),
            REJECT | DISCONNECTED | PARAMETERS_ANSWER | CREDIT_CONNECTED | 0x16 | 0x18 | 0x1A => {}
            DISCONNECT => {
                let (Some(local), Some(remote)) = (r.u16(), r.u16()) else { return };
                self.no_such_channel(id, local, remote);
            }
            _ => self.command(REJECT, id, &[0]),
        }
    }
}

/// Whether a Low Energy connection may have this timing (volume 4, part E,
/// 7.8.18): intervals of 7.5 ms to 4 s, a latency under 500, a timeout of
/// 100 ms to 32 s that's longer than two of the longest silences allowed.
pub fn timing_allowed(least: u16, most: u16, latency: u16, timeout: u16) -> bool {
    (6..=3200).contains(&least)
        && (least..=3200).contains(&most)
        && latency <= 499
        && (10..=3200).contains(&timeout)
        && timeout as u32 * 8 > (1 + latency as u32) * most as u32 * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICES: &[u16] = &[HID_CONTROL, HID_INTERRUPT];

    fn mux() -> Mux {
        Mux::new(false, SERVICES, 0)
    }

    /// A signalling packet to it, as one whole piece.
    fn give(mux: &mut Mux, signal: &[u8]) {
        let cid = if mux.low_energy { 5 } else { 1 };
        let mut packet = Vec::from((signal.len() as u16).to_le_bytes());
        packet.extend_from_slice(&[cid, 0]);
        packet.extend_from_slice(signal);
        mux.received(true, &packet);
    }

    fn answers(mux: &mut Mux) -> Vec<Vec<u8>> {
        core::iter::from_fn(|| mux.outgoing()).map(|(_, payload)| payload).collect()
    }

    fn happened(mux: &mut Mux) -> Vec<Happened> {
        core::iter::from_fn(|| mux.happened()).collect()
    }

    #[test]
    fn splitting_and_joining() {
        let payload: Vec<u8> = (0..100).collect();
        // Low Energy, 27 bytes at a time: 104 bytes in 4 pieces.
        let sent = pieces(0x0ABC, true, 4, &payload, 27);
        assert_eq!(sent.iter().map(|p| p.len() - 4).collect::<Vec<_>>(), [27, 27, 27, 23]);
        assert_eq!(&sent[0][..8], &[0xBC, 0x0A, 27, 0, 100, 0, 4, 0]);
        assert_eq!(&sent[1][..4], &[0xBC, 0x1A, 27, 0]);
        assert_eq!(&pieces(1, false, 1, &[], 1021)[0], &[0x01, 0x20, 4, 0, 0, 0, 1, 0]);
        let mut assembler = Assembler::default();
        for (i, piece) in sent.iter().enumerate() {
            let done = assembler.add(i == 0, &piece[4..], 600);
            assert_eq!(done.is_some(), i == 3);
            if let Some((cid, whole)) = done {
                assert_eq!((cid, &whole), (4, &payload));
            }
        }
    }

    #[test]
    fn broken_pieces() {
        let mut assembler = Assembler::default();
        // A middle without a start; a start without an end, then a whole one.
        assert_eq!(assembler.add(false, &[1, 0, 4, 0, 9], 600), None);
        assert_eq!(assembler.add(true, &[9, 0, 4, 0, 1], 600), None);
        assert_eq!(assembler.add(true, &[1, 0, 4, 0, 7], 600), Some((4, alloc::vec![7])));
        // Byte by byte, even the header.
        for (i, byte) in [2u8, 0, 4, 0, 5].iter().enumerate() {
            assert_eq!(assembler.add(i == 0, &[*byte], 600), None);
        }
        assert_eq!(assembler.add(false, &[6], 600), Some((4, alloc::vec![5, 6])));
        // More than it said; more than is taken, said or sent.
        assert_eq!(assembler.add(true, &[1, 0, 4, 0, 7, 8], 600), None);
        assert_eq!(assembler.add(true, &[0xFF, 0xFF, 4, 0], 600), None);
        assert!(!assembler.active);
        assert_eq!(assembler.add(true, &[0; 700], 600), None);
        assert_eq!(assembler.partial.capacity(), 0);
    }

    #[test]
    fn opens_a_channel() {
        let mut mux = mux();
        assert_eq!(mux.open(SDP), Some(0x40));
        // Connection Request: PSM 1, our channel 0x0040.
        assert_eq!(answers(&mut mux), [[0x02, 1, 4, 0, 1, 0, 0x40, 0]]);
        // Pending, then success: its channel 0x0051.
        give(&mut mux, &[0x03, 1, 8, 0, 0x51, 0, 0x40, 0, 1, 0, 2, 0]);
        assert!(answers(&mut mux).is_empty());
        give(&mut mux, &[0x03, 1, 8, 0, 0x51, 0, 0x40, 0, 0, 0, 0, 0]);
        // Configuration Request: MTU 1024.
        assert_eq!(answers(&mut mux), [[0x04, 2, 8, 0, 0x51, 0, 0, 0, 1, 2, 0, 4]]);
        // Its own (MTU 100, and a hint we don't know), and its answer.
        give(&mut mux, &[0x04, 7, 11, 0, 0x40, 0, 0, 0, 1, 2, 100, 0, 0xFF, 1, 5]);
        assert_eq!(answers(&mut mux), [[0x05, 7, 6, 0, 0x51, 0, 0, 0, 0, 0]]);
        assert!(happened(&mut mux).is_empty() && !mux.send(0x40, &[1]));
        give(&mut mux, &[0x05, 2, 6, 0, 0x40, 0, 0, 0, 0, 0]);
        assert_eq!(happened(&mut mux), [Happened::Opened { cid: 0x40, psm: SDP }]);
        // Data goes to its channel, no more than it takes at once.
        assert!(mux.send(0x40, &[1, 2, 3]) && !mux.send(0x40, &[0; 101]));
        assert_eq!(mux.outgoing(), Some((0x51, alloc::vec![1, 2, 3])));
        mux.received(true, &[2, 0, 0x40, 0, 8, 9]);
        assert_eq!(happened(&mut mux), [Happened::Data { cid: 0x40, payload: alloc::vec![8, 9] }]);
        // Closed by the device: with the wrong channel first (ignored).
        give(&mut mux, &[0x06, 9, 4, 0, 0x40, 0, 0x52, 0]);
        assert!(answers(&mut mux).is_empty());
        give(&mut mux, &[0x06, 9, 4, 0, 0x40, 0, 0x51, 0]);
        assert_eq!(answers(&mut mux), [[0x07, 9, 4, 0, 0x40, 0, 0x51, 0]]);
        assert_eq!(happened(&mut mux), [Happened::Closed { cid: 0x40, psm: SDP }]);
        mux.received(true, &[2, 0, 0x40, 0, 8, 9]);
        assert!(happened(&mut mux).is_empty());
    }

    #[test]
    fn a_device_asks() {
        let mut mux = mux();
        // For a service there isn't (2), from a channel that can't be (6).
        give(&mut mux, &[0x02, 1, 4, 0, 3, 0, 0x60, 0]);
        give(&mut mux, &[0x02, 2, 4, 0, 0x11, 0, 0x05, 0]);
        assert_eq!(answers(&mut mux), [[0x03, 1, 8, 0, 0, 0, 0x60, 0, 2, 0, 0, 0], [0x03, 2, 8, 0, 0, 0, 0x05, 0, 6, 0, 0, 0]]);
        // For HID control: told to wait, then let in.
        give(&mut mux, &[0x02, 3, 4, 0, 0x11, 0, 0x60, 0]);
        assert_eq!(happened(&mut mux), [Happened::Asked { cid: 0x40, psm: HID_CONTROL }]);
        mux.hold(0x40);
        mux.hold(0x40);
        assert_eq!(answers(&mut mux), [[0x03, 3, 8, 0, 0x40, 0, 0x60, 0, 1, 0, 1, 0]]);
        // The same channel again (7); the same service from another (4).
        give(&mut mux, &[0x02, 4, 4, 0, 0x13, 0, 0x60, 0]);
        give(&mut mux, &[0x02, 5, 4, 0, 0x11, 0, 0x61, 0]);
        let results: Vec<u8> = answers(&mut mux).iter().map(|a| a[8]).collect();
        assert_eq!(results, [7, 4]);
        mux.accept(0x40);
        let sent = answers(&mut mux);
        assert_eq!(sent[0], [0x03, 3, 8, 0, 0x40, 0, 0x60, 0, 0, 0, 0, 0]);
        assert_eq!(sent[1][0], 0x04);
        // Interrupt, refused for security.
        give(&mut mux, &[0x02, 6, 4, 0, 0x13, 0, 0x62, 0]);
        assert_eq!(mux.asked(), [(0x41, HID_INTERRUPT)]);
        mux.refuse(0x41, SECURITY_BLOCK);
        assert_eq!(answers(&mut mux), [[0x03, 6, 8, 0, 0, 0, 0x62, 0, 3, 0, 0, 0]]);
        assert!(mux.asked().is_empty());
    }

    #[test]
    fn settings_it_will_not_have() {
        let mut mux = mux();
        mux.open(SDP);
        give(&mut mux, &[0x03, 1, 8, 0, 0x51, 0, 0x40, 0, 0, 0, 0, 0]);
        answers(&mut mux);
        // An MTU of 20; enhanced retransmission mode (3); an option type
        // nobody knows: "not that", with what would do; and "what's 0x55?".
        give(&mut mux, &[0x04, 7, 8, 0, 0x40, 0, 0, 0, 1, 2, 20, 0]);
        give(&mut mux, &[0x04, 8, 15, 0, 0x40, 0, 0, 0, 4, 9, 3, 1, 1, 0, 0, 0, 0, 0, 4]);
        give(&mut mux, &[0x04, 9, 7, 0, 0x40, 0, 0, 0, 0x55, 1, 1]);
        let sent = answers(&mut mux);
        assert_eq!(sent[0], [0x05, 7, 10, 0, 0x51, 0, 0, 0, 1, 0, 1, 2, 48, 0]);
        assert_eq!(sent[1], [0x05, 8, 17, 0, 0x51, 0, 0, 0, 1, 0, 4, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sent[2], [0x05, 9, 7, 0, 0x51, 0, 0, 0, 3, 0, 0x55]);
        // For a channel there isn't: rejected.
        give(&mut mux, &[0x04, 9, 4, 0, 0x77, 0, 0, 0]);
        assert_eq!(answers(&mut mux), [[0x01, 9, 6, 0, 2, 0, 0x77, 0, 0, 0]]);
        // It wants our MTU smaller: asked again with 200.
        give(&mut mux, &[0x05, 2, 10, 0, 0x40, 0, 0, 0, 1, 0, 1, 2, 200, 0]);
        assert_eq!(answers(&mut mux), [[0x04, 3, 8, 0, 0x51, 0, 0, 0, 1, 2, 200, 0]]);
        // One that never agrees is closed.
        for i in 0..20 {
            give(&mut mux, &[0x04, 20 + i, 8, 0, 0x40, 0, 0, 0, 1, 2, 20, 0]);
        }
        assert!(answers(&mut mux).iter().any(|a| a[0] == 0x06));
        mux.tick(ANSWER_MS + 1);
        assert_eq!(happened(&mut mux), [Happened::Closed { cid: 0x40, psm: SDP }]);
    }

    #[test]
    fn small_talk() {
        let mut mux = mux();
        // An echo and two questions in one packet, then an unknown command.
        give(&mut mux, &[8, 1, 2, 0, 0xAA, 0xBB, 0x0A, 2, 2, 0, 2, 0, 0x0A, 3, 2, 0, 9, 0, 0x55, 4, 0, 0]);
        let sent = answers(&mut mux);
        assert_eq!(sent, [alloc::vec![9, 1, 2, 0, 0xAA, 0xBB], alloc::vec![0x0B, 2, 8, 0, 2, 0, 0, 0, 0x80, 0, 0, 0], alloc::vec![0x0B, 3, 4, 0, 9, 0, 1, 0], alloc::vec![1, 4, 2, 0, 0, 0]]);
        // No answer at all: given up after a while.
        mux.open(SDP);
        mux.tick(ANSWER_MS + 1);
        assert_eq!(happened(&mut mux), [Happened::Closed { cid: 0x40, psm: SDP }]);
        // A flood of questions gets a bounded number of answers.
        for i in 0..1000 {
            give(&mut mux, &[8, i as u8, 0, 0]);
        }
        assert!(answers(&mut mux).len() <= MOST_WAITING);
    }

    #[test]
    fn low_energy_signalling() {
        let mut mux = Mux::new(true, &[], 0);
        // 7.5 to 15 ms, latency 30, timeout 3 s: yes. A timeout shorter
        // than two silences: no.
        give(&mut mux, &[0x12, 1, 8, 0, 6, 0, 12, 0, 30, 0, 44, 1]);
        give(&mut mux, &[0x12, 2, 8, 0, 6, 0, 12, 0, 0xF3, 1, 100, 0]);
        assert_eq!(answers(&mut mux), [[0x13, 1, 2, 0, 0, 0], [0x13, 2, 2, 0, 1, 0]]);
        assert_eq!(happened(&mut mux), [Happened::Timing { least: 6, most: 12, latency: 30, timeout: 300 }]);
        // A credit-based channel: no such service.
        give(&mut mux, &[0x14, 3, 10, 0, 0x80, 0, 0x40, 0, 23, 0, 23, 0, 1, 0]);
        assert_eq!(answers(&mut mux), [[0x15, 3, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0]]);
        assert_eq!(mux.open(SDP), None);
        // Attributes and security pass through; classic signalling doesn't.
        mux.received(true, &[1, 0, 6, 0, 5]);
        mux.received(true, &[1, 0, 1, 0, 5]);
        assert_eq!(happened(&mut mux), [Happened::Data { cid: SECURITY, payload: alloc::vec![5] }]);
        assert!(!timing_allowed(5, 12, 0, 100) && !timing_allowed(12, 6, 0, 100) && !timing_allowed(6, 3201, 0, 3200) && !timing_allowed(6, 6, 0, 9));
    }
}
