//! 802.11 frames (IEEE 802.11-2020, chapter 9): reading what routers
//! announce (beacons and probe responses), building the frames that join a
//! network (authentication and association requests), and turning data
//! frames into Ethernet frames and back, which is what Genesis's network
//! stack speaks.

use alloc::string::String;
use alloc::vec::Vec;

pub type Address = [u8; 6];
pub const BROADCAST: Address = [0xFF; 6];

// Frame control's first byte: type and subtype.
pub const ASSOCIATION_REQUEST: u8 = 0x00;
pub const ASSOCIATION_RESPONSE: u8 = 0x10;
pub const PROBE_REQUEST: u8 = 0x40;
pub const PROBE_RESPONSE: u8 = 0x50;
pub const BEACON: u8 = 0x80;
pub const DISASSOCIATION: u8 = 0xA0;
pub const AUTHENTICATION: u8 = 0xB0;
pub const DEAUTHENTICATION: u8 = 0xC0;
pub const DATA: u8 = 0x08;
pub const QOS_DATA: u8 = 0x88;
// Its second byte: flags.
const TO_DS: u8 = 1 << 0;
const FROM_DS: u8 = 1 << 1;
pub const PROTECTED: u8 = 1 << 6;

/// What kind of frame it is: its frame control's first byte, without the
/// protocol bits.
pub fn kind(frame: &[u8]) -> Option<u8> {
    frame.first().map(|b| b & 0xFC)
}

fn address(frame: &[u8], at: usize) -> Address {
    frame[at..at + 6].try_into().unwrap()
}

/// The elements (ID, contents) in a frame body.
pub fn elements(mut body: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        if body.len() < 2 || body.len() < 2 + body[1] as usize {
            return None;
        }
        let (id, length) = (body[0], body[1] as usize);
        let element = (id, &body[2..2 + length]);
        body = &body[2 + length..];
        Some(element)
    })
}

// Element IDs.
const SSID: u8 = 0;
const RATES: u8 = 1;
const DS_PARAMETERS: u8 = 3;
const TIM: u8 = 5;
const HT_CAPABILITIES: u8 = 45;
const RSN: u8 = 48;
const EXTENDED_RATES: u8 = 50;
const HT_OPERATION: u8 = 61;
const VENDOR: u8 = 221;

/// How a network is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    /// WEP: broken, and not offered.
    Wep,
    /// WPA (the first one, with TKIP): not offered.
    Wpa,
    /// WPA2-Personal: a password, which Genesis does.
    Wpa2,
    /// WPA2 and WPA3 both (transition mode): Genesis joins with WPA2.
    Wpa2Wpa3,
    /// WPA3-Personal only (SAE): not yet.
    Wpa3,
    /// A company or university network (802.1X): not yet.
    Enterprise,
}

impl Security {
    pub fn name(self) -> &'static str {
        match self {
            Security::Open => "open",
            Security::Wep => "WEP",
            Security::Wpa => "WPA",
            Security::Wpa2 => "WPA2",
            Security::Wpa2Wpa3 => "WPA2/WPA3",
            Security::Wpa3 => "WPA3",
            Security::Enterprise => "802.1X",
        }
    }

    /// Whether Genesis can join it.
    pub fn joinable(self) -> bool {
        matches!(self, Security::Open | Security::Wpa2 | Security::Wpa2Wpa3)
    }
}

/// A cipher a network uses for its group (broadcast and multicast) frames.
/// WPA2 routers in "WPA/WPA2" mixed mode keep TKIP for those, though
/// their pairwise cipher is CCMP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cipher {
    Ccmp,
    Tkip,
}

impl Cipher {
    pub fn name(self) -> &'static str {
        match self {
            Cipher::Ccmp => "CCMP",
            Cipher::Tkip => "TKIP",
        }
    }
}

/// The group cipher in an RSN element (CCMP unless it says TKIP).
fn rsn_group_cipher(rsn: &[u8]) -> Cipher {
    match rsn.get(2..6) {
        Some([0x00, 0x0F, 0xAC, 2]) => Cipher::Tkip,
        _ => Cipher::Ccmp,
    }
}

/// A suite in an RSN element: IEEE 802.11's OUI (00-0F-AC) and a type.
fn suites(data: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let count = u16::from_le_bytes([*data.first()?, *data.get(1)?]) as usize;
    let list = data.get(2..2 + 4 * count)?;
    let types = list.chunks(4).map(|s| if s[..3] == [0x00, 0x0F, 0xAC] { s[3] } else { 0xFF }).collect();
    Some((types, &data[2 + 4 * count..]))
}

/// What an RSN element offers: pairwise ciphers and key management.
fn rsn_security(rsn: &[u8]) -> Security {
    // Version, the group cipher, the pairwise ciphers, the AKMs.
    let Some(after_group) = rsn.get(6..) else { return Security::Wpa2 };
    let Some((pairwise, rest)) = suites(after_group) else { return Security::Wpa2 };
    let Some((akms, _)) = suites(rest) else { return Security::Wpa2 };
    let ccmp = pairwise.contains(&4);
    let psk = akms.contains(&2);
    let sae = akms.contains(&8);
    match (psk && ccmp, sae) {
        (true, true) => Security::Wpa2Wpa3,
        (true, false) => Security::Wpa2,
        (false, true) => Security::Wpa3,
        _ if akms.iter().any(|&a| a == 1 || a == 5) => Security::Enterprise,
        _ if psk => Security::Wpa, // PSK with TKIP only
        _ => Security::Enterprise,
    }
}

/// A network a router announced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub bssid: Address,
    pub ssid: Vec<u8>,
    pub channel: u8,
    pub security: Security,
    /// Its supported and extended rates, as sent.
    pub rates: Vec<u8>,
    pub extended_rates: Vec<u8>,
    pub capability: u16,
    pub beacon_interval: u16,
    /// Beacons between DTIMs (from beacons; 1 if not heard).
    pub dtim_period: u8,
    /// The cipher for its group frames (from its RSN element).
    pub group_cipher: Cipher,
    /// Its HT (Wi-Fi 4) capabilities, if it has them.
    pub ht: Option<HtCapabilities>,
    /// Whether it does WMM (QoS), which HT needs.
    pub wmm: bool,
}

/// A router's HT capabilities element, as far as Genesis uses it: its
/// capability bits, A-MPDU parameters and the MCS it can receive with one
/// and two streams (bits for MCS 0-7 and 8-15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HtCapabilities {
    pub info: u16,
    pub ampdu: u8,
    pub rx_mcs: [u8; 2],
}

impl HtCapabilities {
    /// Whether it can take two streams at once: MCS 8-15, and its spatial
    /// multiplexing power save not "static" (one stream only).
    pub fn two_streams(&self) -> bool {
        self.rx_mcs[1] != 0 && (self.info >> 2) & 3 != 0
    }
}

impl Network {
    /// Its HT capabilities, if Genesis joins it as HT: it has them, and WMM
    /// (an HT station is a QoS one).
    pub fn ht_in_use(&self) -> Option<HtCapabilities> {
        self.ht.filter(|_| self.wmm)
    }

    /// Its name as text (hidden networks have none).
    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.ssid).into_owned()
    }
}

/// Reads a beacon or probe response.
pub fn network(frame: &[u8]) -> Option<Network> {
    if !matches!(kind(frame)?, BEACON | PROBE_RESPONSE) || frame.len() < 36 {
        return None;
    }
    // Header (24 bytes), then a timestamp, the beacon interval and the
    // capabilities, then elements.
    let beacon_interval = u16::from_le_bytes([frame[32], frame[33]]);
    let capability = u16::from_le_bytes([frame[34], frame[35]]);
    let mut network = Network {
        bssid: address(frame, 16),
        ssid: Vec::new(),
        channel: 0,
        security: if capability & (1 << 4) != 0 { Security::Wep } else { Security::Open },
        rates: Vec::new(),
        extended_rates: Vec::new(),
        capability,
        beacon_interval,
        dtim_period: 1,
        group_cipher: Cipher::Ccmp,
        ht: None,
        wmm: false,
    };
    for (id, data) in elements(&frame[36..]) {
        match id {
            SSID => network.ssid = data.iter().copied().take_while(|&b| b != 0).collect(),
            RATES => network.rates = data.to_vec(),
            EXTENDED_RATES => network.extended_rates = data.to_vec(),
            DS_PARAMETERS if !data.is_empty() => network.channel = data[0],
            TIM if data.len() >= 2 && data[1] > 0 => network.dtim_period = data[1],
            HT_OPERATION if !data.is_empty() && network.channel == 0 => network.channel = data[0],
            HT_CAPABILITIES if data.len() >= 26 => {
                network.ht = Some(HtCapabilities { info: u16::from_le_bytes([data[0], data[1]]), ampdu: data[2], rx_mcs: [data[3], data[4]] });
            }
            // WMM: a vendor element of Microsoft's (its information or
            // parameter element).
            VENDOR if data.len() >= 5 && data[..4] == [0x00, 0x50, 0xF2, 2] && data[4] <= 1 => network.wmm = true,
            RSN => {
                network.security = rsn_security(data);
                network.group_cipher = rsn_group_cipher(data);
            }
            // The first WPA: a vendor element of Microsoft's.
            VENDOR if data.len() >= 4 && data[..4] == [0x00, 0x50, 0xF2, 1] && network.security != Security::Wpa2 => {
                network.security = Security::Wpa;
            }
            _ => {}
        }
    }
    Some(network)
}

/// A management frame's header: to `to`, from `from`, in network `bssid`.
fn management(kind: u8, to: &Address, from: &Address, bssid: &Address) -> Vec<u8> {
    let mut frame = alloc::vec![kind, 0, 0, 0];
    frame.extend_from_slice(to);
    frame.extend_from_slice(from);
    frame.extend_from_slice(bssid);
    frame.extend_from_slice(&[0, 0]); // the card numbers frames
    frame
}

/// An authentication request (open system: WPA2 does its own after).
pub fn authentication(own: &Address, bssid: &Address) -> Vec<u8> {
    let mut frame = management(AUTHENTICATION, bssid, own, bssid);
    frame.extend_from_slice(&[0, 0, 1, 0, 0, 0]); // algorithm 0, sequence 1, status 0
    frame
}

/// The status in an authentication response (0 is success).
pub fn authentication_status(frame: &[u8]) -> Option<u16> {
    (kind(frame)? == AUTHENTICATION && frame.len() >= 30).then(|| u16::from_le_bytes([frame[28], frame[29]]))
}

/// An association request for `network`, with `rsn` (the RSN element, if
/// it's protected).
pub fn association_request(own: &Address, network: &Network, rsn: Option<&[u8]>) -> Vec<u8> {
    let mut frame = management(ASSOCIATION_REQUEST, &network.bssid, own, &network.bssid);
    // Capabilities: as the router's ESS and short preamble/slot bits; the
    // listen interval, in beacons.
    let capability = network.capability & ((1 << 0) | (1 << 5) | (1 << 10));
    frame.extend_from_slice(&capability.to_le_bytes());
    frame.extend_from_slice(&10u16.to_le_bytes());
    frame.extend_from_slice(&[SSID, network.ssid.len() as u8]);
    frame.extend_from_slice(&network.ssid);
    for (id, rates) in [(RATES, &network.rates), (EXTENDED_RATES, &network.extended_rates)] {
        if !rates.is_empty() {
            frame.extend_from_slice(&[id, rates.len() as u8]);
            frame.extend_from_slice(rates);
        }
    }
    if let Some(rsn) = rsn {
        frame.extend_from_slice(rsn);
    }
    // Wi-Fi 4 where the router does it: our HT capabilities, and WMM.
    if network.ht_in_use().is_some() {
        frame.extend_from_slice(&OWN_HT);
        frame.extend_from_slice(&WMM_INFORMATION);
    }
    frame
}

/// Genesis's HT capabilities element, as iwlwifi gives the AX211's at 20
/// MHz: LDPC, spatial multiplexing power save off, short guard interval at
/// 20 MHz, sending STBC and taking one STBC stream (capabilities 0x01AD);
/// A-MPDUs up to 64 KiB at least 8 µs apart; MCS 0 to 15 (two streams),
/// the same for sending.
pub const OWN_HT: [u8; 28] = [
    HT_CAPABILITIES, 26, 0xAD, 0x01, 0x1B, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

/// WMM's information element: version 1, no power save (U-APSD).
pub const WMM_INFORMATION: [u8; 9] = [VENDOR, 7, 0x00, 0x50, 0xF2, 2, 0, 1, 0];

/// The Ethernet frames in an A-MSDU (several packets in one QoS data frame,
/// which a router may send an HT station), or `None` if `frame` isn't one.
/// Each subframe: destination, source, length, then the packet (LLC/SNAP
/// and its body), padded to four bytes but the last.
pub fn amsdu(frame: &[u8], security_header: usize) -> Option<Vec<Vec<u8>>> {
    let kind = kind(frame)?;
    let flags = *frame.get(1)?;
    // QoS data, from the router (no fourth address), with the A-MSDU bit.
    if kind & 0x0C != DATA || kind & 0x80 == 0 || kind & 0x40 != 0 || flags & (TO_DS | FROM_DS) == TO_DS | FROM_DS {
        return None;
    }
    if frame.get(24)? & 0x80 == 0 {
        return None;
    }
    let mut at = 26 + if flags & PROTECTED != 0 { security_header } else { 0 };
    let mut packets = Vec::new();
    while at + 14 <= frame.len() {
        let length = u16::from_be_bytes([frame[at + 12], frame[at + 13]]) as usize;
        let body = frame.get(at + 14..at + 14 + length)?;
        if body.len() >= 8 && body[..6] == SNAP {
            let mut ethernet = Vec::with_capacity(14 + body.len() - 8);
            ethernet.extend_from_slice(&frame[at..at + 12]);
            ethernet.extend_from_slice(&body[6..]);
            packets.push(ethernet);
        }
        at = (at + 14 + length).next_multiple_of(4);
    }
    Some(packets)
}

/// An association response's status (0 is success) and association ID.
pub fn association_response(frame: &[u8]) -> Option<(u16, u16)> {
    (kind(frame)? == ASSOCIATION_RESPONSE && frame.len() >= 30)
        .then(|| (u16::from_le_bytes([frame[26], frame[27]]), u16::from_le_bytes([frame[28], frame[29]]) & 0x3FFF))
}

/// A deauthentication, saying goodbye (reason 3: leaving).
pub fn deauthentication(own: &Address, bssid: &Address) -> Vec<u8> {
    let mut frame = management(DEAUTHENTICATION, bssid, own, bssid);
    frame.extend_from_slice(&3u16.to_le_bytes());
    frame
}

/// The reason in a deauthentication or disassociation from the router.
pub fn goodbye_reason(frame: &[u8]) -> Option<u16> {
    (matches!(kind(frame)?, DEAUTHENTICATION | DISASSOCIATION) && frame.len() >= 26).then(|| u16::from_le_bytes([frame[24], frame[25]]))
}

/// LLC/SNAP: what goes before the EtherType in a data frame's body.
const SNAP: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];

/// An Ethernet frame (destination, source, EtherType, payload) from a data
/// frame from the router. `protected` frames must already be decrypted, with
/// their `security_header` bytes (8 for CCMP) still after the header.
pub fn ethernet(frame: &[u8], security_header: usize) -> Option<Vec<u8>> {
    let kind = kind(frame)?;
    if kind & 0x0C != DATA || frame.len() < 24 {
        return None;
    }
    let flags = frame[1];
    // QoS data has two more bytes of header; frames without data (null
    // ones) have no body.
    let qos = kind & 0x80 != 0;
    if kind & 0x40 != 0 {
        return None;
    }
    let (destination, source) = match flags & (TO_DS | FROM_DS) {
        FROM_DS => (address(frame, 4), address(frame, 16)),
        0 => (address(frame, 4), address(frame, 10)),
        _ => return None, // to the router, or between routers
    };
    let mut at = 24 + if qos { 2 } else { 0 };
    if flags & PROTECTED != 0 {
        at += security_header;
    }
    let body = frame.get(at..)?;
    if body.len() < 8 || body[..6] != SNAP {
        return None;
    }
    let mut ethernet = Vec::with_capacity(14 + body.len() - 8);
    ethernet.extend_from_slice(&destination);
    ethernet.extend_from_slice(&source);
    ethernet.extend_from_slice(&body[6..]);
    Some(ethernet)
}

/// A data frame to the router from an Ethernet frame Genesis's network
/// stack made (destination, source, EtherType, payload).
pub fn data(ethernet: &[u8], bssid: &Address) -> Option<Vec<u8>> {
    data_frame(ethernet, bssid, false)
}

/// The same, as QoS data (best effort, TID 0): what a station that agreed
/// WMM with the router sends, numbered `sequence` (0-4095). QoS data is
/// numbered by the sender's driver, per TID, not the card (as Linux's
/// mac80211 does): frames all numbered alike are taken for repeats once
/// one is sent again, and dropped.
pub fn qos_data(ethernet: &[u8], bssid: &Address, sequence: u16) -> Option<Vec<u8>> {
    let mut frame = data_frame(ethernet, bssid, true)?;
    frame[22..24].copy_from_slice(&((sequence & 0x0FFF) << 4).to_le_bytes());
    Some(frame)
}

fn data_frame(ethernet: &[u8], bssid: &Address, qos: bool) -> Option<Vec<u8>> {
    if ethernet.len() < 14 {
        return None;
    }
    let mut frame = alloc::vec![if qos { QOS_DATA } else { DATA }, TO_DS, 0, 0];
    frame.extend_from_slice(bssid);
    frame.extend_from_slice(&ethernet[6..12]);
    frame.extend_from_slice(&ethernet[..6]);
    frame.extend_from_slice(&[0, 0]);
    if qos {
        frame.extend_from_slice(&[0, 0]);
    }
    frame.extend_from_slice(&SNAP);
    frame.extend_from_slice(&ethernet[12..]);
    Some(frame)
}

/// The EAPOL frame in a data frame (EtherType 0x888E), if it is one.
pub fn eapol(ethernet: &[u8]) -> Option<&[u8]> {
    (ethernet.len() > 14 && ethernet[12..14] == [0x88, 0x8E]).then(|| &ethernet[14..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTER: Address = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
    const US: Address = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    fn beacon(ssid: &[u8], channel: u8, rsn: Option<&[u8]>) -> Vec<u8> {
        let mut frame = management(BEACON, &BROADCAST, &ROUTER, &ROUTER);
        frame.extend_from_slice(&[0; 8]); // timestamp
        frame.extend_from_slice(&100u16.to_le_bytes());
        frame.extend_from_slice(&(0x0001u16 | if rsn.is_some() { 0x10 } else { 0 }).to_le_bytes());
        frame.extend_from_slice(&[SSID, ssid.len() as u8]);
        frame.extend_from_slice(ssid);
        frame.extend_from_slice(&[RATES, 4, 0x82, 0x84, 0x8B, 0x96]);
        frame.extend_from_slice(&[DS_PARAMETERS, 1, channel]);
        if let Some(rsn) = rsn {
            frame.extend_from_slice(rsn);
        }
        frame.extend_from_slice(&[EXTENDED_RATES, 2, 0x24, 0x30]);
        frame
    }

    #[test]
    fn wifi_4() {
        // A router with HT (MCS 0-15, short GI at 20 MHz, SM power save
        // off) and WMM.
        let mut frame = beacon(b"Home", 11, Some(&crate::wpa::rsn_element(Cipher::Ccmp)));
        let mut ht = alloc::vec![HT_CAPABILITIES, 26, 0x2C, 0x01, 0x17, 0xFF, 0xFF];
        ht.resize(28, 0);
        frame.extend_from_slice(&ht);
        frame.extend_from_slice(&[VENDOR, 24, 0x00, 0x50, 0xF2, 2, 1, 1]);
        frame.extend_from_slice(&[0; 18]);
        let found = network(&frame).unwrap();
        let ht = found.ht_in_use().unwrap();
        assert_eq!((ht.info, ht.ampdu, ht.rx_mcs), (0x012C, 0x17, [0xFF, 0xFF]));
        assert!(ht.two_streams());
        let request = association_request(&US, &found, Some(&crate::wpa::rsn_element(Cipher::Ccmp)));
        assert!(request.ends_with(&[OWN_HT.as_slice(), WMM_INFORMATION.as_slice()].concat()));
        // Without WMM it's joined as before.
        let plain = Network { wmm: false, ..found.clone() };
        assert_eq!(plain.ht_in_use(), None);
        assert!(!association_request(&US, &plain, None).windows(2).any(|w| w == [HT_CAPABILITIES, 26]));
        // A router that's SM power save "static" takes one stream.
        assert!(!HtCapabilities { info: 0x0100, ampdu: 0, rx_mcs: [0xFF, 0xFF] }.two_streams());
    }

    #[test]
    fn amsdus() {
        // QoS data from the router, A-MSDU bit set, two packets.
        let mut frame = alloc::vec![QOS_DATA, FROM_DS, 0, 0];
        frame.extend_from_slice(&US);
        frame.extend_from_slice(&ROUTER);
        frame.extend_from_slice(&[9; 6]);
        frame.extend_from_slice(&[0, 0, 0x80, 0]);
        let packet = |source: u8, payload: &[u8]| {
            let mut sub = alloc::vec::Vec::new();
            sub.extend_from_slice(&US);
            sub.extend_from_slice(&[source; 6]);
            sub.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
            sub.extend_from_slice(&SNAP);
            sub.extend_from_slice(&[0x08, 0x00]);
            sub.extend_from_slice(payload);
            sub
        };
        let first = packet(1, &[1, 2, 3]);
        frame.extend_from_slice(&first);
        frame.resize(frame.len().next_multiple_of(4), 0);
        frame.extend_from_slice(&packet(2, &[4, 5]));
        let packets = amsdu(&frame, 0).unwrap();
        assert_eq!(packets.len(), 2);
        assert_eq!(&packets[0][..12], &[US.as_slice(), &[1; 6]].concat()[..]);
        assert_eq!(&packets[0][12..], &[0x08, 0x00, 1, 2, 3]);
        assert_eq!(&packets[1][12..], &[0x08, 0x00, 4, 5]);
        // Plain QoS data isn't one.
        frame[24] = 0;
        assert_eq!(amsdu(&frame, 0), None);
        // QoS data out: the same, with a QoS control field (TID 0).
        let ethernet = [US.as_slice(), &[1; 6], &[0x08, 0x00, 7]].concat();
        let qos = qos_data(&ethernet, &ROUTER, 0x123).unwrap();
        let plain = data(&ethernet, &ROUTER).unwrap();
        assert_eq!((qos[0], qos.len(), &qos[24..26]), (QOS_DATA, plain.len() + 2, &[0u8, 0][..]));
        assert_eq!(&qos[26..], &plain[24..]);
        // Numbered: sequence 0x123 in the top 12 bits of sequence control.
        assert_eq!(u16::from_le_bytes([qos[22], qos[23]]), 0x1230);
        assert_eq!(u16::from_le_bytes([qos_data(&ethernet, &ROUTER, 4096).unwrap()[22], 0]), 0);
    }

    #[test]
    fn reads_beacons() {
        let rsn = crate::wpa::rsn_element(Cipher::Ccmp);
        let found = network(&beacon(b"Home", 6, Some(&rsn))).unwrap();
        assert_eq!(found.name(), "Home");
        assert_eq!((found.bssid, found.channel, found.security), (ROUTER, 6, Security::Wpa2));
        assert_eq!((found.rates.len(), found.extended_rates.len(), found.beacon_interval), (4, 2, 100));
        // Open, WEP (the privacy bit and no RSN), and WPA3 transition mode.
        assert_eq!(network(&beacon(b"Cafe", 11, None)).unwrap().security, Security::Open);
        let mut wep = beacon(b"Old", 1, None);
        wep[34] |= 0x10;
        assert_eq!(network(&wep).unwrap().security, Security::Wep);
        let mut both = rsn.clone();
        both[1] += 4;
        both[14] = 2; // two AKMs
        both.splice(20..20, [0x00, 0x0F, 0xAC, 8]);
        assert_eq!(network(&beacon(b"New", 36, Some(&both))).unwrap().security, Security::Wpa2Wpa3);
        // Not a beacon; cut short.
        assert_eq!(network(&authentication(&US, &ROUTER)), None);
        assert_eq!(network(&beacon(b"Home", 6, None)[..30]), None);
    }

    #[test]
    fn builds_joining_frames() {
        let auth = authentication(&US, &ROUTER);
        assert_eq!(auth.len(), 30);
        assert_eq!(&auth[4..10], &ROUTER);
        assert_eq!(&auth[10..16], &US);
        let home = network(&beacon(b"Home", 6, Some(&crate::wpa::rsn_element(Cipher::Ccmp)))).unwrap();
        assert_eq!(home.group_cipher, Cipher::Ccmp);
        let mixed = network(&beacon(b"Home", 6, Some(&crate::wpa::rsn_element(Cipher::Tkip)))).unwrap();
        assert_eq!((mixed.security, mixed.group_cipher), (Security::Wpa2, Cipher::Tkip));
        let request = association_request(&US, &home, Some(&crate::wpa::rsn_element(Cipher::Ccmp)));
        assert_eq!(request[0], ASSOCIATION_REQUEST);
        let found: Vec<(u8, usize)> = elements(&request[28..]).map(|(id, data)| (id, data.len())).collect();
        assert_eq!(found, [(SSID, 4), (RATES, 4), (EXTENDED_RATES, 2), (RSN, 20)]);
        // A response: status 0, association ID 1 (with its top bits set).
        let mut response = management(ASSOCIATION_RESPONSE, &US, &ROUTER, &ROUTER);
        response.extend_from_slice(&[0x11, 0x04, 0, 0, 0x01, 0xC0]);
        assert_eq!(association_response(&response), Some((0, 1)));
    }

    #[test]
    fn data_frames_and_ethernet() {
        // From Genesis: an IPv4 packet to the router's network.
        let mut ethernet = alloc::vec![0xAA; 6];
        ethernet.extend_from_slice(&US);
        ethernet.extend_from_slice(&[0x08, 0x00, 0x45, 0x00, 0x00, 0x14]);
        let frame = data(&ethernet, &ROUTER).unwrap();
        assert_eq!(frame[..2], [DATA, TO_DS]);
        assert_eq!(&frame[4..10], &ROUTER);
        // Back from the router (from the DS), as a QoS frame, decrypted with
        // its 8-byte CCMP header still there.
        let mut back = alloc::vec![QOS_DATA, FROM_DS | PROTECTED, 0, 0];
        back.extend_from_slice(&US);
        back.extend_from_slice(&ROUTER);
        back.extend_from_slice(&[0xAA; 6]);
        back.extend_from_slice(&[0, 0, 0, 0]);
        back.extend_from_slice(&[0; 8]);
        back.extend_from_slice(&SNAP);
        back.extend_from_slice(&[0x88, 0x8E, 2, 3, 0, 0]);
        let got = ethernet_from(&back);
        assert_eq!(&got[..6], &US);
        assert_eq!(&got[6..12], &[0xAA; 6]);
        assert_eq!(eapol(&got), Some(&[2u8, 3, 0, 0][..]));
    }

    fn ethernet_from(frame: &[u8]) -> Vec<u8> {
        ethernet(frame, 8).unwrap()
    }
}
