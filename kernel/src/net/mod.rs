//! Networking: a small TCP/IP stack of our own, over the e1000 or Realtek
//! RTL8111/8168 driver, Wi-Fi (see `wifi`), or a phone sharing its
//! connection over USB (USB tethering: see `usb`); Wi-Fi or the phone takes
//! over while the cable is out.
//!
//! It speaks Ethernet, ARP (finding the card behind an address), IPv4,
//! ICMP (ping), UDP, DHCP (getting an address from the network), DNS
//! (names to addresses) and TCP (reliable connections, as a client). A
//! kernel thread polls the card every couple of milliseconds and handles
//! whatever came in; everything else talks to it through `NET`.
//!
//! The firewall: Genesis runs no servers, so it has no open ports. Only
//! what it asked for gets in: replies on connections it opened, answers
//! from the name server it asked, and the DHCP server's offers. Anything
//! else is dropped without a word (not even "closed"), so to a port scan
//! the computer isn't there; pings from other computers are ignored too,
//! unless the user lets them through. What's turned away is counted.
//!
//! A Linux program may wait for connections (a server, see linux/sockets.rs):
//! those from this computer itself (127.0.0.1, the "loopback") reach it,
//! but from other computers only if the user opens its port in the
//! firewall. Packets to this computer itself go round without reaching a
//! card.

pub mod dhcp;
pub mod dns;
pub mod stream;
pub mod tcp;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::bell::Bell;
use crate::e1000::{self, E1000};
use crate::rtl8168::{self, Rtl8168};
use crate::scheduler::ThreadId;
use crate::sync::Mutex;
use crate::{console, interrupts, pci, scheduler};

pub type Ip = [u8; 4];
pub type Mac = [u8; 6];

const BROADCAST_MAC: Mac = [0xFF; 6];
pub const BROADCAST: Ip = [255; 4];
const ETHERNET_IPV4: u16 = 0x0800;
const ETHERNET_ARP: u16 = 0x0806;
pub const ICMP: u8 = 1;
pub const TCP: u8 = 6;
pub const UDP: u8 = 17;
/// The most computers remembered from ARP, and how long (in seconds) before
/// asking again where one is.
const ARP_ENTRIES: usize = 64;
const ARP_SECONDS: u64 = 600;
/// The most frames handled in one go, before letting others at the network.
const FRAMES_PER_ROUND: usize = 64;
/// The most pings answered a second (when answering is on).
const PINGS_PER_SECOND: u32 = 10;

/// What DHCP gave us.
#[derive(Clone, Copy)]
pub struct Config {
    pub ip: Ip,
    pub mask: Ip,
    pub gateway: Ip,
    pub dns: Ip,
}

/// The most frames kept waiting either way on a link.
const LINK_QUEUE: usize = 256;

/// A network link run by a thread of its own: a phone sharing its
/// connection over USB (USB tethering), or Wi-Fi. That thread moves frames
/// (Ethernet ones) between the device and these queues; the network's
/// thread takes and gives them here.
pub struct Link {
    /// Rung when there's a frame to send, for the thread that runs it.
    bell: &'static Bell,
    pub mac: Mac,
    pub name: String,
    /// Wi-Fi (rather than a phone).
    pub wifi: bool,
    /// Still plugged in (or still joined).
    pub alive: AtomicBool,
    pub received: Mutex<VecDeque<Vec<u8>>>,
    pub to_send: Mutex<VecDeque<Vec<u8>>>,
}

impl Link {
    pub fn new(mac: Mac, name: String, wifi: bool) -> Link {
        let bell = if wifi { &crate::wifi::BELL } else { &crate::usb::BELL };
        Link { bell, mac, name, wifi, alive: AtomicBool::new(true), received: Mutex::new(VecDeque::new()), to_send: Mutex::new(VecDeque::new()) }
    }

    /// A frame for the network (dropped if it's fallen far behind).
    pub fn deliver(&self, frame: Vec<u8>) {
        let mut queue = self.received.lock();
        if queue.len() < LINK_QUEUE {
            queue.push_back(frame);
        }
        drop(queue);
        BELL.ring();
    }
}

/// The network card, whichever kind it is.
enum Card {
    Intel(E1000),
    Realtek(Rtl8168),
    Link(Arc<Link>),
}

impl Card {
    fn send(&mut self, frame: &[u8]) {
        match self {
            Card::Intel(card) => card.send(frame),
            Card::Realtek(card) => card.send(frame),
            Card::Link(link) => {
                let mut queue = link.to_send.lock();
                if link.alive.load(Relaxed) && queue.len() < LINK_QUEUE {
                    queue.push_back(frame.to_vec());
                }
                drop(queue);
                link.bell.ring();
            }
        }
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        match self {
            Card::Intel(card) => card.receive(),
            Card::Realtek(card) => card.receive(),
            Card::Link(link) => link.received.lock().pop_front(),
        }
    }

    fn mac(&self) -> Mac {
        match self {
            Card::Intel(card) => card.mac,
            Card::Realtek(card) => card.mac,
            Card::Link(link) => link.mac,
        }
    }

    fn link_up(&self) -> bool {
        match self {
            Card::Intel(card) => card.link_up(),
            Card::Realtek(card) => card.link_up(),
            Card::Link(link) => link.alive.load(Relaxed),
        }
    }

    /// Whether it's a link run by another thread (a phone, or Wi-Fi).
    fn is_link(&self) -> bool {
        matches!(self, Card::Link(_))
    }
}

/// A UDP port we're listening on, who it takes datagrams from, and what's
/// come in on it.
struct UdpSocket {
    port: u16,
    /// The computers and ports it has sent to: their answers get in.
    peers: Vec<(Ip, u16)>,
    /// A Linux program's port, bound to wait for anyone: anything from this
    /// computer gets in, and from others if the user opened the port.
    anyone: bool,
    received: VecDeque<(Ip, u16, Vec<u8>)>,
    /// Threads waiting for something to come in.
    waiting: Vec<ThreadId>,
}

/// Wakes the threads in `waiting` (they look again at what they wait for).
pub fn wake(waiting: &mut Vec<ThreadId>) {
    for thread in waiting.drain(..) {
        scheduler::wake(thread);
    }
}

/// Notes `thread` as waiting, once.
pub fn note(waiting: &mut Vec<ThreadId>, thread: ThreadId) {
    if !waiting.contains(&thread) {
        waiting.push(thread);
    }
}

/// The most datagrams kept on a port until they're read.
const UDP_QUEUE: usize = 64;
/// The most packets going round to this computer itself at once.
const LOOPBACK_QUEUE: usize = 1024;

/// What the firewall has turned away since Genesis started.
#[derive(Clone, Copy, Default)]
pub struct Blocked {
    /// Connection attempts, and stray TCP segments.
    pub tcp: u64,
    pub udp: u64,
    pub pings: u64,
    /// Fragments, and anything else not for us.
    pub other: u64,
}

pub struct Firewall {
    /// Answer pings from other computers (normally they're ignored).
    pub answer_pings: bool,
    pub blocked: Blocked,
    /// Ports the user opened for a Linux program's server (`firewall open`):
    /// other computers may reach those (TCP and UDP).
    pub open: Vec<u16>,
}

pub struct Net {
    nic: Card,
    /// A second way to the network, used while the first's link is down: a
    /// phone plugged in while the cable is in (or the other way round).
    spare: Option<Card>,
    pub mac: Mac,
    pub config: Option<Config>,
    /// Which card has which address, and when we learned it (in ticks).
    arp: Vec<(Ip, Mac, u64)>,
    /// Addresses we've asked ARP about: only answers about those count.
    asked: Vec<Ip>,
    /// The identifier on our pings (random), and who we last pinged.
    ping_id: u16,
    ping_target: Ip,
    /// Pings answered this second, and which second (in ticks / TIMER_HZ).
    pings_answered: (u64, u32),
    /// IP packets waiting for ARP to find where to send them.
    waiting: Vec<(Ip, Vec<u8>)>,
    /// Ping replies: sequence number and when each came back (in ticks).
    pongs: Vec<(u16, u64)>,
    udp: Vec<UdpSocket>,
    pub tcp: Vec<tcp::Connection>,
    /// Ports Linux programs wait for connections on.
    pub listeners: Vec<tcp::Listener>,
    /// IP packets sent to this computer itself, to be handled as if they'd
    /// come in.
    loopback: VecDeque<Vec<u8>>,
    pub dhcp: dhcp::Client,
    pub firewall: Firewall,
    ip_id: u16,
    pub received: u64,
    pub sent: u64,
    /// Bytes of those frames, in and out.
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

pub static NET: Mutex<Option<Net>> = Mutex::new(None);

/// Finds a network card, starts the network thread and asks the network
/// for an address. Returns what was found, for the boot log.
pub fn init(devices: &[pci::Device]) -> Option<String> {
    let nic = if let Some(device) = devices.iter().find(|d| e1000::supports(d)) {
        Card::Intel(E1000::init(device)?)
    } else {
        let device = devices.iter().find(|d| rtl8168::supports(d))?;
        match Rtl8168::init(device) {
            Ok(card) => Card::Realtek(card),
            Err(why) => {
                console::warn(format_args!("The Realtek network card couldn't be used: {why}"));
                return None;
            }
        }
    };
    let mac = nic.mac();
    let name = match &nic {
        Card::Intel(_) => String::from("Intel Ethernet (e1000)"),
        Card::Realtek(card) => card.name(),
        Card::Link(link) => link.name.clone(),
    };
    {
        let mut guard = NET.lock();
        if let Some(net) = guard.as_mut() {
            // A phone got here first (plugged in as Genesis started): the
            // card is the spare, used once its cable has a link.
            net.spare = Some(nic);
            return Some(format!("{name}, address {}; a phone's connection is in use until its cable has a link", mac_text(&mac)));
        }
        *guard = Some(Net::new(nic));
    }
    let thread = scheduler::spawn("network", run, 0)?;
    scheduler::detach(thread);
    Some(format!("{name}, address {}", mac_text(&mac)))
}

/// A phone sharing its connection was plugged in (USB tethering), or
/// Wi-Fi joined a network: it becomes the way to the network if there's no
/// other, or the cable is out; otherwise it waits as the spare, for when it
/// is. Says what happened, for the boot log.
pub fn attach_link(link: Arc<Link>) -> String {
    let name = link.name.clone();
    let mut start = false;
    let used = {
        let mut guard = NET.lock();
        match guard.as_mut() {
            None => {
                *guard = Some(Net::new(Card::Link(link)));
                start = true;
                true
            }
            Some(net) if !net.nic.link_up() => {
                let old = core::mem::replace(&mut net.nic, Card::Link(link));
                net.spare = (!old.is_link()).then_some(old);
                net.restart();
                true
            }
            Some(net) => {
                net.spare = Some(Card::Link(link));
                false
            }
        }
    };
    if start && let Some(thread) = scheduler::spawn("network", run, 0) {
        scheduler::detach(thread);
    }
    if used { format!("{name} connected: asking it for an address") } else { format!("{name} connected: used whenever the cable's out") }
}

impl Net {
    fn new(nic: Card) -> Net {
        Net {
            mac: nic.mac(),
            nic,
            spare: None,
            config: None,
            arp: Vec::new(),
            asked: Vec::new(),
            ping_id: crate::random::secure_u64() as u16,
            ping_target: [0; 4],
            pings_answered: (0, 0),
            waiting: Vec::new(),
            pongs: Vec::new(),
            udp: Vec::new(),
            tcp: Vec::new(),
            listeners: Vec::new(),
            loopback: VecDeque::new(),
            dhcp: dhcp::Client::new(),
            firewall: Firewall { answer_pings: false, blocked: Blocked::default(), open: Vec::new() },
            ip_id: 1,
            received: 0,
            sent: 0,
            received_bytes: 0,
            sent_bytes: 0,
        }
    }

    /// Starts over on a different card: a new address from DHCP, and
    /// nothing remembered about the old network.
    fn restart(&mut self) {
        self.mac = self.nic.mac();
        self.config = None;
        self.arp.clear();
        self.asked.clear();
        self.waiting.clear();
        self.dhcp = dhcp::Client::new();
    }

    /// Switches to the spare card when the one in use loses its link (the
    /// phone was unplugged, or the cable pulled with a phone plugged in),
    /// and back to a cable once it has a link (it's used before a phone).
    fn switch_if_down(&mut self) {
        if matches!(&self.spare, Some(Card::Link(link)) if !link.alive.load(Relaxed)) {
            self.spare = None;
        }
        let cable_back = self.nic.is_link() && self.spare.as_ref().is_some_and(|spare| !spare.is_link() && spare.link_up());
        if !cable_back && (self.nic.link_up() || !self.spare.as_ref().is_some_and(Card::link_up)) {
            return;
        }
        let spare = self.spare.take().unwrap();
        let old = core::mem::replace(&mut self.nic, spare);
        // A phone that's gone is let go; a card stays, for when its cable
        // comes back.
        if !old.is_link() || old.link_up() {
            self.spare = Some(old);
        }
        self.restart();
    }
}

pub fn mac_text(mac: &Mac) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5])
}

pub fn ip_text(ip: &Ip) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn parse_ip(text: &str) -> Option<Ip> {
    let mut ip = [0u8; 4];
    let mut parts = text.split('.');
    for byte in &mut ip {
        *byte = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(ip)
}

/// Runs `f` on the network, if there is one.
pub fn with<R>(f: impl FnOnce(&mut Net) -> R) -> Option<R> {
    NET.lock().as_mut().map(f)
}

/// The same, then handles whatever `f` sent to this computer itself at
/// once (rather than on the network thread's next round).
pub fn with_now<R>(f: impl FnOnce(&mut Net) -> R) -> Option<R> {
    with(|net| {
        let result = f(net);
        net.go_round();
        result
    })
}

/// Waits up to `ms` milliseconds for `done` to say yes (checking every few
/// milliseconds while the network thread does the work).
pub fn wait_for<R>(ms: u64, mut done: impl FnMut(&mut Net) -> Option<R>) -> Option<R> {
    let until = interrupts::ticks() + ms * interrupts::TIMER_HZ / 1000;
    loop {
        if let Some(result) = with(&mut done).flatten() {
            return Some(result);
        }
        if interrupts::ticks() >= until || scheduler::should_stop() {
            return None;
        }
        scheduler::sleep(3);
    }
}

/// The network thread.
fn run(_: usize) {
    let mut last = (0, interrupts::ticks());
    loop {
        BELL.answer();
        // A bounded number of frames each round, so a flood can't keep the
        // network (and everyone waiting on it) locked up.
        let more = with(|net| {
            let mut left = FRAMES_PER_ROUND;
            for _ in 0..FRAMES_PER_ROUND {
                let Some(frame) = net.nic.receive() else { break };
                left -= 1;
                net.received += 1;
                net.received_bytes += frame.len() as u64;
                net.handle(&frame);
            }
            net.go_round();
            net.timers();
            left == 0
        });
        let now = interrupts::ticks();
        let patience = with(|net| {
            let traffic = net.received + net.sent;
            if traffic != last.0 {
                last = (traffic, now);
            }
            let quiet = (now - last.1) * 1000 / interrupts::TIMER_HZ;
            net.patience(quiet)
        });
        match patience.unwrap_or(STILL_MS) {
            _ if more == Some(true) => scheduler::sleep(1),
            // (A card that's looked at: often, but no more than this.)
            ACTIVE_MS => scheduler::sleep(ACTIVE_MS),
            patience => drop(BELL.wait(patience)),
        }
    }
}

/// Rung for the network thread when a link has frames for it, and when
/// something's sent (its answer will come).
static BELL: Bell = Bell::new();

/// How often the network thread looks at a card that doesn't interrupt,
/// while there's traffic, in milliseconds; for how long after the last of
/// it; how often then; and how often when nothing can come but by a ring.
const ACTIVE_MS: u64 = 2;
const ACTIVE_FOR_MS: u64 = 200;
const QUIET_MS: u64 = 10;
const STILL_MS: u64 = 100;

/// The Internet checksum: the ones' complement of the ones' complement sum
/// of 16-bit words, starting from `sum` (for pseudo-headers).
pub fn checksum(data: &[u8], mut sum: u32) -> u16 {
    for pair in data.chunks(2) {
        sum += u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]) as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// The sum of the pseudo-header TCP and UDP checksums include.
pub fn pseudo_header(source: Ip, destination: Ip, protocol: u8, length: usize) -> u32 {
    let words = [
        u16::from_be_bytes([source[0], source[1]]),
        u16::from_be_bytes([source[2], source[3]]),
        u16::from_be_bytes([destination[0], destination[1]]),
        u16::from_be_bytes([destination[2], destination[3]]),
        protocol as u16,
        length as u16,
    ];
    words.iter().map(|&w| w as u32).sum()
}

fn be16(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

impl Net {
    /// Whether the cable is in (or the phone plugged in).
    pub fn link_up(&self) -> bool {
        self.nic.link_up()
    }

    /// The link's speed, if the card says.
    pub fn speed(&self) -> Option<&'static str> {
        match &self.nic {
            Card::Realtek(card) => card.speed(),
            _ => None,
        }
    }

    /// What the card is, and frames it couldn't take in, for the `net`
    /// command.
    pub fn card(&self) -> (String, u64) {
        match &self.nic {
            Card::Intel(_) => (String::from("Intel Ethernet (e1000)"), 0),
            Card::Realtek(card) => (card.name(), card.errors),
            Card::Link(link) => (link.name.clone(), 0),
        }
    }

    /// Whether the connection is through a phone (USB tethering).
    pub fn through_phone(&self) -> bool {
        matches!(&self.nic, Card::Link(link) if !link.wifi)
    }

    /// Whether the connection is over Wi-Fi.
    pub fn through_wifi(&self) -> bool {
        matches!(&self.nic, Card::Link(link) if link.wifi)
    }

    pub fn ip(&self) -> Ip {
        self.config.map_or([0; 4], |c| c.ip)
    }

    fn handle(&mut self, frame: &[u8]) {
        if frame.len() < 14 {
            return;
        }
        let payload = &frame[14..];
        match be16(frame, 12) {
            ETHERNET_ARP => self.handle_arp(payload),
            ETHERNET_IPV4 => self.handle_ipv4(payload, false),
            _ => {}
        }
    }

    /// Handles the packets sent to this computer itself (each may send
    /// more: an answer), a bounded number at a time.
    fn go_round(&mut self) {
        for _ in 0..LOOPBACK_QUEUE {
            let Some(packet) = self.loopback.pop_front() else { break };
            self.handle_ipv4(&packet, true);
        }
    }

    /// Whether `ip` is this computer itself.
    pub fn is_local(&self, ip: Ip) -> bool {
        ip[0] == 127 || (self.config.is_some() && ip == self.ip())
    }

    /// The address packets to `destination` come from: 127.0.0.1 to this
    /// computer itself by that address, else ours.
    pub fn source_for(&self, destination: Ip) -> Ip {
        if destination[0] == 127 { [127, 0, 0, 1] } else { self.ip() }
    }

    fn send_frame(&mut self, destination: Mac, kind: u16, payload: &[u8]) {
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.extend_from_slice(&destination);
        frame.extend_from_slice(&self.mac);
        frame.extend_from_slice(&kind.to_be_bytes());
        frame.extend_from_slice(payload);
        self.nic.send(&frame);
        if !self.nic.is_link() {
            BELL.ring();
        }
        self.sent += 1;
        self.sent_bytes += frame.len() as u64;
    }

    // ARP.

    fn handle_arp(&mut self, packet: &[u8]) {
        if packet.len() < 28 || be16(packet, 0) != 1 || be16(packet, 2) != ETHERNET_IPV4 {
            return;
        }
        let operation = be16(packet, 6);
        let sender_mac: Mac = packet[8..14].try_into().unwrap();
        let sender_ip: Ip = packet[14..18].try_into().unwrap();
        let target_ip: Ip = packet[24..28].try_into().unwrap();
        if sender_mac[0] & 1 != 0 || sender_ip == [0; 4] || sender_ip == BROADCAST {
            return; // nonsense: a group address, or no address
        }
        // Only answers to what we asked are believed (anyone can claim to be
        // the router otherwise, and see everything we send). Someone asking
        // for us is remembered too, but can't replace what we already know.
        match operation {
            2 if self.asked.contains(&sender_ip) => {
                self.asked.retain(|&ip| ip != sender_ip);
                self.learn(sender_ip, sender_mac, true);
            }
            1 if self.config.is_some() && target_ip == self.ip() => {
                self.learn(sender_ip, sender_mac, false);
                self.send_arp(2, sender_mac, sender_ip);
            }
            _ => {}
        }
    }

    /// Asks the network which card has `ip`.
    fn ask_arp(&mut self, ip: Ip) {
        if !self.asked.contains(&ip) {
            if self.asked.len() >= 32 {
                self.asked.remove(0);
            }
            self.asked.push(ip);
        }
        self.send_arp(1, BROADCAST_MAC, ip);
    }

    fn send_arp(&mut self, operation: u16, target_mac: Mac, target_ip: Ip) {
        let mut packet = Vec::with_capacity(28);
        packet.extend_from_slice(&[0, 1, 8, 0, 6, 4]);
        packet.extend_from_slice(&operation.to_be_bytes());
        packet.extend_from_slice(&self.mac);
        packet.extend_from_slice(&self.ip());
        packet.extend_from_slice(if operation == 1 { &[0; 6] } else { &target_mac });
        packet.extend_from_slice(&target_ip);
        let destination = if operation == 1 { BROADCAST_MAC } else { target_mac };
        self.send_frame(destination, ETHERNET_ARP, &packet);
    }

    /// Remembers which card has `ip` (replacing what we knew only if
    /// `replace`), and sends anything waiting for it.
    fn learn(&mut self, ip: Ip, mac: Mac, replace: bool) {
        let now = interrupts::ticks();
        match self.arp.iter_mut().find(|(known, ..)| *known == ip) {
            Some(entry) if replace => (entry.1, entry.2) = (mac, now),
            Some(_) => return,
            None => {
                if self.arp.len() >= ARP_ENTRIES {
                    self.arp.remove(0); // the longest known
                }
                self.arp.push((ip, mac, now));
            }
        }
        let (ready, still): (Vec<_>, Vec<_>) = core::mem::take(&mut self.waiting).into_iter().partition(|(hop, _)| *hop == ip);
        self.waiting = still;
        for (_, packet) in ready {
            self.send_frame(mac, ETHERNET_IPV4, &packet);
        }
    }

    // IPv4.

    /// An IP packet: from a card, or (`local`) sent by this computer to
    /// itself.
    fn handle_ipv4(&mut self, packet: &[u8], local: bool) {
        if packet.len() < 20 || packet[0] >> 4 != 4 {
            return;
        }
        let header = (packet[0] & 0xF) as usize * 4;
        let total = (be16(packet, 2) as usize).min(packet.len());
        if header < 20 || total < header {
            return;
        }
        let source: Ip = packet[12..16].try_into().unwrap();
        let destination: Ip = packet[16..20].try_into().unwrap();
        // For our address, or broadcast to everyone (on the whole network or
        // just ours). Until DHCP has given us an address, only its offers
        // (UDP, checked again below) are let in.
        let ours = match self.config {
            _ if local => true,
            None => packet[9] == UDP,
            Some(c) => {
                let subnet_broadcast: Ip = core::array::from_fn(|i| c.ip[i] | !c.mask[i]);
                destination == c.ip || destination == BROADCAST || destination == subnet_broadcast
            }
        };
        if !ours || be16(packet, 6) & 0x3FFF != 0 || checksum(&packet[..header], 0) != 0 {
            self.firewall.blocked.other += 1;
            return; // not for us, a fragment, or damaged
        }
        // Sent to our address rather than broadcast to everyone: the only
        // way to reach a connection or ask us anything.
        let to_us = local || self.config.is_some_and(|c| destination == c.ip);
        let body = &packet[header..total];
        match packet[9] {
            ICMP if to_us => self.handle_icmp(source, body),
            UDP => self.handle_udp(source, destination, to_us, local, body),
            TCP if to_us => tcp::handle(self, source, destination, local, body),
            TCP => self.firewall.blocked.tcp += 1,
            _ => self.firewall.blocked.other += 1,
        }
    }

    /// Sends an IP packet, finding the next hop's card with ARP first if
    /// need be.
    pub fn send_ip(&mut self, destination: Ip, protocol: u8, payload: &[u8]) {
        let mut packet = Vec::with_capacity(20 + payload.len());
        let total = (20 + payload.len()) as u16;
        self.ip_id = self.ip_id.wrapping_add(1);
        packet.extend_from_slice(&[0x45, 0]);
        packet.extend_from_slice(&total.to_be_bytes());
        packet.extend_from_slice(&self.ip_id.to_be_bytes());
        packet.extend_from_slice(&[0x40, 0, 64, protocol, 0, 0]); // don't fragment, TTL 64
        packet.extend_from_slice(&self.source_for(destination));
        packet.extend_from_slice(&destination);
        let sum = checksum(&packet, 0);
        packet[10..12].copy_from_slice(&sum.to_be_bytes());
        packet.extend_from_slice(payload);

        // To this computer itself: round again, as if it had come in.
        if self.is_local(destination) {
            if self.loopback.len() < LOOPBACK_QUEUE {
                self.loopback.push_back(packet);
            }
            return;
        }

        if destination == BROADCAST {
            return self.send_frame(BROADCAST_MAC, ETHERNET_IPV4, &packet);
        }
        let hop = match self.config {
            Some(c) if (0..4).any(|i| destination[i] & c.mask[i] != c.ip[i] & c.mask[i]) => c.gateway,
            _ => destination,
        };
        match self.arp.iter().find(|(ip, ..)| *ip == hop) {
            Some(&(_, mac, learned)) => {
                self.send_frame(mac, ETHERNET_IPV4, &packet);
                // Known a while: check it's still there (it's used meanwhile).
                if interrupts::ticks().saturating_sub(learned) > ARP_SECONDS * interrupts::TIMER_HZ && !self.asked.contains(&hop) {
                    self.ask_arp(hop);
                }
            }
            None => {
                if self.waiting.len() < 32 {
                    self.waiting.push((hop, packet));
                }
                self.ask_arp(hop);
            }
        }
    }

    // ICMP.

    fn handle_icmp(&mut self, source: Ip, message: &[u8]) {
        if message.len() < 8 || checksum(message, 0) != 0 {
            return;
        }
        match message[0] {
            // Someone pinged us: the firewall ignores it, unless allowed (and
            // then only a few a second, so it can't be used to flood).
            8 if !self.firewall.answer_pings || !self.ping_allowance() => self.firewall.blocked.pings += 1,
            8 => {
                let mut reply = message.to_vec();
                reply[0] = 0;
                reply[2..4].copy_from_slice(&[0, 0]);
                let sum = checksum(&reply, 0);
                reply[2..4].copy_from_slice(&sum.to_be_bytes());
                self.send_ip(source, ICMP, &reply);
            }
            // An answer to our ping, from who we pinged.
            0 if be16(message, 4) == self.ping_id && source == self.ping_target => {
                let sequence = be16(message, 6);
                self.pongs.push((sequence, interrupts::ticks()));
                if self.pongs.len() > 16 {
                    self.pongs.remove(0);
                }
            }
            _ => {}
        }
    }

    /// Whether another ping may be answered this second.
    fn ping_allowance(&mut self) -> bool {
        let second = interrupts::ticks() / interrupts::TIMER_HZ;
        if self.pings_answered.0 != second {
            self.pings_answered = (second, 0);
        }
        self.pings_answered.1 += 1;
        self.pings_answered.1 <= PINGS_PER_SECOND
    }

    pub fn send_ping(&mut self, destination: Ip, sequence: u16) {
        self.ping_target = destination;
        let mut message = Vec::with_capacity(40);
        message.extend_from_slice(&[8, 0, 0, 0]);
        message.extend_from_slice(&self.ping_id.to_be_bytes());
        message.extend_from_slice(&sequence.to_be_bytes());
        message.extend_from_slice(b"Genesis OS ping, 32 bytes long..");
        let sum = checksum(&message, 0);
        message[2..4].copy_from_slice(&sum.to_be_bytes());
        self.send_ip(destination, ICMP, &message);
    }

    pub fn take_pong(&mut self, sequence: u16) -> Option<u64> {
        let index = self.pongs.iter().position(|&(s, _)| s == sequence)?;
        Some(self.pongs.remove(index).1)
    }

    // UDP.

    fn handle_udp(&mut self, source: Ip, destination: Ip, to_us: bool, local: bool, datagram: &[u8]) {
        if datagram.len() < 8 {
            return;
        }
        let (source_port, port) = (be16(datagram, 0), be16(datagram, 2));
        let length = (be16(datagram, 4) as usize).clamp(8, datagram.len());
        // (A checksum of 0 means the sender didn't work one out.)
        if be16(datagram, 6) != 0 && checksum(&datagram[..length], pseudo_header(source, destination, UDP, length)) != 0 {
            self.firewall.blocked.other += 1;
            return;
        }
        let data = &datagram[8..length];
        // DHCP offers come from a DHCP server's port, 67.
        if port == dhcp::CLIENT_PORT && source_port == dhcp::SERVER_PORT && self.dhcp.active() {
            return dhcp::handle(self, data);
        }
        // Otherwise only answers from a computer and port a socket sent to,
        // or (to a port a Linux program waits on) from this computer, or
        // any if the user opened the port.
        let open = local || self.firewall.open.contains(&port);
        let found = self.udp.iter_mut().find(|s| s.port == port && to_us && (s.peers.contains(&(source, source_port)) || (s.anyone && open)));
        match found {
            Some(socket) if socket.received.len() < UDP_QUEUE => {
                socket.received.push_back((source, source_port, data.to_vec()));
                wake(&mut socket.waiting);
            }
            Some(_) => {}
            None => self.firewall.blocked.udp += 1,
        }
    }

    pub fn send_udp(&mut self, destination: Ip, source_port: u16, port: u16, data: &[u8]) {
        let length = 8 + data.len();
        let mut datagram = Vec::with_capacity(length);
        datagram.extend_from_slice(&source_port.to_be_bytes());
        datagram.extend_from_slice(&port.to_be_bytes());
        datagram.extend_from_slice(&(length as u16).to_be_bytes());
        datagram.extend_from_slice(&[0, 0]);
        datagram.extend_from_slice(data);
        let sum = checksum(&datagram, pseudo_header(self.source_for(destination), destination, UDP, length));
        datagram[6..8].copy_from_slice(&(if sum == 0 { 0xFFFF } else { sum }).to_be_bytes());
        self.send_ip(destination, UDP, &datagram);
    }

    /// Opens a UDP port of our own, picked at random from the free ones,
    /// for talking to `peer` (an address and port): nothing else gets in.
    pub fn open_udp(&mut self, peer: (Ip, u16)) -> u16 {
        let port = self.free_port();
        self.udp.push(UdpSocket { port, peers: alloc::vec![peer], anyone: false, received: VecDeque::new(), waiting: Vec::new() });
        port
    }

    /// Opens UDP port `port` (or, if none, one picked at random) for a
    /// Linux program: answers from whoever it sends to get in, and if it
    /// waits for `anyone` (it bound the port), anything from this computer
    /// (and from others, if the user opened the port). `None` if the port's
    /// in use.
    pub fn open_udp_port(&mut self, port: Option<u16>, anyone: bool) -> Option<u16> {
        let port = match port {
            Some(port) if self.udp.iter().any(|s| s.port == port) => return None,
            Some(port) => port,
            None => self.free_port(),
        };
        self.udp.push(UdpSocket { port, peers: Vec::new(), anyone, received: VecDeque::new(), waiting: Vec::new() });
        Some(port)
    }

    /// Sends a datagram from our port `port` to `destination`'s `to`,
    /// whose answers may then come in.
    pub fn send_udp_from(&mut self, port: u16, destination: Ip, to: u16, data: &[u8]) {
        if let Some(socket) = self.udp.iter_mut().find(|s| s.port == port)
            && !socket.peers.contains(&(destination, to))
        {
            if socket.peers.len() >= 64 {
                socket.peers.remove(0);
            }
            socket.peers.push((destination, to));
        }
        self.send_udp(destination, port, to, data);
    }

    /// Whether a datagram waits on port `port` (and its size).
    pub fn udp_waiting(&self, port: u16) -> Option<usize> {
        self.udp.iter().find(|s| s.port == port)?.received.front().map(|(_, _, data)| data.len())
    }

    /// Notes `thread` as waiting for a datagram on port `port`.
    pub fn watch_udp(&mut self, port: u16, thread: ThreadId) {
        if let Some(socket) = self.udp.iter_mut().find(|s| s.port == port) {
            note(&mut socket.waiting, thread);
        }
    }

    pub fn close_udp(&mut self, port: u16) {
        self.udp.retain(|s| s.port != port);
    }

    pub fn take_udp(&mut self, port: u16) -> Option<(Ip, u16, Vec<u8>)> {
        self.udp.iter_mut().find(|s| s.port == port)?.received.pop_front()
    }

    /// The next datagram on `port`, left there.
    pub fn peek_udp(&self, port: u16) -> Option<(Ip, u16, Vec<u8>)> {
        self.udp.iter().find(|s| s.port == port)?.received.front().cloned()
    }

    /// A port for a new connection, picked at random from 49152-65535 (so
    /// someone forging answers can't guess it) among those not in use.
    pub fn free_port(&mut self) -> u16 {
        loop {
            let port = 49152 + (crate::random::secure_u64() % 16384) as u16;
            if !self.udp.iter().any(|s| s.port == port) && !self.tcp.iter().any(|c| c.local_port() == port) && !self.listeners.iter().any(|l| l.port == port) {
                return port;
            }
        }
    }

    /// The ports open here, for the `firewall` command: each with what
    /// it's for and the one computer it takes packets from.
    pub fn open_ports(&self) -> Vec<String> {
        let mut ports = Vec::new();
        if self.dhcp.active() {
            ports.push(format!("UDP {}  DHCP: offers from a DHCP server's port {}", dhcp::CLIENT_PORT, dhcp::SERVER_PORT));
        }
        for socket in &self.udp {
            match (socket.anyone, socket.peers.as_slice()) {
                (true, _) if self.firewall.open.contains(&socket.port) => ports.push(format!("UDP {}  a Linux program's, open to other computers", socket.port)),
                (true, _) => ports.push(format!("UDP {}  a Linux program's, for this computer only", socket.port)),
                (false, [(ip, port)]) => ports.push(format!("UDP {}  answers from {}:{port} only", socket.port, ip_text(ip))),
                (false, peers) => ports.push(format!("UDP {}  answers from the {} it sent to only", socket.port, peers.len())),
            }
        }
        for listener in &self.listeners {
            let reach = if self.firewall.open.contains(&listener.port) { "open to other computers" } else { "for this computer only" };
            ports.push(format!("TCP {}  a Linux program waits for connections, {reach}", listener.port));
        }
        for connection in &self.tcp {
            ports.push(connection.describe());
        }
        ports
    }

    /// How long the network thread may leave it, in milliseconds, with no
    /// traffic for the last `quiet`.
    fn patience(&self, quiet: u64) -> u64 {
        match () {
            // (A link's thread rings.)
            _ if !self.nic.is_link() && quiet < ACTIVE_FOR_MS => ACTIVE_MS,
            _ if !self.nic.is_link() && self.link_up() => QUIET_MS,
            _ if tcp::awaiting(self) => QUIET_MS,
            _ => STILL_MS,
        }
    }

    fn timers(&mut self) {
        self.switch_if_down();
        dhcp::tick(self);
        tcp::tick(self);
    }
}

/// Pings `destination` once; returns the round trip in milliseconds.
pub fn ping(destination: Ip, sequence: u16) -> Option<u64> {
    let sent = interrupts::ticks();
    with(|net| net.send_ping(destination, sequence))?;
    let back = wait_for(2000, |net| net.take_pong(sequence))?;
    Some((back.saturating_sub(sent)) * 1000 / interrupts::TIMER_HZ)
}

/// The address for `host`: written as one, or looked up with DNS.
pub fn resolve(host: &str) -> Result<Ip, &'static str> {
    if let Some(ip) = parse_ip(host) {
        return Ok(ip);
    }
    dns::lookup(host)
}

/// Waits (up to `ms`) for DHCP to have given us an address.
pub fn wait_for_address(ms: u64) -> Option<Config> {
    wait_for(ms, |net| net.config)
}