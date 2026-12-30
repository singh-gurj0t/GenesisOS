//! Reading plain bits: the f(n), uvlc(), le(n), leb128(), su(n) and ns(n)
//! descriptors of the specification (section 4.10), for OBU and frame
//! headers.

use crate::Result;

pub struct BitReader<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> BitReader<'a> {
        BitReader { data, pos: 0 }
    }

    /// get_position(): bits read so far.
    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn byte_pos(&self) -> usize {
        self.pos.div_ceil(8)
    }

    fn bit(&mut self) -> Result<u32> {
        let byte = *self.data.get(self.pos >> 3).ok_or("a header runs past the end of its data")?;
        let b = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(b as u32)
    }

    /// f(n), n <= 32.
    pub fn f(&mut self, n: u32) -> Result<u32> {
        let mut x: u64 = 0;
        for _ in 0..n {
            x = (x << 1) | self.bit()? as u64;
        }
        Ok(x as u32)
    }

    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.bit()? != 0)
    }

    pub fn uvlc(&mut self) -> Result<u32> {
        let mut leading = 0;
        loop {
            if self.bit()? != 0 {
                break;
            }
            leading += 1;
            if leading > 64 {
                return Err("a uvlc value is too long");
            }
        }
        if leading >= 32 {
            return Ok(u32::MAX);
        }
        let v = self.f(leading)?;
        Ok(((v as u64) + (1u64 << leading) - 1) as u32)
    }

    pub fn le(&mut self, n: u32) -> Result<u64> {
        let mut t = 0u64;
        for i in 0..n {
            t |= (self.f(8)? as u64) << (i * 8);
        }
        Ok(t)
    }

    pub fn leb128(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for i in 0..8 {
            let b = self.f(8)? as u64;
            value |= (b & 0x7f) << (i * 7);
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("a leb128 value is too long")
    }

    pub fn su(&mut self, n: u32) -> Result<i32> {
        let v = self.f(n)? as i64;
        let sign = 1i64 << (n - 1);
        Ok(if v & sign != 0 { (v - 2 * sign) as i32 } else { v as i32 })
    }

    pub fn ns(&mut self, n: u32) -> Result<u32> {
        if n <= 1 {
            return Ok(0);
        }
        let w = 32 - n.leading_zeros(); // FloorLog2(n) + 1
        let m = (1u32 << w) - n;
        let v = self.f(w - 1)?;
        if v < m {
            return Ok(v);
        }
        let extra = self.f(1)?;
        Ok((v << 1) - m + extra)
    }

    pub fn byte_alignment(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }

    pub fn skip_bits(&mut self, n: usize) {
        self.pos += n;
    }
}

/// Reads a leb128 from the start of `data`: (value, bytes used).
pub fn leb128(data: &[u8]) -> Result<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let b = *data.get(i).ok_or("a size runs past the end of the data")? as u64;
        value |= (b & 0x7f) << (i * 7);
        if b & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    Err("a leb128 value is too long")
}
