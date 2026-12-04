//! Stream filters (ISO 32000-1, 7.4): FlateDecode (with PNG and TIFF
//! predictors), LZWDecode, ASCIIHexDecode, ASCII85Decode and
//! RunLengthDecode. Image codecs (DCTDecode, JPXDecode...) stop the chain:
//! what's left is the picture's own file.

use alloc::vec::Vec;

use crate::object::{Dict, Object, hex, is_white};

/// The most a stream may decode to.
pub const LIMIT: usize = 256 << 20;

/// An image codec a stream ends with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Jpeg,
    Other,
}

/// Decodes `data` through `filters` (with their `params`); stops at an
/// image codec and says which.
pub fn decode(mut data: Vec<u8>, filters: &[&[u8]], params: &[Option<&Dict>]) -> Result<(Vec<u8>, Option<Codec>), &'static str> {
    for (i, &filter) in filters.iter().enumerate() {
        let param = params.get(i).copied().flatten();
        data = match filter {
            b"FlateDecode" | b"Fl" => predict(inflate(&data)?, param)?,
            b"LZWDecode" | b"LZW" => {
                let early = param.and_then(|p| p.get(b"EarlyChange")).and_then(Object::as_i64).unwrap_or(1) != 0;
                predict(lzw(&data, early)?, param)?
            }
            b"ASCIIHexDecode" | b"AHx" => ascii_hex(&data),
            b"ASCII85Decode" | b"A85" => ascii85(&data),
            b"RunLengthDecode" | b"RL" => run_length(&data),
            b"DCTDecode" | b"DCT" => return Ok((data, Some(Codec::Jpeg))),
            b"Crypt" => data,
            _ => return Ok((data, Some(Codec::Other))),
        };
    }
    Ok((data, None))
}

fn inflate(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    // zlib, as it should be; some streams are raw deflate, or damaged at the
    // end (keep what came out).
    genesis_image::inflate::zlib(data, LIMIT).or_else(|_| genesis_image::inflate::inflate(data.get(2..).unwrap_or(&[]), LIMIT)).or_else(|_| genesis_image::inflate::inflate(data, LIMIT))
}

/// Undoes a PNG (10 and up) or TIFF (2) predictor.
fn predict(data: Vec<u8>, params: Option<&Dict>) -> Result<Vec<u8>, &'static str> {
    let Some(p) = params else { return Ok(data) };
    let get = |k: &[u8], default: i64| p.get(k).and_then(Object::as_i64).unwrap_or(default);
    let predictor = get(b"Predictor", 1);
    if predictor < 2 {
        return Ok(data);
    }
    let colors = get(b"Colors", 1).clamp(1, 32) as usize;
    let bits = get(b"BitsPerComponent", 8).clamp(1, 16) as usize;
    let columns = get(b"Columns", 1).clamp(1, 1 << 20) as usize;
    let bpp = (colors * bits).div_ceil(8);
    let row = (colors * bits * columns).div_ceil(8);
    if predictor == 2 {
        // TIFF: each byte (8-bit samples only here) less the one a pixel before.
        let mut out = data;
        if bits == 8 {
            for line in out.chunks_mut(row) {
                for i in bpp..line.len() {
                    line[i] = line[i].wrapping_add(line[i - bpp]);
                }
            }
        }
        return Ok(out);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut previous = alloc::vec![0u8; row];
    for line in data.chunks(row + 1) {
        if line.len() < 2 {
            break;
        }
        let (kind, raw) = (line[0], &line[1..]);
        let mut current = alloc::vec![0u8; row];
        current[..raw.len()].copy_from_slice(raw);
        for i in 0..row {
            let a = if i >= bpp { current[i - bpp] } else { 0 };
            let b = previous[i];
            let c = if i >= bpp { previous[i - bpp] } else { 0 };
            current[i] = current[i].wrapping_add(match kind {
                1 => a,
                2 => b,
                3 => ((a as u16 + b as u16) / 2) as u8,
                4 => {
                    let p = a as i16 + b as i16 - c as i16;
                    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
                    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
                }
                _ => 0,
            });
        }
        out.extend_from_slice(&current);
        previous = current;
    }
    Ok(out)
}

fn ascii_hex(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high = None;
    for &b in data {
        if b == b'>' {
            break;
        }
        if let Some(v) = hex(b) {
            match high.take() {
                None => high = Some(v),
                Some(h) => out.push(h << 4 | v),
            }
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    out
}

fn ascii85(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 4 / 5);
    let (mut group, mut count) = (0u64, 0);
    let data = data.strip_prefix(b"<~").unwrap_or(data);
    for &b in data {
        match b {
            b'~' => break,
            b'z' if count == 0 => out.extend_from_slice(&[0; 4]),
            b'!'..=b'u' => {
                group = group * 85 + (b - b'!') as u64;
                count += 1;
                if count == 5 {
                    out.extend_from_slice(&(group as u32).to_be_bytes());
                    (group, count) = (0, 0);
                }
            }
            _ => {}
        }
    }
    if count > 1 {
        for _ in count..5 {
            group = group * 85 + 84;
        }
        out.extend_from_slice(&(group as u32).to_be_bytes()[..count - 1]);
    }
    out
}

fn run_length(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let n = data[i] as usize;
        i += 1;
        match n {
            0..=127 => {
                let end = (i + n + 1).min(data.len());
                out.extend_from_slice(&data[i..end]);
                i = end;
            }
            128 => break,
            _ => {
                if let Some(&b) = data.get(i) {
                    out.extend(core::iter::repeat_n(b, 257 - n));
                }
                i += 1;
            }
        }
    }
    out
}

fn lzw(data: &[u8], early: bool) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    let mut table: Vec<(u16, u8)> = Vec::new(); // (prefix code, last byte)
    let reset = |table: &mut Vec<(u16, u8)>| {
        table.clear();
        for b in 0..=255u16 {
            table.push((u16::MAX, b as u8));
        }
        table.push((0, 0)); // 256: clear
        table.push((0, 0)); // 257: end
    };
    reset(&mut table);
    let (mut bits, mut at, mut previous): (u32, usize, Option<u16>) = (9, 0, None);
    let expand = |table: &Vec<(u16, u8)>, mut code: u16, buffer: &mut Vec<u8>| {
        buffer.clear();
        while code != u16::MAX && (code as usize) < table.len() && buffer.len() < 4096 {
            let (prefix, byte) = table[code as usize];
            buffer.push(byte);
            code = prefix;
        }
        buffer.reverse();
    };
    let mut word = Vec::new();
    loop {
        // The next code, `bits` long.
        let mut code = 0u32;
        for _ in 0..bits {
            let Some(&byte) = data.get(at / 8) else { return Ok(out) };
            code = code << 1 | ((byte >> (7 - at % 8)) & 1) as u32;
            at += 1;
        }
        match code {
            256 => {
                reset(&mut table);
                bits = 9;
                previous = None;
                continue;
            }
            257 => return Ok(out),
            _ => {}
        }
        let code = code as u16;
        if (code as usize) < table.len() {
            expand(&table, code, &mut word);
            if let Some(p) = previous {
                table.push((p, word[0]));
            }
        } else if let Some(p) = previous {
            expand(&table, p, &mut word);
            let first = word[0];
            word.push(first);
            table.push((p, first));
        } else {
            return Err("damaged LZW data");
        }
        out.extend_from_slice(&word);
        if out.len() > LIMIT {
            return Err("an LZW stream too big");
        }
        previous = Some(code);
        let size = table.len() + early as usize;
        bits = if size >= 2048 { 12 } else if size >= 1024 { 11 } else if size >= 512 { 10 } else { 9 };
    }
}

/// Whether `b` ends a line or is space (for streams' data starting).
pub fn is_space(b: u8) -> bool {
    is_white(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_filters() {
        assert_eq!(ascii_hex(b"48 65 6c6C 6f>"), b"Hello");
        assert_eq!(ascii85(b"<~87cURD]i,\"Ebo80~>"), b"Hello World!");
        assert_eq!(run_length(&[2, b'a', b'b', b'c', 254, b'x', 128]), b"abcxxx");
    }

    #[test]
    fn lzw_example() {
        // ISO 32000-1's example: "-----A---B" with EarlyChange.
        let data = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(lzw(&data, true).unwrap(), b"-----A---B");
    }
}
