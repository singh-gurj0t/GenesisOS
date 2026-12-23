//! VP9's two readers: plain bits for the uncompressed header, and the boolean
//! (arithmetic) decoder for everything else, which reads each bit with an
//! 8-bit probability of it being 0.

/// Reads bits most-significant first.
pub struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader { data, bit: 0 }
    }

    pub fn bit(&mut self) -> u32 {
        let byte = self.data.get(self.bit >> 3).copied().unwrap_or(0);
        let b = (byte >> (7 - (self.bit & 7))) & 1;
        self.bit += 1;
        b as u32
    }

    pub fn flag(&mut self) -> bool {
        self.bit() != 0
    }

    pub fn literal(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| (v << 1) | self.bit())
    }

    /// A magnitude of `n` bits followed by a sign bit.
    pub fn signed(&mut self, n: u32) -> i32 {
        let v = self.literal(n) as i32;
        if self.flag() { -v } else { v }
    }

    pub fn bytes_read(&self) -> usize {
        self.bit.div_ceil(8)
    }

    pub fn overran(&self) -> bool {
        self.bit > self.data.len() * 8
    }
}

/// The boolean decoder. `value` holds the not-yet-decoded bits, the next one
/// at bit 63; `bits` says how many of them are real (zeros pad the end).
pub struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u64,
    bits: i32,
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    /// Starts decoding `data`; fails if its first bit (a marker that must be
    /// 0) isn't.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        if data.is_empty() {
            return None;
        }
        let mut d = BoolDecoder { data, pos: 0, value: 0, bits: 0, range: 255 };
        d.fill();
        if d.read(128) {
            return None;
        }
        Some(d)
    }

    #[inline(always)]
    fn fill(&mut self) {
        while self.bits <= 56 {
            let byte = if self.pos < self.data.len() { self.data[self.pos] } else { 0 };
            self.pos += 1;
            self.value |= (byte as u64) << (56 - self.bits);
            self.bits += 8;
        }
    }

    /// One bit, 0 with probability `prob / 256`.
    #[inline(always)]
    pub fn read(&mut self, prob: u8) -> bool {
        if self.bits < 16 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * prob as u32) >> 8);
        let big = (split as u64) << 56;
        let bit = if self.value >= big {
            self.range -= split;
            self.value -= big;
            true
        } else {
            self.range = split;
            false
        };
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.value <<= shift;
        self.bits -= shift as i32;
        bit
    }

    #[inline(always)]
    pub fn bit(&mut self) -> u32 {
        self.read(128) as u32
    }

    pub fn literal(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| (v << 1) | self.bit())
    }

    /// Reads a symbol from a binary tree: `tree[i]` > 0 is the index of the
    /// next pair, <= 0 is a leaf holding -symbol; `probs[i / 2]` is the
    /// probability at node `i`.
    #[inline]
    pub fn tree(&mut self, tree: &[i8], probs: &[u8]) -> usize {
        let mut i = 0usize;
        loop {
            let next = tree[i + self.read(probs[i >> 1]) as usize] as i32;
            if next <= 0 {
                return (-next) as usize;
            }
            i = next as usize;
        }
    }

    /// Where libvpx considers the data used so far to end (for packets that
    /// hold several frames without a superframe index).
    pub fn end(&self) -> usize {
        // libvpx's vpx_reader_find_end leaves its window two bytes past the
        // last whole byte it consumed.
        let consumed_bits = self.pos * 8 - self.bits as usize;
        (2 + consumed_bits / 8).min(self.data.len())
    }
}
