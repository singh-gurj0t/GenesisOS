//! DEFLATE (RFC 1951), the compression in PNG, ZIP and gzip, and the zlib
//! wrapper PNG puts round it (RFC 1950). Bits come 64 at a time, and
//! Huffman codes up to 10 bits long are found with one table lookup (the
//! longer, rarer ones a bit at a time, the way zlib's "puff" does).

use alloc::vec::Vec;

use crate::Result;

const DAMAGED: &str = "the compressed data is damaged";

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// Bits not yet used, the next lowest. Above `count` it may hold copies
    /// of the next bytes (refills OR them in again, unchanged).
    buffer: u64,
    count: u32,
}

impl Bits<'_> {
    /// Fills the buffer to at least 56 bits, or as far as the data goes.
    #[inline]
    fn refill(&mut self) {
        if let Some(word) = self.data.get(self.at..self.at + 8) {
            self.buffer |= u64::from_le_bytes([word[0], word[1], word[2], word[3], word[4], word[5], word[6], word[7]]) << self.count;
            let bytes = (63 - self.count) / 8;
            self.at += bytes as usize;
            self.count += bytes * 8;
        } else {
            while self.count <= 56 && self.at < self.data.len() {
                self.buffer |= (self.data[self.at] as u64) << self.count;
                self.at += 1;
                self.count += 8;
            }
        }
    }

    #[inline]
    fn bits(&mut self, n: u32) -> Result<u32> {
        if self.count < n {
            self.refill();
            if self.count < n {
                return Err("the compressed data ends early");
            }
        }
        let value = (self.buffer & ((1u64 << n) - 1)) as u32;
        self.buffer >>= n;
        self.count -= n;
        Ok(value)
    }

    /// Skips to the next whole byte.
    fn align(&mut self) {
        let extra = self.count % 8;
        self.buffer >>= extra;
        self.count -= extra;
    }
}

/// Code lengths up to this many bits are looked up in one go.
const FAST: u32 = 10;

/// A canonical Huffman code: how many codes of each length, the symbols in
/// code order, and a table from the next FAST bits to the symbol and its
/// length (0 where the code is longer, or isn't used).
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
    table: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Huffman {
        let mut counts = [0u16; 16];
        for &length in lengths {
            counts[length as usize] += 1;
        }
        counts[0] = 0;
        let mut offsets = [0u16; 16];
        for length in 1..15 {
            offsets[length + 1] = offsets[length] + counts[length];
        }
        let mut symbols = alloc::vec![0u16; lengths.len()];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length != 0 {
                symbols[offsets[length as usize] as usize] = symbol as u16;
                offsets[length as usize] += 1;
            }
        }
        // Codes are sent first bit first, so the table is indexed by the
        // code reversed.
        let mut table = alloc::vec![0u16; 1 << FAST];
        let (mut code, mut index) = (0u32, 0usize);
        for length in 1..=FAST {
            for _ in 0..counts[length as usize] {
                let Some(&symbol) = symbols.get(index) else { break };
                let mut i = (code.reverse_bits() >> (32 - length)) as usize;
                while i < 1 << FAST {
                    table[i] = symbol << 4 | length as u16;
                    i += 1 << length;
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        Huffman { counts, symbols, table }
    }

    #[inline]
    fn decode(&self, bits: &mut Bits) -> Result<u16> {
        if bits.count < 15 {
            bits.refill();
        }
        let entry = self.table[(bits.buffer & ((1 << FAST) - 1)) as usize];
        let length = (entry & 15) as u32;
        if length != 0 && length <= bits.count {
            bits.buffer >>= length;
            bits.count -= length;
            return Ok(entry >> 4);
        }
        self.decode_slowly(bits)
    }

    /// A bit at a time: for codes longer than FAST bits, and damage.
    fn decode_slowly(&self, bits: &mut Bits) -> Result<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for length in 1..16 {
            code |= bits.bits(1)? as i32;
            let count = self.counts[length] as i32;
            if code - first < count {
                return self.symbols.get((index + code - first) as usize).copied().ok_or(DAMAGED);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(DAMAGED)
    }
}

const LENGTH_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LENGTH_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DISTANCE_BASE: [u16; 30] =
    [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DISTANCE_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
/// The order code length codes come in.
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// Decompresses raw DEFLATE data, giving up past `limit` bytes.
pub fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut bits = Bits { data, at: 0, buffer: 0, count: 0 };
    // Most data packs to a third or a quarter of its size.
    let mut out = Vec::with_capacity(data.len().saturating_mul(4).min(limit).min(64 << 20));
    loop {
        let last = bits.bits(1)? == 1;
        match bits.bits(2)? {
            0 => {
                bits.align();
                let length = bits.bits(16)?;
                let inverse = bits.bits(16)?;
                if length != !inverse & 0xFFFF {
                    return Err(DAMAGED);
                }
                // Whole bytes still in the buffer, then straight from the
                // data.
                let mut left = length as usize;
                while left > 0 && bits.count >= 8 {
                    out.push(bits.bits(8)? as u8);
                    left -= 1;
                }
                if left > 0 {
                    bits.buffer = 0;
                    let bytes = data.get(bits.at..bits.at + left).ok_or("the compressed data ends early")?;
                    out.extend_from_slice(bytes);
                    bits.at += left;
                }
                if out.len() > limit {
                    return Err("the picture is bigger than it says");
                }
            }
            1 => {
                let mut lengths = [0u8; 288];
                lengths[..144].fill(8);
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                lengths[280..].fill(8);
                block(&mut bits, &mut out, &Huffman::new(&lengths), &Huffman::new(&[5; 30]), limit)?;
            }
            2 => {
                let literals = bits.bits(5)? as usize + 257;
                let distances = bits.bits(5)? as usize + 1;
                let code_lengths = bits.bits(4)? as usize + 4;
                let mut lengths = [0u8; 19];
                for &position in &ORDER[..code_lengths] {
                    lengths[position] = bits.bits(3)? as u8;
                }
                let codes = Huffman::new(&lengths);
                let mut lengths = alloc::vec![0u8; literals + distances];
                let mut i = 0;
                while i < lengths.len() {
                    let symbol = codes.decode(&mut bits)?;
                    let (value, repeat) = match symbol {
                        0..=15 => (symbol as u8, 1),
                        16 => (*lengths.get(i.wrapping_sub(1)).ok_or(DAMAGED)?, 3 + bits.bits(2)? as usize),
                        17 => (0, 3 + bits.bits(3)? as usize),
                        _ => (0, 11 + bits.bits(7)? as usize),
                    };
                    if i + repeat > lengths.len() {
                        return Err(DAMAGED);
                    }
                    lengths[i..i + repeat].fill(value);
                    i += repeat;
                }
                block(&mut bits, &mut out, &Huffman::new(&lengths[..literals]), &Huffman::new(&lengths[literals..]), limit)?;
            }
            _ => return Err(DAMAGED),
        }
        if last {
            return Ok(out);
        }
    }
}

/// One compressed block, with its literal/length and distance codes.
fn block(bits: &mut Bits, out: &mut Vec<u8>, literals: &Huffman, distances: &Huffman, limit: usize) -> Result<()> {
    loop {
        let symbol = literals.decode(bits)? as usize;
        if symbol < 256 {
            if out.len() >= limit {
                return Err("the picture is bigger than it says");
            }
            out.push(symbol as u8);
            continue;
        }
        if symbol == 256 {
            return Ok(());
        }
        let index = symbol - 257;
        let length = *LENGTH_BASE.get(index).ok_or(DAMAGED)? as usize + bits.bits(*LENGTH_EXTRA.get(index).unwrap_or(&0) as u32)? as usize;
        let code = distances.decode(bits)? as usize;
        let distance = *DISTANCE_BASE.get(code).ok_or(DAMAGED)? as usize + bits.bits(*DISTANCE_EXTRA.get(code).unwrap_or(&0) as u32)? as usize;
        if distance > out.len() {
            return Err(DAMAGED);
        }
        if out.len() + length > limit {
            return Err("the picture is bigger than it says");
        }
        let start = out.len() - distance;
        if distance == 1 {
            let byte = out[start];
            out.resize(out.len() + length, byte);
        } else {
            // A copy that overlaps what it makes repeats `distance` bytes:
            // copied in whole repeats, which double each time.
            let mut done = 0;
            while done < length {
                let n = (distance + done).min(length - done);
                out.extend_from_within(start..start + n);
                done += n;
            }
        }
    }
}

/// Decompresses zlib data (a two-byte header, DEFLATE, then a checksum).
pub fn zlib(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    match data {
        [method, flags, rest @ ..] if method & 0x0F == 8 && ((*method as u16) << 8 | *flags as u16) % 31 == 0 && flags & 0x20 == 0 => inflate(rest, limit),
        _ => Err("the compressed data isn't zlib"),
    }
}

/// A gzip file's contents (RFC 1952), as web servers send compressed pages:
/// a header (which may carry a name, a comment and extra fields), then
/// DEFLATE data, then a checksum and the size (not needed here).
pub fn gzip(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    const SHORT: &str = "the compressed data ends early";
    if data.len() < 18 || data[..3] != [0x1F, 0x8B, 8] {
        return Err("the compressed data isn't gzip");
    }
    let flags = data[3];
    let mut at = 10;
    if flags & 4 != 0 {
        let extra = data.get(at..at + 2).ok_or(SHORT)?;
        at += 2 + (extra[0] as usize | (extra[1] as usize) << 8);
    }
    // The file's name, then a comment: each ends with a zero byte.
    for flag in [8, 16] {
        if flags & flag != 0 {
            at += data.get(at..).and_then(|rest| rest.iter().position(|&b| b == 0)).ok_or(SHORT)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    inflate(data.get(at..).ok_or(SHORT)?, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_files() {
        // Python's gzip, with the file's name in the header.
        let file = [
            0x1f, 0x8b, 0x08, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0x70, 0x61, 0x67, 0x65, 0x2e, 0x68, 0x74, 0x6d, 0x6c, 0x00, 0xb3, 0x29, 0xb0,
            0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0xd7, 0x51, 0xc8, 0x40, 0xa2, 0x14, 0xd2, 0x8a, 0xf2, 0x73, 0x15, 0x12, 0x15, 0xd2, 0xab, 0x32, 0x0b, 0x0a,
            0x52, 0x53, 0x14, 0x0a, 0x12, 0xd3, 0x53, 0x15, 0x6d, 0xf4, 0x0b, 0xec, 0x00, 0xe5, 0x9c, 0x6a, 0xd4, 0x2f, 0x00, 0x00, 0x00,
        ];
        assert_eq!(gzip(&file, 1000).unwrap(), b"<p>Hello, hello, hello from a gzipped page!</p>");
        assert!(gzip(&file[..12], 1000).is_err());
        assert!(gzip(b"<p>not compressed at all</p>", 1000).is_err());
    }

    #[test]
    fn stored_fixed_and_dynamic_blocks() {
        // A stored block: "hi".
        assert_eq!(inflate(&[0x01, 0x02, 0x00, 0xFD, 0xFF, b'h', b'i'], 100).unwrap(), b"hi");
        // zlib's own compression of a repetitive line (fixed codes, with
        // back-references), made with Python's zlib.compress.
        let compressed = [
            0x78, 0xda, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0xd1, 0x51, 0xc8, 0x20, 0x86, 0x03, 0x00, 0xd3, 0x11, 0x12, 0x55,
        ];
        let text = zlib(&compressed, 1000).unwrap();
        assert_eq!(core::str::from_utf8(&text).unwrap(), "hello world, hello world, hello world, hello world");
        // A longer one, with every byte value in it.
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/");
        let original = std::fs::read(alloc::format!("{folder}text.raw")).unwrap();
        let packed = std::fs::read(alloc::format!("{folder}text.zlib")).unwrap();
        assert_eq!(zlib(&packed, 10_000).unwrap(), original);
        // Damage is noticed, not trusted.
        assert!(zlib(&compressed[..10], 1000).is_err());
        assert!(zlib(&compressed, 10).is_err());
    }
}
