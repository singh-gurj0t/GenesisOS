//! BMP: uncompressed, with 8 bits a pixel and a palette, or 24 or 32 bits.

use alloc::vec;
use alloc::vec::Vec;

use crate::{Image, Result, check_size};

fn u16_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as u32)
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

pub fn decode(data: &[u8]) -> Result<Image> {
    const DAMAGED: &str = "the file is damaged";
    if data.get(..2) != Some(b"BM") {
        return Err("it isn't a BMP picture");
    }
    let offset = u32_at(data, 10).ok_or(DAMAGED)? as usize;
    let header = u32_at(data, 14).ok_or(DAMAGED)? as usize;
    let width = u32_at(data, 18).ok_or(DAMAGED)? as i32;
    let height = u32_at(data, 22).ok_or(DAMAGED)? as i32;
    let bits = u16_at(data, 28).ok_or(DAMAGED)?;
    let compression = u32_at(data, 30).ok_or(DAMAGED)?;
    // 3 is "bit fields", which 32-bit pictures use with the usual layout.
    if compression != 0 && !(compression == 3 && bits == 32) {
        return Err("compressed BMP pictures aren't supported yet");
    }
    if !matches!(bits, 8 | 24 | 32) {
        return Err("only 8-, 24- and 32-bit BMP pictures are supported");
    }
    let (width, top_down) = (width.unsigned_abs() as usize, height < 0);
    let height = height.unsigned_abs() as usize;
    check_size(width, height)?;
    let palette: Vec<u32> = if bits == 8 {
        let colors = match u32_at(data, 46).unwrap_or(0) {
            0 => 256,
            n => (n as usize).min(256),
        };
        (0..colors).map(|i| u32_at(data, 14 + header + i * 4).unwrap_or(0) & 0xFF_FFFF).collect()
    } else {
        Vec::new()
    };
    let row_bytes = (width * bits as usize).div_ceil(32) * 4;
    let mut pixels = vec![0u32; width * height];
    for y in 0..height {
        let source_row = if top_down { y } else { height - 1 - y };
        let row = data.get(offset + source_row * row_bytes..offset + (source_row + 1) * row_bytes).ok_or(DAMAGED)?;
        for (x, pixel) in pixels[y * width..(y + 1) * width].iter_mut().enumerate() {
            let rgb = match bits {
                8 => palette.get(row[x] as usize).copied().unwrap_or(0),
                24 => (row[x * 3 + 2] as u32) << 16 | (row[x * 3 + 1] as u32) << 8 | row[x * 3] as u32,
                _ => (row[x * 4 + 2] as u32) << 16 | (row[x * 4 + 1] as u32) << 8 | row[x * 4] as u32,
            };
            *pixel = 0xFF00_0000 | rgb;
        }
    }
    Ok(Image { width, height, pixels })
}
