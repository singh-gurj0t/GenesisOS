//! GIF: the first frame, with its see-through colour and interlacing. The
//! pixels are palette indexes, compressed with LZW.

use alloc::vec;
use alloc::vec::Vec;

use crate::{Image, Result, check_size};

pub fn decode(data: &[u8]) -> Result<Image> {
    const DAMAGED: &str = "the GIF picture is damaged";
    if !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) || data.len() < 13 {
        return Err("it isn't a GIF picture");
    }
    let word = |at: usize| -> Result<usize> { Ok(u16::from_le_bytes(data.get(at..at + 2).ok_or(DAMAGED)?.try_into().unwrap()) as usize) };
    let (width, height) = (word(6)?, word(8)?);
    check_size(width, height)?;
    let flags = data[10];
    let mut at = 13;
    let read_palette = |at: &mut usize, flags: u8| -> Result<Vec<u32>> {
        let size = 2usize << (flags & 7);
        let bytes = data.get(*at..*at + size * 3).ok_or(DAMAGED)?;
        *at += size * 3;
        Ok(bytes.chunks(3).map(|c| 0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).collect())
    };
    let global = if flags & 0x80 != 0 { read_palette(&mut at, flags)? } else { Vec::new() };
    let mut transparent: Option<u8> = None;
    loop {
        match *data.get(at).ok_or(DAMAGED)? {
            // An extension: a graphic control one says which colour is
            // see-through; the rest are skipped.
            0x21 => {
                let label = *data.get(at + 1).ok_or(DAMAGED)?;
                if label == 0xF9 && data.get(at + 2) == Some(&4) {
                    let packed = *data.get(at + 3).ok_or(DAMAGED)?;
                    if packed & 1 != 0 {
                        transparent = data.get(at + 6).copied();
                    }
                }
                at += 2;
                at = skip_blocks(data, at)?;
            }
            // The first image.
            0x2C => {
                let (left, top, w, h) = (word(at + 1)?, word(at + 3)?, word(at + 5)?, word(at + 7)?);
                let packed = *data.get(at + 9).ok_or(DAMAGED)?;
                at += 10;
                let palette = if packed & 0x80 != 0 { read_palette(&mut at, packed)? } else { global.clone() };
                let minimum = *data.get(at).ok_or(DAMAGED)?;
                at += 1;
                let mut compressed = Vec::new();
                loop {
                    let size = *data.get(at).ok_or(DAMAGED)? as usize;
                    at += 1;
                    if size == 0 {
                        break;
                    }
                    compressed.extend_from_slice(data.get(at..at + size).ok_or(DAMAGED)?);
                    at += size;
                }
                let indexes = lzw(&compressed, minimum, w * h)?;
                // Interlaced rows come every 8th from 0, every 8th from 4,
                // every 4th from 2, then every 2nd from 1.
                let order: Vec<usize> = if packed & 0x40 != 0 {
                    [(0, 8), (4, 8), (2, 4), (1, 2)].iter().flat_map(|&(start, step)| (start..h).step_by(step)).collect()
                } else {
                    (0..h).collect()
                };
                let mut pixels = vec![0u32; width * height];
                for (row, &y) in order.iter().enumerate() {
                    for x in 0..w {
                        let (cx, cy) = (left + x, top + y);
                        if cx >= width || cy >= height {
                            continue;
                        }
                        let index = indexes.get(row * w + x).copied().unwrap_or(0);
                        if Some(index) != transparent {
                            pixels[cy * width + cx] = palette.get(index as usize).copied().unwrap_or(0xFF00_0000);
                        }
                    }
                }
                return Ok(Image { width, height, pixels });
            }
            _ => return Err(DAMAGED),
        }
    }
}

/// Skips a run of data sub-blocks; returns where it ends.
fn skip_blocks(data: &[u8], mut at: usize) -> Result<usize> {
    loop {
        let size = *data.get(at).ok_or("the GIF picture is damaged")? as usize;
        at += 1 + size;
        if size == 0 {
            return Ok(at);
        }
    }
}

/// GIF's LZW: codes of growing width, from `minimum` + 1 bits up to 12.
fn lzw(data: &[u8], minimum: u8, count: usize) -> Result<Vec<u8>> {
    if !(1..=11).contains(&minimum) {
        return Err("the GIF picture is damaged");
    }
    let clear = 1usize << minimum;
    let end = clear + 1;
    // Each code's previous code and last byte; its first byte, for speed.
    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut first = vec![0u8; 4096];
    for i in 0..clear {
        suffix[i] = i as u8;
        first[i] = i as u8;
    }
    let mut out = Vec::with_capacity(count);
    let (mut next, mut width) = (end + 1, minimum as u32 + 1);
    let mut previous: Option<usize> = None;
    let (mut buffer, mut bits, mut at) = (0u32, 0u32, 0usize);
    let mut stack = Vec::with_capacity(4096);
    while out.len() < count {
        while bits < width {
            let Some(&byte) = data.get(at) else { return Ok(pad(out, count)) };
            buffer |= (byte as u32) << bits;
            bits += 8;
            at += 1;
        }
        let code = (buffer & ((1 << width) - 1)) as usize;
        buffer >>= width;
        bits -= width;
        if code == clear {
            next = end + 1;
            width = minimum as u32 + 1;
            previous = None;
            continue;
        }
        if code == end {
            break;
        }
        let Some(last) = previous else {
            out.push(suffix[code.min(clear - 1)]);
            previous = Some(code.min(clear - 1));
            continue;
        };
        // A code not yet made is the last string plus its own first byte.
        let (mut walk, extra) = if code < next { (code, None) } else if code == next { (last, Some(first[last])) } else { return Err("the GIF picture is damaged") };
        stack.clear();
        if let Some(byte) = extra {
            stack.push(byte);
        }
        loop {
            stack.push(suffix[walk]);
            if walk < clear {
                break;
            }
            walk = prefix[walk] as usize;
        }
        out.extend(stack.iter().rev());
        if next < 4096 {
            prefix[next] = last as u16;
            suffix[next] = *stack.last().unwrap();
            first[next] = first[last];
            next += 1;
            if next == 1 << width && width < 12 {
                width += 1;
            }
        }
        previous = Some(code);
    }
    Ok(pad(out, count))
}

fn pad(mut out: Vec<u8>, count: usize) -> Vec<u8> {
    out.resize(count, 0);
    out
}

#[cfg(test)]
mod tests {
    use crate::testing::check;

    #[test]
    fn gifs() {
        check("plain.gif", 0.0, 0);
        check("interlaced.gif", 0.0, 0);
    }
}
