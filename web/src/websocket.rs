//! WebSockets (RFC 6455), the half that doesn't touch the network:
//!
//! - the opening handshake: the key a client sends
//!   (`Sec-WebSocket-Key`), and checking the server's answer (status 101,
//!   `Upgrade: websocket`, and `Sec-WebSocket-Accept`, the key's SHA-1
//!   with the protocol's GUID);
//! - writing a client's frames, which are always masked;
//! - reading a server's frames as the bytes arrive ([`Reader`]): put back
//!   together into messages if they came in pieces, with the protocol's
//!   rules kept (a server's frames are never masked, control frames are
//!   short and whole, text is UTF-8, close codes are ones that may be
//!   sent), and anything else failing the connection with the code the
//!   RFC gives for it.
//!
//! The browser opens the connection (an upgraded stream, from the kernel)
//! and moves the bytes; `genesis_web::fetch` gives scripts `WebSocket`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// What the server's accept value is worked out from.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The biggest message taken (a bigger one fails the connection, 1009).
pub const MAX_MESSAGE: usize = 32 << 20;

// Opcodes.
pub const CONTINUATION: u8 = 0;
pub const TEXT: u8 = 1;
pub const BINARY: u8 = 2;
pub const CLOSE: u8 = 8;
pub const PING: u8 = 9;
pub const PONG: u8 = 10;

/// A whole message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

/// What a server's frames said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    Message(Message),
    /// The server asks for an answer (a pong with the same bytes).
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    /// The server is closing: its code (none if it gave none) and reason.
    Close(Option<u16>, String),
}

/// Why the connection must be failed: the code to close it with, and a
/// reason (for the console).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: u16,
    pub reason: &'static str,
}

fn fail<T>(code: u16, reason: &'static str) -> Result<T, Failure> {
    Err(Failure { code, reason })
}

// The handshake.

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= chunk.len() { BASE64[(n >> shift & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// SHA-1 (FIPS 180-4). Only for the handshake's accept value, which the
/// RFC defines with it; nothing here relies on it being secure.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut message = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for t in 0..16 {
            w[t] = u32::from_be_bytes([block[t * 4], block[t * 4 + 1], block[t * 4 + 2], block[t * 4 + 3]]);
        }
        for t in 16..80 {
            w[t] = (w[t - 3] ^ w[t - 8] ^ w[t - 14] ^ w[t - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (t, &word) in w.iter().enumerate() {
            let (f, k) = match t {
                0..20 => ((b & c) | (!b & d), 0x5A82_7999),
                20..40 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, temp);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// The `Sec-WebSocket-Key` a client sends: 16 random bytes, in base64.
pub fn key(random: [u8; 16]) -> String {
    base64(&random)
}

/// The `Sec-WebSocket-Accept` a server must answer `key` with.
pub fn accept(key: &str) -> String {
    base64(&sha1(format!("{key}{GUID}").as_bytes()))
}

/// What the handshake settled: the subprotocol the server picked (empty
/// if none), and its extensions (none are asked for, so none).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Opened {
    pub protocol: String,
    pub extensions: String,
}

/// Checks the server's answer to the opening handshake: `status`, its
/// headers, the `key` sent, and the subprotocols asked for. Returns what
/// was agreed, or why the connection can't be used (in a console's
/// words).
pub fn check_answer<'a>(status: u16, headers: impl Iterator<Item = (&'a str, &'a str)> + Clone, key: &str, protocols: &[String]) -> Result<Opened, String> {
    let header = |name: &str| headers.clone().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
    if status != 101 {
        return Err(format!("Error during WebSocket handshake: Unexpected response code: {status}"));
    }
    if !header("upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket")) {
        return Err(String::from("Error during WebSocket handshake: 'Upgrade' header value is not 'websocket'"));
    }
    if !header("connection").is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade"))) {
        return Err(String::from("Error during WebSocket handshake: 'Connection' header value is not 'Upgrade'"));
    }
    if header("sec-websocket-accept") != Some(accept(key).as_str()) {
        return Err(String::from("Error during WebSocket handshake: Incorrect 'Sec-WebSocket-Accept' header value"));
    }
    if header("sec-websocket-extensions").is_some_and(|v| !v.is_empty()) {
        return Err(String::from("Error during WebSocket handshake: Response must not include 'Sec-WebSocket-Extensions' header if not present in request"));
    }
    let protocol = header("sec-websocket-protocol").unwrap_or("").to_string();
    if !protocol.is_empty() && !protocols.contains(&protocol) {
        return Err(String::from("Error during WebSocket handshake: 'Sec-WebSocket-Protocol' header value doesn't match any of the requested ones"));
    }
    if protocol.is_empty() && !protocols.is_empty() {
        return Err(String::from("Error during WebSocket handshake: Sent non-empty 'Sec-WebSocket-Protocol' header but no response was received"));
    }
    Ok(Opened { protocol, extensions: String::new() })
}

/// Whether `name` can be a subprotocol (a token, as the RFC says).
pub fn protocol_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b))
}

/// Whether a close code may be sent by a script: 1000, or 3000 to 4999.
pub fn script_close_code(code: u16) -> bool {
    code == 1000 || (3000..5000).contains(&code)
}

/// Whether a close code may come over the wire.
fn valid_close_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1011 | 3000..=4999)
}

// Frames.

/// A client's frame (whole: FIN set), masked with `mask`.
pub fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => out.push(0x80 | n as u8),
        n if n <= 0xFFFF => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// A client's frame for a message.
pub fn message_frame(message: &Message, mask: [u8; 4]) -> Vec<u8> {
    match message {
        Message::Text(text) => frame(TEXT, text.as_bytes(), mask),
        Message::Binary(bytes) => frame(BINARY, bytes, mask),
    }
}

/// A client's close frame: its code (if any) and reason (at most 123
/// bytes, which the caller checks).
pub fn close_frame(code: Option<u16>, reason: &str, mask: [u8; 4]) -> Vec<u8> {
    let mut payload = Vec::new();
    if let Some(code) = code {
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
    }
    frame(CLOSE, &payload, mask)
}

/// Reads a server's frames as they arrive.
#[derive(Default)]
pub struct Reader {
    /// Bytes of a frame not all here yet.
    buffer: Vec<u8>,
    /// A message coming in pieces: its opcode and what's come so far.
    fragments: Option<(u8, Vec<u8>)>,
    /// A close frame came: nothing after it counts.
    closed: bool,
}

impl Reader {
    pub fn new() -> Reader {
        Reader::default()
    }

    /// Takes bytes from the connection; returns what whole frames they
    /// finish, or why the connection must be failed.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<Incoming>, Failure> {
        let mut out = Vec::new();
        if self.closed {
            return Ok(out);
        }
        let mut buffer = core::mem::take(&mut self.buffer);
        buffer.extend_from_slice(data);
        let mut at = 0;
        while let Some((incoming, used)) = self.next_frame(&buffer[at..])? {
            at += used;
            if let Some(incoming) = incoming {
                let close = matches!(incoming, Incoming::Close(..));
                out.push(incoming);
                if close {
                    self.closed = true;
                    break;
                }
            }
        }
        buffer.drain(..at);
        self.buffer = buffer;
        Ok(out)
    }

    /// The frame at the start of `data`, if it's all here: what it
    /// finishes (a message's middle piece finishes nothing), and how many
    /// bytes it took.
    fn next_frame(&mut self, data: &[u8]) -> Result<Option<(Option<Incoming>, usize)>, Failure> {
        if data.len() < 2 {
            return Ok(None);
        }
        let (first, second) = (data[0], data[1]);
        let fin = first & 0x80 != 0;
        if first & 0x70 != 0 {
            return fail(1002, "a frame used reserved bits (no extensions were agreed)");
        }
        let opcode = first & 0x0F;
        if second & 0x80 != 0 {
            return fail(1002, "the server masked a frame");
        }
        let (length, header) = match second & 0x7F {
            126 => {
                let Some(bytes) = data.get(2..4) else { return Ok(None) };
                (u16::from_be_bytes([bytes[0], bytes[1]]) as u64, 4)
            }
            127 => {
                let Some(bytes) = data.get(2..10) else { return Ok(None) };
                let length = u64::from_be_bytes(bytes.try_into().unwrap_or([0; 8]));
                if length >> 63 != 0 {
                    return fail(1002, "a frame's length is too big");
                }
                (length, 10)
            }
            n => (n as u64, 2),
        };
        let control = opcode >= 8;
        if control && (length > 125 || !fin) {
            return fail(1002, "a control frame was long, or in pieces");
        }
        if !matches!(opcode, CONTINUATION | TEXT | BINARY | CLOSE | PING | PONG) {
            return fail(1002, "a frame had an opcode that isn't one");
        }
        let so_far = self.fragments.as_ref().map_or(0, |(_, bytes)| bytes.len() as u64);
        if !control && so_far + length > MAX_MESSAGE as u64 {
            return fail(1009, "a message was too big");
        }
        let total = header + length as usize;
        if data.len() < total {
            return Ok(None);
        }
        let payload = &data[header..total];
        let incoming = match opcode {
            PING => Some(Incoming::Ping(payload.to_vec())),
            PONG => Some(Incoming::Pong(payload.to_vec())),
            CLOSE => Some(close_payload(payload)?),
            CONTINUATION => {
                let Some((_, bytes)) = &mut self.fragments else { return fail(1002, "a continuation frame came with no message to continue") };
                bytes.extend_from_slice(payload);
                if fin {
                    let (kind, bytes) = self.fragments.take().unwrap_or_default();
                    Some(Incoming::Message(message(kind, bytes)?))
                } else {
                    None
                }
            }
            kind => {
                if self.fragments.is_some() {
                    return fail(1002, "a new message started before the last one ended");
                }
                if fin {
                    Some(Incoming::Message(message(kind, payload.to_vec())?))
                } else {
                    self.fragments = Some((kind, payload.to_vec()));
                    None
                }
            }
        };
        Ok(Some((incoming, total)))
    }
}

fn message(kind: u8, bytes: Vec<u8>) -> Result<Message, Failure> {
    if kind == TEXT {
        String::from_utf8(bytes).map(Message::Text).or_else(|_| fail(1007, "a text message wasn't UTF-8"))
    } else {
        Ok(Message::Binary(bytes))
    }
}

fn close_payload(payload: &[u8]) -> Result<Incoming, Failure> {
    match payload.len() {
        0 => Ok(Incoming::Close(None, String::new())),
        1 => fail(1002, "a close frame had half a code"),
        _ => {
            let code = u16::from_be_bytes([payload[0], payload[1]]);
            if !valid_close_code(code) {
                return fail(1002, "a close frame had a code that can't be sent");
            }
            let reason = core::str::from_utf8(&payload[2..]).or_else(|_| fail(1007, "a close frame's reason wasn't UTF-8"))?;
            Ok(Incoming::Close(Some(code), String::from(reason)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use alloc::vec;

    /// A server's frame (unmasked).
    fn server(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![(if fin { 0x80 } else { 0 }) | opcode];
        match payload.len() {
            n if n < 126 => out.push(n as u8),
            n if n <= 0xFFFF => {
                out.push(126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn the_handshake() {
        // RFC 6455's own example.
        assert_eq!(accept("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(key(*b"the sample nonce"), "dGhlIHNhbXBsZSBub25jZQ==");
        // SHA-1's own test vectors.
        let hex = |bytes: [u8; 20]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(sha1(&[b'a'; 1_000])), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
        let good = [("Upgrade", "websocket"), ("Connection", "Upgrade"), ("Sec-WebSocket-Accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")];
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        assert_eq!(check_answer(101, good.iter().copied(), key, &[]), Ok(Opened::default()));
        assert!(check_answer(200, good.iter().copied(), key, &[]).unwrap_err().contains("Unexpected response code: 200"));
        let wrong = [("Upgrade", "websocket"), ("Connection", "upgrade"), ("Sec-WebSocket-Accept", "nope")];
        assert!(check_answer(101, wrong.iter().copied(), key, &[]).unwrap_err().contains("Sec-WebSocket-Accept"));
        // A subprotocol: only one that was asked for.
        let chat = [("Upgrade", "WebSocket"), ("Connection", "keep-alive, Upgrade"), ("Sec-WebSocket-Accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), ("Sec-WebSocket-Protocol", "chat")];
        let asked = ["chat".to_string(), "superchat".to_string()];
        assert_eq!(check_answer(101, chat.iter().copied(), key, &asked).unwrap().protocol, "chat");
        assert!(check_answer(101, chat.iter().copied(), key, &asked[1..]).is_err());
        assert!(check_answer(101, good.iter().copied(), key, &asked).is_err(), "asked for one, got none");
        assert!(protocol_name("chat.v2") && !protocol_name("a b") && !protocol_name(""));
    }

    #[test]
    fn a_clients_frames_are_masked() {
        // RFC 6455 5.7: "Hello", masked with 37 fa 21 3d.
        assert_eq!(frame(TEXT, b"Hello", [0x37, 0xfa, 0x21, 0x3d]), [0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58]);
        // 256 bytes takes a 16-bit length; 65536, a 64-bit one.
        let medium = frame(BINARY, &[0; 256], [0; 4]);
        assert_eq!(&medium[..4], [0x82, 0xFE, 0x01, 0x00]);
        assert_eq!(medium.len(), 4 + 4 + 256);
        let big = frame(BINARY, &[0; 65536], [1, 2, 3, 4]);
        assert_eq!(&big[..10], [0x82, 0xFF, 0, 0, 0, 0, 0, 1, 0, 0]);
        assert_eq!(close_frame(Some(1000), "bye", [0; 4]), [0x88, 0x85, 0, 0, 0, 0, 0x03, 0xE8, b'b', b'y', b'e']);
    }

    #[test]
    fn reading_a_servers_frames() {
        let mut reader = Reader::new();
        // RFC 6455 5.7: an unmasked "Hello", then "Hel" + "lo" in pieces,
        // with a ping between them.
        let mut bytes = vec![0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
        bytes.extend([0x01, 0x03, 0x48, 0x65, 0x6c]);
        bytes.extend([0x89, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]);
        bytes.extend([0x80, 0x02, 0x6c, 0x6f]);
        // Fed a byte at a time, as a slow connection might.
        let mut got = Vec::new();
        for byte in &bytes {
            got.extend(reader.feed(&[*byte]).unwrap());
        }
        assert_eq!(got, [
            Incoming::Message(Message::Text("Hello".to_string())),
            Incoming::Ping(b"Hello".to_vec()),
            Incoming::Message(Message::Text("Hello".to_string())),
        ]);
        // Binary, with 16- and 64-bit lengths, all at once.
        let mut bytes = server(true, BINARY, &[7; 300]);
        bytes.extend(server(true, BINARY, &[9; 70_000]));
        bytes.extend(server(true, CLOSE, &[0x03, 0xE8, b'o', b'k']));
        bytes.extend(server(true, TEXT, b"after close: ignored"));
        let got = reader.feed(&bytes).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], Incoming::Message(Message::Binary(vec![7; 300])));
        assert_eq!(got[1], Incoming::Message(Message::Binary(vec![9; 70_000])));
        assert_eq!(got[2], Incoming::Close(Some(1000), "ok".to_string()));
    }

    #[test]
    fn broken_frames_fail_the_connection() {
        let code = |bytes: Vec<u8>| Reader::new().feed(&bytes).unwrap_err().code;
        assert_eq!(code(vec![0x81, 0x81, 1, 2, 3, 4, 0x41]), 1002, "masked by the server");
        assert_eq!(code(vec![0xC1, 0x01, 0x41]), 1002, "a reserved bit");
        assert_eq!(code(vec![0x83, 0x00]), 1002, "opcode 3");
        assert_eq!(code(server(false, PING, b"x")), 1002, "a ping in pieces");
        assert_eq!(code(server(true, PING, &[0; 126])), 1002, "a long ping");
        assert_eq!(code(server(true, CONTINUATION, b"x")), 1002, "nothing to continue");
        let mut two = server(false, TEXT, b"a");
        two.extend(server(true, TEXT, b"b"));
        assert_eq!(code(two), 1002, "a new message inside another");
        assert_eq!(code(server(true, TEXT, &[0xFF, 0xFE])), 1007, "text that isn't UTF-8");
        assert_eq!(code(server(true, CLOSE, &[0x03])), 1002, "half a close code");
        assert_eq!(code(server(true, CLOSE, &[0x03, 0xED])), 1002, "close code 1005 can't be sent");
        assert_eq!(code(vec![0x82, 0x7F, 0, 0, 0, 0, 0x10, 0, 0, 0]), 1009, "too big");
        // Empty close frames and pongs are fine.
        assert_eq!(Reader::new().feed(&server(true, CLOSE, b"")).unwrap(), [Incoming::Close(None, String::new())]);
        assert!(script_close_code(1000) && script_close_code(4999) && !script_close_code(1001) && !script_close_code(2999));
    }
}
