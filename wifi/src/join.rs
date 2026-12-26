//! Joining a network, the 802.11 side (IEEE 802.11-2020, 11.3): open
//! authentication, association, then (for WPA2) the 4-way handshake. This
//! decides what to send and when it's done or has failed; the driver sends
//! frames, gives it what comes back, and tells the firmware about the
//! station and its keys as it goes.

use alloc::string::String;
use alloc::vec::Vec;

use crate::ieee80211::{self, Address, Network, Security};
use crate::wpa::{self, Action, Supplicant};

/// Where joining is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Authenticating,
    Associating,
    /// WPA2's handshake.
    Handshake,
    Joined,
    Failed,
}

/// What the driver should do.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Send this management frame to the router.
    Send(Vec<u8>),
    /// Send this EAPOL frame (as an Ethernet frame: to the router, from this
    /// card, EtherType 0x888E) in a data frame.
    SendEapol(Vec<u8>),
    /// The router took us in, with this association ID: tell the firmware.
    Associated(u16),
    /// Give the card the pairwise key, then the group key (index, key).
    Pairwise([u8; 16]),
    Group(u8, Vec<u8>),
    /// Joined: data can flow.
    Joined,
    Failed(String),
}

/// How many times authentication and association are tried.
const TRIES: u32 = 3;

pub struct Joiner {
    own: Address,
    network: Network,
    rsn: Option<Vec<u8>>,
    supplicant: Option<Supplicant>,
    pub phase: Phase,
    tries: u32,
}

impl Joiner {
    /// Starts joining `network`, as `own`, with `pmk` for a WPA2 one
    /// (`snonce` fresh random bytes). Returns the first steps.
    pub fn new(own: Address, network: Network, pmk: Option<[u8; 32]>, snonce: [u8; 32]) -> (Joiner, Vec<Step>) {
        let protected = network.security != Security::Open;
        let rsn = protected.then(|| wpa::rsn_element(network.group_cipher));
        let supplicant = match (protected, pmk) {
            (true, Some(pmk)) => Some(Supplicant::new(pmk, own, network.bssid, rsn.clone().unwrap_or_default(), snonce)),
            _ => None,
        };
        let mut joiner = Joiner { own, network, rsn, supplicant, phase: Phase::Authenticating, tries: 1 };
        if protected && joiner.supplicant.is_none() {
            joiner.phase = Phase::Failed;
            return (joiner, alloc::vec![Step::Failed(String::from("it needs a password"))]);
        }
        let first = ieee80211::authentication(&joiner.own, &joiner.network.bssid);
        (joiner, alloc::vec![Step::Send(first)])
    }

    /// The router.
    pub fn router(&self) -> Address {
        self.network.bssid
    }

    fn fail(&mut self, why: String) -> Vec<Step> {
        self.phase = Phase::Failed;
        alloc::vec![Step::Failed(why)]
    }

    /// No answer in time: sends again, or gives up.
    pub fn timeout(&mut self) -> Vec<Step> {
        match self.phase {
            Phase::Authenticating | Phase::Associating if self.tries < TRIES => {
                self.tries += 1;
                let frame = if self.phase == Phase::Authenticating {
                    ieee80211::authentication(&self.own, &self.network.bssid)
                } else {
                    ieee80211::association_request(&self.own, &self.network, self.rsn.as_deref())
                };
                alloc::vec![Step::Send(frame)]
            }
            Phase::Authenticating => self.fail(String::from("the router didn't answer")),
            Phase::Associating => self.fail(String::from("the router didn't let us join (no answer to associating)")),
            Phase::Handshake => self.fail(String::from("the router didn't finish the password handshake (is the password right?)")),
            Phase::Joined | Phase::Failed => Vec::new(),
        }
    }

    /// A frame from the air (decrypted, if it was protected; `security_header`
    /// is how many bytes of security header are still after its header).
    pub fn frame(&mut self, frame: &[u8], security_header: usize) -> Vec<Step> {
        // Only frames from our router.
        if frame.len() < 24 || frame[10..16] != self.network.bssid {
            return Vec::new();
        }
        if let Some(reason) = ieee80211::goodbye_reason(frame)
            && self.phase != Phase::Failed
        {
            return self.fail(alloc::format!("the router turned us away (reason {reason})"));
        }
        match self.phase {
            Phase::Authenticating => match ieee80211::authentication_status(frame) {
                Some(0) => {
                    self.phase = Phase::Associating;
                    self.tries = 1;
                    alloc::vec![Step::Send(ieee80211::association_request(&self.own, &self.network, self.rsn.as_deref()))]
                }
                Some(status) => self.fail(alloc::format!("the router said no to authenticating (status {status})")),
                None => Vec::new(),
            },
            Phase::Associating => match ieee80211::association_response(frame) {
                Some((0, aid)) => {
                    let mut steps = alloc::vec![Step::Associated(aid)];
                    if self.supplicant.is_some() {
                        self.phase = Phase::Handshake;
                    } else {
                        self.phase = Phase::Joined;
                        steps.push(Step::Joined);
                    }
                    steps
                }
                Some((status, _)) => self.fail(alloc::format!("the router said no to joining (status {status})")),
                None => Vec::new(),
            },
            Phase::Handshake | Phase::Joined => {
                let Some(ethernet) = ieee80211::ethernet(frame, security_header) else { return Vec::new() };
                let Some(eapol) = ieee80211::eapol(&ethernet) else { return Vec::new() };
                let (router, own) = (self.network.bssid, self.own);
                let Some(supplicant) = self.supplicant.as_mut() else { return Vec::new() };
                match supplicant.receive(eapol) {
                    Ok(actions) => {
                        let mut steps = Vec::new();
                        for action in actions {
                            steps.push(match action {
                                Action::Send(body) => Step::SendEapol(eapol_frame(&router, &own, &body)),
                                Action::Pairwise(key) => Step::Pairwise(key),
                                Action::Group(index, key) => Step::Group(index, key),
                            });
                        }
                        if self.phase == Phase::Handshake && supplicant.done {
                            self.phase = Phase::Joined;
                            steps.push(Step::Joined);
                        }
                        steps
                    }
                    // A wrong password shows as message 3's signature not
                    // checking out; the router then gives up on us.
                    Err(why) if self.phase == Phase::Handshake && why.contains("password") => self.fail(String::from(why)),
                    Err(_) => Vec::new(),
                }
            }
            Phase::Failed => Vec::new(),
        }
    }

}

/// An EAPOL body as an Ethernet frame to the router.
fn eapol_frame(router: &Address, own: &Address, body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + body.len());
    frame.extend_from_slice(router);
    frame.extend_from_slice(own);
    frame.extend_from_slice(&[0x88, 0x8E]);
    frame.extend_from_slice(body);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ieee80211::{ASSOCIATION_REQUEST, AUTHENTICATION};

    const ROUTER: Address = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
    const US: Address = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    fn network(security: Security) -> Network {
        Network {
            bssid: ROUTER,
            ssid: b"Home".to_vec(),
            channel: 6,
            security,
            rates: alloc::vec![0x82, 0x84, 0x8B, 0x96],
            extended_rates: Vec::new(),
            capability: 0x0411,
            beacon_interval: 100,
            dtim_period: 1,
            group_cipher: crate::ieee80211::Cipher::Ccmp,
            ht: None,
            wmm: false,
            ht_operation: None,
            vht: None,
            width: crate::ieee80211::Width::Mhz20,
        }
    }

    /// A management frame from the router to us.
    fn from_router(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut frame = alloc::vec![kind, 0, 0, 0];
        frame.extend_from_slice(&US);
        frame.extend_from_slice(&ROUTER);
        frame.extend_from_slice(&ROUTER);
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(body);
        frame
    }

    #[test]
    fn joins_an_open_network() {
        let (mut joiner, steps) = Joiner::new(US, network(Security::Open), None, [0; 32]);
        let [Step::Send(auth)] = steps.as_slice() else { panic!("{steps:?}") };
        assert_eq!(auth[0], AUTHENTICATION);
        // Someone else's frame is ignored.
        let mut stranger = from_router(AUTHENTICATION, &[0, 0, 2, 0, 0, 0]);
        stranger[10] = 0x99;
        assert!(joiner.frame(&stranger, 0).is_empty());
        let steps = joiner.frame(&from_router(AUTHENTICATION, &[0, 0, 2, 0, 0, 0]), 0);
        let [Step::Send(request)] = steps.as_slice() else { panic!("{steps:?}") };
        assert_eq!(request[0], ASSOCIATION_REQUEST);
        assert_eq!(joiner.phase, Phase::Associating);
        let steps = joiner.frame(&from_router(0x10, &[0x11, 0x04, 0, 0, 0x05, 0xC0]), 0);
        assert_eq!(steps, [Step::Associated(5), Step::Joined]);
        assert_eq!(joiner.phase, Phase::Joined);
    }

    #[test]
    fn retries_then_gives_up() {
        let (mut joiner, _) = Joiner::new(US, network(Security::Open), None, [0; 32]);
        assert!(matches!(joiner.timeout().as_slice(), [Step::Send(_)]));
        assert!(matches!(joiner.timeout().as_slice(), [Step::Send(_)]));
        assert!(matches!(joiner.timeout().as_slice(), [Step::Failed(_)]));
        assert_eq!(joiner.phase, Phase::Failed);
        // A router saying no.
        let (mut joiner, _) = Joiner::new(US, network(Security::Open), None, [0; 32]);
        assert!(matches!(joiner.frame(&from_router(AUTHENTICATION, &[0, 0, 2, 0, 17, 0]), 0).as_slice(), [Step::Failed(_)]));
        // A protected one with no password.
        let (joiner, steps) = Joiner::new(US, network(Security::Wpa2), None, [0; 32]);
        assert!(matches!(steps.as_slice(), [Step::Failed(_)]));
        assert_eq!(joiner.phase, Phase::Failed);
    }

    #[test]
    fn joins_a_wpa2_network() {
        let pmk = wpa::pmk(b"password", b"Home");
        let snonce = [7u8; 32];
        let (mut joiner, _) = Joiner::new(US, network(Security::Wpa2), Some(pmk), snonce);
        // The association request carries the RSN element.
        let steps = joiner.frame(&from_router(AUTHENTICATION, &[0, 0, 2, 0, 0, 0]), 0);
        let [Step::Send(request)] = steps.as_slice() else { panic!("{steps:?}") };
        assert!(ieee80211::elements(&request[28..]).any(|(id, data)| id == 48 && data.len() == 20));
        let steps = joiner.frame(&from_router(0x10, &[0x11, 0x04, 0, 0, 0x01, 0xC0]), 0);
        assert_eq!(steps, [Step::Associated(1)]);
        assert_eq!(joiner.phase, Phase::Handshake);
        // Message 1, in a data frame from the router (from the DS).
        let anonce = [9u8; 32];
        let mut message1 = alloc::vec![0u8; 99];
        message1[..5].copy_from_slice(&[2, 3, 0, 95, 2]);
        message1[5..7].copy_from_slice(&(2u16 | 1 << 3 | 1 << 7).to_be_bytes());
        message1[9..17].copy_from_slice(&1u64.to_be_bytes());
        message1[17..49].copy_from_slice(&anonce);
        let mut data = alloc::vec![0x08, 0x02, 0, 0];
        data.extend_from_slice(&US);
        data.extend_from_slice(&ROUTER);
        data.extend_from_slice(&ROUTER);
        data.extend_from_slice(&[0, 0, 0xAA, 0xAA, 0x03, 0, 0, 0, 0x88, 0x8E]);
        data.extend_from_slice(&message1);
        let steps = joiner.frame(&data, 0);
        let [Step::SendEapol(reply)] = steps.as_slice() else { panic!("{steps:?}") };
        // Message 2, as an Ethernet frame to the router.
        assert_eq!(&reply[..6], &ROUTER);
        assert_eq!(&reply[6..12], &US);
        assert_eq!(&reply[12..14], &[0x88, 0x8E]);
        assert_eq!(&reply[14 + 17..14 + 49], &snonce);
    }
}
