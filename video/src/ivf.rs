//! IVF, the simple container libvpx's tools write: a 32-byte header, then
//! each frame as a 12-byte header (its size and timestamp) and its data.

use crate::Result;

pub struct Ivf<'a> {
    data: &'a [u8],
    pos: usize,
    pub fourcc: [u8; 4],
    pub width: u16,
    pub height: u16,
    /// Timestamps are in units of `timebase_num / timebase_den` seconds.
    pub timebase_num: u32,
    pub timebase_den: u32,
}

pub struct IvfFrame<'a> {
    pub timestamp: u64,
    pub data: &'a [u8],
}

impl<'a> Ivf<'a> {
    pub fn new(data: &'a [u8]) -> Result<Ivf<'a>> {
        if data.len() < 32 || &data[..4] != b"DKIF" {
            return Err("it isn't an IVF file");
        }
        let header_len = u16::from_le_bytes([data[6], data[7]]) as usize;
        if header_len < 32 || header_len > data.len() {
            return Err("the IVF header is damaged");
        }
        let u32_at = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        Ok(Ivf {
            data,
            pos: header_len,
            fourcc: data[8..12].try_into().unwrap(),
            width: u16::from_le_bytes([data[12], data[13]]),
            height: u16::from_le_bytes([data[14], data[15]]),
            timebase_den: u32_at(16),
            timebase_num: u32_at(20),
        })
    }
}

impl<'a> Iterator for Ivf<'a> {
    type Item = IvfFrame<'a>;

    fn next(&mut self) -> Option<IvfFrame<'a>> {
        let header = self.data.get(self.pos..self.pos + 12)?;
        let size = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let timestamp = u64::from_le_bytes(header[4..12].try_into().unwrap());
        let start = self.pos + 12;
        let data = self.data.get(start..start.checked_add(size)?)?;
        self.pos = start + size;
        Some(IvfFrame { timestamp, data })
    }
}
