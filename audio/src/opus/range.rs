//! The range decoder (RFC 6716 section 4.1), which every other part of
//! Opus reads its symbols through. Symbols come from the front of the
//! frame; "raw" bits (CELT's fine energy and PVQ refinements) from the
//! back.

const SYM_BITS: u32 = 8;
const CODE_BITS: u32 = 32;
const SYM_MAX: u32 = (1 << SYM_BITS) - 1;
const CODE_TOP: u32 = 1 << (CODE_BITS - 1);
const CODE_BOT: u32 = CODE_TOP >> SYM_BITS;
const CODE_EXTRA: u32 = (CODE_BITS - 2) % SYM_BITS + 1;
const WINDOW_SIZE: i32 = 32;
/// Bits of an unsigned integer's top part that go through the range coder.
const UINT_BITS: i32 = 8;
/// Fractional bit counts are in eighths.
pub const BITRES: i32 = 3;

/// The number of bits needed to write `x` (0 for 0).
#[inline]
pub fn ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

pub struct RangeDecoder<'a> {
    buf: &'a [u8],
    /// Bytes read from the end, for raw bits.
    end_offs: u32,
    end_window: u32,
    nend_bits: i32,
    nbits_total: i32,
    offs: u32,
    rng: u32,
    val: u32,
    ext: u32,
    rem: i32,
    pub error: bool,
    storage: u32,
}

impl<'a> RangeDecoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        let mut dec = RangeDecoder {
            buf,
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            nbits_total: (CODE_BITS + 1 - ((CODE_BITS - CODE_EXTRA) / SYM_BITS) * SYM_BITS) as i32,
            offs: 0,
            rng: 1 << CODE_EXTRA,
            val: 0,
            ext: 0,
            rem: 0,
            error: false,
            storage: buf.len() as u32,
        };
        dec.rem = dec.read_byte();
        dec.val = dec.rng - 1 - (dec.rem as u32 >> (SYM_BITS - CODE_EXTRA));
        dec.normalize();
        dec
    }

    /// The buffer's length as the decoder sees it (CELT can shrink it).
    pub fn storage(&self) -> u32 {
        self.storage
    }

    /// Pretends the frame is `bytes` long (hybrid mode hands the end of a
    /// frame to CELT after SILK; CELT may also be told the frame is
    /// shorter than the packet).
    pub fn shrink(&mut self, bytes: u32) {
        self.storage = bytes.min(self.buf.len() as u32);
    }

    /// The final range, which the encoder also reports, so tests can
    /// check every symbol was read just as it was written.
    pub fn range(&self) -> u32 {
        self.rng
    }

    fn read_byte(&mut self) -> i32 {
        if self.offs < self.storage {
            let b = self.buf[self.offs as usize];
            self.offs += 1;
            b as i32
        } else {
            0
        }
    }

    fn read_byte_from_end(&mut self) -> i32 {
        if self.end_offs < self.storage {
            self.end_offs += 1;
            self.buf[(self.storage - self.end_offs) as usize] as i32
        } else {
            0
        }
    }

    fn normalize(&mut self) {
        while self.rng <= CODE_BOT {
            self.nbits_total += SYM_BITS as i32;
            self.rng <<= SYM_BITS;
            let sym = self.rem;
            self.rem = self.read_byte();
            let sym = ((sym << SYM_BITS) | self.rem) >> (SYM_BITS - CODE_EXTRA);
            self.val = ((self.val << SYM_BITS).wrapping_add(SYM_MAX & !(sym as u32))) & (CODE_TOP - 1);
        }
    }

    /// Bits used so far, rounded up.
    #[inline]
    pub fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng)
    }

    /// Pretends `bits` bits have been read (CELT's silence flag).
    pub fn skip_to(&mut self, bits: i32) {
        self.nbits_total += bits - self.tell();
    }

    /// Bits used so far, in eighths, rounded up.
    pub fn tell_frac(&self) -> u32 {
        let nbits = (self.nbits_total as u32) << BITRES;
        let mut l = ilog(self.rng);
        let mut r = self.rng >> (l - 16);
        for _ in 0..BITRES {
            r = r * r >> 15;
            let b = (r >> 16) as i32;
            l = l << 1 | b;
            r >>= b;
        }
        nbits.wrapping_sub(l as u32)
    }

    /// The first half of decoding a symbol with total frequency `ft`.
    pub fn decode(&mut self, ft: u32) -> u32 {
        self.ext = self.rng / ft;
        let s = self.val / self.ext;
        ft - (s + 1).min(ft)
    }

    pub fn decode_bin(&mut self, bits: u32) -> u32 {
        self.ext = self.rng >> bits;
        let s = self.val / self.ext;
        (1u32 << bits) - (s + 1).min(1 << bits)
    }

    /// The second half: the symbol covered [fl, fh) out of ft.
    pub fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        let s = self.ext.wrapping_mul(ft - fh);
        self.val = self.val.wrapping_sub(s);
        self.rng = if fl > 0 { self.ext.wrapping_mul(fh - fl) } else { self.rng.wrapping_sub(s) };
        self.normalize();
    }

    /// A bit that is one with probability 1/2^logp.
    pub fn bit_logp(&mut self, logp: u32) -> bool {
        let r = self.rng;
        let d = self.val;
        let s = r >> logp;
        let ret = d < s;
        if !ret {
            self.val = d - s;
        }
        self.rng = if ret { s } else { r - s };
        self.normalize();
        ret
    }

    /// A symbol from an "inverse" cumulative table with 2^ftb total.
    pub fn icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        let mut s = self.rng;
        let d = self.val;
        let r = s >> ftb;
        let mut ret = 0usize;
        let mut t;
        loop {
            t = s;
            s = r.wrapping_mul(icdf[ret] as u32);
            if d >= s {
                break;
            }
            ret += 1;
        }
        self.val = d - s;
        self.rng = t - s;
        self.normalize();
        ret
    }

    pub fn icdf16(&mut self, icdf: &[u16], ftb: u32) -> usize {
        let mut s = self.rng;
        let d = self.val;
        let r = s >> ftb;
        let mut ret = 0usize;
        let mut t;
        loop {
            t = s;
            s = r.wrapping_mul(icdf[ret] as u32);
            if d >= s {
                break;
            }
            ret += 1;
        }
        self.val = d - s;
        self.rng = t - s;
        self.normalize();
        ret
    }

    /// A whole number in [0, ft).
    pub fn uint(&mut self, ft: u32) -> u32 {
        let ft = ft - 1;
        let mut ftb = ilog(ft);
        if ftb > UINT_BITS {
            ftb -= UINT_BITS;
            let top = (ft >> ftb) + 1;
            let s = self.decode(top);
            self.update(s, s + 1, top);
            let t = s << ftb | self.bits(ftb as u32);
            if t <= ft {
                return t;
            }
            self.error = true;
            ft
        } else {
            let ft = ft + 1;
            let s = self.decode(ft);
            self.update(s, s + 1, ft);
            s
        }
    }

    /// Raw bits from the end of the frame.
    pub fn bits(&mut self, bits: u32) -> u32 {
        let mut window = self.end_window;
        let mut available = self.nend_bits;
        if (available as u32) < bits {
            loop {
                window |= (self.read_byte_from_end() as u32) << available;
                available += SYM_BITS as i32;
                if available > WINDOW_SIZE - SYM_BITS as i32 {
                    break;
                }
            }
        }
        let ret = if bits == 32 { window } else { window & ((1u32 << bits) - 1) };
        window = if bits == 32 { 0 } else { window >> bits };
        available -= bits as i32;
        self.end_window = window;
        self.nend_bits = available;
        self.nbits_total += bits as i32;
        ret
    }
}
