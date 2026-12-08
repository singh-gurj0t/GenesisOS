//! The TLS client: TLS 1.3 (RFC 8446), and TLS 1.2 (RFC 5246) for servers
//! that haven't moved on.
//!
//! It offers ChaCha20-Poly1305 and AES-128-GCM with SHA-256, and key
//! exchange on X25519 or P-256. TLS 1.2 is held to its modern subset: those
//! ciphers with ephemeral (ECDHE) key exchange (RFC 7905, RFC 5289), the
//! extended master secret (RFC 7627) where the server has it, and none of
//! the old RSA key exchange, CBC or SHA-1. A TLS 1.2 server that also
//! speaks 1.3 marks its hello, so an attacker can't push us down to 1.2.
//!
//! Either way the server proves who it is with a certificate chain up to a
//! trusted root, naming the host, and a signature with that certificate's
//! key: over the whole handshake (TLS 1.3), or over its key exchange and
//! both hellos' randoms (TLS 1.2).
//!
//! The client does no I/O: whatever arrives from the network goes into
//! [`Client::receive`], and [`Client::outgoing`] says what to send back.
//! Decrypted data from the server collects for [`Client::plaintext`].

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::aead::Aead;
use crate::ecdsa::{self, Curve};
use crate::hmac::{derive_secret, expand_label, extract, hmac_sha256, prf};
use crate::rsa;
use crate::sha2::{Hash, Sha256};
use crate::x25519;
use crate::x509::{self, Certificate, Key};

// Record types.
const CHANGE_CIPHER_SPEC: u8 = 20;
const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;
const APPLICATION_DATA: u8 = 23;

// Handshake messages.
const HELLO_REQUEST: u8 = 0;
const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
const NEW_SESSION_TICKET: u8 = 4;
const ENCRYPTED_EXTENSIONS: u8 = 8;
const CERTIFICATE: u8 = 11;
const SERVER_KEY_EXCHANGE: u8 = 12;
const CERTIFICATE_REQUEST: u8 = 13;
const SERVER_HELLO_DONE: u8 = 14;
const CERTIFICATE_VERIFY: u8 = 15;
const CLIENT_KEY_EXCHANGE: u8 = 16;
const FINISHED: u8 = 20;
const KEY_UPDATE: u8 = 24;
/// Stands in for our first hello in the transcript, after a retry.
const MESSAGE_HASH: u8 = 254;
/// The biggest handshake message accepted (a long certificate chain is
/// tens of kilobytes), and the most certificates in a chain.
const MAX_HANDSHAKE_MESSAGE: usize = 128 * 1024;
const MAX_CERTIFICATES: usize = 10;

// Cipher suites: TLS 1.3's, then TLS 1.2's (which name the key exchange
// and the kind of certificate too).
const AES_128_GCM_SHA256: u16 = 0x1301;
const CHACHA20_POLY1305_SHA256: u16 = 0x1303;
const ECDHE_ECDSA_AES_128_GCM_SHA256: u16 = 0xC02B;
const ECDHE_RSA_AES_128_GCM_SHA256: u16 = 0xC02F;
const ECDHE_RSA_CHACHA20_POLY1305_SHA256: u16 = 0xCCA8;
const ECDHE_ECDSA_CHACHA20_POLY1305_SHA256: u16 = 0xCCA9;

/// The suites we offer, best first.
const SUITES: [u16; 6] = [
    CHACHA20_POLY1305_SHA256,
    AES_128_GCM_SHA256,
    ECDHE_ECDSA_CHACHA20_POLY1305_SHA256,
    ECDHE_RSA_CHACHA20_POLY1305_SHA256,
    ECDHE_ECDSA_AES_128_GCM_SHA256,
    ECDHE_RSA_AES_128_GCM_SHA256,
];

// Key exchange groups.
const X25519: u16 = 0x001D;
const SECP256R1: u16 = 0x0017;
const SECP384R1: u16 = 0x0018;

/// A ServerHello with this "random" is really a HelloRetryRequest.
const HELLO_RETRY: [u8; 32] = [
    0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8, 0x91, 0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07,
    0x9E, 0x09, 0xE2, 0xC8, 0xA8, 0x33, 0x9C,
];

/// A server that speaks TLS 1.3 but answers in 1.2 ends its random with
/// this, so that if someone between us took 1.3 out of our hello, we know.
const DOWNGRADE: [u8; 8] = *b"DOWNGRD\x01";

/// Signature schemes we accept: ECDSA on P-256 and P-384 (with SHA-512 too
/// in TLS 1.2, where 0x0603 doesn't mean P-521), RSA-PSS, and RSA PKCS #1
/// v1.5 (in TLS 1.3, for certificates only).
const SIGNATURE_SCHEMES: [u16; 9] = [0x0403, 0x0503, 0x0603, 0x0804, 0x0805, 0x0806, 0x0401, 0x0501, 0x0601];

/// A record can carry this much plaintext.
const MAX_FRAGMENT: usize = 16384;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    ServerHello,
    // TLS 1.3.
    EncryptedExtensions,
    Certificate,
    CertificateVerify,
    Finished,
    // TLS 1.2.
    Certificate12,
    KeyExchange12,
    HelloDone12,
    ChangeCipherSpec12,
    Finished12,
    Connected,
    Closed,
}

fn is_tls13(suite: u16) -> bool {
    suite >> 8 == 0x13
}

fn is_gcm(suite: u16) -> bool {
    matches!(suite, AES_128_GCM_SHA256 | ECDHE_ECDSA_AES_128_GCM_SHA256 | ECDHE_RSA_AES_128_GCM_SHA256)
}

/// The keys for one direction.
struct Keys {
    aead: Aead,
    /// The nonce's fixed part: the whole IV (TLS 1.3, and ChaCha20 in TLS
    /// 1.2), or AES-GCM's 4-byte salt then zeros (TLS 1.2).
    iv: [u8; 12],
    sequence: u64,
    /// TLS 1.3's traffic secret, for key updates.
    secret: [u8; 32],
    suite: u16,
}

impl Keys {
    /// TLS 1.3's keys, from a traffic secret.
    fn new(suite: u16, secret: [u8; 32]) -> Keys {
        let length = if suite == AES_128_GCM_SHA256 { 16 } else { 32 };
        let key = expand_label(&secret, "key", &[], length);
        let aead = if suite == AES_128_GCM_SHA256 { Aead::aes128_gcm(&key) } else { Aead::chacha20_poly1305(&key) };
        Keys { aead, iv: expand_label(&secret, "iv", &[], 12).try_into().unwrap(), sequence: 0, secret, suite }
    }

    /// TLS 1.2's keys, from its key block.
    fn tls12(suite: u16, key: &[u8], iv: &[u8]) -> Keys {
        let aead = if is_gcm(suite) { Aead::aes128_gcm(key) } else { Aead::chacha20_poly1305(key) };
        let mut fixed = [0; 12];
        fixed[..iv.len()].copy_from_slice(iv);
        Keys { aead, iv: fixed, sequence: 0, secret: [0; 32], suite }
    }

    /// The nonce for the next record: the IV with the record's number
    /// mixed into its end (in TLS 1.2's AES-GCM, the salt then the number).
    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = self.iv;
        for (byte, s) in nonce[4..].iter_mut().zip(self.sequence.to_be_bytes()) {
            *byte ^= s;
        }
        self.sequence += 1;
        nonce
    }

    /// The keys after a KeyUpdate (TLS 1.3).
    fn updated(&self) -> Keys {
        Keys::new(self.suite, derive_secret(&self.secret, "traffic upd", &[]))
    }

    /// What TLS 1.2 authenticates with each record besides its contents:
    /// the record's number, type and version, and the plaintext's length.
    fn additional_data(&self, header: &[u8], length: usize) -> [u8; 13] {
        let mut data = [0; 13];
        data[..8].copy_from_slice(&self.sequence.to_be_bytes());
        data[8..].copy_from_slice(&[header[0], header[1], header[2], (length >> 8) as u8, length as u8]);
        data
    }

    /// A whole record of `kind` holding `data` (no more than a record's
    /// worth), encrypted.
    fn seal(&mut self, kind: u8, data: &[u8]) -> Vec<u8> {
        if is_tls13(self.suite) {
            // The real type goes inside; outside, every record looks alike.
            let mut inner = data.to_vec();
            inner.push(kind);
            let length = inner.len() + Aead::TAG;
            let mut record = vec![APPLICATION_DATA, 3, 3, (length >> 8) as u8, length as u8];
            let nonce = self.nonce();
            let sealed = self.aead.seal(&nonce, &record, &inner);
            record.extend_from_slice(&sealed);
            return record;
        }
        let additional = self.additional_data(&[kind, 3, 3], data.len());
        let nonce = self.nonce();
        // AES-GCM sends the nonce's changing part (the record's number).
        let explicit = if is_gcm(self.suite) { &nonce[4..] } else { &[][..] };
        let sealed = self.aead.seal(&nonce, &additional, data);
        let length = explicit.len() + sealed.len();
        let mut record = vec![kind, 3, 3, (length >> 8) as u8, length as u8];
        record.extend_from_slice(explicit);
        record.extend_from_slice(&sealed);
        record
    }

    /// Decrypts a record: its real type, and what it holds.
    fn open(&mut self, header: &[u8], body: &[u8]) -> Result<(u8, Vec<u8>), String> {
        const GARBLED: &str = "a record from the server didn't decrypt (it was changed, or the keys are wrong)";
        if is_tls13(self.suite) {
            if header[0] != APPLICATION_DATA {
                return Err(String::from("the server sent a record of a kind it shouldn't"));
            }
            let nonce = self.nonce();
            let mut inner = self.aead.open(&nonce, header, body).ok_or(GARBLED)?;
            // The real type is the last byte that isn't padding.
            let end = inner.iter().rposition(|&b| b != 0).ok_or("the server sent an empty record")?;
            let kind = inner[end];
            inner.truncate(end);
            return Ok((kind, inner));
        }
        let explicit = if is_gcm(self.suite) { 8 } else { 0 };
        let length = body.len().checked_sub(explicit + Aead::TAG).ok_or(GARBLED)?;
        let additional = self.additional_data(header, length);
        let mut nonce = self.nonce();
        if explicit > 0 {
            nonce[4..].copy_from_slice(&body[..8]);
        }
        let data = self.aead.open(&nonce, &additional, &body[explicit..]).ok_or(GARBLED)?;
        Ok((header[0], data))
    }
}

pub struct Client {
    host: String,
    /// The time now, as YYYYMMDDhhmmss, for checking certificates' dates.
    now: u64,
    state: State,
    client_random: [u8; 32],
    server_random: [u8; 32],
    session_id: [u8; 32],
    /// Our key exchange secrets: X25519's, and P-256's and P-384's (made
    /// from it, but kept apart).
    secret: [u8; 32],
    p256_secret: Vec<u8>,
    p384_secret: Vec<u8>,
    transcript: Sha256,
    suite: u16,
    // TLS 1.3's secrets.
    handshake_secret: [u8; 32],
    client_handshake_secret: [u8; 32],
    server_handshake_secret: [u8; 32],
    // TLS 1.2's: whether the server does the extended master secret and
    // wants a certificate, our half of the key exchange, the secret it
    // shares, and the master secret made from that.
    extended_master_secret: bool,
    certificate_requested: bool,
    key_share: Vec<u8>,
    premaster: Vec<u8>,
    master: Vec<u8>,
    send: Option<Keys>,
    receive: Option<Keys>,
    /// TLS 1.2: the server's keys, until its ChangeCipherSpec says it's
    /// using them.
    pending: Option<Keys>,
    certificates: Vec<Vec<u8>>,
    /// Bytes from the network not yet made into records, and handshake bytes
    /// not yet made into messages.
    incoming: Vec<u8>,
    messages: Vec<u8>,
    outgoing: Vec<u8>,
    plaintext: Vec<u8>,
}

fn u16_be(data: &[u8], at: usize) -> Result<u16, String> {
    data.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or_else(|| String::from("the server sent a message cut short"))
}

fn u24_be(data: &[u8], at: usize) -> Result<usize, String> {
    data.get(at..at + 3).map(|b| (b[0] as usize) << 16 | (b[1] as usize) << 8 | b[2] as usize).ok_or_else(|| String::from("the server sent a message cut short"))
}

fn extension(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

/// What an alert's number means.
fn alert_name(description: u8) -> &'static str {
    match description {
        10 => "unexpected message",
        20 => "bad record MAC",
        40 => "handshake failure",
        42 => "bad certificate",
        47 => "illegal parameter",
        48 => "unknown CA",
        50 => "decode error",
        51 => "decrypt error",
        70 => "protocol version",
        71 => "insufficient security",
        80 => "internal error",
        109 => "missing extension",
        112 => "unrecognized name",
        _ => "error",
    }
}

impl Client {
    /// Starts a connection to `host`: 96 random bytes (the hello's random,
    /// a session ID, and the key exchange's secret), and the time. The
    /// ClientHello is then waiting in [`outgoing`](Self::outgoing).
    pub fn new(host: &str, random: &[u8; 96], now: u64) -> Client {
        let secret: [u8; 32] = random[64..].try_into().unwrap();
        let mut client = Client {
            host: String::from(host),
            now,
            state: State::ServerHello,
            client_random: random[..32].try_into().unwrap(),
            server_random: [0; 32],
            session_id: random[32..64].try_into().unwrap(),
            secret,
            p256_secret: prf(&secret, "P-256 key exchange", &[], 32),
            p384_secret: prf(&secret, "P-384 key exchange", &[], 48),
            transcript: Sha256::new(),
            suite: 0,
            handshake_secret: [0; 32],
            client_handshake_secret: [0; 32],
            server_handshake_secret: [0; 32],
            extended_master_secret: false,
            certificate_requested: false,
            key_share: Vec::new(),
            premaster: Vec::new(),
            master: Vec::new(),
            send: None,
            receive: None,
            pending: None,
            certificates: Vec::new(),
            incoming: Vec::new(),
            messages: Vec::new(),
            outgoing: Vec::new(),
            plaintext: Vec::new(),
        };
        // Keys for X25519, and for P-256 for servers that would rather
        // have it. (One that wants P-384 asks us to say hello again.)
        let hello = client.client_hello(&[X25519, SECP256R1], &[]);
        client.transcript.update(&hello);
        client.outgoing.extend_from_slice(&[HANDSHAKE, 3, 1]);
        client.outgoing.extend_from_slice(&(hello.len() as u16).to_be_bytes());
        client.outgoing.extend_from_slice(&hello);
        client
    }

    /// Our ClientHello, with TLS 1.3 key shares for `groups`, and the
    /// cookie (an extension's contents) a HelloRetryRequest gave, if any.
    fn client_hello(&self, groups: &[u16], cookie: &[u8]) -> Vec<u8> {
        let mut body = vec![3, 3];
        body.extend_from_slice(&self.client_random);
        body.push(32);
        body.extend_from_slice(&self.session_id);
        body.extend_from_slice(&((SUITES.len() * 2) as u16).to_be_bytes());
        body.extend(SUITES.iter().flat_map(|s| s.to_be_bytes()));
        body.extend_from_slice(&[1, 0]); // no compression

        let mut extensions = Vec::new();
        // The server's name (not for addresses written as numbers).
        let host = &self.host;
        if !host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            let mut entry = vec![0];
            entry.extend_from_slice(&(host.len() as u16).to_be_bytes());
            entry.extend_from_slice(host.as_bytes());
            let mut list = (entry.len() as u16).to_be_bytes().to_vec();
            list.extend_from_slice(&entry);
            extension(&mut extensions, 0, &list);
        }
        // Supported groups: X25519, P-256, P-384. (In TLS 1.2 these are
        // also the curves an ECDSA certificate may be on.)
        extension(&mut extensions, 10, &[0, 6, 0x00, 0x1D, 0x00, 0x17, 0x00, 0x18]);
        extension(&mut extensions, 11, &[1, 0]); // EC point formats (TLS 1.2): uncompressed
        let mut schemes = ((SIGNATURE_SCHEMES.len() * 2) as u16).to_be_bytes().to_vec();
        schemes.extend(SIGNATURE_SCHEMES.iter().flat_map(|s| s.to_be_bytes()));
        extension(&mut extensions, 13, &schemes);
        extension(&mut extensions, 16, b"\x00\x09\x08http/1.1"); // ALPN
        extension(&mut extensions, 23, &[]); // extended master secret (TLS 1.2)
        extension(&mut extensions, 43, &[4, 3, 4, 3, 3]); // supported versions: TLS 1.3, 1.2
        if !cookie.is_empty() {
            extension(&mut extensions, 44, cookie);
        }
        let mut shares = Vec::new();
        for &group in groups {
            if let Some(key) = self.public_key(group) {
                shares.extend_from_slice(&group.to_be_bytes());
                shares.extend_from_slice(&(key.len() as u16).to_be_bytes());
                shares.extend_from_slice(&key);
            }
        }
        let mut share = (shares.len() as u16).to_be_bytes().to_vec();
        share.extend_from_slice(&shares);
        extension(&mut extensions, 51, &share);
        extension(&mut extensions, 0xFF01, &[0]); // renegotiation info (TLS 1.2): we never renegotiate
        body.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
        body.extend_from_slice(&extensions);

        let mut message = vec![CLIENT_HELLO];
        message.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        message.extend_from_slice(&body);
        message
    }

    /// Our key for a key exchange on `group`, to send.
    fn public_key(&self, group: u16) -> Option<Vec<u8>> {
        match group {
            X25519 => Some(x25519::public_key(&self.secret).to_vec()),
            SECP256R1 => ecdsa::ecdh_public_key(Curve::P256, &self.p256_secret),
            SECP384R1 => ecdsa::ecdh_public_key(Curve::P384, &self.p384_secret),
            _ => None,
        }
    }

    /// The secret we share with the server, from its key for `group`.
    fn shared_secret(&self, group: u16, theirs: &[u8]) -> Result<Vec<u8>, String> {
        const INVALID: &str = "the server's key exchange was invalid";
        let shared = match group {
            X25519 => {
                let shared = x25519::x25519(&self.secret, theirs.try_into().map_err(|_| INVALID)?);
                (shared != [0; 32]).then(|| shared.to_vec())
            }
            SECP256R1 => ecdsa::ecdh_shared_secret(Curve::P256, &self.p256_secret, theirs),
            SECP384R1 => ecdsa::ecdh_shared_secret(Curve::P384, &self.p384_secret, theirs),
            _ => return Err(format!("the server picked a key exchange Genesis didn't offer ({group:#06x})")),
        };
        shared.ok_or_else(|| String::from(INVALID))
    }

    /// Whether the handshake is done and data can flow.
    pub fn connected(&self) -> bool {
        self.state == State::Connected
    }

    /// Whether the server has said it's finished (close_notify).
    pub fn closed(&self) -> bool {
        self.state == State::Closed
    }

    /// The version of TLS in use, once the server has picked it.
    pub fn version(&self) -> Option<&'static str> {
        match self.suite {
            0 => None,
            suite if is_tls13(suite) => Some("TLS 1.3"),
            _ => Some("TLS 1.2"),
        }
    }

    /// The cipher in use, once the server has picked it.
    pub fn cipher(&self) -> Option<&'static str> {
        match self.suite {
            0 => None,
            suite if is_gcm(suite) => Some("AES-128-GCM"),
            _ => Some("ChaCha20-Poly1305"),
        }
    }

    fn tls12(&self) -> bool {
        self.suite != 0 && !is_tls13(self.suite)
    }

    /// What to send to the server.
    pub fn outgoing(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.outgoing)
    }

    /// What the server has sent, decrypted.
    pub fn plaintext(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.plaintext)
    }

    /// Encrypts `data` to send.
    pub fn send(&mut self, data: &[u8]) -> Result<(), String> {
        if self.state != State::Connected {
            return Err(String::from("the connection isn't open"));
        }
        self.seal(APPLICATION_DATA, data);
        Ok(())
    }

    /// Says we're finished sending (close_notify).
    pub fn close(&mut self) {
        if self.send.is_some() {
            self.seal(ALERT, &[1, 0]);
        }
    }

    fn seal(&mut self, kind: u8, data: &[u8]) {
        let keys = self.send.as_mut().expect("no keys to send with");
        for chunk in data.chunks(MAX_FRAGMENT) {
            let record = keys.seal(kind, chunk);
            self.outgoing.extend_from_slice(&record);
        }
    }

    /// A record in the clear.
    fn send_plain(&mut self, kind: u8, data: &[u8]) {
        self.outgoing.extend_from_slice(&[kind, 3, 3]);
        self.outgoing.extend_from_slice(&(data.len() as u16).to_be_bytes());
        self.outgoing.extend_from_slice(data);
    }

    /// Takes in bytes from the server.
    pub fn receive(&mut self, data: &[u8]) -> Result<(), String> {
        self.incoming.extend_from_slice(data);
        while self.incoming.len() >= 5 {
            let length = u16_be(&self.incoming, 3)? as usize;
            if length > MAX_FRAGMENT + 256 {
                return Err(String::from("the server sent a record that's too long"));
            }
            if self.incoming.len() < 5 + length {
                break;
            }
            let record: Vec<u8> = self.incoming.drain(..5 + length).collect();
            let (header, body) = record.split_at(5);
            if header[0] == CHANGE_CIPHER_SPEC {
                self.change_cipher_spec(body)?;
                continue;
            }
            let (kind, data) = match (header[0], self.receive.as_mut()) {
                // An alert in the clear once there are keys can't be from the
                // server (anyone between could have sent it): it can't close
                // the connection cleanly, so a cut-off answer is never taken
                // for a whole one.
                (ALERT, Some(_)) if body.len() == 2 => {
                    return Err(format!("the connection was cut off (an unencrypted alert {} arrived after encryption began)", body[1]));
                }
                (_, Some(keys)) => keys.open(header, body)?,
                (kind, None) => (kind, body.to_vec()),
            };
            match kind {
                HANDSHAKE => {
                    self.messages.extend_from_slice(&data);
                    self.handle_messages()?;
                }
                APPLICATION_DATA if self.state == State::Connected => self.plaintext.extend_from_slice(&data),
                ALERT => self.alert(&data)?,
                _ => return Err(String::from("the server sent a record of a kind it shouldn't")),
            }
        }
        Ok(())
    }

    /// In TLS 1.2, the server switching to its new keys. (TLS 1.3 servers
    /// send one too, which means nothing, for old middleboxes.)
    fn change_cipher_spec(&mut self, body: &[u8]) -> Result<(), String> {
        if body != [1] {
            return Err(String::from("the server sent a garbled change of keys"));
        }
        if self.state == State::ChangeCipherSpec12 {
            if !self.messages.is_empty() {
                return Err(String::from("the server changed keys partway through a handshake message"));
            }
            self.receive = self.pending.take();
            self.state = State::Finished12;
        } else if self.tls12() {
            return Err(String::from("the server changed keys when it shouldn't have"));
        }
        Ok(())
    }

    fn alert(&mut self, body: &[u8]) -> Result<(), String> {
        match body {
            [_, 0] => {
                self.state = State::Closed;
                Ok(())
            }
            // In TLS 1.2 a warning can be passed over. (Some servers warn
            // that they don't know the name we asked for, before even
            // saying hello.)
            [1, description] if self.tls12() || (*description == 112 && self.state == State::ServerHello) => Ok(()),
            [_, description] => Err(match (self.state, *description) {
                (State::ServerHello, 40) => String::from("the server and Genesis have no cipher, key exchange or signature in common (handshake failure, alert 40)"),
                (State::ServerHello, 70) => String::from("the server doesn't speak TLS 1.2 or 1.3 (protocol version, alert 70)"),
                (_, description) => format!("the server ended the connection ({}, alert {description})", alert_name(description)),
            }),
            _ => Err(String::from("the server sent a garbled alert")),
        }
    }

    fn handle_messages(&mut self) -> Result<(), String> {
        while self.messages.len() >= 4 {
            let length = u24_be(&self.messages, 1)?;
            // Real handshake messages (certificate chains included) are a
            // few kilobytes; a huge one is a server trying to use up memory.
            if length > MAX_HANDSHAKE_MESSAGE {
                return Err(String::from("the server sent an enormous handshake message"));
            }
            if self.messages.len() < 4 + length {
                break;
            }
            let message: Vec<u8> = self.messages.drain(..4 + length).collect();
            self.handle(&message)?;
        }
        Ok(())
    }

    fn handle(&mut self, message: &[u8]) -> Result<(), String> {
        let body = &message[4..];
        match (self.state, message[0]) {
            // TLS 1.2 servers may ask to start over (renegotiate), which we
            // don't do; it's left out of the transcript.
            (_, HELLO_REQUEST) if self.tls12() => Ok(()),
            (State::ServerHello, SERVER_HELLO) => self.server_hello(message),

            // TLS 1.3.
            (State::EncryptedExtensions, ENCRYPTED_EXTENSIONS) => {
                self.transcript.update(message);
                self.state = State::Certificate;
                Ok(())
            }
            (State::Certificate, CERTIFICATE_REQUEST) => Err(String::from("the server wants a certificate from us, which Genesis can't give")),
            (State::Certificate, CERTIFICATE) => {
                self.certificate(body)?;
                self.transcript.update(message);
                self.state = State::CertificateVerify;
                Ok(())
            }
            (State::CertificateVerify, CERTIFICATE_VERIFY) => {
                self.certificate_verify(body)?;
                self.transcript.update(message);
                self.state = State::Finished;
                Ok(())
            }
            (State::Finished, FINISHED) => self.finished(message),

            // TLS 1.2.
            (State::Certificate12, CERTIFICATE) => {
                self.certificate(body)?;
                self.transcript.update(message);
                self.state = State::KeyExchange12;
                Ok(())
            }
            (State::KeyExchange12, SERVER_KEY_EXCHANGE) => {
                self.server_key_exchange(body)?;
                self.transcript.update(message);
                self.state = State::HelloDone12;
                Ok(())
            }
            (State::HelloDone12, CERTIFICATE_REQUEST) => {
                // We have none, and will say so; it's up to the server
                // whether to go on without one.
                self.certificate_requested = true;
                self.transcript.update(message);
                Ok(())
            }
            (State::HelloDone12, SERVER_HELLO_DONE) => {
                self.transcript.update(message);
                self.client_finished12();
                Ok(())
            }
            // A ticket for resuming later, though we didn't ask for one.
            (State::ChangeCipherSpec12, NEW_SESSION_TICKET) => {
                self.transcript.update(message);
                Ok(())
            }
            (State::Finished12, FINISHED) => {
                let expected = prf(&self.master, "server finished", &self.transcript.clone().finish(), 12);
                if body != expected {
                    return Err(String::from("the server's Finished didn't check out"));
                }
                self.state = State::Connected;
                Ok(())
            }

            (State::Connected, NEW_SESSION_TICKET) => Ok(()), // for resuming later, which we don't
            (State::Connected, KEY_UPDATE) if !self.tls12() => {
                self.receive = self.receive.as_ref().map(Keys::updated);
                // If asked, update ours too, telling the server first.
                if body.first() == Some(&1) {
                    self.seal(HANDSHAKE, &[KEY_UPDATE, 0, 0, 1, 0]);
                    self.send = self.send.as_ref().map(Keys::updated);
                }
                Ok(())
            }
            (state, kind) => Err(format!("the server sent handshake message {kind} when it should have sent {}", match state {
                State::ServerHello => "its hello",
                State::EncryptedExtensions => "its extensions",
                State::Certificate | State::Certificate12 => "its certificate",
                State::CertificateVerify => "its signature",
                State::KeyExchange12 => "its key exchange",
                State::HelloDone12 => "the end of its hello",
                State::ChangeCipherSpec12 => "its change of keys",
                State::Finished | State::Finished12 => "its Finished",
                _ => "nothing",
            })),
        }
    }

    fn server_hello(&mut self, message: &[u8]) -> Result<(), String> {
        const SHORT: &str = "the server's hello was cut short";
        let body = &message[4..];
        let legacy_version = u16_be(body, 0)?;
        let random: [u8; 32] = body.get(2..34).ok_or(SHORT)?.try_into().unwrap();
        let id_length = *body.get(34).ok_or(SHORT)? as usize;
        let session_id = body.get(35..35 + id_length).ok_or(SHORT)?;
        let mut at = 35 + id_length;
        let suite = u16_be(body, at)?;
        if body.get(at + 2) != Some(&0) {
            return Err(String::from("the server wants to compress, which TLS no longer does"));
        }
        at += 3;
        let (mut version, mut share, mut cookie) = (None, None, None);
        // TLS 1.2 servers may leave the extensions out altogether.
        if at < body.len() {
            let end = at + 2 + u16_be(body, at)? as usize;
            at += 2;
            while at + 4 <= end.min(body.len()) {
                let (kind, length) = (u16_be(body, at)?, u16_be(body, at + 2)? as usize);
                let data = body.get(at + 4..at + 4 + length).ok_or(SHORT)?;
                match kind {
                    23 => self.extended_master_secret = true,
                    43 => version = Some(u16_be(data, 0)?),
                    44 => cookie = Some(data),
                    51 => share = Some(data),
                    0xFF01 if data != [0] => return Err(String::from("the server wants to renegotiate a connection we never had")),
                    _ => {}
                }
                at += 4 + length;
            }
        }
        let retry = random == HELLO_RETRY;
        match version {
            Some(0x0304) => {}
            Some(_) => return Err(String::from("the server picked a TLS version Genesis didn't offer")),
            None if legacy_version != 0x0303 => {
                return Err(String::from("the server only speaks TLS 1.1 or older, which isn't safe any more (Genesis speaks 1.2 and 1.3)"));
            }
            None if retry || self.suite != 0 => return Err(String::from("the server switched to TLS 1.2 partway through its hello")),
            None => {
                self.server_random = random;
                return self.server_hello12(message, suite);
            }
        }

        // TLS 1.3.
        if session_id != self.session_id {
            return Err(String::from("the server's hello didn't echo our session ID"));
        }
        if !matches!(suite, AES_128_GCM_SHA256 | CHACHA20_POLY1305_SHA256) {
            return Err(format!("the server picked a cipher Genesis didn't offer ({suite:#06x})"));
        }
        if self.suite != 0 && suite != self.suite {
            return Err(String::from("the server changed its cipher after asking us to say hello again"));
        }
        let share = share.ok_or("the server gave no key for the key exchange")?;
        let group = u16_be(share, 0)?;
        if retry {
            return self.hello_retry(message, suite, group, cookie.unwrap_or(&[]));
        }
        // After asking for a P-384 key, it must use that.
        if self.suite != 0 && group != SECP384R1 {
            return Err(String::from("the server changed its key exchange after asking us to say hello again"));
        }
        let key = share.get(4..4 + u16_be(share, 2)? as usize).ok_or(SHORT)?;
        let shared = self.shared_secret(group, key)?;
        self.server_random = random;        self.suite = suite;
        self.transcript.update(message);
        let hash = self.transcript.clone().finish();
        let early = extract(&[0; 32], &[0; 32]);
        let derived = derive_secret(&early, "derived", &Sha256::digest(b""));
        self.handshake_secret = extract(&derived, &shared);
        self.client_handshake_secret = derive_secret(&self.handshake_secret, "c hs traffic", &hash);
        self.server_handshake_secret = derive_secret(&self.handshake_secret, "s hs traffic", &hash);
        self.send = Some(Keys::new(suite, self.client_handshake_secret));
        self.receive = Some(Keys::new(suite, self.server_handshake_secret));
        self.state = State::EncryptedExtensions;
        // Anything after the hello came unencrypted, but everything from
        // here on must be encrypted.
        if !self.messages.is_empty() {
            return Err(String::from("the server sent more after its hello before changing keys"));
        }
        Ok(())
    }

    /// A HelloRetryRequest: the server wants a key for a group we listed but
    /// didn't send one for (P-384). We say hello again, with that key.
    fn hello_retry(&mut self, message: &[u8], suite: u16, group: u16, cookie: &[u8]) -> Result<(), String> {
        if self.suite != 0 {
            return Err(String::from("the server asked us to say hello again a second time"));
        }
        if group != SECP384R1 {
            return Err(format!("the server wants a key exchange Genesis didn't offer ({group:#06x})"));
        }
        self.suite = suite;
        // The transcript starts again, from a hash of our first hello.
        let first = self.transcript.clone().finish();
        self.transcript = Sha256::new();
        self.transcript.update(&[MESSAGE_HASH, 0, 0, 32]);
        self.transcript.update(&first);
        self.transcript.update(message);
        let hello = self.client_hello(&[group], cookie);
        self.transcript.update(&hello);
        self.send_plain(HANDSHAKE, &hello);
        Ok(())
    }
    /// A TLS 1.2 ServerHello: the certificate, key exchange and the end of
    /// the hello come next, in the clear.
    fn server_hello12(&mut self, message: &[u8], suite: u16) -> Result<(), String> {
        if self.server_random[24..] == DOWNGRADE {
            return Err(String::from("someone between us and the server is forcing an older TLS on us (the server speaks 1.3)"));
        }
        if is_tls13(suite) || !SUITES.contains(&suite) {
            return Err(format!("the server picked a cipher Genesis didn't offer ({suite:#06x})"));
        }
        self.suite = suite;
        self.transcript.update(message);
        self.state = State::Certificate12;
        Ok(())
    }

    /// The server's certificates, which must make a chain from one naming
    /// the host up to a root we trust.
    fn certificate(&mut self, body: &[u8]) -> Result<(), String> {
        const SHORT: &str = "the server's certificate message was cut short";
        let tls13 = !self.tls12();
        // TLS 1.3 starts with a context (empty), and gives each certificate
        // extensions.
        let mut at = if tls13 { 1 + *body.first().ok_or(SHORT)? as usize } else { 0 };
        let end = at + 3 + u24_be(body, at)?;
        at += 3;
        while at < end.min(body.len()) {
            let length = u24_be(body, at)?;
            let certificate = body.get(at + 3..at + 3 + length).ok_or(SHORT)?;
            if certificate.is_empty() || self.certificates.len() >= MAX_CERTIFICATES {
                return Err(String::from("the server sent an empty certificate, or far too many"));
            }
            self.certificates.push(certificate.to_vec());
            at += 3 + length;
            if tls13 {
                at += 2 + u16_be(body, at)? as usize;
            }
        }
        if self.certificates.is_empty() {
            return Err(String::from("the server sent no certificate"));
        }
        x509::verify_chain(&self.certificates, &self.host, self.now).map_err(|why| format!("the server isn't who it says: {why}"))
    }

    /// Checks the server's signature over `content` with its certificate's
    /// key: TLS 1.3's CertificateVerify, or TLS 1.2's ServerKeyExchange.
    fn check_signature(&self, scheme: u16, content: &[u8], signature: &[u8]) -> Result<(), String> {
        let tls12 = self.tls12();
        let leaf = Certificate::parse(&self.certificates[0]).ok_or("the server's certificate couldn't be read")?;
        let good = match (scheme, leaf.key) {
            // ECDSA: TLS 1.3 ties each scheme to a curve, TLS 1.2 only to a
            // hash.
            (0x0403 | 0x0503 | 0x0603, Key::Ec { curve, point }) if tls12 || (scheme, curve) == (0x0403, Curve::P256) || (scheme, curve) == (0x0503, Curve::P384) => {
                let hash = match scheme {
                    0x0403 => Hash::Sha256,
                    0x0503 => Hash::Sha384,
                    _ => Hash::Sha512,
                };
                ecdsa::split_der(signature).is_some_and(|(r, s)| ecdsa::verify(curve, point, &hash.digest(content), r, s))
            }
            (0x0804..=0x0806, Key::Rsa { n, e }) => {
                let hash = [Hash::Sha256, Hash::Sha384, Hash::Sha512][(scheme - 0x0804) as usize];
                rsa::PublicKey { n, e }.verify_pss(hash, content, signature)
            }
            (0x0401 | 0x0501 | 0x0601, Key::Rsa { n, e }) if tls12 => {
                let hash = [Hash::Sha256, Hash::Sha384, Hash::Sha512][(scheme >> 8) as usize - 4];
                rsa::PublicKey { n, e }.verify_pkcs1(hash, content, signature)
            }
            _ => return Err(format!("the server signed in a way Genesis can't check ({scheme:#06x})")),
        };
        if good { Ok(()) } else { Err(String::from("the server's signature didn't check out")) }
    }

    fn certificate_verify(&mut self, body: &[u8]) -> Result<(), String> {
        let scheme = u16_be(body, 0)?;
        let length = u16_be(body, 2)? as usize;
        let signature = body.get(4..4 + length).ok_or("the server's signature was cut short")?;
        let mut content = vec![0x20; 64];
        content.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
        content.extend_from_slice(&self.transcript.clone().finish());
        self.check_signature(scheme, &content, signature)
    }

    fn finished(&mut self, message: &[u8]) -> Result<(), String> {
        let hash = self.transcript.clone().finish();
        let key = expand_label(&self.server_handshake_secret, "finished", &[], 32);
        if hmac_sha256(&key, &[&hash])[..] != message[4..] {
            return Err(String::from("the server's Finished didn't check out"));
        }
        self.transcript.update(message);
        let hash = self.transcript.clone().finish();
        let derived = derive_secret(&self.handshake_secret, "derived", &Sha256::digest(b""));
        let master = extract(&derived, &[0; 32]);
        let client_secret = derive_secret(&master, "c ap traffic", &hash);
        let server_secret = derive_secret(&master, "s ap traffic", &hash);

        // A change cipher spec for old middleboxes, then our Finished.
        self.outgoing.extend_from_slice(&[CHANGE_CIPHER_SPEC, 3, 3, 0, 1, 1]);
        let key = expand_label(&self.client_handshake_secret, "finished", &[], 32);
        let mut finished = vec![FINISHED, 0, 0, 32];
        finished.extend_from_slice(&hmac_sha256(&key, &[&hash]));
        self.seal(HANDSHAKE, &finished);

        self.send = Some(Keys::new(self.suite, client_secret));
        self.receive = Some(Keys::new(self.suite, server_secret));
        self.state = State::Connected;
        // The handshake keys end with the server's Finished: nothing more
        // may follow under them.
        if !self.messages.is_empty() {
            return Err(String::from("the server sent more after its Finished before changing keys"));
        }
        Ok(())
    }

    /// TLS 1.2's ServerKeyExchange: the server's half of an ECDHE key
    /// exchange, signed (with both hellos' randoms) by its certificate's
    /// key. We work out our half and the secret we'll share.
    fn server_key_exchange(&mut self, body: &[u8]) -> Result<(), String> {
        const SHORT: &str = "the server's key exchange was cut short";
        if body.first() != Some(&3) {
            return Err(String::from("the server's key exchange isn't on a named curve"));
        }
        let group = u16_be(body, 1)?;
        let length = *body.get(3).ok_or(SHORT)? as usize;
        let theirs = body.get(4..4 + length).ok_or(SHORT)?;
        let scheme = u16_be(body, 4 + length)?;
        let signature_length = u16_be(body, 6 + length)? as usize;
        let signature = body.get(8 + length..8 + length + signature_length).ok_or(SHORT)?;

        // The suite says what kind of certificate signs.
        let leaf = Certificate::parse(&self.certificates[0]).ok_or("the server's certificate couldn't be read")?;
        let ecdsa_suite = matches!(self.suite, ECDHE_ECDSA_AES_128_GCM_SHA256 | ECDHE_ECDSA_CHACHA20_POLY1305_SHA256);
        if matches!(leaf.key, Key::Ec { .. }) != ecdsa_suite {
            return Err(String::from("the server's certificate doesn't suit the cipher it picked"));
        }
        let mut content = Vec::with_capacity(68 + length);
        content.extend_from_slice(&self.client_random);
        content.extend_from_slice(&self.server_random);
        content.extend_from_slice(&body[..4 + length]);
        self.check_signature(scheme, &content, signature)?;
        self.premaster = self.shared_secret(group, theirs)?;
        self.key_share = self.public_key(group).ok_or("the server's key exchange was invalid")?;
        Ok(())
    }

    /// The end of a TLS 1.2 server's hello: our half of the key exchange,
    /// then (on the new keys) our Finished.
    fn client_finished12(&mut self) {
        if self.certificate_requested {
            let empty = [CERTIFICATE, 0, 0, 3, 0, 0, 0];
            self.transcript.update(&empty);
            self.send_plain(HANDSHAKE, &empty);
        }
        let mut exchange = vec![CLIENT_KEY_EXCHANGE, 0, 0, 1 + self.key_share.len() as u8, self.key_share.len() as u8];
        exchange.extend_from_slice(&self.key_share);
        self.transcript.update(&exchange);
        self.send_plain(HANDSHAKE, &exchange);

        // The master secret: from the shared secret and either the whole
        // handshake so far (the extended master secret) or the randoms.
        self.master = if self.extended_master_secret {
            prf(&self.premaster, "extended master secret", &self.transcript.clone().finish(), 48)
        } else {
            prf(&self.premaster, "master secret", &[self.client_random, self.server_random].concat(), 48)
        };
        let (key, iv) = if is_gcm(self.suite) { (16, 4) } else { (32, 12) };
        let block = prf(&self.master, "key expansion", &[self.server_random, self.client_random].concat(), 2 * (key + iv));
        let (client_key, rest) = block.split_at(key);
        let (server_key, rest) = rest.split_at(key);
        let (client_iv, server_iv) = rest.split_at(iv);

        self.send_plain(CHANGE_CIPHER_SPEC, &[1]);
        self.send = Some(Keys::tls12(self.suite, client_key, client_iv));
        self.pending = Some(Keys::tls12(self.suite, server_key, server_iv));
        let mut finished = vec![FINISHED, 0, 0, 12];
        finished.extend_from_slice(&prf(&self.master, "client finished", &self.transcript.clone().finish(), 12));
        self.transcript.update(&finished);
        self.seal(HANDSHAKE, &finished);
        self.state = State::ChangeCipherSpec12;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;
    use crate::testdata::*;

    fn fresh() -> Client {
        let mut client = Client::new("example.com", &[7; 96], 20261129120000);
        client.outgoing();
        client
    }

    /// A ServerHello record.
    fn server_hello(version: u16, random: [u8; 32], session_id: &[u8], suite: u16, extensions: &[u8]) -> Vec<u8> {
        let mut body = version.to_be_bytes().to_vec();
        body.extend_from_slice(&random);
        body.push(session_id.len() as u8);
        body.extend_from_slice(session_id);
        body.extend_from_slice(&suite.to_be_bytes());
        body.push(0);
        if !extensions.is_empty() {
            body.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
            body.extend_from_slice(extensions);
        }
        let mut message = vec![SERVER_HELLO, 0, 0, body.len() as u8];
        message.extend_from_slice(&body);
        let mut record = vec![HANDSHAKE, 3, 3, 0, message.len() as u8];
        record.extend_from_slice(&message);
        record
    }

    #[test]
    fn hello() {
        let mut client = Client::new("example.com", &[7; 96], 20261129120000);
        let hello = client.outgoing();
        // A handshake record holding a ClientHello whose length adds up.
        assert_eq!(&hello[..3], &[HANDSHAKE, 3, 1]);
        assert_eq!(u16_be(&hello, 3).unwrap() as usize, hello.len() - 5);
        assert_eq!(hello[5], CLIENT_HELLO);
        assert_eq!(u24_be(&hello, 6).unwrap(), hello.len() - 9);
        // The host name, both versions, every suite and both keys are in it.
        let has = |needle: &[u8]| hello.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"example.com"));
        assert!(has(&[0, 43, 0, 5, 4, 3, 4, 3, 3]));
        assert!(has(&[0, 12, 0x13, 0x03, 0x13, 0x01, 0xCC, 0xA9, 0xCC, 0xA8, 0xC0, 0x2B, 0xC0, 0x2F]));
        assert!(has(&x25519::public_key(&[7; 32])));
        assert!(has(&client.public_key(SECP256R1).unwrap()));
        assert!(!has(&client.public_key(SECP384R1).unwrap()));
        assert!(!client.connected());
        assert_eq!(client.version(), None);
    }

    #[test]
    fn says_hello_again_when_asked() {
        let mut client = fresh();
        let first = client.transcript.clone().finish();
        // The server wants P-384, and gives a cookie to send back.
        let extensions = [0, 43, 0, 2, 3, 4, 0, 51, 0, 2, 0x00, 0x18, 0, 44, 0, 5, 0, 3, 9, 8, 7];
        let retry = server_hello(0x0303, HELLO_RETRY, &[7; 32], AES_128_GCM_SHA256, &extensions);
        client.receive(&retry).unwrap();
        let hello = client.outgoing();
        let has = |needle: &[u8]| hello.windows(needle.len()).any(|w| w == needle);
        assert_eq!((hello[0], hello[5]), (HANDSHAKE, CLIENT_HELLO));
        assert!(has(&client.public_key(SECP384R1).unwrap()));
        assert!(!has(&x25519::public_key(&[7; 32])));
        assert!(has(&[0, 44, 0, 5, 0, 3, 9, 8, 7]));
        // The transcript is now our first hello's hash, the retry, and the
        // new hello.
        let mut expected = Sha256::new();
        expected.update(&[MESSAGE_HASH, 0, 0, 32]);
        expected.update(&first);
        expected.update(&retry[5..]);
        expected.update(&hello[5..]);
        assert_eq!(client.transcript.clone().finish(), expected.finish());
        // Asking twice is refused.
        assert!(client.receive(&retry).unwrap_err().contains("second time"));
        // So is asking for a group Genesis didn't list.
        let mut client = fresh();
        let mut other = extensions;
        other[11] = 0x19;
        assert!(client.receive(&server_hello(0x0303, HELLO_RETRY, &[7; 32], AES_128_GCM_SHA256, &other)).unwrap_err().contains("0x0019"));
    }

    #[test]
    fn picks_versions_safely() {
        let tls12 = |random, suite, extensions: &[u8]| {
            let mut client = fresh();
            client.receive(&server_hello(0x0303, random, &[], suite, extensions)).map(|_| client)
        };
        // TLS 1.2, with the extended master secret: next comes its
        // certificate.
        let client = tls12([1; 32], ECDHE_RSA_AES_128_GCM_SHA256, &[0, 23, 0, 0]).unwrap();
        assert_eq!((client.state, client.extended_master_secret), (State::Certificate12, true));
        assert_eq!((client.version(), client.cipher()), (Some("TLS 1.2"), Some("AES-128-GCM")));
        // Without any extensions at all.
        assert!(tls12([1; 32], ECDHE_ECDSA_CHACHA20_POLY1305_SHA256, &[]).is_ok());
        // A TLS 1.3 cipher in TLS 1.2, or one we didn't offer.
        assert!(tls12([1; 32], AES_128_GCM_SHA256, &[]).err().unwrap().contains("cipher"));
        assert!(tls12([1; 32], 0xC030, &[]).err().unwrap().contains("cipher"));
        // A server that speaks 1.3 saying 1.2: someone is in the way.
        let mut marked = [1; 32];
        marked[24..].copy_from_slice(&DOWNGRADE);
        assert!(tls12(marked, ECDHE_RSA_AES_128_GCM_SHA256, &[]).err().unwrap().contains("forcing"));
        // TLS 1.1 and older are refused.
        let mut client = fresh();
        assert!(client.receive(&server_hello(0x0302, [1; 32], &[], 0xC013, &[])).unwrap_err().contains("TLS 1.1"));
        // TLS 1.3 must echo our session ID.
        let mut client = fresh();
        let error = client.receive(&server_hello(0x0303, [1; 32], &[], AES_128_GCM_SHA256, &[0, 43, 0, 2, 3, 4])).unwrap_err();
        assert!(error.contains("session ID"));
    }

    #[test]
    fn tls12_records_match_openssl() {
        let message = b"GET / HTTP/1.1\r\n";
        for (suite, key, iv, record) in
            [(ECDHE_RSA_AES_128_GCM_SHA256, GCM_KEY, GCM_SALT, GCM_RECORD), (ECDHE_RSA_CHACHA20_POLY1305_SHA256, CHACHA_KEY, CHACHA_IV, CHACHA_RECORD)]
        {
            let record = hex(record);
            let keys = || {
                let mut keys = Keys::tls12(suite, &hex(key), &hex(iv));
                keys.sequence = 1;
                keys
            };
            assert_eq!(keys().seal(APPLICATION_DATA, message), record, "{suite:#06x}");
            assert_eq!(keys().open(&record[..5], &record[5..]).unwrap(), (APPLICATION_DATA, message.to_vec()), "{suite:#06x}");
            // Changed in any way (even just its type), it's refused.
            let mut changed = record.clone();
            changed[record.len() - 1] ^= 1;
            assert!(keys().open(&changed[..5], &changed[5..]).is_err(), "{suite:#06x}");
            assert!(keys().open(&[HANDSHAKE, 3, 3, record[3], record[4]], &record[5..]).is_err(), "{suite:#06x}");
        }
    }

    #[test]
    fn nonces_count_up() {
        let mut keys = Keys::new(CHACHA20_POLY1305_SHA256, [1; 32]);
        let first = keys.nonce();
        let second = keys.nonce();
        assert_eq!(first[..11], second[..11]);
        assert_eq!(first[11] ^ second[11], 1);
    }

    #[test]
    fn alerts() {
        let mut client = fresh();
        let error = client.receive(&[ALERT, 3, 3, 0, 2, 2, 40]).unwrap_err();
        assert!(error.contains("nothing in common") || error.contains("no cipher"), "{error}");
        // A warning that the server doesn't know the name is passed over.
        let mut client = fresh();
        assert!(client.receive(&[ALERT, 3, 3, 0, 2, 1, 112]).is_ok());
        // close_notify closes.
        assert!(client.receive(&[ALERT, 3, 3, 0, 2, 1, 0]).is_ok());
        assert!(client.closed());
    }
}
