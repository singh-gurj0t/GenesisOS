//! The symbol decoder (section 8.2): AV1's arithmetic decoder, which reads
//! symbols with adaptive cumulative distribution functions (CDFs).
//!
//! CDF arrays are kept as the specification lays them out: N + 1 values for
//! an N-symbol alphabet, increasing to 32768, then a counter of how many
//! times the CDF has adapted (which sets its adaptation rate).

pub struct SymbolDecoder<'a> {
    data: &'a [u8],
    /// The next bits to read, from the top bit down: `window_bits` of
    /// them, then zeros; `next` is the first byte not yet in the window.
    window: u64,
    window_bits: u32,
    next: usize,
    value: u32,
    range: u32,
    /// Bits still available (may go negative: padding zeros).
    max_bits: i64,
    pub disable_update: bool,
}

const EC_PROB_SHIFT: u32 = 6;
const EC_MIN_PROB: u32 = 4;

impl<'a> SymbolDecoder<'a> {
    /// init_symbol( sz ) on `data` (sz = data.len()).
    pub fn new(data: &'a [u8], disable_update: bool) -> SymbolDecoder<'a> {
        let sz = data.len();
        let mut d = SymbolDecoder {
            data,
            window: 0,
            window_bits: 0,
            next: 0,
            value: 0,
            range: 1 << 15,
            max_bits: 8 * sz as i64 - 15,
            disable_update,
        };
        let num_bits = (sz * 8).min(15) as u32;
        let buf = d.read_bits(num_bits);
        let padded = buf << (15 - num_bits);
        d.value = ((1 << 15) - 1) ^ padded;
        d
    }

    /// The next `n` (at most 32) bits of the data; zeros past its end.
    #[inline]
    fn read_bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.window_bits < n {
            // Whole bytes, while they fit below the bits still waiting.
            while self.window_bits <= 56 {
                let byte = self.data.get(self.next).copied().unwrap_or(0);
                self.window |= (byte as u64) << (56 - self.window_bits);
                self.window_bits += 8;
                self.next += 1;
            }
        }
        let x = (self.window >> (64 - n)) as u32;
        self.window <<= n;
        self.window_bits -= n;
        x
    }

    /// read_symbol( cdf ): `cdf` has N + 1 entries for N symbols.
    #[inline]
    pub fn read(&mut self, cdf: &mut [u16]) -> usize {
        let n = cdf.len() - 1;
        let mut cur = self.range;
        let mut prev;
        let mut symbol = 0usize;
        loop {
            prev = cur;
            let f = (1u32 << 15) - cdf[symbol] as u32;
            cur = ((self.range >> 8) * (f >> EC_PROB_SHIFT)) >> (7 - EC_PROB_SHIFT);
            cur += EC_MIN_PROB * (n - symbol - 1) as u32;
            if self.value >= cur {
                break;
            }
            symbol += 1;
        }
        self.range = prev - cur;
        self.value -= cur;
        self.renormalize();
        if !self.disable_update {
            let count = cdf[n];
            let rate = 3 + (count > 15) as u32 + (count > 31) as u32 + (n as u32).ilog2().min(2);
            // Below the symbol the CDF falls, from it on it rises.
            let split = symbol.min(n - 1);
            for c in &mut cdf[..split] {
                *c -= *c >> rate;
            }
            for c in &mut cdf[split..n - 1] {
                *c += ((32768 - *c as u32) >> rate) as u16;
            }
            cdf[n] += (count < 32) as u16;
        }
        symbol
    }

    fn renormalize(&mut self) {
        let bits = 15 - self.range.ilog2();
        if bits == 0 {
            return;
        }
        self.range <<= bits;
        let num_bits = (bits as i64).min(self.max_bits.max(0)) as u32;
        let new_data = self.read_bits(num_bits);
        let padded = new_data << (bits - num_bits);
        self.value = padded ^ (((self.value + 1) << bits) - 1);
        self.max_bits -= bits as i64;
    }

    /// read_bool( ): an equiprobable bit.
    pub fn read_bool(&mut self) -> bool {
        // read_symbol with the CDF {1 << 14, 1 << 15, 0}, worked through:
        // symbol 0's bound is ((range >> 8) << 7) + EC_MIN_PROB.
        let cur = ((self.range >> 8) << 7) + EC_MIN_PROB;
        let bit = if self.value >= cur {
            self.range -= cur;
            self.value -= cur;
            false
        } else {
            self.range = cur;
            true
        };
        self.renormalize();
        bit
    }

    /// read_literal( n ).
    pub fn read_literal(&mut self, n: u32) -> u32 {
        let mut x = 0;
        for _ in 0..n {
            x = 2 * x + self.read_bool() as u32;
        }
        x
    }

    /// NS( n ).
    pub fn read_ns(&mut self, n: u32) -> u32 {
        if n <= 1 {
            return 0;
        }
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.read_literal(w - 1);
        if v < m {
            return v;
        }
        let extra = self.read_literal(1);
        (v << 1) - m + extra
    }

    /// Whether more padding bits were used than a conformant stream allows
    /// (exit_symbol's requirement that SymbolMaxBits >= -14).
    pub fn overrun(&self) -> bool {
        self.max_bits < -14
    }
}
