//! Unpacking gzip (RFC 1952: the DEFLATE format of RFC 1951 in a small
//! wrapper), as the bytes arrive: web servers send pages, style sheets and
//! scripts this way when asked (`Accept-Encoding: gzip`), mostly a quarter
//! or a fifth of their size, and a page can be shown before all of it is
//! in only if it can be unpacked a piece at a time.
//!
//! [`Gunzip::feed`] takes whatever has come (any number of bytes, cut
//! anywhere) and adds what it unpacks to the output. When a piece ends in
//! the middle of something (a symbol, a block's tables), that part waits
//! for the next piece. Huffman codes are read the way zlib's `puff` reads
//! them, a bit at a time, which is small and plenty fast for pages.

use alloc::vec;
use alloc::vec::Vec;

/// How far back a match may reach.
const WINDOW: usize = 32 * 1024;
/// The most unpacked (a "zip bomb" stops here).
pub const MAX_OUTPUT: usize = 256 << 20;

const LENGTH_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LENGTH_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
/// The order a dynamic block gives its code-length code's lengths in.
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// A canonical Huffman code: how many codes of each length, and the
/// symbols in code order.
#[derive(Default, Clone)]
struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Huffman, &'static str> {
        let mut count = [0u16; 16];
        for &length in lengths {
            count[length as usize] += 1;
        }
        // Too many codes of some length for a prefix code.
        let mut left: i32 = 1;
        for &n in &count[1..] {
            left = left * 2 - n as i32;
            if left < 0 {
                return Err("a Huffman code is over-subscribed");
            }
        }
        let mut offsets = [0u16; 16];
        for length in 1..15 {
            offsets[length + 1] = offsets[length] + count[length];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (value, &length) in lengths.iter().enumerate() {
            if length != 0 {
                symbol[offsets[length as usize] as usize] = value as u16;
                offsets[length as usize] += 1;
            }
        }
        count[0] = 0;
        Ok(Huffman { count, symbol })
    }
}

/// Reads bits from the bytes come so far; `None` when they run out.
struct Bits<'a> {
    data: &'a [u8],
    /// In bits.
    at: usize,
}

impl Bits<'_> {
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut value = 0;
        for i in 0..n {
            let byte = *self.data.get(self.at / 8)?;
            value |= ((byte >> (self.at % 8)) as u32 & 1) << i;
            self.at += 1;
        }
        Some(value)
    }

    fn decode(&mut self, code: &Huffman) -> Option<Result<u16, &'static str>> {
        let (mut value, mut first, mut index) = (0i32, 0i32, 0i32);
        for length in 1..16 {
            value |= self.bits(1)? as i32;
            let count = code.count[length] as i32;
            if value - count < first {
                return Some(Ok(code.symbol[(index + value - first) as usize]));
            }
            index += count;
            first = (first + count) << 1;
            value <<= 1;
        }
        Some(Err("a code isn't in its Huffman table"))
    }

    fn align(&mut self) {
        self.at = self.at.div_ceil(8) * 8;
    }
}

enum State {
    /// The gzip header.
    Header,
    /// A block's start.
    Block,
    /// A stored block, with this many bytes to come.
    Stored(usize),
    /// A compressed block's symbols.
    Codes,
    /// The gzip trailer (CRC-32 and length).
    Trailer,
    Done,
}

/// Unpacks a gzip stream fed a piece at a time.
pub struct Gunzip {
    state: State,
    /// Bytes come and not used yet, and how many bits of the first are
    /// used.
    input: Vec<u8>,
    at: usize,
    last: bool,
    literals: Huffman,
    distances: Huffman,
    /// What was unpacked lately (for matches to copy from), and in all.
    window: Vec<u8>,
    total: usize,
}

impl Default for Gunzip {
    fn default() -> Gunzip {
        Gunzip::new()
    }
}

impl Gunzip {
    pub fn new() -> Gunzip {
        Gunzip { state: State::Header, input: Vec::new(), at: 0, last: false, literals: Huffman::default(), distances: Huffman::default(), window: Vec::new(), total: 0 }
    }

    /// Whether the whole stream has been unpacked.
    pub fn finished(&self) -> bool {
        matches!(self.state, State::Done)
    }

    fn emit(&mut self, byte: u8, out: &mut Vec<u8>) {
        out.push(byte);
        self.window.push(byte);
    }

    /// Takes the next piece of the stream; adds what it unpacks to `out`.
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
        self.input.extend_from_slice(data);
        let result = self.run(out);
        // What's used of the input, and of the window, goes.
        let used = self.at / 8;
        self.input.drain(..used);
        self.at -= used * 8;
        if self.window.len() > 2 * WINDOW {
            let surplus = self.window.len() - WINDOW;
            self.window.drain(..surplus);
        }
        result
    }

    fn run(&mut self, out: &mut Vec<u8>) -> Result<(), &'static str> {
        loop {
            let start = out.len();
            let progressed = match self.state {
                State::Header => self.header()?,
                State::Block => self.block()?,
                State::Stored(left) => self.stored(left, out),
                State::Codes => self.codes(out)?,
                State::Trailer => {
                    let data = &self.input[self.at / 8..];
                    if data.len() < 8 {
                        false
                    } else {
                        let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                        if size != self.total as u32 {
                            return Err("the unpacked length isn't what the gzip trailer says");
                        }
                        self.at += 64;
                        self.state = State::Done;
                        true
                    }
                }
                State::Done => return Ok(()),
            };
            if self.total > MAX_OUTPUT {
                return Err("it unpacks to far too much");
            }
            if !progressed && out.len() == start {
                return Ok(());
            }
        }
    }

    /// The gzip header: whether it was all here.
    fn header(&mut self) -> Result<bool, &'static str> {
        let data = &self.input[self.at / 8..];
        if data.len() < 10 {
            return Ok(false);
        }
        if data[0] != 0x1F || data[1] != 0x8B || data[2] != 8 {
            return Err("that isn't gzip");
        }
        let flags = data[3];
        let mut at = 10;
        if flags & 4 != 0 {
            let Some(extra) = data.get(at..at + 2) else { return Ok(false) };
            at += 2 + u16::from_le_bytes([extra[0], extra[1]]) as usize;
        }
        for flag in [8, 16] {
            if flags & flag != 0 {
                let Some(end) = data.get(at..).and_then(|rest| rest.iter().position(|&b| b == 0)) else { return Ok(false) };
                at += end + 1;
            }
        }
        if flags & 2 != 0 {
            at += 2;
        }
        if data.len() < at {
            return Ok(false);
        }
        self.at += at * 8;
        self.state = State::Block;
        Ok(true)
    }

    /// A block's header (and tables): whether it was all here.
    fn block(&mut self) -> Result<bool, &'static str> {
        let mut bits = Bits { data: &self.input, at: self.at };
        let Some(header) = bits.bits(3) else { return Ok(false) };
        let last = header & 1 == 1;
        match header >> 1 {
            0 => {
                bits.align();
                let at = bits.at / 8;
                let Some(lengths) = self.input.get(at..at + 4) else { return Ok(false) };
                let length = u16::from_le_bytes([lengths[0], lengths[1]]);
                if length != !u16::from_le_bytes([lengths[2], lengths[3]]) {
                    return Err("a stored block's length doesn't match its check");
                }
                self.at = (at + 4) * 8;
                self.state = State::Stored(length as usize);
            }
            1 => {
                let mut lengths = [0u8; 288];
                lengths[..144].fill(8);
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                lengths[280..].fill(8);
                self.literals = Huffman::new(&lengths)?;
                self.distances = Huffman::new(&[5u8; 30])?;
                self.at = bits.at;
                self.state = State::Codes;
            }
            2 => {
                let Some(tables) = dynamic_tables(&mut bits) else { return Ok(false) };
                let (literals, distances) = tables?;
                self.literals = literals;
                self.distances = distances;
                self.at = bits.at;
                self.state = State::Codes;
            }
            _ => return Err("a block has a type that doesn't exist"),
        }
        self.last = last;
        Ok(true)
    }

    fn end_of_block(&mut self) {
        self.state = if self.last {
            // (The trailer starts on a byte.)
            self.at = self.at.div_ceil(8) * 8;
            State::Trailer
        } else {
            State::Block
        };
    }

    /// Copies out what's come of a stored block. Returns whether it got
    /// anywhere.
    fn stored(&mut self, left: usize, out: &mut Vec<u8>) -> bool {
        let at = self.at / 8;
        let take = left.min(self.input.len() - at);
        for i in 0..take {
            let byte = self.input[at + i];
            self.emit(byte, out);
        }
        self.total += take;
        self.at += take * 8;
        if take == left {
            self.end_of_block();
            return true;
        }
        self.state = State::Stored(left - take);
        take > 0
    }

    /// Unpacks a compressed block's symbols until the input runs out (or
    /// the block ends). Returns whether the block ended.
    fn codes(&mut self, out: &mut Vec<u8>) -> Result<bool, &'static str> {
        loop {
            let mut bits = Bits { data: &self.input, at: self.at };
            let Some(symbol) = bits.decode(&self.literals) else { return Ok(false) };
            let symbol = symbol?;
            if symbol < 256 {
                self.at = bits.at;
                self.emit(symbol as u8, out);
                self.total += 1;
                continue;
            }
            if symbol == 256 {
                self.at = bits.at;
                self.end_of_block();
                return Ok(true);
            }
            let which = (symbol - 257) as usize;
            if which >= 29 {
                return Err("a length code that doesn't exist");
            }
            let Some(extra) = bits.bits(LENGTH_EXTRA[which] as u32) else { return Ok(false) };
            let length = LENGTH_BASE[which] as usize + extra as usize;
            let Some(code) = bits.decode(&self.distances) else { return Ok(false) };
            let code = code? as usize;
            if code >= 30 {
                return Err("a distance code that doesn't exist");
            }
            let Some(extra) = bits.bits(DIST_EXTRA[code] as u32) else { return Ok(false) };
            let distance = DIST_BASE[code] as usize + extra as usize;
            if distance > self.window.len() {
                return Err("a match reaches back before the start");
            }
            self.at = bits.at;
            let from = self.window.len() - distance;
            for i in 0..length {
                let byte = self.window[from + i];
                self.emit(byte, out);
            }
            self.total += length;
        }
    }
}

/// A dynamic block's literal/length and distance codes (`None` if its
/// tables aren't all here yet).
fn dynamic_tables(bits: &mut Bits) -> Option<Result<(Huffman, Huffman), &'static str>> {
    let literals = bits.bits(5)? as usize + 257;
    let distances = bits.bits(5)? as usize + 1;
    let code_lengths = bits.bits(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        return Some(Err("a dynamic block has too many codes"));
    }
    let mut lengths = [0u8; 19];
    for &slot in &ORDER[..code_lengths] {
        lengths[slot] = bits.bits(3)? as u8;
    }
    let lengths_code = match Huffman::new(&lengths) {
        Ok(code) => code,
        Err(why) => return Some(Err(why)),
    };
    let mut all = vec![0u8; literals + distances];
    let mut at = 0;
    while at < all.len() {
        let symbol = match bits.decode(&lengths_code)? {
            Ok(symbol) => symbol,
            Err(why) => return Some(Err(why)),
        };
        let (value, times) = match symbol {
            0..=15 => (symbol as u8, 1),
            16 => {
                if at == 0 {
                    return Some(Err("a length repeats with nothing before it"));
                }
                (all[at - 1], 3 + bits.bits(2)? as usize)
            }
            17 => (0, 3 + bits.bits(3)? as usize),
            _ => (0, 11 + bits.bits(7)? as usize),
        };
        if at + times > all.len() {
            return Some(Err("a dynamic block's lengths run over"));
        }
        all[at..at + times].fill(value);
        at += times;
    }
    if all[256] == 0 {
        return Some(Err("a dynamic block has no end code"));
    }
    let literal_code = match Huffman::new(&all[..literals]) {
        Ok(code) => code,
        Err(why) => return Some(Err(why)),
    };
    let distance_code = match Huffman::new(&all[literals..]) {
        Ok(code) => code,
        Err(why) => return Some(Err(why)),
    };
    Some(Ok((literal_code, distance_code)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::String;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    fn unpack(packed: &[u8], step: usize) -> Result<Vec<u8>, &'static str> {
        let mut gunzip = Gunzip::new();
        let mut out = Vec::new();
        for piece in packed.chunks(step) {
            gunzip.feed(piece, &mut out)?;
        }
        assert!(gunzip.finished(), "step {step}");
        Ok(out)
    }

    /// What `big` is: the text Python packed.
    fn words(n: usize) -> Vec<u8> {
        let mut out = String::new();
        for i in 0..n {
            out.push_str(&format!("word{} the quick brown fox {} jumps over the lazy dog; ", i % 97, (i * 7) % 13));
        }
        out.into_bytes()
    }

    // Made by Python's gzip module (zlib).
    const SHORT: &str = "1f8b08000000000002fff348cdc9c9d751704fcd4b2dce2c5654f040e503006ee1a5891f000000";
    const STORED: &str = "1f8b08000000000004ff014800b7ff73746f72656420626c6f636b20686572652073746f72656420626c6f636b20686572652073746f72656420626c6f636b20686572652073746f72656420626c6f636b2068657265204981364e48000000";
    const NAMED: &str = "1f8b08080000000002ff706167652e68746d6c00b329b0cb4bcc4d4db1d12fb0030059e756d30c000000";
    const BIG: &str = "1f8b08000000000002ff9ddc5d8e6b351085d1a96408c72e97ab2c4603dccb3f34345c1a183d88e7435aacf7b65a8a3e45277b39797b79fd703d7efbe6e3e3974fdf7ef9fde38bd797b79f1e5fbdfcf1b81edf7dfaf1e75f1f2fbf7f7cfdf70f7ef8fcaf3f1f1f5ebefeecf1f6cfa1717ba89e1f9ab787c6f343717ba89f1f5ab787e6f343797be83c3fb46f0fc5f34375ff42bcf39af7eda9f5fcd0b9ff57efbce8e33e8a7ce7d47d15e39dd77ddc77b1df3915d4ed9270474ab9634bbaa3a4ddd112ef3852efbc28df39a4df3929e01912f05c14f04c09786e097816bdf3b6043c8f041c97041c43028e29014750c0b124e0480a38b6041c4501474bc07124e07549c06b48c06bd2c34348c06b49c02b25e0b529e05512f06a0a781d09382f0a3887049c5302ce90807349c09912706e7afc2d09385b02ce4301ef4b02de8302de5302de4101ef2501ef9480f796807749c0bb25e07d24e0ba24e01af4096e52c01512702d0ab85202ae4d015749c0d512701d09b82f09b88704dc5302ee90807b49c09db6416c09b88b02ee9680fb50c0e79280cf9080cf94804f48c06749c02725e0b325e04bfa1db641d027387bfea5c75f7b78a0b75e09b7a95b1acf2e1acf068d6793c6b3a06e1785fb1f0be4a205f2ddf5b768fd6d5b7f0f8d67a416d3d882dc62125c4c928b497431c92ea6e1c524bd98c617417c11c617417c11c417417c11c417417c11c417417c11c417cbf862115f2ce38b457cb18c2f16f1c522be58c4178bf862115f24f145125f24f1451a5f24f1451a5f24f1451a5f24f145125f6ce28b4d7cb1892f36f1c526bed8c417dbf862135f6ce38b4d7c51c617457c51c417457c51c417457c51c417457c51c417657cd1c4176d7cd1c4176d7cd1c4174d7cd1c4174d7cd1c4174d7c71882f0ef1c531be38c417c7f8e2105f1ce30b1a7f69fba5e997965f1a7e69f7a5d9b7882dac5b1acf2e1bcf068d67d3c6b3a06e175d9d4cba3ab969fd2d5a7f9bd6df43e319a9c544b620b798061793e4621a5d4cb28b497831492f26f145105f04f145105f04f145185f04f145185f04f145185f04f1c522be58c4178bf862d9f72e882f16f1c522be58c6178bf862195f24f1451a5f24f145125f24f145125f24f145125f24f145125f6ce38b4d7cb18d2f36f1c536bed8c4179bf862135f6ce28b4d7c51c417457c51c417657c51c417657c51c417657c51c417457cd1c4174d7cd1c4174d7cd1c4174d7cd1c6174d7cd1c6174d7c718c2f0ef1c521be38c41787f8e2105f1ce20b1a7f69fbb5e997965f1b7e69f7c55bebc416d42d8d6774657dd095f54157d6075d591f74657dd895f54157d6875d591f74657dd895f5496a318d2dc82d26c1c524b998441793ec62125e4cd38b497c11c617417c11c617417c11c417417c11c417417c11c417417cb1882f96f1c522be58f8bd0be28b657cb1882f16f1c522be58c417497c91c417497c91c417697c91c417697c91c417697c91c4179bf862135f6ce28b4d7cb1892fb6fd7014f1c536bed8c417dbf8a2882fcaf8a2882f8af8a2882f8af8a2882f8af8a2882f8af8a28d2f9af8a28d2f9af8a28d2f9af8a2892f9af8a2892f9af8e2105f1ce28b437c718c2f0ef1c531be38c41736fed2f64bd32f2dbff6b33bf4f0406fbdc416d4ad8d6774657dfcff2beb7f035f79a7ff8a540000";

    #[test]
    fn unpacks_in_any_pieces() {
        for step in [1, 2, 3, 7, 64, 100_000] {
            assert_eq!(unpack(&hex(SHORT), step).unwrap(), b"Hello, Genesis! Hello, Genesis!", "fixed codes, step {step}");
            assert_eq!(unpack(&hex(STORED), step).unwrap(), b"stored block here ".repeat(4), "stored, step {step}");
            assert_eq!(unpack(&hex(NAMED), step).unwrap(), b"<p>named</p>", "a file name in the header, step {step}");
            let big = unpack(&hex(BIG), step).unwrap();
            assert_eq!(big.len(), 21642, "step {step}");
            assert_eq!(big, words(400), "dynamic codes and long matches, step {step}");
        }
    }

    #[test]
    fn shows_what_it_has_so_far() {
        // Half the stream: much of the text is out already.
        let packed = hex(BIG);
        let mut gunzip = Gunzip::new();
        let mut out = Vec::new();
        gunzip.feed(&packed[..packed.len() / 2], &mut out).unwrap();
        assert!(!gunzip.finished());
        assert!(out.len() > 5_000, "{}", out.len());
        assert_eq!(out[..], words(400)[..out.len()]);
    }

    #[test]
    fn broken_streams_are_errors() {
        assert!(unpack(b"not gzip at all", 4).is_err());
        let mut wrong_length = hex(SHORT);
        let last = wrong_length.len() - 4;
        wrong_length[last] ^= 1;
        assert!(unpack(&wrong_length, 5).is_err(), "the trailer's length is checked");
        // A block type that doesn't exist (11).
        let mut bad = hex(SHORT)[..10].to_vec();
        bad.push(0b111);
        let mut out = Vec::new();
        assert!(Gunzip::new().feed(&bad, &mut out).is_err());
    }
}
