//! VP8L, WebP's lossless pictures (RFC 9649): ARGB pixels, each a literal,
//! a copy of earlier pixels (LZ77) or an entry of a cache of recent colours,
//! all Huffman-coded; then undone "transforms" (prediction from neighbours,
//! a colour transform, green subtracted, and palettes).

use alloc::vec;
use alloc::vec::Vec;

use crate::{Result, check_size};

const DAMAGED: &str = "the WebP picture is damaged";

/// Where the 120 short distances point: (columns left, rows up).
const DISTANCES: [(i8, i8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0),
    (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1),
    (3, 3), (-3, 3), (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0), (1, 5), (-1, 5),
    (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0),
    (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1), (4, 6), (-4, 6), (6, 4), (-6, 4),
    (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7), (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7),
    (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5), (8, 4), (6, 7),
    (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

/// The order in which the code-length code's lengths are stored.
const CODE_LENGTH_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// A picture's size and whether it says it uses alpha.
pub struct Header {
    pub width: usize,
    pub height: usize,
    pub alpha: bool,
}

/// Reads the 5-byte header at the start of a VP8L chunk.
pub fn header(data: &[u8]) -> Result<Header> {
    if data.len() < 5 || data[0] != 0x2F {
        return Err("it isn't a lossless WebP picture");
    }
    let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
    if bits >> 29 != 0 {
        return Err("the lossless WebP picture is a newer version");
    }
    Ok(Header { width: (bits & 0x3FFF) as usize + 1, height: (bits >> 14 & 0x3FFF) as usize + 1, alpha: bits >> 28 & 1 != 0 })
}

/// Decodes a VP8L chunk into 0xAARRGGBB pixels.
pub fn decode(data: &[u8]) -> Result<(Header, Vec<u32>)> {
    let header = header(data)?;
    check_size(header.width, header.height)?;
    let mut bits = Bits::new(&data[5..]);
    let pixels = read_image(&mut bits, header.width, header.height)?;
    Ok((header, pixels))
}

/// Decodes the headerless VP8L stream of an alpha chunk: its green channel
/// is the alpha.
pub fn decode_alpha(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let mut bits = Bits::new(data);
    let pixels = read_image(&mut bits, width, height)?;
    Ok(pixels.iter().map(|&p| (p >> 8) as u8).collect())
}

// ---------------------------------------------------------------------------
// Bits, least significant first.

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    buffer: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Bits { data, at: 0, buffer: 0, count: 0 }
    }

    /// Tops the buffer up to at least 32 bits (zeros past the end, which
    /// [`Bits::check`] catches).
    #[inline(always)]
    fn fill(&mut self) {
        if self.count >= 32 {
            return;
        }
        if let Some(bytes) = self.data.get(self.at..self.at + 4) {
            self.buffer |= (u32::from_le_bytes(bytes.try_into().unwrap()) as u64) << self.count;
            self.at += 4;
            self.count += 32;
        } else {
            while self.count < 32 {
                let byte = self.data.get(self.at).copied().unwrap_or(0);
                self.at += 1;
                self.buffer |= (byte as u64) << self.count;
                self.count += 8;
            }
        }
    }

    #[inline(always)]
    fn read(&mut self, n: u32) -> u32 {
        self.fill();
        let value = (self.buffer & ((1u64 << n) - 1)) as u32;
        self.buffer >>= n;
        self.count -= n;
        value
    }

    /// Fails if more was read than the data holds.
    fn check(&self) -> Result<()> {
        if self.at * 8 - self.count as usize > self.data.len() * 8 { Err(DAMAGED) } else { Ok(()) }
    }
}

// ---------------------------------------------------------------------------
// Huffman codes, read with an 8-bit table and second-level tables for longer
// codes.

const ROOT: u32 = 8;
/// A table entry pointing to a second-level table.
const LINK: u32 = 1 << 31;

struct Code {
    /// symbol | length << 16, or offset | bits << 16 | LINK.
    table: Vec<u32>,
}

impl Code {
    fn new(lengths: &[u8]) -> Result<Code> {
        let mut counts = [0i32; 16];
        for &length in lengths {
            counts[length as usize] += 1;
        }
        counts[0] = 0;
        let used: i32 = counts.iter().sum();
        if used == 0 {
            return Err(DAMAGED);
        }
        // A single symbol takes no bits.
        if used == 1 {
            let symbol = lengths.iter().position(|&l| l != 0).unwrap() as u32;
            return Ok(Code { table: vec![symbol; 1 << ROOT] });
        }
        // The code must be complete.
        let mut left = 1i32;
        for &count in &counts[1..] {
            left = (left << 1) - count;
            if left < 0 {
                return Err(DAMAGED);
            }
        }
        if left != 0 {
            return Err(DAMAGED);
        }
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for length in 1..16 {
            code = (code + counts[length - 1] as u32) << 1;
            next[length] = code;
        }
        // Each symbol's code, bit-reversed (the first bit read is lowest).
        let mut codes = vec![0u32; lengths.len()];
        let mut sub_bits = [0u32; 1 << ROOT];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length != 0 {
                let length = length as usize;
                let reversed = next[length].reverse_bits() >> (32 - length);
                next[length] += 1;
                codes[symbol] = reversed;
                if length as u32 > ROOT {
                    let root = (reversed & 0xFF) as usize;
                    sub_bits[root] = sub_bits[root].max(length as u32 - ROOT);
                }
            }
        }
        let mut table = vec![0u32; 1 << ROOT];
        for (root, &bits) in sub_bits.iter().enumerate() {
            if bits != 0 {
                table[root] = table.len() as u32 | bits << 16 | LINK;
                table.resize(table.len() + (1 << bits), 0);
            }
        }
        for (symbol, &length) in lengths.iter().enumerate() {
            let length = length as u32;
            if length == 0 {
                continue;
            }
            let (reversed, entry) = (codes[symbol], symbol as u32 | length << 16);
            if length <= ROOT {
                for at in (reversed as usize..1 << ROOT).step_by(1 << length) {
                    table[at] = entry;
                }
            } else {
                let link = table[(reversed & 0xFF) as usize];
                let (offset, bits) = ((link & 0xFFFF) as usize, link >> 16 & 0x7F);
                for at in ((reversed >> ROOT) as usize..1 << bits).step_by(1 << (length - ROOT)) {
                    table[offset + at] = entry;
                }
            }
        }
        Ok(Code { table })
    }

    #[inline(always)]
    fn read(&self, bits: &mut Bits) -> u32 {
        bits.fill();
        let peek = bits.buffer as u32;
        let mut entry = self.table[(peek & 0xFF) as usize];
        if entry & LINK != 0 {
            let (offset, sub) = (entry & 0xFFFF, entry >> 16 & 0x7F);
            entry = self.table[(offset + (peek >> ROOT & ((1 << sub) - 1))) as usize];
        }
        let length = entry >> 16;
        bits.buffer >>= length;
        bits.count -= length;
        entry & 0xFFFF
    }
}

/// Reads one prefix code over `size` symbols.
fn read_code(bits: &mut Bits, size: usize) -> Result<Code> {
    let mut lengths = vec![0u8; size];
    if bits.read(1) == 1 {
        // A simple code: one or two symbols.
        let two = bits.read(1) == 1;
        let first = if bits.read(1) == 1 { bits.read(8) } else { bits.read(1) } as usize;
        *lengths.get_mut(first).ok_or(DAMAGED)? = 1;
        if two {
            *lengths.get_mut(bits.read(8) as usize).ok_or(DAMAGED)? = 1;
        }
        return Code::new(&lengths);
    }
    let mut length_lengths = [0u8; 19];
    let count = 4 + bits.read(4) as usize;
    for &at in &CODE_LENGTH_ORDER[..count] {
        length_lengths[at] = bits.read(3) as u8;
    }
    let length_code = Code::new(&length_lengths)?;
    let mut limit = if bits.read(1) == 1 {
        let length_bits = 2 + 2 * bits.read(3);
        let max = 2 + bits.read(length_bits) as usize;
        if max > size {
            return Err(DAMAGED);
        }
        max
    } else {
        size
    };
    let (mut symbol, mut previous) = (0, 8u8);
    while symbol < size {
        if limit == 0 {
            break;
        }
        limit -= 1;
        let length = length_code.read(bits) as u8;
        if length < 16 {
            lengths[symbol] = length;
            symbol += 1;
            if length != 0 {
                previous = length;
            }
        } else {
            let (extra, base, value) = match length {
                16 => (2, 3, previous),
                17 => (3, 3, 0),
                _ => (7, 11, 0),
            };
            let repeat = base + bits.read(extra) as usize;
            if symbol + repeat > size {
                return Err(DAMAGED);
            }
            lengths[symbol..symbol + repeat].fill(value);
            symbol += repeat;
        }
    }
    Code::new(&lengths)
}

/// The five codes for one part of the picture: green (with copy lengths and
/// cache entries), red, blue, alpha and distances.
struct Group {
    green: Code,
    red: Code,
    blue: Code,
    alpha: Code,
    distance: Code,
}

fn read_group(bits: &mut Bits, cache_size: usize) -> Result<Group> {
    Ok(Group {
        green: read_code(bits, 256 + 24 + cache_size)?,
        red: read_code(bits, 256)?,
        blue: read_code(bits, 256)?,
        alpha: read_code(bits, 256)?,
        distance: read_code(bits, 40)?,
    })
}

/// A copy length or distance from its prefix symbol and extra bits.
#[inline(always)]
fn prefix_value(symbol: u32, bits: &mut Bits) -> usize {
    if symbol < 4 {
        return symbol as usize + 1;
    }
    let extra = (symbol - 2) >> 1;
    let offset = (2 + (symbol & 1)) << extra;
    (offset + bits.read(extra)) as usize + 1
}

// ---------------------------------------------------------------------------
// The picture: transforms, then the coded pixels.

enum Transform {
    Predictor { bits: u32, width: usize, data: Vec<u32> },
    Color { bits: u32, width: usize, data: Vec<u32> },
    SubtractGreen,
    Indexing { width_bits: u32, width: usize, table: Vec<u32> },
}

fn read_image(bits: &mut Bits, full_width: usize, height: usize) -> Result<Vec<u32>> {
    let mut transforms = Vec::new();
    let mut width = full_width;
    let mut seen = [false; 4];
    while bits.read(1) == 1 {
        let kind = bits.read(2) as usize;
        if core::mem::replace(&mut seen[kind], true) {
            return Err(DAMAGED);
        }
        match kind {
            0 | 1 => {
                let size_bits = bits.read(3) + 2;
                let (w, h) = (width.div_ceil(1 << size_bits), height.div_ceil(1 << size_bits));
                let data = read_coded(bits, w, h, false)?;
                transforms.push(if kind == 0 {
                    Transform::Predictor { bits: size_bits, width, data }
                } else {
                    Transform::Color { bits: size_bits, width, data }
                });
            }
            2 => transforms.push(Transform::SubtractGreen),
            _ => {
                let size = bits.read(8) as usize + 1;
                let mut table = read_coded(bits, size, 1, false)?;
                for at in 1..size {
                    table[at] = add_pixels(table[at], table[at - 1]);
                }
                table.resize(256, 0);
                let width_bits = match size {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                transforms.push(Transform::Indexing { width_bits, width, table });
                width = width.div_ceil(1 << width_bits);
            }
        }
    }
    let mut pixels = read_coded(bits, width, height, true)?;
    bits.check()?;
    for transform in transforms.iter().rev() {
        match transform {
            Transform::Predictor { bits, width, data } => predict(&mut pixels, *width, height, *bits, data),
            Transform::Color { bits, width, data } => uncolor(&mut pixels, *width, *bits, data),
            Transform::SubtractGreen => {
                for pixel in &mut pixels {
                    let green = *pixel >> 8 & 0xFF;
                    *pixel = add_pixels(*pixel, green << 16 | green);
                }
            }
            Transform::Indexing { width_bits, width, table } => pixels = unindex(&pixels, *width, height, *width_bits, table),
        }
    }
    Ok(pixels)
}

/// Reads coded pixels. `main` is the picture itself, which may use
/// different codes in different parts (the others are its transforms'
/// data).
fn read_coded(bits: &mut Bits, width: usize, height: usize, main: bool) -> Result<Vec<u32>> {
    let cache_bits = if bits.read(1) == 1 {
        let cache_bits = bits.read(4);
        if !(1..=11).contains(&cache_bits) {
            return Err(DAMAGED);
        }
        cache_bits
    } else {
        0
    };
    let cache_size = if cache_bits == 0 { 0 } else { 1usize << cache_bits };
    // Which group of codes each block uses.
    let mut meta_bits = 0;
    let mut meta_width = 0;
    let mut meta: Vec<u32> = Vec::new();
    let mut group_count = 1;
    if main && bits.read(1) == 1 {
        meta_bits = bits.read(3) + 2;
        meta_width = width.div_ceil(1 << meta_bits);
        meta = read_coded(bits, meta_width, height.div_ceil(1 << meta_bits), false)?;
        for entry in &mut meta {
            *entry = *entry >> 8 & 0xFFFF;
        }
        group_count = meta.iter().max().map_or(1, |&m| m as usize + 1);
    }
    // Only the groups used are built (a damaged file could name many).
    // `used` numbers them in the order they're stored.
    let mut used = vec![u32::MAX; group_count];
    if meta.is_empty() {
        used[0] = 0;
    } else {
        for &entry in &meta {
            used[entry as usize] = 0;
        }
        let mut next = 0;
        for slot in used.iter_mut().filter(|slot| **slot == 0) {
            *slot = next;
            next += 1;
        }
        for entry in &mut meta {
            *entry = used[*entry as usize];
        }
    }
    let mut groups = Vec::new();
    for &slot in &used {
        if slot == u32::MAX {
            read_group(bits, cache_size)?;
        } else {
            groups.push(read_group(bits, cache_size)?);
        }
        if bits.at > bits.data.len() + 8 {
            return Err(DAMAGED);
        }
    }

    let total = width * height;
    let mut pixels = vec![0u32; total];
    let mut cache = vec![0u32; cache_size];
    let shift = 32 - cache_bits;
    let (mut at, mut x, mut y) = (0usize, 0usize, 0usize);
    // Pixels up to here are in the cache.
    let mut cached = 0usize;
    let block_mask = (1 << meta_bits) - 1;
    let mut group = &groups[0];
    while at < total {
        if !meta.is_empty() && x & block_mask == 0 {
            group = &groups[meta[(y >> meta_bits) * meta_width + (x >> meta_bits)] as usize];
        }
        let symbol = group.green.read(bits);
        if symbol < 256 {
            let red = group.red.read(bits);
            let blue = group.blue.read(bits);
            let alpha = group.alpha.read(bits);
            pixels[at] = alpha << 24 | red << 16 | symbol << 8 | blue;
            at += 1;
            x += 1;
            if x == width {
                x = 0;
                y += 1;
                if bits.at > bits.data.len() + 8 {
                    return Err(DAMAGED);
                }
            }
        } else if symbol < 280 {
            let length = prefix_value(symbol - 256, bits);
            let code = prefix_value(group.distance.read(bits), bits);
            let distance = if code > 120 {
                code - 120
            } else {
                let (dx, dy) = DISTANCES[code - 1];
                (dx as isize + dy as isize * width as isize).max(1) as usize
            };
            if distance > at || length > total - at {
                return Err(DAMAGED);
            }
            for i in at..at + length {
                pixels[i] = pixels[i - distance];
            }
            at += length;
            x += length;
            while x >= width {
                x -= width;
                y += 1;
            }
            if bits.at > bits.data.len() + 8 {
                return Err(DAMAGED);
            }
            // The group is looked up afresh after a copy.
            if !meta.is_empty() && at < total {
                group = &groups[meta[(y >> meta_bits) * meta_width + (x >> meta_bits)] as usize];
            }
        } else {
            let index = (symbol - 280) as usize;
            if index >= cache_size {
                return Err(DAMAGED);
            }
            // Earlier pixels go into the cache before it's read.
            while cached < at {
                let pixel = pixels[cached];
                cache[(0x1E35_A7BDu32.wrapping_mul(pixel) >> shift) as usize] = pixel;
                cached += 1;
            }
            pixels[at] = cache[index];
            at += 1;
            x += 1;
            if x == width {
                x = 0;
                y += 1;
            }
        }
        if cache_size != 0 && symbol < 256 {
            while cached < at {
                let pixel = pixels[cached];
                cache[(0x1E35_A7BDu32.wrapping_mul(pixel) >> shift) as usize] = pixel;
                cached += 1;
            }
        }
    }
    bits.check()?;
    Ok(pixels)
}

// ---------------------------------------------------------------------------
// Undoing the transforms.

#[inline(always)]
fn add_pixels(a: u32, b: u32) -> u32 {
    (a & 0xFF00_FF00).wrapping_add(b & 0xFF00_FF00) & 0xFF00_FF00 | (a & 0x00FF_00FF).wrapping_add(b & 0x00FF_00FF) & 0x00FF_00FF
}

#[inline(always)]
fn average(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xFEFE_FEFE) >> 1) + (a & b)
}

#[inline(always)]
fn channels(p: u32) -> [i32; 4] {
    [(p >> 24) as i32, (p >> 16 & 0xFF) as i32, (p >> 8 & 0xFF) as i32, (p & 0xFF) as i32]
}

#[inline(always)]
fn join(c: [i32; 4]) -> u32 {
    (c[0] as u32) << 24 | (c[1] as u32) << 16 | (c[2] as u32) << 8 | c[3] as u32
}

fn select(left: u32, top: u32, top_left: u32) -> u32 {
    let (l, t, tl) = (channels(left), channels(top), channels(top_left));
    let mut to_left = 0;
    let mut to_top = 0;
    for c in 0..4 {
        to_left += (t[c] - tl[c]).abs();
        to_top += (l[c] - tl[c]).abs();
    }
    if to_left < to_top { left } else { top }
}

fn clamp_add_subtract_full(a: u32, b: u32, c: u32) -> u32 {
    let (a, b, c) = (channels(a), channels(b), channels(c));
    join(core::array::from_fn(|i| (a[i] + b[i] - c[i]).clamp(0, 255)))
}

fn clamp_add_subtract_half(a: u32, b: u32) -> u32 {
    let (a, b) = (channels(a), channels(b));
    join(core::array::from_fn(|i| (a[i] + (a[i] - b[i]) / 2).clamp(0, 255)))
}

#[inline(always)]
fn prediction(mode: u32, left: u32, top: u32, top_right: u32, top_left: u32) -> u32 {
    match mode {
        1 => left,
        2 => top,
        3 => top_right,
        4 => top_left,
        5 => average(average(left, top_right), top),
        6 => average(left, top_left),
        7 => average(left, top),
        8 => average(top_left, top),
        9 => average(top, top_right),
        10 => average(average(left, top_left), average(top, top_right)),
        11 => select(left, top, top_left),
        12 => clamp_add_subtract_full(left, top, top_left),
        13 => clamp_add_subtract_half(average(left, top), top_left),
        _ => 0xFF00_0000,
    }
}

fn predict(pixels: &mut [u32], width: usize, height: usize, bits: u32, data: &[u32]) {
    let blocks_wide = width.div_ceil(1 << bits);
    // The top row predicts from the left, the first pixel from black.
    pixels[0] = add_pixels(pixels[0], 0xFF00_0000);
    for x in 1..width {
        pixels[x] = add_pixels(pixels[x], pixels[x - 1]);
    }
    for y in 1..height {
        let row = y * width;
        // The left column predicts from above.
        pixels[row] = add_pixels(pixels[row], pixels[row - width]);
        let modes = &data[(y >> bits) * blocks_wide..];
        let mut x = 1;
        while x < width {
            let mode = modes[x >> bits] >> 8 & 0xF;
            let end = ((x >> bits) + 1 << bits).min(width);
            match mode {
                1 => {
                    for at in row + x..row + end {
                        pixels[at] = add_pixels(pixels[at], pixels[at - 1]);
                    }
                }
                2 => {
                    for at in row + x..row + end {
                        pixels[at] = add_pixels(pixels[at], pixels[at - width]);
                    }
                }
                _ => {
                    // The top-right of the last column is the row's first
                    // pixel, which is where it falls in memory anyway.
                    for at in row + x..row + end {
                        let p = prediction(mode, pixels[at - 1], pixels[at - width], pixels[at - width + 1], pixels[at - width - 1]);
                        pixels[at] = add_pixels(pixels[at], p);
                    }
                }
            }
            x = end;
        }
    }
}

#[inline(always)]
fn color_delta(t: u32, c: u32) -> i32 {
    (t as u8 as i8 as i32 * c as u8 as i8 as i32) >> 5
}

fn uncolor(pixels: &mut [u32], width: usize, bits: u32, data: &[u32]) {
    let blocks_wide = width.div_ceil(1 << bits);
    for (y, row) in pixels.chunks_mut(width).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let element = data[(y >> bits) * blocks_wide + (x >> bits)];
            let (green_to_red, green_to_blue, red_to_blue) = (element & 0xFF, element >> 8 & 0xFF, element >> 16 & 0xFF);
            let p = *pixel;
            let green = p >> 8 & 0xFF;
            let red = ((p >> 16 & 0xFF) as i32 + color_delta(green_to_red, green)) as u32 & 0xFF;
            let blue = ((p & 0xFF) as i32 + color_delta(green_to_blue, green) + color_delta(red_to_blue, red)) as u32 & 0xFF;
            *pixel = p & 0xFF00_FF00 | red << 16 | blue;
        }
    }
}

fn unindex(packed: &[u32], width: usize, height: usize, width_bits: u32, table: &[u32]) -> Vec<u32> {
    let packed_width = width.div_ceil(1 << width_bits);
    let bits_per_pixel = 8 >> width_bits;
    let (per, mask) = ((1usize << width_bits) - 1, (1u32 << bits_per_pixel) - 1);
    let mut pixels = vec![0u32; width * height];
    for y in 0..height {
        let source = &packed[y * packed_width..(y + 1) * packed_width];
        for (x, pixel) in pixels[y * width..(y + 1) * width].iter_mut().enumerate() {
            let index = source[x >> width_bits] >> 8 >> ((x & per) as u32 * bits_per_pixel) & mask;
            *pixel = table[index as usize];
        }
    }
    pixels
}
