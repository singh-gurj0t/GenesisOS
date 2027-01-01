//! Reading big-endian numbers out of font tables. Every read is checked:
//! past the end of the data it gives 0 (or an empty slice), so a damaged
//! font draws wrongly but never crashes anything.

/// A view of part of a font file.
#[derive(Clone, Copy, Default)]
pub struct Data<'a>(pub &'a [u8]);

impl<'a> Data<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn u8(&self, at: usize) -> u8 {
        self.0.get(at).copied().unwrap_or(0)
    }

    #[inline]
    pub fn i8(&self, at: usize) -> i8 {
        self.u8(at) as i8
    }

    #[inline]
    pub fn u16(&self, at: usize) -> u16 {
        match self.0.get(at..at.saturating_add(2)) {
            Some(b) => u16::from_be_bytes([b[0], b[1]]),
            None => 0,
        }
    }

    #[inline]
    pub fn i16(&self, at: usize) -> i16 {
        self.u16(at) as i16
    }

    #[inline]
    pub fn u24(&self, at: usize) -> u32 {
        match self.0.get(at..at.saturating_add(3)) {
            Some(b) => u32::from_be_bytes([0, b[0], b[1], b[2]]),
            None => 0,
        }
    }

    #[inline]
    pub fn u32(&self, at: usize) -> u32 {
        match self.0.get(at..at.saturating_add(4)) {
            Some(b) => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            None => 0,
        }
    }

    #[inline]
    pub fn i32(&self, at: usize) -> i32 {
        self.u32(at) as i32
    }

    /// Everything from `at` on.
    #[inline]
    pub fn from(&self, at: usize) -> Data<'a> {
        Data(self.0.get(at..).unwrap_or(&[]))
    }

    /// `len` bytes from `at` (fewer if the data ends first).
    #[inline]
    pub fn range(&self, at: usize, len: usize) -> Data<'a> {
        let start = at.min(self.0.len());
        let end = at.saturating_add(len).min(self.0.len());
        Data(&self.0[start..end])
    }

    /// The data at a 16-bit offset stored at `at` (empty for offset 0,
    /// which means "none" in OpenType's layout tables).
    #[inline]
    pub fn offset16(&self, at: usize) -> Data<'a> {
        match self.u16(at) {
            0 => Data(&[]),
            offset => self.from(offset as usize),
        }
    }

    /// The same for a 32-bit offset.
    #[inline]
    pub fn offset32(&self, at: usize) -> Data<'a> {
        match self.u32(at) {
            0 => Data(&[]),
            offset => self.from(offset as usize),
        }
    }
}

/// An OpenType tag (`b"GSUB"`) as a number.
pub const fn tag(t: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*t)
}
