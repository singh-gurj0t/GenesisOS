//! DEFLATE compression (RFC 1951) and its zlib wrapping (RFC 1950), for
//! writing PNGs: LZ77 (repeats found through hash chains over the last
//! 32 KB) coded with the fixed Huffman codes. Not the smallest output a
//! compressor can make, but quick, and screenshots of the desktop (flat
//! colours, repeated rows) shrink a lot.

use alloc::vec;
use alloc::vec::Vec;

const WINDOW: usize = 32 * 1024;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const HASH_BITS: usize = 15;
/// How many earlier places with the same 3 bytes are tried for each
/// match: more finds longer ones, slower.
const CHAIN: usize = 24;

/// Bits written least significant first, as DEFLATE wants.
struct Bits {
    out: Vec<u8>,
    word: u64,
    count: u32,
}

impl Bits {
    fn put(&mut self, value: u32, bits: u32) {
        self.word |= (value as u64) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.out.push(self.word as u8);
            self.word >>= 8;
            self.count -= 8;
        }
    }

    /// A Huffman code: its bits go most significant first.
    fn code(&mut self, code: u32, bits: u32) {
        self.put(code.reverse_bits() >> (32 - bits), bits);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.out.push(self.word as u8);
        }
        self.out
    }
}

/// A literal byte or length code (0 to 287) in the fixed Huffman code.
fn literal(bits: &mut Bits, symbol: u32) {
    match symbol {
        0..=143 => bits.code(0x30 + symbol, 8),
        144..=255 => bits.code(0x190 + symbol - 144, 9),
        256..=279 => bits.code(symbol - 256, 7),
        _ => bits.code(0xC0 + symbol - 280, 8),
    }
}

/// Length codes' first lengths and extra bits (257 to 285).
const LENGTH_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LENGTH_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
/// Distance codes' first distances and extra bits (0 to 29).
const DISTANCE_BASE: [u16; 30] =
    [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DISTANCE_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

fn repeat(bits: &mut Bits, length: usize, distance: usize) {
    let code = LENGTH_BASE.iter().rposition(|&base| base as usize <= length).unwrap();
    literal(bits, 257 + code as u32);
    bits.put((length - LENGTH_BASE[code] as usize) as u32, LENGTH_EXTRA[code] as u32);
    let code = DISTANCE_BASE.iter().rposition(|&base| base as usize <= distance).unwrap();
    bits.code(code as u32, 5);
    bits.put((distance - DISTANCE_BASE[code] as usize) as u32, DISTANCE_EXTRA[code] as u32);
}

fn hash(data: &[u8], at: usize) -> usize {
    let value = (data[at] as u32) << 16 | (data[at + 1] as u32) << 8 | data[at + 2] as u32;
    (value.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// `data` compressed: one final block with the fixed codes.
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let mut bits = Bits { out: Vec::with_capacity(data.len() / 4 + 64), word: 0, count: 0 };
    bits.put(1, 1); // the last block
    bits.put(1, 2); // fixed Huffman codes
    // The last place each hash was seen, and (for every place in the
    // window) the place before it with the same hash.
    let mut head = vec![usize::MAX; 1 << HASH_BITS];
    let mut previous = vec![usize::MAX; WINDOW];
    let insert = |head: &mut [usize], previous: &mut [usize], at: usize| {
        if at + MIN_MATCH <= data.len() {
            let h = hash(data, at);
            previous[at % WINDOW] = head[h];
            head[h] = at;
        }
    };
    let mut at = 0;
    while at < data.len() {
        let mut best = (0, 0);
        if at + MIN_MATCH <= data.len() {
            let mut candidate = head[hash(data, at)];
            let most = (data.len() - at).min(MAX_MATCH);
            for _ in 0..CHAIN {
                if candidate == usize::MAX || at - candidate > WINDOW - 1 || candidate >= at {
                    break;
                }
                if data[candidate + best.0] == data[at + best.0] {
                    let length = data[candidate..].iter().zip(&data[at..at + most]).take_while(|(a, b)| a == b).count();
                    if length > best.0 {
                        best = (length, at - candidate);
                        if length == most {
                            break;
                        }
                    }
                }
                candidate = previous[candidate % WINDOW];
            }
        }
        if best.0 >= MIN_MATCH {
            repeat(&mut bits, best.0, best.1);
            for i in at..at + best.0 {
                insert(&mut head, &mut previous, i);
            }
            at += best.0;
        } else {
            literal(&mut bits, data[at] as u32);
            insert(&mut head, &mut previous, at);
            at += 1;
        }
    }
    literal(&mut bits, 256); // end of block
    bits.finish()
}

/// Adler-32, zlib's checksum.
fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

/// `data` compressed, in zlib's wrapping.
pub fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.extend(deflate(data));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflate;

    fn round_trip(data: &[u8]) -> usize {
        let packed = zlib(data);
        assert_eq!(inflate::zlib(&packed, data.len() + 16).unwrap(), data);
        packed.len()
    }

    #[test]
    fn compresses_and_comes_back() {
        assert_eq!(round_trip(b""), 8);
        round_trip(b"a");
        round_trip(b"hello hello hello hello");
        // Every byte value, and long runs (lengths up to 258, distances
        // across the whole window).
        let every: Vec<u8> = (0..=255).collect();
        round_trip(&every);
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..70_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        round_trip(&noise);
        let mut text = Vec::new();
        for i in 0..5000 {
            text.extend_from_slice(alloc::format!("line {} of a long text, repeating {}\n", i % 37, i % 11).as_bytes());
        }
        let size = round_trip(&text);
        assert!(size * 8 < text.len(), "{size} of {}", text.len());
        let flat = vec![7u8; 1_000_000];
        assert!(round_trip(&flat) < 10_000);
        // Repeats from just under the window's edge.
        let mut far = noise[..WINDOW - 10].to_vec();
        far.extend_from_slice(&noise[..500]);
        round_trip(&far);
    }
}
