//! Joining a network with the running card, staying in it, and leaving
//! (see `genesis_wifi::join` for the 802.11 side and
//! `genesis_wifi::station` for the firmware's): the card tuned to the
//! router's channel with the router as station 0, then authentication,
//! association and WPA2's handshake, then frames to and from the network
//! stack (through a `net::Link`).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The next sequence number for our QoS data (best effort): numbered here,
/// as Linux numbers it per TID, since the card leaves QoS data's numbers
/// to the driver.
static SEQUENCE: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);

fn next_sequence() -> u16 {
    SEQUENCE.fetch_add(1, core::sync::atomic::Ordering::Relaxed) & 0x0FFF
}
use core::sync::atomic::Ordering::Relaxed;

use genesis_wifi::ieee80211::{self, Address, Cipher, Network, PROTECTED, Security, Width};
use genesis_wifi::join::{Joiner, Phase, Step};
use genesis_wifi::regulatory;
use genesis_wifi::station::{self, ADD, LinkInfo, REMOVE};
use genesis_wifi::transport::{NOTIFICATION, decrypted};
use genesis_wifi::{scan, tx, wpa};

use super::{Driver, Running};
use crate::{interrupts, net, random, scheduler};

/// The router is station 0.
const STATION: u8 = 0;
/// How long to wait for each answer while authenticating and associating,
/// and for the handshake's messages; and for all of it.
const ANSWER_MS: u64 = 400;
const HANDSHAKE_MS: u64 = 3000;
const ALL_MS: u64 = 15_000;

/// Frames sent and heard while joining, for saying how it went.
#[derive(Default)]
struct Tally {
    sent: u32,
    heard: u32,
    from_router: u32,
}

/// In a network.
pub struct Joined {
    pub network: Network,
    /// The way to the network stack.
    pub link: Arc<net::Link>,
    protected: bool,
    /// The handshake, for group key updates.
    joiner: Joiner,
    /// Keys given to the card (pairwise, and group indexes), to take back.
    group_keys: Vec<u8>,
    /// Frames each way since joining, for the hardware report.
    pub traffic: Traffic,
}

/// Frames each way since joining, and what became of them: what the
/// hardware report says when no address comes.
#[derive(Default)]
pub struct Traffic {
    /// Frames heard from the router, and the first few: their frame
    /// control bytes (kind, then flags) and the card's status word.
    pub heard: u32,
    pub first: Vec<(u8, u8, u32)>,
    /// Protected ones the card couldn't decrypt or check, and the status
    /// words of the first few (which say why).
    pub undecrypted: u32,
    pub statuses: Vec<u32>,
    /// Ones that weren't for the network stack (management, null data and
    /// the like), and key updates.
    pub other: u32,
    pub keys: u32,
    /// Handed to the network stack, and how many of those were for this
    /// computer only (not for everyone, as networks' chatter is).
    pub delivered: u32,
    pub ours: u32,
    /// Frames from the network stack: given to the card, and refused (its
    /// queue full, say).
    pub sent: u32,
    pub refused: u32,
}

impl Traffic {
    fn deliver(&mut self, link: &net::Link, ethernet: Vec<u8>) {
        /// The first byte of an address for several computers has this bit.
        const FOR_SEVERAL: u8 = 1;
        self.delivered = self.delivered.saturating_add(1);
        if ethernet.first().is_some_and(|first| first & FOR_SEVERAL == 0) {
            self.ours = self.ours.saturating_add(1);
        }
        link.deliver(ethernet);
    }
}

impl Joined {
    /// One line on the traffic since joining, with the card's reports on
    /// what it sent (acknowledged by the router, and not).
    pub fn traffic_line(&self, acked: u32, unacked: u32) -> String {
        let t = &self.traffic;
        let statuses: Vec<String> = t.statuses.iter().map(|s| format!("{s:#x}")).collect();
        let statuses = if statuses.is_empty() { String::new() } else { format!(" (statuses {})", statuses.join(", ")) };
        let first: Vec<String> = t.first.iter().map(|(kind, flags, status)| format!("{kind:02x}/{flags:02x} {status:#x}")).collect();
        let first = if first.is_empty() { String::new() } else { format!(" First heard (kind/flags status): {}.", first.join(", ")) };
        format!(
            "   Traffic since joining: heard {} frames from the router: {} for the network stack, {} key updates, {} other, {} not decrypted{statuses}; sent {} (the card refused {}; {acked} acknowledged, {unacked} not).{first}",
            t.heard, t.delivered, t.keys, t.other, t.undecrypted, t.sent, t.refused
        )
    }
}

fn now_ms() -> u64 {
    interrupts::ticks() * 1000 / interrupts::TIMER_HZ
}

/// The link's settings for `network`.
fn link_info(network: &Network, active: bool) -> LinkInfo {
    let rates = [network.rates.as_slice(), network.extended_rates.as_slice()].concat();
    let mode = network.ht_operation.filter(|_| network.ht_in_use().is_some()).map(|o| o.protection);
    LinkInfo {
        active,
        phy: 0,
        short_preamble: network.capability & (1 << 5) != 0,
        short_slot: network.capability & (1 << 10) != 0,
        beacon_interval: network.beacon_interval.max(16),
        dtim_period: network.dtim_period,
        basic_rates: tx::basic_rates(&rates),
        protection: station::protection(mode, network.width > Width::Mhz20),
    }
}

/// How Genesis joins `network`, for the log: Wi-Fi 5 or 4 and how wide, or
/// the older rates.
fn kind_of(network: &Network) -> String {
    match (network.vht_in_use(), network.ht_in_use()) {
        (Some(_), _) => format!("Wi-Fi 5 (VHT, {} MHz)", network.width.mhz()),
        (None, Some(_)) => format!("Wi-Fi 4 (HT, {} MHz)", network.width.mhz()),
        _ => String::from("the older rates (no HT)"),
    }
}

/// Rate control's width once authorized.
fn tlc_width(network: &Network) -> u8 {
    match network.width {
        Width::Mhz20 => tx::TLC_20MHZ,
        Width::Mhz40 => tx::TLC_40MHZ,
        Width::Mhz80 => tx::TLC_80MHZ,
    }
}

/// The fixed rate for frames before joining (the lowest basic one).
fn join_rate(network: &Network) -> u32 {
    if network.channel > 14 { tx::RATE_6M } else { tx::RATE_1M }
}

impl Running {
    /// Joins `network` (with `password`, if it's protected), on a channel
    /// no wider than `widest` (and what it runs and the country's rules
    /// allow), saying how in `log`.
    pub fn join(&mut self, network: &Network, password: &str, widest: Width, log: &mut Vec<String>) -> Result<Joined, String> {
        let name = network.name();
        // The country's rules: its channel must be allowed. (A radar or
        // listen-only one is fine for a router heard there: it does the
        // radar detection, and its channel switches make us leave.)
        let channel = self.rules.as_ref().and_then(|rules| rules.channel(network.channel));
        if let Some(rules) = self.rules.as_ref()
            && !channel.is_some_and(|c| c.allowed())
        {
            let why = format!("channel {} isn't allowed by {} rules", network.channel, rules.country_name());
            log.push(format!("10. Couldn't join {name}: {why}."));
            return Err(why);
        }
        let width = match self.rules.as_ref() {
            Some(rules) => rules.widest(network.channel, network.router_width().min(widest)),
            None => Width::Mhz20,
        };
        let network = &Network { width, ..network.clone() };
        let radar = if channel.is_some_and(|c| c.radar()) { ", a radar channel" } else { "" };
        log.push(format!("10. Joining {name} (channel {}{radar}, {}, as {}):", network.channel, network.security.name(), kind_of(network)));
        let protected = network.security != Security::Open;
        // The PMK first: the password and the network's name.
        let pmk = protected.then(|| wpa::pmk(password.as_bytes(), &network.ssid));
        let own = self.own;
        let mut tally = Tally::default();
        self.driver.sent.clear();
        let result = join_network(&mut self.driver, &own, network, pmk, log, &mut tally);
        match result {
            Ok((joiner, group_keys)) => {
                let link = Arc::new(net::Link::new(own, format!("Wi-Fi ({name})"), true));
                log.push(format!("11. In {name}."));
                self.driver.acked = 0;
                self.driver.unacked = 0;
                Ok(Joined { network: network.clone(), link, protected, joiner, group_keys, traffic: Traffic::default() })
            }
            Err(why) => {
                log.push(format!("10. Couldn't join {name}: {why}."));
                // What the card said about each frame (0x01 and 0x02 are
                // acknowledged, 0x82/0x83 not, others dropped), and what came back.
                let statuses: Vec<String> = self.driver.sent.iter().map(|s| format!("{:#04x}", s.status)).collect();
                log.push(format!(
                    "   Frames sent: {}; the card's reports on them: {}; frames heard: {}, {} of them from the router.",
                    tally.sent,
                    if statuses.is_empty() { String::from("none") } else { statuses.join(", ") },
                    tally.heard,
                    tally.from_router
                ));
                undo(&mut self.driver, &own, &[0], protected, network.group_cipher);
                Err(why)
            }
        }
    }

    /// While in a network: frames between the card and the network stack,
    /// group key updates, and whether the router's still there. Returns why
    /// the connection's gone, if it has.
    pub fn service(&mut self, joined: &mut Joined) -> Option<String> {
        let driver = &mut self.driver;
        driver.pump();
        if driver.failed() {
            return Some(String::from("the card's firmware stopped"));
        }
        let router = joined.network.bssid;
        let frames: Vec<_> = driver.frames.drain(..).collect();
        for received in frames {
            let frame = &received.frame;
            if frame.len() < 24 || frame[10..16] != router {
                continue;
            }
            if let Some(reason) = ieee80211::goodbye_reason(frame) {
                return Some(format!("the router let us go (reason {reason})"));
            }
            // A channel switch (on a radar channel, the router heard radar):
            // stop sending at once, and find it again with a scan.
            if let Some(channel) = ieee80211::channel_switch(frame) {
                return Some(format!("the router is moving to channel {channel}"));
            }
            let traffic = &mut joined.traffic;
            traffic.heard = traffic.heard.saturating_add(1);
            if traffic.first.len() < 8 {
                traffic.first.push((frame[0], frame[1], received.status));
            }
            let protected = frame[1] & PROTECTED != 0;
            let header = if protected {
                match decrypted(received.status) {
                    Some(header) => header,
                    None => {
                        traffic.undecrypted = traffic.undecrypted.saturating_add(1);
                        if traffic.statuses.len() < 6 && !traffic.statuses.contains(&received.status) {
                            traffic.statuses.push(received.status);
                        }
                        continue;
                    }
                }
            } else {
                0
            };
            // Several packets in one frame (an A-MSDU).
            if let Some(packets) = ieee80211::amsdu(frame, header) {
                for ethernet in packets {
                    joined.traffic.deliver(&joined.link, ethernet);
                }
                continue;
            }
            let Some(ethernet) = ieee80211::ethernet(frame, header) else {
                traffic.other = traffic.other.saturating_add(1);
                continue;
            };
            if ieee80211::eapol(&ethernet).is_some() {
                traffic.keys = traffic.keys.saturating_add(1);
                // A new group key.
                for step in joined.joiner.frame(frame, header) {
                    match step {
                        Step::SendEapol(reply) => {
                            let qos = joined.network.ht_in_use().is_some();
                            if let Some(mut data) = if qos { ieee80211::qos_data(&reply, &router, next_sequence()) } else { ieee80211::data(&reply, &router) } {
                                data[1] |= PROTECTED;
                                let _ = driver.send(tx::DATA_TID, &data, None, true);
                            }
                        }
                        Step::Group(index, key) => {
                            let command = station::sec_key(ADD, index, true, joined.network.group_cipher, &key);
                            if driver.command(station::SEC_KEY, &command).is_ok() && !joined.group_keys.contains(&index) {
                                joined.group_keys.push(index);
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            joined.traffic.deliver(&joined.link, ethernet);
        }
        // Out: what the network stack sent.
        loop {
            let next = joined.link.to_send.lock().pop_front();
            let Some(ethernet) = next else { break };
            let made = if joined.network.ht_in_use().is_some() { ieee80211::qos_data(&ethernet, &router, next_sequence()) } else { ieee80211::data(&ethernet, &router) };
            let Some(mut data) = made else { continue };
            if joined.protected {
                data[1] |= PROTECTED;
            }
            // (The queue being full drops it, as a full cable card would.)
            match driver.send(tx::DATA_TID, &data, None, joined.protected) {
                Ok(()) => joined.traffic.sent = joined.traffic.sent.saturating_add(1),
                Err(_) => joined.traffic.refused = joined.traffic.refused.saturating_add(1),
            }
        }
        // The router's beacons stopping: it's gone (Linux's limits).
        let mut lost = None;
        for message in driver.waiting.drain(..) {
            if message.group <= 1 && message.command == station::MISSED_BEACONS && message.sequence & NOTIFICATION != 0 {
                if let Some((since_heard, in_a_row)) = station::missed_beacons(&message.data)
                    && in_a_row >= 19
                    && since_heard >= 6
                {
                    lost = Some(String::from("the router's beacons stopped"));
                }
            }
        }
        lost
    }

    /// Leaves the network (saying goodbye, if it's still there).
    pub fn leave(&mut self, joined: Joined, goodbye: bool, log: &mut Vec<String>) {
        joined.link.alive.store(false, Relaxed);
        let driver = &mut self.driver;
        if goodbye {
            let frame = ieee80211::deauthentication(&self.own, &joined.network.bssid);
            let _ = driver.send(tx::MANAGEMENT_TID, &frame, Some(join_rate(&joined.network)), joined.protected);
            scheduler::sleep(30);
        }
        let mut keys = alloc::vec![0];
        keys.extend(joined.group_keys.iter().copied());
        undo(driver, &self.own, &keys, joined.protected, joined.network.group_cipher);
        log.push(format!("   Left {}.", joined.network.name()));
        self.interrupts_again();
    }

    /// The traffic since joining `joined`, with the card's reports on what
    /// it sent.
    pub fn traffic_line(&self, joined: &Joined) -> String {
        joined.traffic_line(self.driver.acked, self.driver.unacked)
    }

    /// In a network: lets the card doze between beacons once idle for 100
    /// ms (`manage`), or keeps it awake, as iwlwifi's power management does.
    pub fn power_save(&mut self, manage: bool) -> Result<(), String> {
        self.driver.command(station::MAC_POWER, &station::mac_power(manage)).map(|_| ())
    }

    /// While not in a network: what the card sent, let go (so it never
    /// runs out of places to put it).
    pub fn idle(&mut self) {
        self.driver.pump();
        self.driver.frames.clear();
        self.driver.waiting.clear();
    }
}

/// The firmware tuned to `network`'s channel, the router a station, then
/// authentication, association and the handshake. Returns the handshake
/// (for group key updates) and the group keys given to the card.
fn join_network(driver: &mut Driver, own: &Address, network: &Network, pmk: Option<[u8; 32]>, log: &mut Vec<String>, tally: &mut Tally) -> Result<(Joiner, Vec<u8>), String> {
    let band = if network.channel > 14 { scan::BAND_5GHZ } else { scan::BAND_24GHZ };
    let rates = tx::legacy_rates(&[network.rates.as_slice(), network.extended_rates.as_slice()].concat());
    let rates = if rates == 0 { if band == scan::BAND_5GHZ { 0x0FF0 } else { 0x0FFF } } else { rates };
    // The channel's width, and where the router's own 20 MHz is in it (for
    // 40 MHz, its second channel is above if its HT operation says 1).
    let above = network.ht_operation.is_some_and(|o| o.secondary == 1);
    let centre = regulatory::centre(network.channel, network.width, above);
    let position = regulatory::control_position(network.channel, centre);
    let (ht, vht) = (network.ht_in_use(), network.vht_in_use());
    // 1. The channel, the link, the router as a station.
    let setup: [(&str, (u8, u8), u8, Vec<u8>); 7] = [
        ("tuning to its channel", station::PHY_CONTEXT, 0, station::phy_context(ADD, network.channel, band, regulatory::phy_width(network.width), position).to_vec()),
        ("listening on it", station::RLC_CONFIG, station::RLC_VERSION, station::rlc_config().to_vec()),
        ("pointing the link at it", scan::LINK_CONFIG, 0, station::link_modify(own, 0, &link_info(network, false)).to_vec()),
        ("making the link active", scan::LINK_CONFIG, 0, station::link_modify(own, station::LINK_ACTIVE | station::LINK_RATES, &link_info(network, true)).to_vec()),
        // (No dozing while joining: the handshake's frames come promptly.
        // Once in, it follows the battery: see `power_save` and
        // `Request::PowerSave`.)
        ("power", station::MAC_POWER, 0, station::mac_power(false).to_vec()),
        ("the router as a station", station::STA_CONFIG, 0, station::sta_config(&network.bssid, 0, true, ht, vht).to_vec()),
        ("rate control", tx::TLC_CONFIG, 0, tx::tlc_config(STATION, rates, 3, ht, vht, tx::TLC_20MHZ).to_vec()),
    ];
    for (what, id, version, payload) in setup {
        driver.command_v(id, version, &payload).map_err(|why| format!("{what}: {why}"))?;
    }
    driver.add_queue(STATION, tx::MANAGEMENT_TID, 128).map_err(|why| format!("a queue for management frames: {why}"))?;
    driver.add_queue(STATION, tx::DATA_TID, 256).map_err(|why| format!("a queue for data: {why}"))?;
    driver.command(station::SESSION_PROTECTION, &station::session_protection(ADD)).map_err(|why| format!("time on its channel: {why}"))?;
    log.push(String::from("   Tuned to its channel, the router a station, queues ready."));

    // 2. Authentication, association, the handshake.
    let mut snonce = [0u8; 32];
    random::secure(&mut snonce);
    let (mut joiner, mut steps) = Joiner::new(*own, network.clone(), pmk, snonce);
    driver.frames.clear();
    driver.collecting = true;
    let rate = join_rate(network);
    let started = now_ms();
    let mut deadline = started + ANSWER_MS;
    let mut group_keys = Vec::new();
    let mut joined = false;
    loop {
        for step in core::mem::take(&mut steps) {
            match step {
                Step::Send(frame) => {
                    driver.send(tx::MANAGEMENT_TID, &frame, Some(rate), false)?;
                    tally.sent += 1;
                    deadline = now_ms() + ANSWER_MS;
                }
                Step::SendEapol(ethernet) => {
                    let made = if network.ht_in_use().is_some() { ieee80211::qos_data(&ethernet, &network.bssid, next_sequence()) } else { ieee80211::data(&ethernet, &network.bssid) };
                    let frame = made.ok_or("an EAPOL frame that didn't fit")?;
                    driver.send(tx::DATA_TID, &frame, Some(rate), false)?;
                    tally.sent += 1;
                }
                Step::Associated(aid) => {
                    after_association(driver, own, network, aid)?;
                    log.push(format!("   Authenticated and associated (ID {aid}, {}).", kind_of(network)));
                    deadline = now_ms() + HANDSHAKE_MS;
                }
                // (Message 4 went out first, unencrypted: the keys apply
                // to what's sent after.)
                Step::Pairwise(key) => {
                    driver.command(station::SEC_KEY, &station::sec_key(ADD, 0, false, Cipher::Ccmp, &key)).map_err(|why| format!("the pairwise key: {why}"))?;
                }
                Step::Group(index, key) => {
                    let command = station::sec_key(ADD, index, true, network.group_cipher, &key);
                    driver.command(station::SEC_KEY, &command).map_err(|why| format!("the group key ({}): {why}", network.group_cipher.name()))?;
                    group_keys.push(index);
                }
                Step::Joined => joined = true,
                Step::Failed(why) => return Err(why),
            }
        }
        if joined {
            break;
        }
        driver.pump();
        if driver.failed() {
            return Err(format!("the firmware stopped ({})", driver.error_report()));
        }
        for received in driver.frames.drain(..).collect::<Vec<_>>() {
            tally.heard += 1;
            if received.frame.get(10..16) == Some(&network.bssid[..]) {
                tally.from_router += 1;
            }
            let protected = received.frame.get(1).is_some_and(|f| f & PROTECTED != 0);
            steps.extend(joiner.frame(&received.frame, if protected { 8 } else { 0 }));
        }
        let now = now_ms();
        if steps.is_empty() && now > deadline {
            steps = joiner.timeout();
            deadline = now + if joiner.phase == Phase::Handshake { HANDSHAKE_MS } else { ANSWER_MS };
        }
        if now > started + ALL_MS {
            return Err(String::from("it took too long"));
        }
        scheduler::sleep(1);
    }
    // 3. Authorized: data can flow.
    let authorized: [(&str, (u8, u8), Vec<u8>); 3] = [
        ("authorizing the MAC", scan::MAC_CONFIG, station::mac_modify(own, Some(aid_of(driver)), true).to_vec()),
        ("authorizing the station", station::STA_CONFIG, station::sta_config(&network.bssid, aid_of(driver), false, ht, vht).to_vec()),
        ("rate control", tx::TLC_CONFIG, tx::tlc_config(STATION, rates, 3, ht, vht, tlc_width(network)).to_vec()),
    ];
    for (what, id, payload) in authorized {
        driver.command(id, &payload).map_err(|why| format!("{what}: {why}"))?;
    }
    let _ = driver.command(station::SESSION_PROTECTION, &station::session_protection(REMOVE));
    let acknowledged = driver.sent.iter().filter(|s| s.acknowledged()).count();
    log.push(format!(
        "   Sent {} frames ({acknowledged} acknowledged), heard {} ({} from the router); the keys are in (pairwise CCMP, group {}).",
        tally.sent,
        tally.heard,
        tally.from_router,
        network.group_cipher.name()
    ));
    Ok((joiner, group_keys))
}

/// The association ID given to the MAC (kept in the driver once
/// associated).
fn aid_of(driver: &Driver) -> u16 {
    driver.aid
}

/// The firmware told the router took us in.
fn after_association(driver: &mut Driver, own: &Address, network: &Network, aid: u16) -> Result<(), String> {
    driver.aid = aid;
    let steps: [(&str, (u8, u8), Vec<u8>); 4] = [
        ("telling the link about the network", scan::LINK_CONFIG, station::link_modify(own, station::LINK_AFTER_ASSOC, &link_info(network, true)).to_vec()),
        ("the station's association", station::STA_CONFIG, station::sta_config(&network.bssid, aid, true, network.ht_in_use(), network.vht_in_use()).to_vec()),
        ("the MAC's association", scan::MAC_CONFIG, station::mac_modify(own, Some(aid), false).to_vec()),
        ("multicast", station::MCAST_FILTER, station::mcast_filter(&network.bssid).to_vec()),
    ];
    for (what, id, payload) in steps {
        driver.command(id, &payload).map_err(|why| format!("{what}: {why}"))?;
    }
    Ok(())
}

/// Takes back everything joining set up (as far as it got): keys (the
/// pairwise one CCMP, group ones with `group_cipher`), queues, the
/// station, the association, the link's channel, the PHY context.
fn undo(driver: &mut Driver, own: &Address, keys: &[u8], protected: bool, group_cipher: Cipher) {
    driver.collecting = false;
    driver.frames.clear();
    let _ = driver.command(station::SESSION_PROTECTION, &station::session_protection(REMOVE));
    if protected {
        for &index in keys {
            let cipher = if index == 0 { Cipher::Ccmp } else { group_cipher };
            let _ = driver.command(station::SEC_KEY, &station::sec_key(REMOVE, index, index != 0, cipher, &[]));
        }
    }
    if !driver.queues.is_empty() {
        driver.remove_queues(STATION);
    }
    let _ = driver.command(station::STA_REMOVE, &station::sta_remove());
    driver.aid = 0;
    let _ = driver.command(scan::MAC_CONFIG, &station::mac_modify(own, None, false));
    let idle = LinkInfo { active: false, phy: u32::MAX, short_preamble: false, short_slot: false, beacon_interval: 100, dtim_period: 1, basic_rates: (0x0F, 0x15), protection: 0 };
    let _ = driver.command(scan::LINK_CONFIG, &station::link_modify(own, station::LINK_ACTIVE, &idle));
    // The link removed and added afresh, as Linux does.
    let mut remove = scan::link_config(own);
    remove[..4].copy_from_slice(&REMOVE.to_le_bytes());
    let _ = driver.command(scan::LINK_CONFIG, &remove);
    let _ = driver.command(scan::LINK_CONFIG, &scan::link_config(own));
    let _ = driver.command(station::PHY_CONTEXT, &station::phy_context(REMOVE, 1, scan::BAND_24GHZ, 0, 0));
    driver.waiting.clear();
}
