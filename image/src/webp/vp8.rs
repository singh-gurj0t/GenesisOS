//! VP8 key frames (RFC 6386), the pictures in lossy WebP files: a boolean
//! entropy decoder; 16x16 macroblocks predicted from their neighbours (as a
//! whole or as sixteen 4x4 subblocks), plus DCT-coded differences; then the
//! loop filter, which smooths the edges between blocks. The result is Y, U
//! and V planes (U and V at half size), which [`Frame::to_rgba`] turns into
//! pixels the way libwebp does (its "fancy" chroma upsampling).

use alloc::vec;
use alloc::vec::Vec;

use super::tables::{AC_TABLE, COEFFICIENT_PROBABILITIES, DC_TABLE, SUBBLOCK_MODE_PROBABILITIES, UPDATE_PROBABILITIES};
use crate::{Result, check_size};

const DAMAGED: &str = "the WebP picture is damaged";

/// A decoded frame: Y, U and V planes the size of its macroblocks.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    stride: usize,
    uv_stride: usize,
}

/// A VP8 frame's size, from its first ten bytes.
pub fn size(data: &[u8]) -> Result<(usize, usize)> {
    if data.len() < 10 {
        return Err(DAMAGED);
    }
    if data[0] & 1 != 0 {
        return Err("the WebP picture isn't a key frame");
    }
    if data[3..6] != [0x9D, 0x01, 0x2A] {
        return Err("it isn't a lossy WebP picture");
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as usize & 0x3FFF;
    let height = u16::from_le_bytes([data[8], data[9]]) as usize & 0x3FFF;
    Ok((width, height))
}

// ---------------------------------------------------------------------------
// The boolean decoder (RFC 6386, section 7).

struct Bools<'a> {
    data: &'a [u8],
    at: usize,
    /// The bits read so far, `count` of them below the 8 compared with the
    /// range (`count` may dip below 0 between reads).
    value: u64,
    count: i32,
    range: u32,
}

impl<'a> Bools<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut bools = Bools { data, at: 0, value: 0, count: -8, range: 255 };
        bools.fill();
        bools
    }

    /// Reads more bytes (zeros past the end, as libwebp does).
    #[inline(never)]
    fn fill(&mut self) {
        while self.count <= 48 {
            let byte = self.data.get(self.at).copied().unwrap_or(0);
            self.at += 1;
            self.value = self.value << 8 | byte as u64;
            self.count += 8;
        }
    }

    /// Reads a bool that is 0 with probability `probability` / 256.
    #[inline(always)]
    fn read(&mut self, probability: u8) -> bool {
        if self.count < 0 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * probability as u32) >> 8);
        let big_split = (split as u64) << self.count;
        let bit = self.value >= big_split;
        if bit {
            self.range -= split;
            self.value -= big_split;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.count -= shift as i32;
        bit
    }

    /// An unsigned number, `bits` long, most significant bit first.
    fn literal(&mut self, bits: u32) -> i32 {
        (0..bits).fold(0, |value, _| value << 1 | self.read(128) as i32)
    }

    /// A number then its sign.
    fn signed(&mut self, bits: u32) -> i32 {
        let value = self.literal(bits);
        if self.read(128) { -value } else { value }
    }

    /// A flag, then (if it's set) a signed number; otherwise 0.
    fn optional(&mut self, bits: u32) -> i32 {
        if self.read(128) { self.signed(bits) } else { 0 }
    }
}

// ---------------------------------------------------------------------------
// Modes.

/// Whole-block modes. Their numbers match the subblock modes they stand for
/// when predicting subblock modes.
const DC: u8 = 0;
const TM: u8 = 1;
const V: u8 = 2;
const H: u8 = 3;
/// The other subblock modes (RFC 6386, section 11.2).
const LD: u8 = 4;
const RD: u8 = 5;
const VR: u8 = 6;
const VL: u8 = 7;
const HD: u8 = 8;
const HU: u8 = 9;

/// The subblock mode tree: positive entries lead on, others are leaves.
const SUBBLOCK_TREE: [i8; 18] = [0, 2, -1, 4, -2, 6, 8, 12, -3, 10, -5, -6, -4, 14, -7, 16, -8, -9];

fn read_tree(bools: &mut Bools, tree: &[i8], probabilities: &[u8]) -> u8 {
    let mut at = 0usize;
    loop {
        let next = tree[at + bools.read(probabilities[at >> 1]) as usize];
        if next <= 0 {
            return (-next) as u8;
        }
        at = next as usize;
    }
}

// ---------------------------------------------------------------------------
// Coefficients.

const BANDS: [usize; 16] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7];
const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
/// The extra bits' probabilities of categories 3 to 6.
const CATEGORIES: [&[u8]; 4] =
    [&[173, 148, 140], &[176, 155, 140, 135], &[180, 157, 141, 134, 130], &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]];

type BandProbabilities = [[[u8; 11]; 3]; 8];

/// A coefficient bigger than 1, from the rest of the token tree.
fn large_value(bools: &mut Bools, p: &[u8; 11]) -> i32 {
    if !bools.read(p[3]) {
        if !bools.read(p[4]) { 2 } else { 3 + bools.read(p[5]) as i32 }
    } else if !bools.read(p[6]) {
        if !bools.read(p[7]) {
            5 + bools.read(159) as i32
        } else {
            7 + 2 * bools.read(165) as i32 + bools.read(145) as i32
        }
    } else {
        let high = bools.read(p[8]) as usize;
        let category = 2 * high + bools.read(p[9 + high]) as usize;
        let extra = CATEGORIES[category].iter().fold(0, |value, &probability| value << 1 | bools.read(probability) as i32);
        extra + 3 + (8 << category)
    }
}

/// Reads a block's coefficients from position `first`, dequantized into
/// `out` (in raster order). Returns the position after the last one read.
fn read_coefficients(bools: &mut Bools, probabilities: &BandProbabilities, context: usize, steps: [i32; 2], first: usize, out: &mut [i16]) -> usize {
    let mut n = first;
    let mut p = &probabilities[BANDS[n]][context];
    while n < 16 {
        if !bools.read(p[0]) {
            return n;
        }
        while !bools.read(p[1]) {
            n += 1;
            if n == 16 {
                return 16;
            }
            p = &probabilities[BANDS[n]][0];
        }
        let (value, next) = if !bools.read(p[2]) { (1, 1) } else { (large_value(bools, p), 2) };
        let value = if bools.read(128) { -value } else { value };
        // Stored as 16 bits, as the reference decoder does.
        out[ZIGZAG[n]] = (value * steps[(n > 0) as usize]) as i16;
        n += 1;
        if n < 16 {
            p = &probabilities[BANDS[n]][next];
        }
    }
    16
}

/// The inverse Walsh-Hadamard transform of the second-order block, giving
/// each luma block's DC coefficient.
fn inverse_walsh(input: &[i16; 16], coefficients: &mut [i16]) {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let a0 = input[i] as i32 + input[12 + i] as i32;
        let a1 = input[4 + i] as i32 + input[8 + i] as i32;
        let a2 = input[4 + i] as i32 - input[8 + i] as i32;
        let a3 = input[i] as i32 - input[12 + i] as i32;
        t[i] = a0 + a1;
        t[8 + i] = a0 - a1;
        t[4 + i] = a3 + a2;
        t[12 + i] = a3 - a2;
    }
    for i in 0..4 {
        let dc = t[i * 4] + 3;
        let a0 = dc + t[3 + i * 4];
        let a1 = t[1 + i * 4] + t[2 + i * 4];
        let a2 = t[1 + i * 4] - t[2 + i * 4];
        let a3 = dc - t[3 + i * 4];
        coefficients[(i * 4) * 16] = ((a0 + a1) >> 3) as i16;
        coefficients[(i * 4 + 1) * 16] = ((a3 + a2) >> 3) as i16;
        coefficients[(i * 4 + 2) * 16] = ((a0 - a1) >> 3) as i16;
        coefficients[(i * 4 + 3) * 16] = ((a3 - a2) >> 3) as i16;
    }
}

#[inline(always)]
fn mul1(a: i32) -> i32 {
    ((a * 20091) >> 16) + a
}

#[inline(always)]
fn mul2(a: i32) -> i32 {
    (a * 35468) >> 16
}

#[inline(always)]
fn clamp255(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Adds a block's inverse DCT to the 4x4 pixels at `at`.
fn inverse_dct_add(input: &[i16], plane: &mut [u8], at: usize, stride: usize) {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let (i0, i4, i8, i12) = (input[i] as i32, input[4 + i] as i32, input[8 + i] as i32, input[12 + i] as i32);
        let a = i0 + i8;
        let b = i0 - i8;
        let c = mul2(i4) - mul1(i12);
        let d = mul1(i4) + mul2(i12);
        t[i * 4] = a + d;
        t[i * 4 + 1] = b + c;
        t[i * 4 + 2] = b - c;
        t[i * 4 + 3] = a - d;
    }
    for i in 0..4 {
        let dc = t[i] + 4;
        let a = dc + t[8 + i];
        let b = dc - t[8 + i];
        let c = mul2(t[4 + i]) - mul1(t[12 + i]);
        let d = mul1(t[4 + i]) + mul2(t[12 + i]);
        let row = &mut plane[at + i * stride..at + i * stride + 4];
        for (pixel, value) in row.iter_mut().zip([a + d, b + c, b - c, a - d]) {
            *pixel = clamp255(*pixel as i32 + (value >> 3));
        }
    }
}

/// Adds a block with only a DC coefficient.
fn inverse_dc_add(dc: i16, plane: &mut [u8], at: usize, stride: usize) {
    let value = (dc as i32 + 4) >> 3;
    for row in 0..4 {
        for pixel in &mut plane[at + row * stride..at + row * stride + 4] {
            *pixel = clamp255(*pixel as i32 + value);
        }
    }
}

// ---------------------------------------------------------------------------
// Prediction. Pixels above the picture are 127 and those left of it 129
// (the corner above the first row is 127).

fn avg2(a: u8, b: u8) -> u8 {
    ((a as u32 + b as u32 + 1) >> 1) as u8
}

fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((a as u32 + 2 * b as u32 + c as u32 + 2) >> 2) as u8
}

/// Predicts a 16x16 or 8x8 block at (`x`, `y`) in a plane.
fn predict_block(plane: &mut [u8], stride: usize, x: usize, y: usize, size: usize, mode: u8) {
    let at = y * stride + x;
    let mut top = [127u8; 16];
    let mut left = [129u8; 16];
    if y > 0 {
        top[..size].copy_from_slice(&plane[at - stride..at - stride + size]);
    }
    if x > 0 {
        for (i, l) in left[..size].iter_mut().enumerate() {
            *l = plane[at + i * stride - 1];
        }
    }
    let corner = if y == 0 {
        127
    } else if x == 0 {
        129
    } else {
        plane[at - stride - 1]
    };
    let shift = if size == 16 { 4 } else { 3 };
    let sum = |values: &[u8]| values.iter().map(|&v| v as u32).sum::<u32>();
    let dc = match (x > 0, y > 0) {
        (true, true) => (sum(&top[..size]) + sum(&left[..size]) + size as u32) >> (shift + 1),
        (true, false) => (sum(&left[..size]) + (size as u32 >> 1)) >> shift,
        (false, true) => (sum(&top[..size]) + (size as u32 >> 1)) >> shift,
        (false, false) => 128,
    } as u8;
    for row in 0..size {
        let line = &mut plane[at + row * stride..at + row * stride + size];
        match mode {
            DC => line.fill(dc),
            V => line.copy_from_slice(&top[..size]),
            H => line.fill(left[row]),
            _ => {
                for (pixel, &t) in line.iter_mut().zip(&top[..size]) {
                    *pixel = clamp255(left[row] as i32 + t as i32 - corner as i32);
                }
            }
        }
    }
}

/// Predicts a 4x4 subblock from the 8 pixels above it (`a`, with those above
/// and to the right), the 4 to its left (`l`) and the corner (`p`).
fn predict_subblock(mode: u8, a: &[u8; 8], l: &[u8; 4], p: u8) -> [[u8; 4]; 4] {
    // The edge, from the bottom left round to the top right.
    let e = [l[3], l[2], l[1], l[0], p, a[0], a[1], a[2], a[3]];
    let e3 = |i: usize| avg3(e[i - 1], e[i], e[i + 1]);
    let e2 = |i: usize| avg2(e[i], e[i + 1]);
    let a3 = |i: usize| avg3(if i == 0 { p } else { a[i - 1] }, a[i], a[i + 1]);
    let a2 = |i: usize| avg2(a[i], a[i + 1]);
    let mut b = [[0u8; 4]; 4];
    match mode {
        DC => {
            let sum: u32 = a[..4].iter().chain(l).map(|&v| v as u32).sum();
            b = [[((sum + 4) >> 3) as u8; 4]; 4];
        }
        TM => {
            for r in 0..4 {
                for c in 0..4 {
                    b[r][c] = clamp255(l[r] as i32 + a[c] as i32 - p as i32);
                }
            }
        }
        V => {
            let row = [a3(0), a3(1), a3(2), a3(3)];
            b = [row; 4];
        }
        H => {
            let column = [avg3(p, l[0], l[1]), avg3(l[0], l[1], l[2]), avg3(l[1], l[2], l[3]), avg3(l[2], l[3], l[3])];
            for r in 0..4 {
                b[r] = [column[r]; 4];
            }
        }
        LD => {
            for r in 0..4 {
                for c in 0..4 {
                    b[r][c] = if r + c < 6 { a3(r + c + 1) } else { avg3(a[6], a[7], a[7]) };
                }
            }
        }
        RD => {
            for r in 0..4 {
                for c in 0..4 {
                    b[r][c] = e3(4 - r + c);
                }
            }
        }
        VR => {
            b[3][0] = e3(2);
            b[2][0] = e3(3);
            (b[3][1], b[1][0]) = (e3(4), e3(4));
            (b[2][1], b[0][0]) = (e2(4), e2(4));
            (b[3][2], b[1][1]) = (e3(5), e3(5));
            (b[2][2], b[0][1]) = (e2(5), e2(5));
            (b[3][3], b[1][2]) = (e3(6), e3(6));
            (b[2][3], b[0][2]) = (e2(6), e2(6));
            b[1][3] = e3(7);
            b[0][3] = e2(7);
        }
        VL => {
            b[0][0] = a2(0);
            b[1][0] = a3(1);
            (b[2][0], b[0][1]) = (a2(1), a2(1));
            (b[1][1], b[3][0]) = (a3(2), a3(2));
            (b[2][1], b[0][2]) = (a2(2), a2(2));
            (b[3][1], b[1][2]) = (a3(3), a3(3));
            (b[2][2], b[0][3]) = (a2(3), a2(3));
            (b[3][2], b[1][3]) = (a3(4), a3(4));
            b[2][3] = a3(5);
            b[3][3] = a3(6);
        }
        HD => {
            b[3][0] = e2(0);
            b[3][1] = e3(1);
            (b[2][0], b[3][2]) = (e2(1), e2(1));
            (b[2][1], b[3][3]) = (e3(2), e3(2));
            (b[2][2], b[1][0]) = (e2(2), e2(2));
            (b[2][3], b[1][1]) = (e3(3), e3(3));
            (b[1][2], b[0][0]) = (e2(3), e2(3));
            (b[1][3], b[0][1]) = (e3(4), e3(4));
            b[0][2] = e3(5);
            b[0][3] = e3(6);
        }
        HU => {
            b[0][0] = avg2(l[0], l[1]);
            b[0][1] = avg3(l[0], l[1], l[2]);
            (b[0][2], b[1][0]) = (avg2(l[1], l[2]), avg2(l[1], l[2]));
            (b[0][3], b[1][1]) = (avg3(l[1], l[2], l[3]), avg3(l[1], l[2], l[3]));
            (b[1][2], b[2][0]) = (avg2(l[2], l[3]), avg2(l[2], l[3]));
            (b[1][3], b[2][1]) = (avg3(l[2], l[3], l[3]), avg3(l[2], l[3], l[3]));
            b[2][2] = l[3];
            b[2][3] = l[3];
            b[3] = [l[3]; 4];
        }
        _ => unreachable!("subblock modes are 0 to 9"),
    }
    b
}

// ---------------------------------------------------------------------------
// The loop filter (RFC 6386, section 15), as libwebp writes it.

#[derive(Clone, Copy, Default)]
struct Filter {
    /// 2 * level + interior limit; 0 for no filtering.
    limit: i32,
    interior: i32,
    hev_threshold: i32,
    /// Whether the edges inside the macroblock are filtered too.
    inner: bool,
}

#[inline(always)]
fn s8(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline(always)]
fn s4(v: i32) -> i32 {
    v.clamp(-16, 15)
}

#[inline(always)]
fn px(p: &[u8], at: usize, step: usize, offset: isize) -> i32 {
    p[(at as isize + offset * step as isize) as usize] as i32
}

#[inline(always)]
fn set(p: &mut [u8], at: usize, step: usize, offset: isize, v: i32) {
    p[(at as isize + offset * step as isize) as usize] = clamp255(v);
}

/// Whether to filter across the edge before `at` (`step` goes across it).
#[inline(always)]
fn needs_filter(p: &[u8], at: usize, step: usize, threshold: i32) -> bool {
    let (p1, p0, q0, q1) = (px(p, at, step, -2), px(p, at, step, -1), px(p, at, step, 0), px(p, at, step, 1));
    4 * (p0 - q0).abs() + (p1 - q1).abs() <= threshold
}

#[inline(always)]
fn needs_filter2(p: &[u8], at: usize, step: usize, threshold: i32, interior: i32) -> bool {
    let v: [i32; 8] = core::array::from_fn(|i| px(p, at, step, i as isize - 4));
    let [p3, p2, p1, p0, q0, q1, q2, q3] = v;
    4 * (p0 - q0).abs() + (p1 - q1).abs() <= threshold
        && (p3 - p2).abs() <= interior
        && (p2 - p1).abs() <= interior
        && (p1 - p0).abs() <= interior
        && (q3 - q2).abs() <= interior
        && (q2 - q1).abs() <= interior
        && (q1 - q0).abs() <= interior
}

#[inline(always)]
fn high_variance(p: &[u8], at: usize, step: usize, threshold: i32) -> bool {
    let (p1, p0, q0, q1) = (px(p, at, step, -2), px(p, at, step, -1), px(p, at, step, 0), px(p, at, step, 1));
    (p1 - p0).abs() > threshold || (q1 - q0).abs() > threshold
}

/// Adjusts the two pixels by the edge, using the outer two as well.
#[inline(always)]
fn filter2(p: &mut [u8], at: usize, step: usize) {
    let (p1, p0, q0, q1) = (px(p, at, step, -2), px(p, at, step, -1), px(p, at, step, 0), px(p, at, step, 1));
    let a = 3 * (q0 - p0) + s8(p1 - q1);
    let a1 = s4((a + 4) >> 3);
    let a2 = s4((a + 3) >> 3);
    set(p, at, step, -1, p0 + a2);
    set(p, at, step, 0, q0 - a1);
}

/// The subblock edge filter: four pixels change.
#[inline(always)]
fn filter4(p: &mut [u8], at: usize, step: usize) {
    let (p1, p0, q0, q1) = (px(p, at, step, -2), px(p, at, step, -1), px(p, at, step, 0), px(p, at, step, 1));
    let a = 3 * (q0 - p0);
    let a1 = s4((a + 4) >> 3);
    let a2 = s4((a + 3) >> 3);
    let a3 = (a1 + 1) >> 1;
    set(p, at, step, -2, p1 + a3);
    set(p, at, step, -1, p0 + a2);
    set(p, at, step, 0, q0 - a1);
    set(p, at, step, 1, q1 - a3);
}

/// The macroblock edge filter: six pixels change.
#[inline(always)]
fn filter6(p: &mut [u8], at: usize, step: usize) {
    let v: [i32; 6] = core::array::from_fn(|i| px(p, at, step, i as isize - 3));
    let [p2, p1, p0, q0, q1, q2] = v;
    let a = s8(3 * (q0 - p0) + s8(p1 - q1));
    let a1 = (27 * a + 63) >> 7;
    let a2 = (18 * a + 63) >> 7;
    let a3 = (9 * a + 63) >> 7;
    set(p, at, step, -3, p2 + a3);
    set(p, at, step, -2, p1 + a2);
    set(p, at, step, -1, p0 + a1);
    set(p, at, step, 0, q0 - a1);
    set(p, at, step, 1, q1 - a2);
    set(p, at, step, 2, q2 - a3);
}

/// Filters `count` pixels along an edge: `step` crosses it, `along` runs
/// down it. `outer` is a macroblock edge.
fn filter_edge(p: &mut [u8], at: usize, step: usize, along: usize, count: usize, limit: i32, filter: &Filter, outer: bool) {
    let threshold = 2 * limit + 1;
    for i in 0..count {
        let at = at + i * along;
        if needs_filter2(p, at, step, threshold, filter.interior) {
            if high_variance(p, at, step, filter.hev_threshold) {
                filter2(p, at, step);
            } else if outer {
                filter6(p, at, step);
            } else {
                filter4(p, at, step);
            }
        }
    }
}

fn simple_edge(p: &mut [u8], at: usize, step: usize, along: usize, limit: i32) {
    let threshold = 2 * limit + 1;
    for i in 0..16 {
        let at = at + i * along;
        if needs_filter(p, at, step, threshold) {
            filter2(p, at, step);
        }
    }
}

// ---------------------------------------------------------------------------
// The frame.

#[derive(Clone, Copy, Default)]
struct Quantizer {
    y1: [i32; 2],
    y2: [i32; 2],
    uv: [i32; 2],
}

pub fn decode(data: &[u8]) -> Result<Frame> {
    let (width, height) = size(data)?;
    check_size(width, height)?;
    let tag = data[0] as usize | (data[1] as usize) << 8 | (data[2] as usize) << 16;
    let first_size = tag >> 5;
    let rest = &data[10..];
    if first_size > rest.len() {
        return Err(DAMAGED);
    }
    let mut d = Bools::new(&rest[..first_size]);
    let _color_space = d.read(128);
    let _clamping = d.read(128);

    // Segments: up to four sets of quantizer and filter strengths.
    let segmentation = d.read(128);
    let (mut update_map, mut absolute) = (false, true);
    let (mut segment_quantizers, mut segment_filters, mut segment_probabilities) = ([0i32; 4], [0i32; 4], [255u8; 3]);
    if segmentation {
        update_map = d.read(128);
        if d.read(128) {
            absolute = d.read(128);
            for q in &mut segment_quantizers {
                *q = d.optional(7);
            }
            for f in &mut segment_filters {
                *f = d.optional(6);
            }
        }
        if update_map {
            for p in &mut segment_probabilities {
                *p = if d.read(128) { d.literal(8) as u8 } else { 255 };
            }
        }
    }

    // The loop filter.
    let simple = d.read(128);
    let level = d.literal(6);
    let sharpness = d.literal(3);
    let (mut reference_deltas, mut mode_deltas) = ([0i32; 4], [0i32; 4]);
    let use_deltas = d.read(128);
    if use_deltas && d.read(128) {
        for delta in reference_deltas.iter_mut().chain(mode_deltas.iter_mut()) {
            if d.read(128) {
                *delta = d.signed(6);
            }
        }
    }
    let filter_type = if level == 0 { 0 } else if simple { 1 } else { 2 };
    let mut strengths = [[Filter::default(); 2]; 4];
    for (s, pair) in strengths.iter_mut().enumerate() {
        let base = if segmentation { segment_filters[s] + if absolute { 0 } else { level } } else { level };
        for (subblocks, strength) in pair.iter_mut().enumerate() {
            let mut level = base;
            if use_deltas {
                level += reference_deltas[0];
                if subblocks == 1 {
                    level += mode_deltas[0];
                }
            }
            let level = level.clamp(0, 63);
            if level > 0 {
                let mut interior = level;
                if sharpness > 0 {
                    interior >>= if sharpness > 4 { 2 } else { 1 };
                    interior = interior.min(9 - sharpness);
                }
                let interior = interior.max(1);
                *strength = Filter {
                    limit: 2 * level + interior,
                    interior,
                    hev_threshold: if level >= 40 {
                        2
                    } else if level >= 15 {
                        1
                    } else {
                        0
                    },
                    inner: subblocks == 1,
                };
            } else {
                *strength = Filter { inner: subblocks == 1, ..Filter::default() };
            }
        }
    }

    // The coefficients' partitions.
    let partition_count = 1usize << d.literal(2);
    let after = &rest[first_size..];
    let sizes = after.get(..3 * (partition_count - 1)).ok_or(DAMAGED)?;
    let mut left = &after[sizes.len()..];
    let mut partitions = Vec::with_capacity(partition_count);
    for p in 0..partition_count {
        let size = if p + 1 == partition_count {
            left.len()
        } else {
            (sizes[3 * p] as usize | (sizes[3 * p + 1] as usize) << 8 | (sizes[3 * p + 2] as usize) << 16).min(left.len())
        };
        partitions.push(Bools::new(&left[..size]));
        left = &left[size..];
    }

    // Quantizers.
    let base = d.literal(7);
    let deltas: [i32; 5] = core::array::from_fn(|_| d.optional(4));
    let mut quantizers = [Quantizer::default(); 4];
    for (s, quantizer) in quantizers.iter_mut().enumerate() {
        let q = if segmentation { segment_quantizers[s] + if absolute { 0 } else { base } } else { base };
        let dc = |delta: i32, max: i32| DC_TABLE[(q + delta).clamp(0, max) as usize] as i32;
        let ac = |delta: i32| AC_TABLE[(q + delta).clamp(0, 127) as usize] as i32;
        *quantizer = Quantizer {
            y1: [dc(deltas[0], 127), ac(0)],
            y2: [dc(deltas[1], 127) * 2, ((ac(deltas[2]) * 101581) >> 16).max(8)],
            uv: [dc(deltas[3], 117), ac(deltas[4])],
        };
    }
    let _refresh_probabilities = d.read(128);

    // Coefficient probabilities.
    let mut probabilities = COEFFICIENT_PROBABILITIES;
    for (t, plane) in probabilities.iter_mut().enumerate() {
        for (b, band) in plane.iter_mut().enumerate() {
            for (c, context) in band.iter_mut().enumerate() {
                for (n, probability) in context.iter_mut().enumerate() {
                    if d.read(UPDATE_PROBABILITIES[t][b][c][n]) {
                        *probability = d.literal(8) as u8;
                    }
                }
            }
        }
    }
    let skip_probability = if d.read(128) { Some(d.literal(8) as u8) } else { None };

    // The macroblocks.
    let (mbs_wide, mbs_high) = (width.div_ceil(16), height.div_ceil(16));
    let (stride, uv_stride) = (mbs_wide * 16, mbs_wide * 8);
    let mut y = vec![0u8; stride * mbs_high * 16];
    let mut u = vec![0u8; uv_stride * mbs_high * 8];
    let mut v = vec![0u8; uv_stride * mbs_high * 8];
    let mut filters = vec![Filter::default(); mbs_wide * mbs_high];
    let mut top_modes = vec![[DC; 4]; mbs_wide];
    // Which blocks above had coefficients: bits 0-3 luma, 4-5 U, 6-7 V.
    let mut top_nonzero = vec![0u8; mbs_wide];
    let mut top_nonzero_dc = vec![false; mbs_wide];
    let mut coefficients = [0i16; 384];
    for mb_y in 0..mbs_high {
        let mut left_modes = [DC; 4];
        let (mut left_nonzero, mut left_nonzero_dc) = (0u8, false);
        let tokens = &mut partitions[mb_y & (partition_count - 1)];
        for mb_x in 0..mbs_wide {
            // Its modes.
            let segment = if update_map {
                if !d.read(segment_probabilities[0]) {
                    d.read(segment_probabilities[1]) as usize
                } else {
                    2 + d.read(segment_probabilities[2]) as usize
                }
            } else {
                0
            };
            let skip = skip_probability.is_some_and(|p| d.read(p));
            let subblocks = !d.read(145);
            let mut modes = [DC; 16];
            if !subblocks {
                let mode = if d.read(156) {
                    if d.read(128) { TM } else { H }
                } else if d.read(163) {
                    V
                } else {
                    DC
                };
                modes[0] = mode;
                top_modes[mb_x] = [mode; 4];
                left_modes = [mode; 4];
            } else {
                for by in 0..4 {
                    let mut left = left_modes[by];
                    for bx in 0..4 {
                        let above = top_modes[mb_x][bx];
                        let mode = read_tree(&mut d, &SUBBLOCK_TREE, &SUBBLOCK_MODE_PROBABILITIES[above as usize][left as usize]);
                        modes[by * 4 + bx] = mode;
                        top_modes[mb_x][bx] = mode;
                        left = mode;
                    }
                    left_modes[by] = left;
                }
            }
            let uv_mode = if !d.read(142) {
                DC
            } else if !d.read(114) {
                V
            } else if d.read(183) {
                TM
            } else {
                H
            };

            // Its coefficients. Each block is 0 (nothing to add), 1 (just a
            // DC coefficient) or 2 (a whole transform).
            coefficients.fill(0);
            let mut kinds = [0u8; 24];
            let quantizer = &quantizers[segment];
            if !skip {
                let mut first = 0;
                let mut luma = &probabilities[3];
                if !subblocks {
                    let mut dc = [0i16; 16];
                    let context = top_nonzero_dc[mb_x] as usize + left_nonzero_dc as usize;
                    let n = read_coefficients(tokens, &probabilities[1], context, quantizer.y2, 0, &mut dc);
                    top_nonzero_dc[mb_x] = n > 0;
                    left_nonzero_dc = n > 0;
                    if n > 1 {
                        inverse_walsh(&dc, &mut coefficients);
                    } else {
                        let dc0 = ((dc[0] as i32 + 3) >> 3) as i16;
                        for block in 0..16 {
                            coefficients[block * 16] = dc0;
                        }
                    }
                    first = 1;
                    luma = &probabilities[0];
                }
                let (mut top, mut left) = (top_nonzero[mb_x], left_nonzero);
                for by in 0..4 {
                    let mut l = left >> by & 1;
                    for bx in 0..4 {
                        let block = by * 4 + bx;
                        let context = (l + (top >> bx & 1)) as usize;
                        let out = &mut coefficients[block * 16..block * 16 + 16];
                        let n = read_coefficients(tokens, luma, context, quantizer.y1, first, out);
                        l = (n > first) as u8;
                        top = top & !(1 << bx) | l << bx;
                        kinds[block] = if n > 1 { 2 } else { (out[0] != 0) as u8 };
                    }
                    left = left & !(1 << by) | l << by;
                }
                for (plane, shift) in [(16, 4), (20, 6)] {
                    for by in 0..2 {
                        let mut l = left >> (shift + by) & 1;
                        for bx in 0..2 {
                            let block = plane + by * 2 + bx;
                            let context = (l + (top >> (shift + bx) & 1)) as usize;
                            let out = &mut coefficients[block * 16..block * 16 + 16];
                            let n = read_coefficients(tokens, &probabilities[2], context, quantizer.uv, 0, out);
                            l = (n > 0) as u8;
                            top = top & !(1 << (shift + bx)) | l << (shift + bx);
                            kinds[block] = if n > 1 { 2 } else { (out[0] != 0) as u8 };
                        }
                        left = left & !(1 << (shift + by)) | l << (shift + by);
                    }
                }
                top_nonzero[mb_x] = top;
                left_nonzero = left;
            } else {
                top_nonzero[mb_x] = 0;
                left_nonzero = 0;
                if !subblocks {
                    top_nonzero_dc[mb_x] = false;
                    left_nonzero_dc = false;
                }
            }
            if filter_type > 0 {
                let mut filter = strengths[segment][subblocks as usize];
                filter.inner |= kinds.iter().any(|&k| k != 0);
                filters[mb_y * mbs_wide + mb_x] = filter;
            }

            // Predict, and add the differences.
            let (x0, y0) = (mb_x * 16, mb_y * 16);
            let add = |plane: &mut [u8], stride: usize, at: usize, block: usize, coefficients: &[i16; 384]| match kinds[block] {
                0 => {}
                1 => inverse_dc_add(coefficients[block * 16], plane, at, stride),
                _ => inverse_dct_add(&coefficients[block * 16..block * 16 + 16], plane, at, stride),
            };
            if subblocks {
                for by in 0..4 {
                    for bx in 0..4 {
                        let (x, yy) = (x0 + bx * 4, y0 + by * 4);
                        let at = yy * stride + x;
                        let mut above = [127u8; 8];
                        if yy > 0 {
                            above[..4].copy_from_slice(&y[at - stride..at - stride + 4]);
                            if bx < 3 {
                                above[4..].copy_from_slice(&y[at - stride + 4..at - stride + 8]);
                            }
                        }
                        // The right column's above-right pixels are those
                        // above the macroblock's top right.
                        if bx == 3 && mb_y > 0 {
                            let row = (y0 - 1) * stride;
                            if mb_x + 1 < mbs_wide {
                                above[4..].copy_from_slice(&y[row + x0 + 16..row + x0 + 20]);
                            } else {
                                above[4..].fill(y[row + x0 + 15]);
                            }
                        }
                        let mut left = [129u8; 4];
                        if x > 0 {
                            for (i, l) in left.iter_mut().enumerate() {
                                *l = y[at + i * stride - 1];
                            }
                        }
                        let corner = if yy == 0 {
                            127
                        } else if x == 0 {
                            129
                        } else {
                            y[at - stride - 1]
                        };
                        let predicted = predict_subblock(modes[by * 4 + bx], &above, &left, corner);
                        for (r, row) in predicted.iter().enumerate() {
                            y[at + r * stride..at + r * stride + 4].copy_from_slice(row);
                        }
                        add(&mut y, stride, at, by * 4 + bx, &coefficients);
                    }
                }
            } else {
                predict_block(&mut y, stride, x0, y0, 16, modes[0]);
                for block in 0..16 {
                    add(&mut y, stride, (y0 + block / 4 * 4) * stride + x0 + block % 4 * 4, block, &coefficients);
                }
            }
            for (plane, first) in [(&mut u, 16), (&mut v, 20)] {
                predict_block(plane, uv_stride, mb_x * 8, mb_y * 8, 8, uv_mode);
                for block in 0..4 {
                    let at = (mb_y * 8 + block / 2 * 4) * uv_stride + mb_x * 8 + block % 2 * 4;
                    add(plane, uv_stride, at, first + block, &coefficients);
                }
            }
        }
    }

    // The loop filter, macroblock by macroblock.
    if filter_type > 0 {
        for mb_y in 0..mbs_high {
            for mb_x in 0..mbs_wide {
                let filter = filters[mb_y * mbs_wide + mb_x];
                if filter.limit == 0 {
                    continue;
                }
                let at = mb_y * 16 * stride + mb_x * 16;
                let uv_at = mb_y * 8 * uv_stride + mb_x * 8;
                let (outer, inner) = (filter.limit + 4, filter.limit);
                if filter_type == 1 {
                    if mb_x > 0 {
                        simple_edge(&mut y, at, 1, stride, outer);
                    }
                    if filter.inner {
                        for k in [4, 8, 12] {
                            simple_edge(&mut y, at + k, 1, stride, inner);
                        }
                    }
                    if mb_y > 0 {
                        simple_edge(&mut y, at, stride, 1, outer);
                    }
                    if filter.inner {
                        for k in [4, 8, 12] {
                            simple_edge(&mut y, at + k * stride, stride, 1, inner);
                        }
                    }
                } else {
                    if mb_x > 0 {
                        filter_edge(&mut y, at, 1, stride, 16, outer, &filter, true);
                        filter_edge(&mut u, uv_at, 1, uv_stride, 8, outer, &filter, true);
                        filter_edge(&mut v, uv_at, 1, uv_stride, 8, outer, &filter, true);
                    }
                    if filter.inner {
                        for k in [4, 8, 12] {
                            filter_edge(&mut y, at + k, 1, stride, 16, inner, &filter, false);
                        }
                        filter_edge(&mut u, uv_at + 4, 1, uv_stride, 8, inner, &filter, false);
                        filter_edge(&mut v, uv_at + 4, 1, uv_stride, 8, inner, &filter, false);
                    }
                    if mb_y > 0 {
                        filter_edge(&mut y, at, stride, 1, 16, outer, &filter, true);
                        filter_edge(&mut u, uv_at, uv_stride, 1, 8, outer, &filter, true);
                        filter_edge(&mut v, uv_at, uv_stride, 1, 8, outer, &filter, true);
                    }
                    if filter.inner {
                        for k in [4, 8, 12] {
                            filter_edge(&mut y, at + k * stride, stride, 1, 16, inner, &filter, false);
                        }
                        filter_edge(&mut u, uv_at + 4 * uv_stride, uv_stride, 1, 8, inner, &filter, false);
                        filter_edge(&mut v, uv_at + 4 * uv_stride, uv_stride, 1, 8, inner, &filter, false);
                    }
                }
            }
        }
    }
    Ok(Frame { width, height, y, u, v, stride, uv_stride })
}

// ---------------------------------------------------------------------------
// YUV to RGB, as libwebp does it: chroma upsampled by weighting the four
// nearest samples 9:3:3:1, then BT.601 in fixed point.

#[inline(always)]
fn rgb(y: u32, u: u32, v: u32) -> u32 {
    let mul = |value: u32, coefficient: i32| (value as i32 * coefficient) >> 8;
    let clip = |value: i32| {
        if value & !16383 == 0 {
            (value >> 6) as u32
        } else if value < 0 {
            0
        } else {
            255
        }
    };
    let luma = mul(y, 19077);
    let r = clip(luma + mul(v, 26149) - 14234);
    let g = clip(luma - mul(u, 6419) - mul(v, 13320) + 8708);
    let b = clip(luma + mul(u, 33050) - 17685);
    0xFF00_0000 | r << 16 | g << 8 | b
}

/// One or two rows of pixels, between the chroma rows `top` and `current`
/// (U in the low half of each value, V in the high).
#[allow(clippy::too_many_arguments)]
fn upsample(top_y: &[u8], bottom_y: Option<&[u8]>, top_u: &[u8], top_v: &[u8], u: &[u8], v: &[u8], top_out: &mut [u32], mut bottom_out: Option<&mut [u32]>) {
    let len = top_out.len();
    let load = |x: usize, us: &[u8], vs: &[u8]| us[x] as u32 | (vs[x] as u32) << 16;
    let put = |out: &mut [u32], ys: &[u8], x: usize, uv: u32| out[x] = rgb(ys[x] as u32, uv & 0xFF, uv >> 16);
    let mut tl = load(0, top_u, top_v);
    let mut l = load(0, u, v);
    put(top_out, top_y, 0, (3 * tl + l + 0x0002_0002) >> 2);
    if let (Some(out), Some(ys)) = (bottom_out.as_deref_mut(), bottom_y) {
        put(out, ys, 0, (3 * l + tl + 0x0002_0002) >> 2);
    }
    for x in 1..=(len - 1) >> 1 {
        let t = load(x, top_u, top_v);
        let uv = load(x, u, v);
        let average = tl + t + l + uv + 0x0008_0008;
        let diagonal12 = (average + 2 * (t + l)) >> 3;
        let diagonal03 = (average + 2 * (tl + uv)) >> 3;
        put(top_out, top_y, 2 * x - 1, (diagonal12 + tl) >> 1);
        put(top_out, top_y, 2 * x, (diagonal03 + t) >> 1);
        if let (Some(out), Some(ys)) = (bottom_out.as_deref_mut(), bottom_y) {
            put(out, ys, 2 * x - 1, (diagonal03 + l) >> 1);
            put(out, ys, 2 * x, (diagonal12 + uv) >> 1);
        }
        tl = t;
        l = uv;
    }
    if len & 1 == 0 {
        put(top_out, top_y, len - 1, (3 * tl + l + 0x0002_0002) >> 2);
        if let (Some(out), Some(ys)) = (bottom_out.as_deref_mut(), bottom_y) {
            put(out, ys, len - 1, (3 * l + tl + 0x0002_0002) >> 2);
        }
    }
}

impl Frame {
    /// The frame as 0xAARRGGBB pixels, with `alpha` (one byte per pixel)
    /// if given.
    pub fn to_rgba(&self, alpha: Option<&[u8]>) -> Vec<u32> {
        let (w, h) = (self.width, self.height);
        let mut out = vec![0u32; w * h];
        let y_row = |r: usize| &self.y[r * self.stride..r * self.stride + w];
        let u_row = |r: usize| &self.u[r * self.uv_stride..(r + 1) * self.uv_stride];
        let v_row = |r: usize| &self.v[r * self.uv_stride..(r + 1) * self.uv_stride];
        upsample(y_row(0), None, u_row(0), v_row(0), u_row(0), v_row(0), &mut out[..w], None);
        let mut k = 1;
        while 2 * k - 1 < h {
            let top = 2 * k - 1;
            let (before, after) = out.split_at_mut(top * w + w);
            let top_out = &mut before[top * w..];
            if top + 1 < h {
                let bottom_out = &mut after[..w];
                upsample(y_row(top), Some(y_row(top + 1)), u_row(k - 1), v_row(k - 1), u_row(k), v_row(k), top_out, Some(bottom_out));
            } else {
                upsample(y_row(top), None, u_row(k - 1), v_row(k - 1), u_row(k - 1), v_row(k - 1), top_out, None);
            }
            k += 1;
        }
        if let Some(alpha) = alpha {
            for (pixel, &a) in out.iter_mut().zip(alpha) {
                *pixel = *pixel & 0xFF_FFFF | (a as u32) << 24;
            }
        }
        out
    }
}
