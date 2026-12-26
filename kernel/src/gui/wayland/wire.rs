//! Wayland's messages as they travel: each starts with the object it's for
//! (a 32-bit number) and a word holding its size in bytes (the high 16
//! bits, header included) and its opcode (the low 16); then its arguments,
//! each a 32-bit word or more, in the order the protocol lists them:
//! numbers (signed, unsigned, or fixed-point with 8 bits of fraction),
//! objects (their numbers, 0 for none), strings and arrays (a length, then
//! the bytes, padded to a word; a string's length counts its 0). Open
//! files go beside the bytes (SCM_RIGHTS), in the order they're named.

use alloc::vec::Vec;

/// A message that doesn't hold what its kind says it does.
pub struct Bad;

/// The arguments of a request, read in order.
pub struct Args<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Args<'a> {
    pub fn new(data: &'a [u8]) -> Args<'a> {
        Args { data, at: 0 }
    }

    pub fn uint(&mut self) -> Result<u32, Bad> {
        let word = self.data.get(self.at..self.at + 4).ok_or(Bad)?;
        self.at += 4;
        Ok(u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
    }

    pub fn int(&mut self) -> Result<i32, Bad> {
        self.uint().map(|word| word as i32)
    }

    /// An object (or a new one's number): 0 is none.
    pub fn object(&mut self) -> Result<u32, Bad> {
        self.uint()
    }

    /// A string; `None` for a null one.
    pub fn string(&mut self) -> Result<Option<&'a str>, Bad> {
        let bytes = self.array()?;
        match bytes.split_last() {
            None => Ok(None),
            Some((0, text)) => core::str::from_utf8(text).map(Some).map_err(|_| Bad),
            Some(_) => Err(Bad),
        }
    }

    pub fn array(&mut self) -> Result<&'a [u8], Bad> {
        let length = self.uint()? as usize;
        let bytes = self.data.get(self.at..self.at.checked_add(length).ok_or(Bad)?).ok_or(Bad)?;
        self.at += length.next_multiple_of(4);
        Ok(bytes)
    }
}

/// An event being put together.
pub struct Event {
    bytes: Vec<u8>,
}

impl Event {
    pub fn new(object: u32, opcode: u16) -> Event {
        let mut bytes = Vec::with_capacity(32);
        bytes.extend_from_slice(&object.to_le_bytes());
        bytes.extend_from_slice(&(opcode as u32).to_le_bytes());
        Event { bytes }
    }

    pub fn uint(mut self, value: u32) -> Event {
        self.bytes.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn int(self, value: i32) -> Event {
        self.uint(value as u32)
    }

    pub fn string(self, text: &str) -> Event {
        let mut bytes = Vec::from(text.as_bytes());
        bytes.push(0);
        self.array(&bytes)
    }

    pub fn array(mut self, bytes: &[u8]) -> Event {
        self.bytes.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(bytes);
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        self
    }

    /// The message, its size put in.
    pub fn finish(mut self) -> Vec<u8> {
        let size = self.bytes.len() as u32;
        let word = u32::from_le_bytes([self.bytes[4], self.bytes[5], self.bytes[6], self.bytes[7]]) | size << 16;
        self.bytes[4..8].copy_from_slice(&word.to_le_bytes());
        self.bytes
    }
}
