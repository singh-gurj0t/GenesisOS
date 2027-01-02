//! WebP: a RIFF file holding a lossy picture ([`vp8`], RFC 6386), a
//! lossless one ([`vp8l`], RFC 9649), or (in the extended format) either
//! with an alpha channel, or an animation of them.
//!
//! [`decode`] gives a still picture, or an animation's first frame;
//! [`Animation`] gives every frame, composited onto the canvas the way
//! libwebp's animation decoder does it (so it matches what Chrome shows).

pub mod vp8;
pub mod vp8l;
mod tables;

use alloc::vec;
use alloc::vec::Vec;

use crate::{Image, Result, check_size};

const DAMAGED: &str = "the WebP picture is damaged";

/// What a WebP file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub width: usize,
    pub height: usize,
    pub animated: bool,
    pub alpha: bool,
    pub lossless: bool,
}

/// A chunk: its four-letter name and what it holds.
type Chunk<'a> = ([u8; 4], &'a [u8]);

/// The chunks in a run of RIFF data.
fn chunks(mut data: &[u8]) -> Result<Vec<Chunk<'_>>> {
    let mut list = Vec::new();
    while data.len() >= 8 {
        let name: [u8; 4] = data[..4].try_into().unwrap();
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        let body = data.get(8..8 + size).ok_or(DAMAGED)?;
        list.push((name, body));
        // Chunks are padded to an even size.
        data = data.get(8 + size + (size & 1)..).unwrap_or(&[]);
    }
    Ok(list)
}

/// The chunks after the RIFF header.
fn file_chunks(data: &[u8]) -> Result<Vec<Chunk<'_>>> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("it isn't a WebP picture");
    }
    let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let end = size.saturating_add(8).min(data.len());
    chunks(&data[12..end.max(12)])
}

fn u24(bytes: &[u8]) -> usize {
    bytes[0] as usize | (bytes[1] as usize) << 8 | (bytes[2] as usize) << 16
}

/// Reads what a WebP file holds, without decoding it.
pub fn info(data: &[u8]) -> Result<Info> {
    let list = file_chunks(data)?;
    let (name, body) = *list.first().ok_or(DAMAGED)?;
    match &name {
        b"VP8 " => {
            let (width, height) = vp8::size(body)?;
            Ok(Info { width, height, animated: false, alpha: false, lossless: false })
        }
        b"VP8L" => {
            let header = vp8l::header(body)?;
            Ok(Info { width: header.width, height: header.height, animated: false, alpha: header.alpha, lossless: true })
        }
        b"VP8X" => {
            let flags = *body.first().ok_or(DAMAGED)?;
            let size = body.get(4..10).ok_or(DAMAGED)?;
            let lossless = list.iter().any(|(name, body)| name == b"VP8L" || name == b"ANMF" && body.len() > 20 && &body[16..20] == b"VP8L");
            Ok(Info { width: u24(&size[..3]) + 1, height: u24(&size[3..]) + 1, animated: flags & 2 != 0, alpha: flags & 16 != 0, lossless })
        }
        _ => Err(DAMAGED),
    }
}

/// Reads an alpha chunk (ALPH) for a `width` by `height` picture.
pub fn decode_alpha(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let header = *data.first().ok_or(DAMAGED)?;
    let mut alpha = match header & 3 {
        0 => data.get(1..1 + width * height).ok_or(DAMAGED)?.to_vec(),
        1 => vp8l::decode_alpha(&data[1..], width, height)?,
        _ => return Err(DAMAGED),
    };
    // Undo the filter: each value was stored as its difference from one
    // predicted from the left, above, or both.
    let filter = header >> 2 & 3;
    if filter != 0 {
        for x in 1..width {
            alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
        }
        for y in 1..height {
            let (above, row) = alpha[(y - 1) * width..(y + 1) * width].split_at_mut(width);
            row[0] = row[0].wrapping_add(above[0]);
            for x in 1..width {
                let prediction = match filter {
                    1 => row[x - 1],
                    2 => above[x],
                    _ => (row[x - 1] as i32 + above[x] as i32 - above[x - 1] as i32).clamp(0, 255) as u8,
                };
                row[x] = row[x].wrapping_add(prediction);
            }
        }
    }
    Ok(alpha)
}

/// A frame's picture from its chunks (an optional ALPH, then VP8 or VP8L),
/// with whether it has alpha.
fn decode_picture(list: &[Chunk]) -> Result<(usize, usize, Vec<u32>, bool)> {
    let mut alpha = None;
    for &(name, body) in list {
        match &name {
            b"ALPH" => alpha = Some(body),
            b"VP8 " => {
                let frame = vp8::decode(body)?;
                // A damaged alpha chunk leaves the picture opaque, as in
                // libwebp.
                let values = alpha.and_then(|a| decode_alpha(a, frame.width, frame.height).ok());
                let pixels = frame.to_rgba(values.as_deref());
                return Ok((frame.width, frame.height, pixels, alpha.is_some()));
            }
            b"VP8L" => {
                let (header, pixels) = vp8l::decode(body)?;
                return Ok((header.width, header.height, pixels, header.alpha));
            }
            _ => {}
        }
    }
    Err("the WebP file has no picture")
}

/// Reads a WebP picture (an animation's first frame).
pub fn decode(data: &[u8]) -> Result<Image> {
    let list = file_chunks(data)?;
    if list.iter().any(|(name, _)| name == b"ANMF") {
        let mut animation = Animation::new(data)?;
        return animation.next_frame()?.map(|(image, _)| image).ok_or(DAMAGED);
    }
    let (width, height, pixels, _) = decode_picture(&list)?;
    if let Some((_, body)) = list.iter().find(|(name, _)| name == b"VP8X") {
        let size = body.get(4..10).ok_or(DAMAGED)?;
        if (u24(&size[..3]) + 1, u24(&size[3..]) + 1) != (width, height) {
            return Err(DAMAGED);
        }
    }
    Ok(Image { width, height, pixels })
}

// ---------------------------------------------------------------------------
// Animation.

#[derive(Clone, Copy, Default)]
struct Placement {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    /// Whether it's drawn over the canvas (rather than replacing it).
    blend: bool,
    /// Whether its area is cleared once it has been shown.
    dispose: bool,
    alpha: bool,
}

/// An animated WebP's frames, decoded one at a time.
pub struct Animation<'a> {
    pub width: usize,
    pub height: usize,
    /// How many times it plays (0: forever).
    pub loop_count: u16,
    /// The background colour (0xAARRGGBB) the file suggests; like Chrome,
    /// the canvas starts see-through instead.
    pub background: u32,
    frames: Vec<&'a [u8]>,
    next: usize,
    canvas: Vec<u32>,
    /// The canvas after the last frame, cleared where that frame asked.
    disposed: Vec<u32>,
    previous: Placement,
    previous_key: bool,
}

impl<'a> Animation<'a> {
    pub fn new(data: &'a [u8]) -> Result<Animation<'a>> {
        let list = file_chunks(data)?;
        let (name, header) = *list.first().ok_or(DAMAGED)?;
        if &name != b"VP8X" {
            return Err("the WebP picture isn't animated");
        }
        let size = header.get(4..10).ok_or(DAMAGED)?;
        let (width, height) = (u24(&size[..3]) + 1, u24(&size[3..]) + 1);
        check_size(width, height)?;
        let mut animation = Animation {
            width,
            height,
            loop_count: 0,
            background: 0,
            frames: Vec::new(),
            next: 0,
            canvas: vec![0; width * height],
            disposed: vec![0; width * height],
            previous: Placement::default(),
            previous_key: false,
        };
        for (name, body) in list {
            match &name {
                b"ANIM" if body.len() >= 6 => {
                    let [b, g, r, a] = body[..4].try_into().unwrap();
                    animation.background = u32::from_be_bytes([a, r, g, b]);
                    animation.loop_count = u16::from_le_bytes([body[4], body[5]]);
                }
                b"ANMF" if body.len() >= 16 => animation.frames.push(body),
                _ => {}
            }
        }
        if animation.frames.is_empty() {
            return Err("the WebP animation has no frames");
        }
        Ok(animation)
    }

    /// How many frames it has.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Goes back to the first frame.
    pub fn rewind(&mut self) {
        self.next = 0;
    }

    /// The next frame, composited, and how long to show it (in
    /// milliseconds); `None` after the last.
    pub fn next_frame(&mut self) -> Result<Option<(Image, u32)>> {
        let Some(&body) = self.frames.get(self.next) else { return Ok(None) };
        let (width, height) = (self.width, self.height);
        let flags = body[15];
        let mut frame = Placement {
            x: 2 * u24(&body[0..3]),
            y: 2 * u24(&body[3..6]),
            width: u24(&body[6..9]) + 1,
            height: u24(&body[9..12]) + 1,
            blend: flags & 2 == 0,
            dispose: flags & 1 != 0,
            alpha: false,
        };
        let duration = u24(&body[12..15]) as u32;
        if frame.x + frame.width > width || frame.y + frame.height > height {
            return Err(DAMAGED);
        }
        let (w, h, pixels, alpha) = decode_picture(&chunks(&body[16..])?)?;
        if (w, h) != (frame.width, frame.height) {
            return Err(DAMAGED);
        }
        frame.alpha = alpha;

        // A key frame doesn't depend on the ones before it (libwebp's
        // IsKeyFrame).
        let full = |p: &Placement| p.width == width && p.height == height;
        let key = self.next == 0
            || (!frame.alpha || !frame.blend) && full(&frame)
            || self.previous.dispose && (full(&self.previous) || self.previous_key);
        if key {
            self.canvas.fill(0);
        } else {
            self.canvas.copy_from_slice(&self.disposed);
        }
        for row in 0..frame.height {
            let at = (frame.y + row) * width + frame.x;
            self.canvas[at..at + frame.width].copy_from_slice(&pixels[row * frame.width..(row + 1) * frame.width]);
        }
        // Blend see-through pixels over what was there.
        if self.next > 0 && frame.blend && !key {
            let previous = self.previous;
            for row in 0..frame.height {
                let y = frame.y + row;
                let ranges: [(usize, usize); 2] = if !previous.dispose
                    || y < previous.y
                    || y >= previous.y + previous.height
                    || frame.x >= previous.x + previous.width
                    || frame.x + frame.width <= previous.x
                {
                    [(frame.x, frame.x + frame.width), (0, 0)]
                } else {
                    // Not over the previous frame's cleared area.
                    [(frame.x, previous.x.max(frame.x)), ((previous.x + previous.width).min(frame.x + frame.width), frame.x + frame.width)]
                };
                for (start, end) in ranges {
                    for x in start..end {
                        let at = y * width + x;
                        if self.canvas[at] >> 24 != 255 {
                            self.canvas[at] = blend(self.canvas[at], self.disposed[at]);
                        }
                    }
                }
            }
        }

        self.previous = frame;
        self.previous_key = key;
        self.disposed.copy_from_slice(&self.canvas);
        if frame.dispose {
            for row in 0..frame.height {
                let at = (frame.y + row) * width + frame.x;
                self.disposed[at..at + frame.width].fill(0);
            }
        }
        self.next += 1;
        Ok(Some((Image { width, height, pixels: self.canvas.clone() }, duration)))
    }
}

/// `source` over `under`, neither premultiplied, as libwebp does it.
fn blend(source: u32, under: u32) -> u32 {
    let source_alpha = source >> 24;
    if source_alpha == 0 {
        return under;
    }
    let under_alpha = (under >> 24) * (256 - source_alpha) >> 8;
    let alpha = source_alpha + under_alpha;
    let scale = (1u32 << 24) / alpha;
    let channel = |shift: u32| {
        let value = (source >> shift & 0xFF) * source_alpha + (under >> shift & 0xFF) * under_alpha;
        (value.wrapping_mul(scale) >> 24) & 0xFF
    };
    alpha << 24 | channel(16) << 16 | channel(8) << 8 | channel(0)
}

#[cfg(test)]
mod tests;
