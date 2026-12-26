//! Bare CFF fonts (Adobe Technical Note 5176), as PDFs embed them
//! (FontFile3 /Type1C and /CIDFontType0C): which glyph has which name (or
//! CID), the font's own encoding, and the font wrapped in a minimal
//! OpenType file so genesis-text draws its outlines.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::encoding_tables::{CFF_STANDARD_STRINGS, STANDARD_NAMES};

pub struct Cff {
    pub glyph_count: usize,
    /// Each glyph's name (simple fonts) or CID (CID-keyed ones).
    pub names: Vec<String>,
    pub cids: Option<Vec<u16>>,
    /// The font's own encoding: each code's glyph (0: none).
    pub builtin: [u16; 256],
    pub units_per_em: u16,
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn u8(&self, at: usize) -> Option<usize> {
        self.0.get(at).map(|&b| b as usize)
    }

    fn u16(&self, at: usize) -> Option<usize> {
        Some(self.u8(at)? << 8 | self.u8(at + 1)?)
    }

    fn offset(&self, at: usize, size: usize) -> Option<usize> {
        (0..size).try_fold(0usize, |v, i| Some(v << 8 | self.u8(at + i)?))
    }

    /// An INDEX at `at`: its items' ranges, and where it ends.
    fn index(&self, at: usize) -> Option<(Vec<(usize, usize)>, usize)> {
        let count = self.u16(at)?;
        if count == 0 {
            return Some((Vec::new(), at + 2));
        }
        let size = self.u8(at + 2)?;
        let offsets_at = at + 3;
        let data = offsets_at + (count + 1) * size - 1;
        let mut items = Vec::with_capacity(count);
        for i in 0..count {
            let (a, b) = (self.offset(offsets_at + i * size, size)?, self.offset(offsets_at + (i + 1) * size, size)?);
            items.push((data + a, data + b));
        }
        let end = data + self.offset(offsets_at + count * size, size)?;
        Some((items, end))
    }
}

/// A Top DICT's operators and their operands.
fn dict(data: &[u8]) -> Vec<(u16, Vec<f32>)> {
    let mut out = Vec::new();
    let mut operands = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b = data[i] as i32;
        i += 1;
        match b {
            0..=21 => {
                let op = if b == 12 {
                    i += 1;
                    1200 + *data.get(i - 1).unwrap_or(&0) as u16
                } else {
                    b as u16
                };
                out.push((op, core::mem::take(&mut operands)));
            }
            28 => {
                operands.push(i16::from_be_bytes([*data.get(i).unwrap_or(&0), *data.get(i + 1).unwrap_or(&0)]) as f32);
                i += 2;
            }
            29 => {
                let v = data.get(i..i + 4).map_or(0, |b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                operands.push(v as f32);
                i += 4;
            }
            30 => {
                // A real number, in nibbles.
                let mut text = String::new();
                'number: while i < data.len() {
                    let byte = data[i];
                    i += 1;
                    for nibble in [byte >> 4, byte & 15] {
                        match nibble {
                            0..=9 => text.push((b'0' + nibble) as char),
                            0xA => text.push('.'),
                            0xB => text.push('E'),
                            0xC => text.push_str("E-"),
                            0xE => text.push('-'),
                            0xF => break 'number,
                            _ => {}
                        }
                    }
                }
                operands.push(parse_real(&text));
            }
            32..=246 => operands.push((b - 139) as f32),
            247..=250 => {
                operands.push(((b - 247) * 256 + *data.get(i).unwrap_or(&0) as i32 + 108) as f32);
                i += 1;
            }
            251..=254 => {
                operands.push((-(b - 251) * 256 - *data.get(i).unwrap_or(&0) as i32 - 108) as f32);
                i += 1;
            }
            _ => {}
        }
    }
    out
}

/// A decimal number like "0.001" or "1E-3", without a maths library.
fn parse_real(text: &str) -> f32 {
    let (mantissa, exponent) = match text.split_once('E') {
        Some((m, e)) => (m, e.parse::<i32>().unwrap_or(0)),
        None => (text, 0),
    };
    let negative = mantissa.starts_with('-');
    let digits = mantissa.trim_start_matches('-');
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let mut value = whole.parse::<f64>().unwrap_or(0.0);
    let mut scale = 0.1f64;
    for c in fraction.chars() {
        value += c.to_digit(10).unwrap_or(0) as f64 * scale;
        scale /= 10.0;
    }
    for _ in 0..exponent.unsigned_abs().min(30) {
        value = if exponent > 0 { value * 10.0 } else { value / 10.0 };
    }
    (if negative { -value } else { value }) as f32
}

pub fn parse(data: &[u8]) -> Option<Cff> {
    let r = Reader(data);
    let header = r.u8(2)?;
    let (_, after_names) = r.index(header)?;
    let (top, after_top) = r.index(after_names)?;
    let (strings, _) = r.index(after_top)?;
    let &(a, b) = top.first()?;
    let top = dict(data.get(a..b)?);
    let get = |op: u16| top.iter().find(|(o, _)| *o == op).map(|(_, v)| v.clone());
    let charstrings = get(17)?.first().copied()? as usize;
    let (glyphs, _) = r.index(charstrings)?;
    let glyph_count = glyphs.len();
    let cid_keyed = get(1230).is_some();
    let matrix = get(1207).unwrap_or_default();
    let units_per_em = match matrix.first() {
        Some(&m) if m > 0.0 => ((1.0 / m) + 0.5) as u16,
        _ => 1000,
    };
    let sid_name = |sid: usize| -> String {
        if sid < 391 {
            String::from(CFF_STANDARD_STRINGS[sid])
        } else {
            strings.get(sid - 391).and_then(|&(a, b)| data.get(a..b)).map(|s| String::from_utf8_lossy(s).into_owned()).unwrap_or_default()
        }
    };
    // The charset: each glyph's SID (or CID), glyph 0 being .notdef.
    let mut ids = vec![0usize; glyph_count];
    match get(15).and_then(|v| v.first().copied()).unwrap_or(0.0) as usize {
        0 => {
            // ISOAdobe: glyph n is SID n.
            for (gid, id) in ids.iter_mut().enumerate() {
                *id = gid;
            }
        }
        1 | 2 => {}
        offset => {
            let format = r.u8(offset)?;
            let mut at = offset + 1;
            let mut gid = 1;
            match format {
                0 => {
                    while gid < glyph_count {
                        ids[gid] = r.u16(at)?;
                        at += 2;
                        gid += 1;
                    }
                }
                1 | 2 => {
                    while gid < glyph_count {
                        let first = r.u16(at)?;
                        let left = if format == 1 { r.u8(at + 2)? } else { r.u16(at + 2)? };
                        at += if format == 1 { 3 } else { 4 };
                        for k in 0..=left {
                            if gid >= glyph_count {
                                break;
                            }
                            ids[gid] = first + k;
                            gid += 1;
                        }
                    }
                }
                _ => return None,
            }
        }
    }
    let (names, cids) = if cid_keyed { (Vec::new(), Some(ids.iter().map(|&i| i as u16).collect())) } else { (ids.iter().map(|&sid| sid_name(sid)).collect::<Vec<String>>(), None) };
    // The font's own encoding.
    let mut builtin = [0u16; 256];
    if !cid_keyed {
        let by_name = |name: &str| names.iter().position(|n| n == name).unwrap_or(0) as u16;
        match get(16).and_then(|v| v.first().copied()).unwrap_or(0.0) as usize {
            0 => {
                for (code, slot) in builtin.iter_mut().enumerate() {
                    if !STANDARD_NAMES[code].is_empty() {
                        *slot = by_name(STANDARD_NAMES[code]);
                    }
                }
            }
            1 => {}
            offset => {
                let format = r.u8(offset)?;
                let mut at = offset + 1;
                match format & 0x7F {
                    0 => {
                        let count = r.u8(at)?;
                        for gid in 1..=count {
                            builtin[r.u8(at + gid)?] = gid as u16;
                        }
                        at += 1 + count;
                    }
                    1 => {
                        let ranges = r.u8(at)?;
                        let mut gid = 1;
                        for k in 0..ranges {
                            let (first, left) = (r.u8(at + 1 + 2 * k)?, r.u8(at + 2 + 2 * k)?);
                            for slot in &mut builtin[first..=(first + left).min(255)] {
                                *slot = gid;
                                gid += 1;
                            }
                        }
                        at += 1 + 2 * ranges;
                    }
                    _ => {}
                }
                if format & 0x80 != 0 {
                    let count = r.u8(at)?;
                    for k in 0..count {
                        let code = r.u8(at + 1 + 3 * k)?;
                        let sid = r.u16(at + 2 + 3 * k)?;
                        builtin[code] = by_name(&sid_name(sid));
                    }
                }
            }
        }
    }
    Some(Cff { glyph_count, names, cids, builtin, units_per_em })
}

impl Cff {
    /// The glyph a name draws (0: none).
    pub fn glyph(&self, name: &str) -> u16 {
        self.names.iter().position(|n| n == name).unwrap_or(0) as u16
    }
}

/// The CFF data in a minimal OpenType file (head, hhea, hmtx, maxp), for
/// genesis-text to read its outlines.
pub fn wrap(data: &[u8], cff: &Cff) -> Vec<u8> {
    let n = cff.glyph_count.max(1) as u16;
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&cff.units_per_em.to_be_bytes());
    head[46..48].copy_from_slice(&8u16.to_be_bytes());
    head[48..50].copy_from_slice(&2i16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    let em = cff.units_per_em as i16;
    hhea[4..6].copy_from_slice(&(em * 4 / 5).to_be_bytes());
    hhea[6..8].copy_from_slice(&(-em / 5).to_be_bytes());
    hhea[10..12].copy_from_slice(&cff.units_per_em.to_be_bytes());
    hhea[18..20].copy_from_slice(&1i16.to_be_bytes());
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
    let mut hmtx = vec![0u8; 4 + 2 * (n as usize - 1)];
    hmtx[0..2].copy_from_slice(&cff.units_per_em.to_be_bytes());
    let mut maxp = vec![0u8; 6];
    maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&n.to_be_bytes());
    let tables: [(&[u8; 4], &[u8]); 5] = [(b"CFF ", data), (b"head", &head), (b"hhea", &hhea), (b"hmtx", &hmtx), (b"maxp", &maxp)];
    let mut out = Vec::new();
    out.extend_from_slice(b"OTTO");
    out.extend_from_slice(&5u16.to_be_bytes());
    out.extend_from_slice(&[0, 64, 0, 2, 0, 16]);
    let mut offset = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, table) in tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(table.len() as u32).to_be_bytes());
        body.extend_from_slice(table);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * tables.len() + body.len();
    }
    out.extend_from_slice(&body);
    out
}
