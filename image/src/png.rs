//! PNG (ISO/IEC 15948): every colour type and bit depth, palettes and
//! their transparency, and Adam7 interlacing. The image data is zlib, each
//! row first "filtered" (stored as its difference from its neighbours).

use alloc::vec;
use alloc::vec::Vec;

use crate::{Image, Result, check_size, inflate};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Adam7's passes: where each starts, and its steps across and down.
const PASSES: [(usize, usize, usize, usize); 7] = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];

struct Header {
    width: usize,
    height: usize,
    depth: u8,
    /// 0 grey, 2 RGB, 3 palette, 4 grey and alpha, 6 RGBA.
    color: u8,
    interlaced: bool,
}

impl Header {
    fn channels(&self) -> usize {
        match self.color {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    /// Bytes in a row `width` pixels wide (after its filter byte).
    fn row_bytes(&self, width: usize) -> usize {
        (width * self.channels() * self.depth as usize).div_ceil(8)
    }

    /// Bytes from one pixel to the next, for filtering (at least 1).
    fn pixel_bytes(&self) -> usize {
        (self.channels() * self.depth as usize).div_ceil(8)
    }
}

pub fn decode(data: &[u8]) -> Result<Image> {
    if data.get(..8) != Some(&SIGNATURE) {
        return Err("it isn't a PNG picture");
    }
    let mut header = None;
    let mut palette: Vec<u32> = Vec::new();
    // tRNS: alpha for palette entries, or the colour (as samples) that's
    // see-through.
    let mut alpha: Vec<u8> = Vec::new();
    let mut transparent: Option<[u16; 3]> = None;
    let mut compressed = Vec::new();
    let mut at = 8;
    while at + 8 <= data.len() {
        let length = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let kind = &data[at + 4..at + 8];
        let body = data.get(at + 8..at + 8 + length).ok_or("the picture is cut short")?;
        at += 12 + length;
        let word = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
        match kind {
            b"IHDR" if length >= 13 => {
                let read = |i: usize| u32::from_be_bytes(body[i..i + 4].try_into().unwrap()) as usize;
                let h = Header { width: read(0), height: read(4), depth: body[8], color: body[9], interlaced: body[12] == 1 };
                let valid_depth = match h.color {
                    0 => matches!(h.depth, 1 | 2 | 4 | 8 | 16),
                    3 => matches!(h.depth, 1 | 2 | 4 | 8),
                    2 | 4 | 6 => matches!(h.depth, 8 | 16),
                    _ => false,
                };
                if !valid_depth || body[10] != 0 || body[11] != 0 {
                    return Err("the PNG picture is of a kind that doesn't exist");
                }
                check_size(h.width, h.height)?;
                header = Some(h);
            }
            b"PLTE" => palette = body.chunks(3).filter(|c| c.len() == 3).map(|c| 0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).collect(),
            b"tRNS" => match header.as_ref().map(|h| h.color) {
                Some(3) => alpha = body.to_vec(),
                Some(0) if length >= 2 => transparent = Some([word(0); 3]),
                Some(2) if length >= 6 => transparent = Some([word(0), word(2), word(4)]),
                _ => {}
            },
            b"IDAT" => compressed.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
    }
    let header = header.ok_or("the PNG picture has no header")?;
    for (entry, &a) in palette.iter_mut().zip(&alpha) {
        *entry = (*entry & 0xFF_FFFF) | (a as u32) << 24;
    }

    // Every row (of every pass) and its filter byte.
    let passes: Vec<(usize, usize, usize, usize)> = if header.interlaced { PASSES.to_vec() } else { vec![(0, 0, 1, 1)] };
    let expected: usize = passes
        .iter()
        .map(|&(x0, y0, dx, dy)| {
            let (w, h) = ((header.width + dx - 1 - x0) / dx, (header.height + dy - 1 - y0) / dy);
            if w == 0 || h == 0 { 0 } else { (header.row_bytes(w) + 1) * h }
        })
        .sum();
    let raw = inflate::zlib(&compressed, expected + 1024)?;
    if raw.len() < expected {
        return Err("the picture is cut short");
    }

    let mut pixels = vec![0u32; header.width * header.height];
    let mut at = 0;
    for (x0, y0, dx, dy) in passes {
        let (w, h) = ((header.width + dx - 1 - x0) / dx, (header.height + dy - 1 - y0) / dy);
        if w == 0 || h == 0 {
            continue;
        }
        let row_bytes = header.row_bytes(w);
        let rows = unfilter(&raw[at..at + (row_bytes + 1) * h], row_bytes, h, header.pixel_bytes())?;
        at += (row_bytes + 1) * h;
        for (row_index, row) in rows.chunks(row_bytes).enumerate() {
            let y = y0 + row_index * dy;
            for column in 0..w {
                let x = x0 + column * dx;
                pixels[y * header.width + x] = pixel(&header, row, column, &palette, transparent);
            }
        }
    }
    Ok(Image { width: header.width, height: header.height, pixels })
}

/// Undoes each row's filter. Returns the rows, without their filter bytes.
fn unfilter(data: &[u8], row_bytes: usize, rows: usize, bpp: usize) -> Result<Vec<u8>> {
    let mut out = vec![0u8; row_bytes * rows];
    for y in 0..rows {
        let filter = data[y * (row_bytes + 1)];
        let line = &data[y * (row_bytes + 1) + 1..(y + 1) * (row_bytes + 1)];
        let (done, rest) = out.split_at_mut(y * row_bytes);
        let above = if y > 0 { &done[(y - 1) * row_bytes..] } else { &[][..] };
        let current = &mut rest[..row_bytes];
        for i in 0..row_bytes {
            let a = if i >= bpp { current[i - bpp] as i16 } else { 0 };
            let b = above.get(i).map_or(0, |&v| v as i16);
            let c = if i >= bpp { above.get(i - bpp).map_or(0, |&v| v as i16) } else { 0 };
            let predicted = match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 => {
                    // Paeth: whichever neighbour is nearest a + b - c.
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
                }
                _ => return Err("the PNG picture is damaged"),
            };
            current[i] = line[i].wrapping_add(predicted as u8);
        }
    }
    Ok(out)
}

/// Pixel `x` of a row, as 0xAARRGGBB.
fn pixel(header: &Header, row: &[u8], x: usize, palette: &[u32], transparent: Option<[u16; 3]>) -> u32 {
    let depth = header.depth as usize;
    // Sample `i` of the pixel, at full precision.
    let sample = |i: usize| -> u16 {
        let index = x * header.channels() + i;
        match depth {
            16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
            8 => row[index] as u16,
            _ => {
                let bit = index * depth;
                ((row[bit / 8] >> (8 - depth - bit % 8)) & ((1 << depth) - 1)) as u16
            }
        }
    };
    // As 8 bits.
    let scale = |value: u16| -> u32 {
        match depth {
            16 => (value >> 8) as u32,
            8 => value as u32,
            _ => value as u32 * 255 / ((1 << depth) - 1),
        }
    };
    let rgba = |r: u32, g: u32, b: u32, a: u32| a << 24 | r << 16 | g << 8 | b;
    match header.color {
        0 => {
            let v = sample(0);
            let a = if transparent.is_some_and(|t| t[0] == v) { 0 } else { 255 };
            rgba(scale(v), scale(v), scale(v), a)
        }
        2 => {
            let (r, g, b) = (sample(0), sample(1), sample(2));
            let a = if transparent == Some([r, g, b]) { 0 } else { 255 };
            rgba(scale(r), scale(g), scale(b), a)
        }
        3 => palette.get(sample(0) as usize).copied().unwrap_or(0xFF00_0000),
        4 => rgba(scale(sample(0)), scale(sample(0)), scale(sample(0)), scale(sample(1))),
        _ => rgba(scale(sample(0)), scale(sample(1)), scale(sample(2)), scale(sample(3))),
    }
}

#[cfg(test)]
mod tests {
    use crate::testing::check;

    #[test]
    fn every_kind_of_png() {
        for name in ["rgba.png", "rgb-interlaced.png", "gray-alpha.png", "gray.png", "gray1.png", "gray16.png", "palette.png", "palette4.png"] {
            check(name, 0.0, 0);
        }
    }
}
