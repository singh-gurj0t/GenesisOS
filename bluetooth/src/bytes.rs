//! Reading packets. Everything here came from a controller or over the
//! air, so nothing is indexed: each read says whether the bytes were
//! there, and a packet cut short simply ends the reading.

use alloc::string::String;
use core::fmt;

/// A Bluetooth address, as it's sent: least significant byte first (it's
/// written the other way round: `02:22:33:44:55:66`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Address(pub [u8; 6]);

impl Address {
    /// Reads one as it's written, `02:22:33:44:55:66`.
    pub fn parse(text: &str) -> Option<Address> {
        let mut bytes = [0u8; 6];
        let mut parts = text.split(':');
        for byte in bytes.iter_mut().rev() {
            let part = parts.next()?;
            if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            *byte = u8::from_str_radix(part, 16).ok()?;
        }
        parts.next().is_none().then_some(Address(bytes))
    }

    /// Most significant byte first, as the key functions take it.
    pub fn big_endian(&self) -> [u8; 6] {
        let mut bytes = self.0;
        bytes.reverse();
        bytes
    }

    /// Whether, as a random address, it's a resolvable private one: made
    /// from a key only paired devices know, and changed every so often (its
    /// top two bits are 01).
    pub fn is_resolvable(&self) -> bool {
        self.0[5] >> 6 == 0b01
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.big_endian();
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

/// Reads little-endian fields off the front of a packet.
#[derive(Clone, Copy)]
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { rest: bytes }
    }

    pub fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        if count > self.rest.len() {
            return None;
        }
        let (taken, rest) = self.rest.split_at(count);
        self.rest = rest;
        Some(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.array().map(|[byte]| byte)
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn u24(&mut self) -> Option<u32> {
        self.array().map(|[a, b, c]| u32::from_le_bytes([a, b, c, 0]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    /// Big-endian ones, as SDP has them.
    pub fn u16_be(&mut self) -> Option<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub fn u32_be(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    pub fn address(&mut self) -> Option<Address> {
        self.array().map(Address)
    }

    /// What hasn't been read yet.
    pub fn rest(&self) -> &'a [u8] {
        self.rest
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }
}

/// The most characters of a device's name that are kept.
pub const NAME_CHARACTERS: usize = 40;

/// A device's name as it can be shown: it's whatever the device says, so
/// it ends at the first zero byte, and characters that would break a line,
/// turn text around or not show at all are left out. Empty if nothing's
/// left.
pub fn clean_name(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end.min(248)]);
    let hidden = |c: char| {
        c.is_control() || matches!(c, '\u{FFFD}' | '\u{FEFF}' | '\u{00AD}' | '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FFF0}'..='\u{FFFB}' | '\u{E0000}'..='\u{E0FFF}')
    };
    let mut name = String::new();
    for c in text.chars().filter(|&c| !hidden(c)).map(|c| if c.is_whitespace() { ' ' } else { c }) {
        // (No leading spaces, and one at a time.)
        if c == ' ' && (name.is_empty() || name.ends_with(' ')) {
            continue;
        }
        if name.chars().count() >= NAME_CHARACTERS {
            break;
        }
        name.push(c);
    }
    name.truncate(name.trim_end().len());
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let address = Address::parse("02:22:33:44:55:66").unwrap();
        assert_eq!(address.0, [0x66, 0x55, 0x44, 0x33, 0x22, 0x02]);
        assert_eq!(std::format!("{address}"), "02:22:33:44:55:66");
        for wrong in ["", "02:22:33:44:55", "02:22:33:44:55:66:77", "02:22:33:44:55:6g", "+2:22:33:44:55:66", "2:22:33:44:55:66"] {
            assert_eq!(Address::parse(wrong), None, "{wrong}");
        }
        assert!(Address::parse("42:22:33:44:55:66").unwrap().is_resolvable());
        assert!(!Address::parse("c2:22:33:44:55:66").unwrap().is_resolvable());
    }

    #[test]
    fn reads_only_what_is_there() {
        let mut reader = Reader::new(&[1, 2, 3, 4]);
        assert_eq!(reader.u16(), Some(0x0201));
        assert_eq!(reader.u24(), None);
        assert_eq!((reader.u16_be(), reader.u8(), reader.is_empty()), (Some(0x0304), None, true));
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(clean_name(b"Travel Mouse\0\0junk"), "Travel Mouse");
        assert_eq!(clean_name(b"  two\r\n lines\x1B[2J "), "two lines[2J");
        // Right-to-left override, zero-width space, broken UTF-8.
        assert_eq!(clean_name("a\u{202E}b\u{200B}c".as_bytes()), "abc");
        assert_eq!(clean_name(&[0xFF, 0xFE, b'x', 0xC3]), "x");
        assert_eq!(clean_name(&[b'm'; 300]).len(), NAME_CHARACTERS);
        assert_eq!(clean_name(b"\0"), "");
        assert_eq!(clean_name("Größe 日本".as_bytes()), "Größe 日本");
    }
}
