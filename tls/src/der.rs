//! Reading DER, the binary encoding (of ASN.1) that certificates and
//! signatures are written in: a tag byte, a length, then the contents.

pub const BOOLEAN: u8 = 0x01;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const UTC_TIME: u8 = 0x17;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const SEQUENCE: u8 = 0x30;

/// Reads values one after another from some DER.
#[derive(Clone, Copy)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// The next value: its tag, its contents, and all of it (tag and length
    /// included).
    pub fn next(&mut self) -> Option<(u8, &'a [u8], &'a [u8])> {
        let tag = *self.data.first()?;
        let first = *self.data.get(1)?;
        let (length, header) = if first < 0x80 {
            (first as usize, 2)
        } else {
            let count = (first & 0x7F) as usize;
            if count == 0 || count > 4 {
                return None;
            }
            let bytes = self.data.get(2..2 + count)?;
            (bytes.iter().fold(0usize, |length, &b| length << 8 | b as usize), 2 + count)
        };
        let whole = self.data.get(..header.checked_add(length)?)?;
        self.data = &self.data[whole.len()..];
        Some((tag, &whole[header..], whole))
    }

    /// The next value's contents, if it has tag `tag`.
    pub fn expect(&mut self, tag: u8) -> Option<&'a [u8]> {
        match self.next()? {
            (found, contents, _) if found == tag => Some(contents),
            _ => None,
        }
    }

    /// The next value, if it has tag `tag`; otherwise nothing is read.
    pub fn optional(&mut self, tag: u8) -> Option<&'a [u8]> {
        if self.data.first() == Some(&tag) { self.expect(tag) } else { None }
    }

    /// The next value's contents if it's a SEQUENCE, as a reader.
    pub fn sequence(&mut self) -> Option<Reader<'a>> {
        self.expect(SEQUENCE).map(Reader::new)
    }

    /// An INTEGER's bytes without the sign byte DER adds before a top bit.
    pub fn unsigned(&mut self) -> Option<&'a [u8]> {
        let bytes = self.expect(INTEGER)?;
        match bytes {
            [0, rest @ ..] if !rest.is_empty() => Some(rest),
            [first, ..] if first & 0x80 != 0 => None, // negative
            _ => Some(bytes),
        }
    }

    /// A BIT STRING's bytes (which here always use whole bytes).
    pub fn bits(&mut self) -> Option<&'a [u8]> {
        match self.expect(BIT_STRING)? {
            [0, rest @ ..] => Some(rest),
            _ => None,
        }
    }
}
