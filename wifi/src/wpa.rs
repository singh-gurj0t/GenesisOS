//! WPA2-Personal (IEEE 802.11-2020, 12.7): turning a network's passphrase
//! into keys, and the 4-way handshake with the router that agrees fresh
//! ones for the connection.
//!
//! - The passphrase and the network's name make the PMK (PBKDF2-HMAC-SHA1,
//!   4096 rounds).
//! - In the handshake, the router sends a random number (ANonce); this side
//!   picks one too (SNonce), and both work out the PTK from the PMK, the two
//!   addresses and the two numbers: a key to sign the handshake's messages
//!   (KCK), one to wrap keys sent in it (KEK), and the one that encrypts the
//!   traffic (TK). The router then sends the group key (GTK), for
//!   broadcasts, wrapped with the KEK.
//!
//! This is the "key descriptor version 2" kind (HMAC-SHA1 and AES key
//! wrap), which WPA2 routers with AES (CCMP) use. The traffic itself is
//! encrypted by the card, given the keys. WPA3 (SAE) isn't here yet; most
//! WPA3 routers also take WPA2 (transition mode).

use alloc::vec::Vec;

use genesis_tls::aead::Aes128;

use crate::ieee80211::Cipher;
use crate::sha1::{Hmac, hmac_sha1, pbkdf2};

/// The PMK for `passphrase` (8 to 63 characters) on the network `ssid`.
pub fn pmk(passphrase: &[u8], ssid: &[u8]) -> [u8; 32] {
    let mut pmk = [0u8; 32];
    pbkdf2(passphrase, ssid, 4096, &mut pmk);
    pmk
}

/// IEEE 802.11's PRF (HMAC-SHA1 in counter mode), `out.len()` bytes.
pub fn prf(key: &[u8], label: &[u8], data: &[u8], out: &mut [u8]) {
    let hmac = Hmac::new(key);
    for (i, chunk) in out.chunks_mut(20).enumerate() {
        let block = hmac.mac(&[label, &[0], data, &[i as u8]]);
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
}

/// The keys agreed in the handshake (for CCMP: 16 bytes each).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ptk {
    pub kck: [u8; 16],
    pub kek: [u8; 16],
    pub tk: [u8; 16],
}

/// The PTK from the PMK, the router's (`aa`) and this side's (`spa`)
/// addresses, and the two random numbers.
pub fn ptk(pmk: &[u8; 32], aa: &[u8; 6], spa: &[u8; 6], anonce: &[u8; 32], snonce: &[u8; 32]) -> Ptk {
    let mut data = Vec::with_capacity(76);
    let (first, second) = if aa < spa { (aa, spa) } else { (spa, aa) };
    data.extend_from_slice(first);
    data.extend_from_slice(second);
    let (first, second) = if anonce < snonce { (anonce, snonce) } else { (snonce, anonce) };
    data.extend_from_slice(first);
    data.extend_from_slice(second);
    let mut bytes = [0u8; 48];
    prf(pmk, b"Pairwise key expansion", &data, &mut bytes);
    Ptk { kck: bytes[..16].try_into().unwrap(), kek: bytes[16..32].try_into().unwrap(), tk: bytes[32..].try_into().unwrap() }
}

/// AES key wrap (RFC 3394) of `data` (a multiple of 8 bytes, at least 16).
pub fn wrap(kek: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 16 || data.len() % 8 != 0 {
        return None;
    }
    let aes = Aes128::new(kek);
    let n = data.len() / 8;
    let mut a = [0xA6u8; 8];
    let mut r: Vec<[u8; 8]> = data.chunks(8).map(|c| c.try_into().unwrap()).collect();
    for j in 0..6 {
        for (i, block) in r.iter_mut().enumerate() {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&a);
            b[8..].copy_from_slice(block);
            aes.encrypt(&mut b);
            let t = (n * j + i + 1) as u64;
            a = (u64::from_be_bytes(b[..8].try_into().unwrap()) ^ t).to_be_bytes();
            block.copy_from_slice(&b[8..]);
        }
    }
    let mut out = a.to_vec();
    r.iter().for_each(|block| out.extend_from_slice(block));
    Some(out)
}

/// AES key unwrap (RFC 3394): `None` if it doesn't check out.
pub fn unwrap(kek: &[u8; 16], wrapped: &[u8]) -> Option<Vec<u8>> {
    if wrapped.len() < 24 || wrapped.len() % 8 != 0 {
        return None;
    }
    let aes = Aes128::new(kek);
    let n = wrapped.len() / 8 - 1;
    let mut a: [u8; 8] = wrapped[..8].try_into().unwrap();
    let mut r: Vec<[u8; 8]> = wrapped[8..].chunks(8).map(|c| c.try_into().unwrap()).collect();
    for j in (0..6).rev() {
        for i in (0..n).rev() {
            let t = (n * j + i + 1) as u64;
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&(u64::from_be_bytes(a) ^ t).to_be_bytes());
            b[8..].copy_from_slice(&r[i]);
            aes.decrypt(&mut b);
            a.copy_from_slice(&b[..8]);
            r[i].copy_from_slice(&b[8..]);
        }
    }
    (a == [0xA6; 8]).then(|| r.concat())
}

// Key information bits in an EAPOL-Key frame.
const VERSION_MASK: u16 = 0b111;
/// HMAC-SHA1 for the MIC, AES key wrap for key data.
pub const VERSION_HMAC_SHA1_AES: u16 = 2;
const PAIRWISE: u16 = 1 << 3;
const INSTALL: u16 = 1 << 6;
const ACK: u16 = 1 << 7;
const MIC: u16 = 1 << 8;
const SECURE: u16 = 1 << 9;
const ENCRYPTED_DATA: u16 = 1 << 12;

/// Where things are in an EAPOL-Key frame (from the EAPOL header).
const KEY_INFO: usize = 5;
const REPLAY: usize = 9;
const NONCE: usize = 17;
const MIC_AT: usize = 81;
const DATA_LENGTH: usize = 97;
const HEADER: usize = 99;

/// An EAPOL-Key frame, read.
struct KeyFrame<'a> {
    version: u8,
    info: u16,
    replay: u64,
    nonce: [u8; 32],
    data: &'a [u8],
}

fn read_key_frame(frame: &[u8]) -> Option<KeyFrame<'_>> {
    // EAPOL: version, type 3 (key), body length; then a key descriptor of
    // type 2 (RSN).
    if frame.len() < HEADER || frame[1] != 3 || frame[4] != 2 {
        return None;
    }
    let body = u16::from_be_bytes([frame[2], frame[3]]) as usize;
    let length = u16::from_be_bytes([frame[DATA_LENGTH], frame[DATA_LENGTH + 1]]) as usize;
    if 4 + body > frame.len() || HEADER + length > 4 + body {
        return None;
    }
    Some(KeyFrame {
        version: frame[0],
        info: u16::from_be_bytes([frame[KEY_INFO], frame[KEY_INFO + 1]]),
        replay: u64::from_be_bytes(frame[REPLAY..REPLAY + 8].try_into().unwrap()),
        nonce: frame[NONCE..NONCE + 32].try_into().unwrap(),
        data: &frame[HEADER..HEADER + length],
    })
}

/// An EAPOL-Key frame to send, its MIC worked out with `kck`.
fn key_frame(version: u8, info: u16, replay: u64, nonce: &[u8; 32], data: &[u8], kck: &[u8; 16]) -> Vec<u8> {
    let mut frame = alloc::vec![0u8; HEADER + data.len()];
    let body = (frame.len() - 4) as u16;
    frame[0] = version;
    frame[1] = 3;
    frame[2..4].copy_from_slice(&body.to_be_bytes());
    frame[4] = 2;
    frame[KEY_INFO..KEY_INFO + 2].copy_from_slice(&info.to_be_bytes());
    frame[REPLAY..REPLAY + 8].copy_from_slice(&replay.to_be_bytes());
    frame[NONCE..NONCE + 32].copy_from_slice(nonce);
    frame[DATA_LENGTH..DATA_LENGTH + 2].copy_from_slice(&(data.len() as u16).to_be_bytes());
    frame[HEADER..].copy_from_slice(data);
    let mic = hmac_sha1(kck, &[&frame]);
    frame[MIC_AT..MIC_AT + 16].copy_from_slice(&mic[..16]);
    frame
}

/// Whether a received frame's MIC is right.
fn mic_ok(frame: &[u8], kck: &[u8; 16]) -> bool {
    let mut copy = frame.to_vec();
    copy[MIC_AT..MIC_AT + 16].fill(0);
    let mic = hmac_sha1(kck, &[&copy]);
    // Compared in the same time whatever they hold.
    mic[..16].iter().zip(&frame[MIC_AT..MIC_AT + 16]).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
}

/// The group key, from a handshake message's (unwrapped) key data.
fn group_key(data: &[u8]) -> Option<(u8, Vec<u8>)> {
    let mut at = 0;
    while at + 2 <= data.len() {
        let (id, length) = (data[at], data[at + 1] as usize);
        if at + 2 + length > data.len() {
            break;
        }
        let body = &data[at + 2..at + 2 + length];
        // A KDE: vendor element 0xDD, IEEE 802.11's OUI, type 1 (GTK).
        if id == 0xDD && body.len() >= 6 && body[..4] == [0x00, 0x0F, 0xAC, 0x01] {
            return Some((body[4] & 0b11, body[6..].to_vec()));
        }
        if id == 0xDD && length == 0 {
            break; // padding
        }
        at += 2 + length;
    }
    None
}

/// What the handshake says to do next.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Send this EAPOL frame to the router (unencrypted, before the keys
    /// are in; encrypted after).
    Send(Vec<u8>),
    /// Give the card the pairwise key (for traffic to and from the router).
    Pairwise([u8; 16]),
    /// Give the card the group key, with its index (for broadcasts).
    Group(u8, Vec<u8>),
}

/// This side of the 4-way handshake (and of later group key updates).
pub struct Supplicant {
    pmk: [u8; 32],
    own: [u8; 6],
    router: [u8; 6],
    /// The RSN element this side sent when associating: message 2 carries
    /// it, so the router sees nothing changed it.
    rsn: Vec<u8>,
    snonce: [u8; 32],
    anonce: Option<[u8; 32]>,
    ptk: Option<Ptk>,
    /// The last replay counter accepted from the router.
    replay: Option<u64>,
    pub done: bool,
}

impl Supplicant {
    /// `snonce` must be fresh random bytes.
    pub fn new(pmk: [u8; 32], own: [u8; 6], router: [u8; 6], rsn: Vec<u8>, snonce: [u8; 32]) -> Supplicant {
        Supplicant { pmk, own, router, rsn, snonce, anonce: None, ptk: None, replay: None, done: false }
    }

    /// Handles an EAPOL frame from the router (from its header on).
    pub fn receive(&mut self, frame: &[u8]) -> Result<Vec<Action>, &'static str> {
        let key = read_key_frame(frame).ok_or("not an EAPOL-Key frame this understands")?;
        if key.info & VERSION_MASK != VERSION_HMAC_SHA1_AES {
            return Err("the router uses a kind of WPA key exchange Genesis doesn't have yet (not WPA2 with AES)");
        }
        if key.info & ACK == 0 {
            return Err("an EAPOL-Key frame not from the router");
        }
        if self.replay.is_some_and(|last| key.replay <= last) {
            return Err("an old EAPOL-Key frame (replayed)");
        }
        let pairwise = key.info & PAIRWISE != 0;
        match (pairwise, key.info & MIC != 0) {
            // Message 1: the router's number.
            (true, false) => {
                let ptk = ptk(&self.pmk, &self.router, &self.own, &key.nonce, &self.snonce);
                let reply = key_frame(key.version, VERSION_HMAC_SHA1_AES | PAIRWISE | MIC, key.replay, &self.snonce, &self.rsn, &ptk.kck);
                self.anonce = Some(key.nonce);
                self.ptk = Some(ptk);
                self.replay = Some(key.replay);
                Ok(alloc::vec![Action::Send(reply)])
            }
            // Message 3: the keys go in.
            (true, true) => {
                let ptk = self.ptk.clone().ok_or("message 3 of the handshake came before message 1")?;
                if self.anonce != Some(key.nonce) {
                    return Err("the router's number changed between messages 1 and 3");
                }
                if !mic_ok(frame, &ptk.kck) {
                    return Err("message 3 of the handshake wasn't signed with the right key (is the password right?)");
                }
                if key.info & (INSTALL | ENCRYPTED_DATA) != INSTALL | ENCRYPTED_DATA {
                    return Err("message 3 of the handshake didn't carry its keys");
                }
                let data = unwrap(&ptk.kek, key.data).ok_or("message 3's keys didn't unwrap")?;
                let (index, gtk) = group_key(&data).ok_or("message 3 had no group key")?;
                self.replay = Some(key.replay);
                let reply = key_frame(key.version, VERSION_HMAC_SHA1_AES | PAIRWISE | MIC | SECURE, key.replay, &[0; 32], &[], &ptk.kck);
                self.done = true;
                Ok(alloc::vec![Action::Send(reply), Action::Pairwise(ptk.tk), Action::Group(index, gtk)])
            }
            // A new group key, later on.
            (false, true) => {
                let ptk = self.ptk.clone().ok_or("a group key came before the handshake")?;
                if !mic_ok(frame, &ptk.kck) {
                    return Err("a group key message wasn't signed with the right key");
                }
                let data = unwrap(&ptk.kek, key.data).ok_or("a group key didn't unwrap")?;
                let (index, gtk) = group_key(&data).ok_or("a group key message had no key")?;
                self.replay = Some(key.replay);
                let reply = key_frame(key.version, VERSION_HMAC_SHA1_AES | MIC | SECURE, key.replay, &[0; 32], &[], &ptk.kck);
                Ok(alloc::vec![Action::Send(reply), Action::Group(index, gtk)])
            }
            (false, false) => Err("an EAPOL-Key frame of a kind this doesn't handle"),
        }
    }
}

/// The RSN element Genesis sends when joining a WPA2-Personal network:
/// version 1, the router's own cipher for group traffic (it must match:
/// TKIP on a "WPA/WPA2" mixed-mode router), CCMP for pairwise traffic,
/// PSK.
pub fn rsn_element(group: Cipher) -> Vec<u8> {
    let group = match group {
        Cipher::Ccmp => 4,
        Cipher::Tkip => 2,
    };
    alloc::vec![
        0x30, 20, 1, 0, // RSN, version 1
        0x00, 0x0F, 0xAC, group, // group
        1, 0, 0x00, 0x0F, 0xAC, 4, // one pairwise: CCMP
        1, 0, 0x00, 0x0F, 0xAC, 2, // one AKM: PSK
        0, 0, // capabilities
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    const AA: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const SPA: [u8; 6] = [2, 0, 0, 0, 0, 2];

    fn nonces() -> ([u8; 32], [u8; 32]) {
        (core::array::from_fn(|i| i as u8), core::array::from_fn(|i| 32 + i as u8))
    }

    #[test]
    fn keys() {
        // Checked with Python (hashlib, hmac).
        let pmk = pmk(b"password", b"IEEE");
        let (anonce, snonce) = nonces();
        let ptk = ptk(&pmk, &AA, &SPA, &anonce, &snonce);
        let expected = hex("ddbd6993ddcef2e55f87a620a190ea20f5cc999d44a9959ee883d5bdf5e1798e7495c0aa22588288f3b758fb4318d00a");
        assert_eq!([ptk.kck, ptk.kek, ptk.tk].concat(), expected);
        // The same whichever side's address or number is bigger.
        assert_eq!(super::ptk(&pmk, &SPA, &AA, &snonce, &anonce), ptk);
        let mic = hmac_sha1(&ptk.kck, &[&(0..99).collect::<Vec<u8>>()]);
        assert_eq!(mic[..16].to_vec(), hex("cf4152a3d459857a12c9bf5f46ec4b81"));
    }

    #[test]
    fn key_wrap() {
        // RFC 3394, 4.1.
        let kek: [u8; 16] = hex("000102030405060708090A0B0C0D0E0F").try_into().unwrap();
        let wrapped = wrap(&kek, &hex("00112233445566778899AABBCCDDEEFF")).unwrap();
        assert_eq!(wrapped, hex("1FA68B0A8112B447AEF34BD8FB5A7B829D3E862371D2CFE5"));
        assert_eq!(unwrap(&kek, &wrapped).unwrap(), hex("00112233445566778899AABBCCDDEEFF"));
        let mut broken = wrapped.clone();
        broken[10] ^= 1;
        assert_eq!(unwrap(&kek, &broken), None);
    }

    /// The router's side, for the test: message 1, then message 3 with the
    /// group key wrapped (as Python's cryptography package wraps it).
    #[test]
    fn handshake() {
        let pmk = pmk(b"password", b"IEEE");
        let (anonce, snonce) = nonces();
        let mut supplicant = Supplicant::new(pmk, SPA, AA, rsn_element(Cipher::Ccmp), snonce);
        let ptk = ptk(&pmk, &AA, &SPA, &anonce, &snonce);

        // Message 1: no MIC.
        let mut message1 = alloc::vec![0u8; HEADER];
        message1[..5].copy_from_slice(&[2, 3, 0, 95, 2]);
        message1[KEY_INFO..KEY_INFO + 2].copy_from_slice(&(VERSION_HMAC_SHA1_AES | PAIRWISE | ACK).to_be_bytes());
        message1[7..9].copy_from_slice(&16u16.to_be_bytes());
        message1[REPLAY..REPLAY + 8].copy_from_slice(&1u64.to_be_bytes());
        message1[NONCE..NONCE + 32].copy_from_slice(&anonce);
        let actions = supplicant.receive(&message1).unwrap();
        let [Action::Send(message2)] = actions.as_slice() else { panic!("{actions:?}") };
        // Message 2: this side's number and RSN element, signed.
        let read = read_key_frame(message2).unwrap();
        assert_eq!(read.nonce, snonce);
        assert_eq!(read.data, rsn_element(Cipher::Ccmp).as_slice());
        assert_eq!(rsn_element(Cipher::Tkip)[4..8], [0x00, 0x0F, 0xAC, 2]);
        assert_eq!(read.info, VERSION_HMAC_SHA1_AES | PAIRWISE | MIC);
        assert_eq!(read.replay, 1);
        assert!(mic_ok(message2, &ptk.kck));
        // The same message again is a replay.
        assert!(supplicant.receive(&message1).is_err());

        // Message 3: the group key, wrapped with the KEK, signed.
        let wrapped = hex("4c59d562fbc568c96929b242b5c77150b1c09e5df5467d23aa90aa75f45c56ec4e153727f393e5033fe356d530d1d83124fa3b29e4f691c0");
        let info = VERSION_HMAC_SHA1_AES | PAIRWISE | ACK | MIC | INSTALL | SECURE | ENCRYPTED_DATA;
        let message3 = key_frame(2, info, 2, &anonce, &wrapped, &ptk.kck);
        // Signed with the wrong key (a wrong password), it's turned away.
        let wrong = super::ptk(&super::pmk(b"wrong password", b"IEEE"), &AA, &SPA, &anonce, &snonce);
        assert!(supplicant.receive(&key_frame(2, info, 2, &anonce, &wrapped, &wrong.kck)).is_err());
        let actions = supplicant.receive(&message3).unwrap();
        assert_eq!(actions.len(), 3);
        let Action::Send(message4) = &actions[0] else { panic!() };
        let read = read_key_frame(message4).unwrap();
        assert_eq!(read.info, VERSION_HMAC_SHA1_AES | PAIRWISE | MIC | SECURE);
        assert_eq!(read.replay, 2);
        assert!(mic_ok(message4, &ptk.kck));
        assert_eq!(actions[1], Action::Pairwise(ptk.tk));
        assert_eq!(actions[2], Action::Group(1, (100..116).collect()));
        assert!(supplicant.done);
    }
}
