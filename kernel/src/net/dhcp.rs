//! DHCP: asking the network for an address. We broadcast a DISCOVER; a
//! server OFFERs an address; we REQUEST it; the server ACKs, along with
//! the network's mask, its router (gateway) and its name server.

use alloc::vec::Vec;

use super::{BROADCAST, Config, Ip, Net};
use crate::interrupts;

pub const CLIENT_PORT: u16 = 68;
/// Where DHCP servers answer from.
pub const SERVER_PORT: u16 = 67;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Discovering,
    Requesting { offered: Ip, server: Ip },
    Bound,
}

pub struct Client {
    xid: u32,
    state: State,
    next_try: u64,
    tries: u32,
    pub lease_seconds: u32,
    /// When the address was given (in ticks), and by which server: halfway
    /// through the lease, we ask that server to renew it.
    bound_at: u64,
    server: Ip,
}

impl Client {
    /// Still getting an address (so offers are let in).
    pub fn active(&self) -> bool {
        self.state != State::Bound
    }

    pub fn new() -> Client {
        Client {
            xid: crate::random::secure_u64() as u32,
            state: State::Discovering,
            next_try: 0,
            tries: 0,
            lease_seconds: 0,
            bound_at: 0,
            server: [0; 4],
        }
    }
}

/// Sends (or resends) whatever the conversation is waiting on.
pub fn tick(net: &mut Net) {
    let now = interrupts::ticks();
    // Halfway through the lease, ask to keep the address.
    let lease = net.dhcp.lease_seconds as u64;
    if net.dhcp.state == State::Bound
        && lease > 0
        && lease != u32::MAX as u64
        && now >= net.dhcp.bound_at + lease / 2 * interrupts::TIMER_HZ
        && let Some(config) = net.config
    {
        net.dhcp.state = State::Requesting { offered: config.ip, server: net.dhcp.server };
        (net.dhcp.next_try, net.dhcp.tries) = (0, 0);
    }
    if net.dhcp.state == State::Bound || now < net.dhcp.next_try {
        return;
    }
    net.dhcp.tries += 1;
    // Quickly at first, then every ten seconds.
    let wait = if net.dhcp.tries < 5 { 2 } else { 10 };
    net.dhcp.next_try = now + wait * interrupts::TIMER_HZ;
    match net.dhcp.state {
        State::Discovering => send(net, DISCOVER, None),
        State::Requesting { offered, server } => send(net, REQUEST, Some((offered, server))),
        State::Bound => {}
    }
}

fn send(net: &mut Net, kind: u8, request: Option<(Ip, Ip)>) {
    let mut packet = Vec::with_capacity(300);
    packet.extend_from_slice(&[1, 1, 6, 0]);
    packet.extend_from_slice(&net.dhcp.xid.to_be_bytes());
    packet.extend_from_slice(&[0, 0, 0x80, 0]); // seconds; "answer by broadcast"
    packet.extend_from_slice(&[0; 16]); // client, your, server and relay addresses
    packet.extend_from_slice(&net.mac);
    packet.extend_from_slice(&[0; 10 + 64 + 128]);
    packet.extend_from_slice(&MAGIC);
    packet.extend_from_slice(&[53, 1, kind]);
    packet.extend_from_slice(&[61, 7, 1]);
    packet.extend_from_slice(&net.mac);
    packet.extend_from_slice(&[12, 7]);
    packet.extend_from_slice(b"genesis");
    if let Some((offered, server)) = request {
        packet.extend_from_slice(&[50, 4]);
        packet.extend_from_slice(&offered);
        packet.extend_from_slice(&[54, 4]);
        packet.extend_from_slice(&server);
    }
    packet.extend_from_slice(&[55, 4, 1, 3, 6, 51, 255]);
    net.send_udp(BROADCAST, CLIENT_PORT, SERVER_PORT, &packet);
}

/// A DHCP message for us.
pub fn handle(net: &mut Net, packet: &[u8]) {
    if packet.len() < 240 || packet[0] != 2 || packet[4..8] != net.dhcp.xid.to_be_bytes() || packet[236..240] != MAGIC {
        return;
    }
    let yours: Ip = packet[16..20].try_into().unwrap();
    let (mut kind, mut mask, mut gateway, mut dns, mut server, mut lease) = (0, [255, 255, 255, 0], [0; 4], [0; 4], [0; 4], 0);
    let mut at = 240;
    while at < packet.len() && packet[at] != 255 {
        let code = packet[at];
        if code == 0 {
            at += 1;
            continue;
        }
        let Some(&length) = packet.get(at + 1) else { break };
        let Some(value) = packet.get(at + 2..at + 2 + length as usize) else { break };
        let four = || -> Ip { value.get(..4).and_then(|v| v.try_into().ok()).unwrap_or([0; 4]) };
        match code {
            53 => kind = value.first().copied().unwrap_or(0),
            1 => mask = four(),
            3 => gateway = four(),
            6 => dns = four(),
            54 => server = four(),
            51 => lease = u32::from_be_bytes(four()),
            _ => {}
        }
        at += 2 + length as usize;
    }
    match (kind, net.dhcp.state) {
        (OFFER, State::Discovering) => {
            net.dhcp.state = State::Requesting { offered: yours, server };
            (net.dhcp.next_try, net.dhcp.tries) = (0, 0);
            tick(net);
        }
        // Only the server we asked, about the address it offered.
        (ACK, State::Requesting { offered, server: chosen }) if server == chosen && yours == offered => {
            net.config = Some(Config { ip: yours, mask, gateway, dns: if dns == [0; 4] { gateway } else { dns } });
            net.dhcp.state = State::Bound;
            net.dhcp.lease_seconds = lease;
            (net.dhcp.bound_at, net.dhcp.server) = (interrupts::ticks(), chosen);
        }
        // The server we asked says no: the address is gone; start again.
        (NAK, State::Requesting { server: chosen, .. }) if server == chosen => {
            net.config = None;
            net.dhcp.state = State::Discovering;
            net.dhcp.xid = crate::random::secure_u64() as u32;
            (net.dhcp.next_try, net.dhcp.tries) = (0, 0);
        }
        _ => {}
    }
}
