//! EXIF's orientation: which way up a picture is meant to be shown. Phones
//! and cameras store a photo as the sensor saw it and say in its EXIF data
//! how to turn it, so a photo taken with the phone on its side says "turn
//! me a quarter". JPEG keeps EXIF in an APP1 segment, PNG in an `eXIf`
//! chunk and WebP in an `EXIF` chunk; in each it's a small TIFF structure,
//! whose first directory may have the Orientation tag (0x0112).

use crate::Image;
use alloc::vec;

/// The orientation `data`'s EXIF gives, as EXIF numbers them: 1 as
/// stored; 2 mirrored left to right; 3 turned half way; 4 mirrored top to
/// bottom; 5 mirrored along the top-left to bottom-right diagonal; 6 to be
/// turned a quarter clockwise; 7 mirrored along the other diagonal; 8 to be
/// turned a quarter anticlockwise. 1 if there's no EXIF or it doesn't say.
pub fn orientation(data: &[u8]) -> u8 {
    let tiff = match data {
        [0xFF, 0xD8, ..] => in_jpeg(data),
        [0x89, b'P', b'N', b'G', ..] => in_png(data),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => in_webp(data),
        _ => None,
    };
    tiff.and_then(orientation_in_tiff).unwrap_or(1)
}

/// The Orientation tag in EXIF's TIFF structure ("II" or "MM" for its byte
/// order, 42, then where its first directory is), if it's there and valid.
pub fn orientation_in_tiff(tiff: &[u8]) -> Option<u8> {
    let big_endian = match tiff.get(..2)? {
        b"II" => false,
        b"MM" => true,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let bytes: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if big_endian { u16::from_be_bytes(bytes) } else { u16::from_le_bytes(bytes) })
    };
    let u32_at = |at: usize| {
        let bytes: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if big_endian { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let directory = u32_at(4)? as usize;
    let count = u16_at(directory)? as usize;
    for i in 0..count {
        // Each entry: tag, type, count, then the value (if it fits in four
        // bytes, as a SHORT does) or where it is.
        let entry = directory.checked_add(2 + 12 * i)?;
        if u16_at(entry)? != 0x0112 {
            continue;
        }
        const SHORT: u16 = 3;
        if u16_at(entry + 2)? != SHORT || u32_at(entry + 4)? != 1 {
            return None;
        }
        let value = u16_at(entry + 8)?;
        return (1..=8).contains(&value).then_some(value as u8);
    }
    None
}

/// A JPEG's EXIF: the APP1 segment that starts "Exif\0\0", before the
/// first scan.
fn in_jpeg(data: &[u8]) -> Option<&[u8]> {
    let mut at = 2;
    loop {
        while data.get(at) == Some(&0xFF) && data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let (Some(0xFF), Some(&marker)) = (data.get(at), data.get(at + 1)) else {
            return None;
        };
        at += 2;
        match marker {
            0xD9 | 0xDA => return None,
            0xD0..=0xD7 | 0x01 => continue,
            _ => {}
        }
        let length = u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize;
        let body = data.get(at + 2..at + length.max(2))?;
        if marker == 0xE1 {
            if let Some(tiff) = body.strip_prefix(b"Exif\0\0") {
                return Some(tiff);
            }
        }
        at += length;
    }
}

/// A PNG's EXIF: its `eXIf` chunk.
fn in_png(data: &[u8]) -> Option<&[u8]> {
    let mut at = 8;
    while at + 8 <= data.len() {
        let length = u32::from_be_bytes(data[at..at + 4].try_into().ok()?) as usize;
        let kind = &data[at + 4..at + 8];
        let body = data.get(at + 8..(at + 8).checked_add(length)?)?;
        match kind {
            b"eXIf" => return Some(body),
            b"IEND" => return None,
            _ => {}
        }
        at = at.checked_add(12 + length)?;
    }
    None
}

/// A WebP's EXIF: its `EXIF` chunk (which some tools start with JPEG's
/// "Exif\0\0").
fn in_webp(data: &[u8]) -> Option<&[u8]> {
    let size = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
    let end = size.saturating_add(8).min(data.len());
    let mut chunks = data.get(12..end)?;
    while chunks.len() >= 8 {
        let size = u32::from_le_bytes(chunks[4..8].try_into().ok()?) as usize;
        let body = chunks.get(8..8usize.checked_add(size)?)?;
        if &chunks[..4] == b"EXIF" {
            return Some(body.strip_prefix(b"Exif\0\0").unwrap_or(body));
        }
        // Chunks are padded to an even size.
        chunks = chunks.get(8 + size + (size & 1)..).unwrap_or(&[]);
    }
    None
}

impl Image {
    /// The picture turned and mirrored as EXIF's `orientation` says
    /// (see [`orientation`]), so it's the right way up.
    pub fn oriented(mut self, orientation: u8) -> Image {
        let (width, height) = (self.width, self.height);
        match orientation {
            2 => self.pixels.chunks_exact_mut(width).for_each(|row| row.reverse()),
            3 => self.pixels.reverse(),
            4 => {
                for y in 0..height / 2 {
                    let (top, bottom) = self.pixels.split_at_mut((height - 1 - y) * width);
                    top[y * width..(y + 1) * width].swap_with_slice(&mut bottom[..width]);
                }
            }
            5..=8 => {
                // Each pixel of the turned picture (`height` wide), from
                // the stored one's (x, y).
                let mut pixels = vec![0u32; width * height];
                for y in 0..width {
                    for x in 0..height {
                        let (from_x, from_y) = match orientation {
                            5 => (y, x),
                            6 => (y, height - 1 - x),
                            7 => (width - 1 - y, height - 1 - x),
                            _ => (width - 1 - y, x),
                        };
                        pixels[y * height + x] = self.pixels[from_y * width + from_x];
                    }
                }
                return Image { width: height, height: width, pixels };
            }
            _ => {}
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TIFF structure with one directory entry: Orientation = `value`.
    fn tiff(value: u16, big_endian: bool) -> alloc::vec::Vec<u8> {
        let (u16b, u32b): (fn(u16) -> [u8; 2], fn(u32) -> [u8; 4]) =
            if big_endian { (u16::to_be_bytes, u32::to_be_bytes) } else { (u16::to_le_bytes, u32::to_le_bytes) };
        let mut t = alloc::vec::Vec::new();
        t.extend_from_slice(if big_endian { b"MM" } else { b"II" });
        t.extend_from_slice(&u16b(42));
        t.extend_from_slice(&u32b(8));
        t.extend_from_slice(&u16b(2));
        // An entry that isn't the orientation, then the orientation.
        t.extend_from_slice(&u16b(0x010F));
        t.extend_from_slice(&u16b(2));
        t.extend_from_slice(&u32b(4));
        t.extend_from_slice(b"Cam\0");
        t.extend_from_slice(&u16b(0x0112));
        t.extend_from_slice(&u16b(3));
        t.extend_from_slice(&u32b(1));
        t.extend_from_slice(&u16b(value));
        t.extend_from_slice(&[0, 0]);
        t.extend_from_slice(&u32b(0));
        t
    }

    #[test]
    fn orientation_from_either_byte_order() {
        for big_endian in [false, true] {
            for value in 1..=8 {
                assert_eq!(orientation_in_tiff(&tiff(value, big_endian)), Some(value as u8));
            }
            assert_eq!(orientation_in_tiff(&tiff(9, big_endian)), None);
            assert_eq!(orientation_in_tiff(&tiff(6, big_endian)[..20]), None);
        }
        assert_eq!(orientation_in_tiff(b"XX\0\0"), None);
    }

    #[test]
    fn found_in_each_kind_of_file() {
        let exif = tiff(6, false);
        // JPEG: SOI, an APP0, the APP1 with EXIF, then a scan.
        let mut jpeg = alloc::vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xE1];
        jpeg.extend_from_slice(&((exif.len() + 8) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&exif);
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0, 2, 0xFF, 0xD9]);
        assert_eq!(orientation(&jpeg), 6);
        // A JPEG whose EXIF is after the scan doesn't count.
        let mut late = alloc::vec![0xFF, 0xD8, 0xFF, 0xDA, 0, 2];
        late.extend_from_slice(&jpeg[8..]);
        assert_eq!(orientation(&late), 1);

        let mut png = alloc::vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
        png.extend_from_slice(&(exif.len() as u32).to_be_bytes());
        png.extend_from_slice(b"eXIf");
        png.extend_from_slice(&exif);
        png.extend_from_slice(&[0; 4]);
        assert_eq!(orientation(&png), 6);

        for prefix in [&b""[..], b"Exif\0\0"] {
            let mut chunk = alloc::vec::Vec::new();
            chunk.extend_from_slice(b"VP8X");
            chunk.extend_from_slice(&10u32.to_le_bytes());
            chunk.extend_from_slice(&[8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            chunk.extend_from_slice(b"EXIF");
            chunk.extend_from_slice(&((prefix.len() + exif.len()) as u32).to_le_bytes());
            chunk.extend_from_slice(prefix);
            chunk.extend_from_slice(&exif);
            let mut webp = alloc::vec::Vec::new();
            webp.extend_from_slice(b"RIFF");
            webp.extend_from_slice(&((chunk.len() + 4) as u32).to_le_bytes());
            webp.extend_from_slice(b"WEBP");
            webp.extend_from_slice(&chunk);
            assert_eq!(orientation(&webp), 6);
        }
        assert_eq!(orientation(b"GIF89a"), 1);
    }

    #[test]
    fn turned_as_exif_says() {
        // 3 wide, 2 high:  a b c
        //                  d e f
        let image = Image { width: 3, height: 2, pixels: alloc::vec![1, 2, 3, 4, 5, 6] };
        let cases: [(u8, usize, &[u32]); 8] = [
            (1, 3, &[1, 2, 3, 4, 5, 6]),
            (2, 3, &[3, 2, 1, 6, 5, 4]),
            (3, 3, &[6, 5, 4, 3, 2, 1]),
            (4, 3, &[4, 5, 6, 1, 2, 3]),
            (5, 2, &[1, 4, 2, 5, 3, 6]),
            // A quarter clockwise: the left column becomes the top row.
            (6, 2, &[4, 1, 5, 2, 6, 3]),
            (7, 2, &[6, 3, 5, 2, 4, 1]),
            (8, 2, &[3, 6, 2, 5, 1, 4]),
        ];
        for (orientation, width, pixels) in cases {
            let turned = image.clone().oriented(orientation);
            assert_eq!((turned.width, turned.height, &turned.pixels[..]), (width, 6 / width, pixels), "{orientation}");
        }
        // An odd number of rows keeps the middle one.
        let tall = Image { width: 1, height: 3, pixels: alloc::vec![1, 2, 3] };
        assert_eq!(tall.oriented(4).pixels, [3, 2, 1]);
    }
}
