//! JPEG (ITU T.81, with JFIF's colours): baseline and progressive, any
//! sampling, restart markers, greyscale and YCbCr (and Adobe's RGB, CMYK
//! and YCCK). Every
//! scan's coefficients are collected first; then each 8×8 block is
//! dequantized and turned back into pixels (an inverse DCT), and the colour
//! planes are combined, chroma smoothly upsampled as libjpeg does.

use alloc::vec;
use alloc::vec::Vec;

use crate::{Image, Result, Run, check_size};

const DAMAGED: &str = "the JPEG picture is damaged";

/// Where each coefficient of the zig-zag order sits in an 8×8 block.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29,
    22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Codes up to this many bits long are found with one table lookup.
const FAST: u32 = 9;

#[derive(Clone, Default)]
struct Huffman {
    /// For each code length: the largest code (or -1), and where its
    /// values start minus the smallest code.
    max_code: [i32; 18],
    offset: [i32; 17],
    values: Vec<u8>,
    /// For each value of the next FAST bits: the code's length << 8 and
    /// its value, or 0 where the code is longer.
    fast: Vec<u16>,
}

impl Huffman {
    fn new(counts: &[u8; 16], values: &[u8]) -> Huffman {
        let mut table = Huffman { max_code: [-1; 18], offset: [0; 17], values: values.to_vec(), fast: vec![0; 1 << FAST] };
        let (mut code, mut index) = (0i32, 0i32);
        for length in 1..=16 {
            let count = counts[length - 1] as i32;
            if count > 0 {
                table.offset[length] = index - code;
                if length as u32 <= FAST {
                    for k in 0..count {
                        let Some(&value) = values.get((index + k) as usize) else { break };
                        let first = ((code + k) as usize) << (FAST as usize - length);
                        for slot in &mut table.fast[first..first + (1 << (FAST as usize - length))] {
                            *slot = (length as u16) << 8 | value as u16;
                        }
                    }
                }
                code += count;
                index += count;
                table.max_code[length] = code - 1;
            }
            code <<= 1;
        }
        table.max_code[17] = i32::MAX;
        table
    }
}

#[derive(Clone, Default)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    quant: usize,
    /// Blocks across and down, padded out to whole MCUs.
    blocks_wide: usize,
    blocks_high: usize,
    /// Its size in pixels, before padding.
    width: usize,
    height: usize,
    coefficients: Vec<i16>,
    dc: usize,
    ac: usize,
    predictor: i32,
}

/// Reads the entropy-coded data a bit at a time, most significant first,
/// taking out the zero byte stuffed after each 0xFF and stopping at a
/// marker.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    buffer: u32,
    count: u32,
    marker: Option<u8>,
}

impl Bits<'_> {
    fn fill(&mut self) {
        while self.count <= 24 {
            let byte = if self.marker.is_some() {
                0
            } else {
                match (self.data.get(self.at), self.data.get(self.at + 1)) {
                    (Some(0xFF), Some(0)) => {
                        self.at += 2;
                        0xFF
                    }
                    (Some(0xFF), Some(&next)) => {
                        self.marker = Some(next);
                        0
                    }
                    (Some(&byte), _) => {
                        self.at += 1;
                        byte
                    }
                    (None, _) => 0,
                }
            };
            self.buffer |= (byte as u32) << (24 - self.count);
            self.count += 8;
        }
    }

    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        self.fill();
        let value = self.buffer >> (32 - n);
        self.buffer <<= n;
        self.count -= n;
        value
    }

    fn bit(&mut self) -> bool {
        self.bits(1) == 1
    }

    /// A value of `n` bits, its sign carried the JPEG way.
    fn signed(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let value = self.bits(n) as i32;
        if value < 1 << (n - 1) { value - (1 << n) + 1 } else { value }
    }

    fn decode(&mut self, table: &Huffman) -> Result<u8> {
        // Most codes are short: one look in the table. (After `fill` there
        // are always more than FAST bits.)
        self.fill();
        let entry = table.fast.get((self.buffer >> (32 - FAST)) as usize).copied().unwrap_or(0);
        if entry != 0 {
            let length = (entry >> 8) as u32;
            self.buffer <<= length;
            self.count -= length;
            return Ok(entry as u8);
        }
        let mut code = 0i32;
        for length in 1..=16 {
            code = code << 1 | self.bits(1) as i32;
            if code <= table.max_code[length] {
                return table.values.get((code + table.offset[length]) as usize).copied().ok_or(DAMAGED);
            }
        }
        Err(DAMAGED)
    }

    /// Skips the restart marker due now, and starts afresh after it.
    fn restart(&mut self) {
        match self.marker {
            Some(0xD0..=0xD7) => self.at += 2,
            _ => {
                // Look for it, should the data be off.
                while self.at + 1 < self.data.len() && !(self.data[self.at] == 0xFF && (0xD0..=0xD7).contains(&self.data[self.at + 1])) {
                    self.at += 1;
                }
                self.at = (self.at + 2).min(self.data.len());
            }
        }
        (self.buffer, self.count, self.marker) = (0, 0, None);
    }
}

struct Decoder {
    width: usize,
    height: usize,
    progressive: bool,
    components: Vec<Component>,
    quant: [[u16; 64]; 4],
    dc_tables: [Huffman; 4],
    ac_tables: [Huffman; 4],
    restart_interval: usize,
    max_h: usize,
    max_v: usize,
    /// Adobe's marker's colour transform (0: none, RGB or CMYK; 1: YCbCr;
    /// 2: YCCK), if it has one.
    adobe: Option<u8>,
    eob_run: u32,
}

/// A picture's samples, before they're colours: grey (1 per pixel), RGB
/// (3) or CMYK (4), as stored. (Adobe's programs store CMYK inverted.)
pub struct Samples {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub data: Vec<u8>,
    /// It had Adobe's marker (so CMYK in it is inverted).
    pub adobe: bool,
}

impl Samples {
    /// As colours.
    pub fn to_image(&self) -> Image {
        let n = self.channels;
        let pixels = self
            .data
            .chunks_exact(n)
            .map(|p| {
                let (r, g, b) = match n {
                    1 => (p[0] as u32, p[0] as u32, p[0] as u32),
                    3 => (p[0] as u32, p[1] as u32, p[2] as u32),
                    _ => {
                        let (c, m, y, k) = if self.adobe { (p[0] as u32, p[1] as u32, p[2] as u32, p[3] as u32) } else { (255 - p[0] as u32, 255 - p[1] as u32, 255 - p[2] as u32, 255 - p[3] as u32) };
                        (c * k / 255, m * k / 255, y * k / 255)
                    }
                };
                0xFF00_0000 | r << 16 | g << 8 | b
            })
            .collect();
        Image { width: self.width, height: self.height, pixels }
    }
}

pub fn decode(data: &[u8]) -> Result<Image> {
    decode_with(data, &crate::serial)
}

/// `decode`, with the last stage (the inverse DCT, upsampling and colour)
/// split up through `run`.
pub fn decode_with(data: &[u8], run: Run) -> Result<Image> {
    decode_samples_with(data, run).map(|s| s.to_image())
}

/// The picture's samples, without turning CMYK into colours.
pub fn decode_samples(data: &[u8]) -> Result<Samples> {
    decode_samples_with(data, &crate::serial)
}

/// `decode_samples`, with the last stage split up through `run`.
pub fn decode_samples_with(data: &[u8], run: Run) -> Result<Samples> {
    if data.get(..2) != Some(&[0xFF, 0xD8]) {
        return Err("it isn't a JPEG picture");
    }
    let mut decoder = Decoder {
        width: 0,
        height: 0,
        progressive: false,
        components: Vec::new(),
        quant: [[1; 64]; 4],
        dc_tables: Default::default(),
        ac_tables: Default::default(),
        restart_interval: 0,
        max_h: 1,
        max_v: 1,
        adobe: None,
        eob_run: 0,
    };
    let mut at = 2;
    loop {
        // The next marker (skipping any fill bytes).
        while data.get(at) == Some(&0xFF) && data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let (Some(0xFF), Some(&marker)) = (data.get(at), data.get(at + 1)) else {
            break; // ran out: show what there is
        };
        at += 2;
        if marker == 0xD9 {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        let length = u16::from_be_bytes(data.get(at..at + 2).ok_or(DAMAGED)?.try_into().unwrap()) as usize;
        let body = data.get(at + 2..at + length).ok_or(DAMAGED)?;
        match marker {
            0xC0 | 0xC1 | 0xC2 => decoder.frame(body, marker == 0xC2)?,
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Err("lossless and arithmetic-coded JPEGs aren't supported"),
            0xC4 => decoder.huffman_tables(body)?,
            0xDB => decoder.quantization_tables(body)?,
            0xDD => decoder.restart_interval = u16::from_be_bytes([body[0], body[1]]) as usize,
            0xEE if body.starts_with(b"Adobe") && body.len() >= 12 => decoder.adobe = Some(body[11]),
            0xDA => {
                at += length;
                at = decoder.scan(body, data, at)?;
                continue;
            }
            _ => {}
        }
        at += length;
    }
    if decoder.components.is_empty() {
        return Err("the JPEG picture has no frame");
    }
    Ok(decoder.finish(run))
}

impl Decoder {
    fn frame(&mut self, body: &[u8], progressive: bool) -> Result<()> {
        if body.len() < 6 || body[0] != 8 {
            return Err("only 8-bit JPEGs are supported");
        }
        self.height = u16::from_be_bytes([body[1], body[2]]) as usize;
        self.width = u16::from_be_bytes([body[3], body[4]]) as usize;
        check_size(self.width, self.height)?;
        self.progressive = progressive;
        let count = body[5] as usize;
        if !matches!(count, 1 | 3 | 4) {
            return Err("only greyscale, colour and CMYK JPEGs are supported");
        }
        for i in 0..count {
            let c = body.get(6 + i * 3..9 + i * 3).ok_or(DAMAGED)?;
            let (h, v) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(DAMAGED);
            }
            self.components.push(Component { id: c[0], h, v, quant: (c[2] & 3) as usize, ..Component::default() });
        }
        self.max_h = self.components.iter().map(|c| c.h).max().unwrap();
        self.max_v = self.components.iter().map(|c| c.v).max().unwrap();
        let (mcus_wide, mcus_high) = (self.width.div_ceil(8 * self.max_h), self.height.div_ceil(8 * self.max_v));
        for c in &mut self.components {
            c.blocks_wide = mcus_wide * c.h;
            c.blocks_high = mcus_high * c.v;
            c.width = (self.width * c.h).div_ceil(self.max_h);
            c.height = (self.height * c.v).div_ceil(self.max_v);
            c.coefficients = vec![0; c.blocks_wide * c.blocks_high * 64];
        }
        Ok(())
    }

    fn huffman_tables(&mut self, mut body: &[u8]) -> Result<()> {
        while body.len() >= 17 {
            let (class, id) = (body[0] >> 4, (body[0] & 3) as usize);
            let counts: [u8; 16] = body[1..17].try_into().unwrap();
            let total: usize = counts.iter().map(|&c| c as usize).sum();
            let values = body.get(17..17 + total).ok_or(DAMAGED)?;
            let table = Huffman::new(&counts, values);
            if class == 0 {
                self.dc_tables[id] = table;
            } else {
                self.ac_tables[id] = table;
            }
            body = &body[17 + total..];
        }
        Ok(())
    }

    fn quantization_tables(&mut self, mut body: &[u8]) -> Result<()> {
        while !body.is_empty() {
            let (wide, id) = (body[0] >> 4 != 0, (body[0] & 3) as usize);
            let size = if wide { 128 } else { 64 };
            let values = body.get(1..1 + size).ok_or(DAMAGED)?;
            for k in 0..64 {
                // Given in zig-zag order; kept in natural order.
                self.quant[id][ZIGZAG[k]] = if wide { u16::from_be_bytes([values[2 * k], values[2 * k + 1]]) } else { values[k] as u16 };
            }
            body = &body[1 + size..];
        }
        Ok(())
    }

    /// A scan: which components, which coefficients, which bits. Decodes its
    /// data, which starts at `at`; returns where the next marker is.
    fn scan(&mut self, header: &[u8], data: &[u8], at: usize) -> Result<usize> {
        let count = *header.first().ok_or(DAMAGED)? as usize;
        let mut order = Vec::new();
        for i in 0..count {
            let (id, tables) = (*header.get(1 + i * 2).ok_or(DAMAGED)?, *header.get(2 + i * 2).ok_or(DAMAGED)?);
            let index = self.components.iter().position(|c| c.id == id).ok_or(DAMAGED)?;
            self.components[index].dc = (tables >> 4 & 3) as usize;
            self.components[index].ac = (tables & 3) as usize;
            order.push(index);
        }
        let rest = header.get(1 + count * 2..4 + count * 2).ok_or(DAMAGED)?;
        let (start, end, high, low) = (rest[0] as usize, (rest[1] as usize).min(63), rest[2] >> 4, rest[2] & 15);
        let mut bits = Bits { data, at, buffer: 0, count: 0, marker: None };
        for &i in &order {
            self.components[i].predictor = 0;
        }
        self.eob_run = 0;
        let mut until_restart = if self.restart_interval > 0 { self.restart_interval } else { usize::MAX };
        // One block at a time across the component, or MCU by MCU.
        let units: Vec<(usize, usize, usize)> = if order.len() == 1 {
            let c = &self.components[order[0]];
            let (wide, high_blocks) = (c.width.div_ceil(8), c.height.div_ceil(8));
            (0..high_blocks).flat_map(|y| (0..wide).map(move |x| (x, y, usize::MAX))).collect()
        } else {
            let (wide, high_mcus) = (self.width.div_ceil(8 * self.max_h), self.height.div_ceil(8 * self.max_v));
            (0..high_mcus).flat_map(|y| (0..wide).map(move |x| (x, y, 0))).collect()
        };
        for (x, y, interleaved) in units {
            if interleaved == usize::MAX {
                let c = order[0];
                let block = y * self.components[c].blocks_wide + x;
                self.block(&mut bits, c, block, start, end, high, low)?;
            } else {
                for &c in &order {
                    let (h, v, wide) = (self.components[c].h, self.components[c].v, self.components[c].blocks_wide);
                    for by in 0..v {
                        for bx in 0..h {
                            let block = (y * v + by) * wide + x * h + bx;
                            self.block(&mut bits, c, block, start, end, high, low)?;
                        }
                    }
                }
            }
            until_restart -= 1;
            if until_restart == 0 {
                until_restart = self.restart_interval;
                bits.restart();
                for &i in &order {
                    self.components[i].predictor = 0;
                }
                self.eob_run = 0;
            }
        }
        // Past the data to the next marker.
        let mut at = bits.at;
        while at + 1 < data.len() && !(data[at] == 0xFF && data[at + 1] != 0 && !(0xD0..=0xD7).contains(&data[at + 1])) {
            at += 1;
        }
        Ok(at)
    }

    /// One block's coefficients in a scan.
    #[allow(clippy::too_many_arguments)]
    fn block(&mut self, bits: &mut Bits, c: usize, block: usize, start: usize, end: usize, high: u8, low: u8) -> Result<()> {
        let component = &mut self.components[c];
        let Some(coefficients) = component.coefficients.get_mut(block * 64..block * 64 + 64) else { return Ok(()) };
        let (dc_table, ac_table) = (&self.dc_tables[component.dc], &self.ac_tables[component.ac]);
        if !self.progressive {
            // Baseline: the DC difference, then the AC run lengths.
            let size = bits.decode(dc_table)? as u32;
            component.predictor += bits.signed(size);
            coefficients[0] = component.predictor as i16;
            let mut k = 1;
            while k < 64 {
                let symbol = bits.decode(ac_table)?;
                let (run, size) = ((symbol >> 4) as usize, (symbol & 15) as u32);
                if size == 0 {
                    if run != 15 {
                        break;
                    }
                    k += 16;
                    continue;
                }
                k += run;
                if k > 63 {
                    break;
                }
                coefficients[ZIGZAG[k]] = bits.signed(size) as i16;
                k += 1;
            }
            return Ok(());
        }
        if start == 0 {
            // Progressive DC: first the top bits, then one more bit a scan.
            if high == 0 {
                let size = bits.decode(dc_table)? as u32;
                component.predictor += bits.signed(size);
                coefficients[0] = (component.predictor * (1 << low)) as i16;
            } else if bits.bit() {
                coefficients[0] |= 1 << low;
            }
            return Ok(());
        }
        if high == 0 {
            // Progressive AC, first pass: like baseline, plus runs of blocks
            // with nothing more in this band ("end of band" runs).
            if self.eob_run > 0 {
                self.eob_run -= 1;
                return Ok(());
            }
            let mut k = start;
            while k <= end {
                let symbol = bits.decode(ac_table)?;
                let (run, size) = ((symbol >> 4) as u32, (symbol & 15) as u32);
                if size == 0 {
                    if run < 15 {
                        self.eob_run = (1 << run) - 1 + bits.bits(run);
                        break;
                    }
                    k += 16;
                    continue;
                }
                k += run as usize;
                if k > 63 {
                    break;
                }
                coefficients[ZIGZAG[k]] = (bits.signed(size) * (1 << low)) as i16;
                k += 1;
            }
            return Ok(());
        }
        // Progressive AC refinement: one more bit for each coefficient
        // already non-zero, and new ones (±1 at this bit) among the zeros.
        let bit = 1i16 << low;
        let refine = |bits: &mut Bits, value: &mut i16| {
            if bits.bit() && *value & bit == 0 {
                *value += if *value > 0 { bit } else { -bit };
            }
        };
        let mut k = start;
        if self.eob_run == 0 {
            while k <= end {
                let symbol = bits.decode(ac_table)?;
                let (mut run, size) = ((symbol >> 4) as i32, symbol & 15);
                let mut value = 0i16;
                if size == 0 {
                    if run < 15 {
                        self.eob_run = (1 << run) + bits.bits(run as u32);
                        break;
                    }
                } else {
                    value = if bits.bit() { bit } else { -bit };
                }
                while k <= end {
                    let coefficient = &mut coefficients[ZIGZAG[k]];
                    k += 1;
                    if *coefficient != 0 {
                        refine(bits, coefficient);
                    } else {
                        if run == 0 {
                            if value != 0 {
                                *coefficient = value;
                            }
                            break;
                        }
                        run -= 1;
                    }
                }
            }
        }
        if self.eob_run > 0 {
            // The rest of the band: refine what's already there.
            while k <= end {
                let coefficient = &mut coefficients[ZIGZAG[k]];
                if *coefficient != 0 {
                    refine(bits, coefficient);
                }
                k += 1;
            }
            self.eob_run -= 1;
        }
        Ok(())
    }

    /// Turns the coefficients into samples. Bands of block rows, and of
    /// output rows, are independent: `run` may do them at once.
    fn finish(self, run: Run) -> Samples {
        // Each component's samples, a plane of its padded size, made four
        // block rows at a time.
        let mut planes: Vec<(usize, usize, Vec<u8>)> = self.components.iter().map(|c| (c.blocks_wide * 8, c.blocks_high * 8, vec![0u8; c.blocks_wide * 64 * c.blocks_high])).collect();
        const BLOCK_ROWS: usize = 4;
        let bands: Vec<(usize, usize)> = self.components.iter().enumerate().flat_map(|(i, c)| (0..c.blocks_high).step_by(BLOCK_ROWS).map(move |by| (i, by))).collect();
        {
            let outs: Vec<Shared> = planes.iter_mut().map(|(_, _, plane)| Shared::new(plane)).collect();
            run(bands.len(), &|band| {
                let (i, first) = bands[band];
                let c = &self.components[i];
                let (wide, quant) = (c.blocks_wide * 8, &self.quant[c.quant]);
                let last = (first + BLOCK_ROWS).min(c.blocks_high);
                // SAFETY: each band writes only its own block rows.
                let plane = unsafe { outs[i].part(first * 8 * wide, last * 8 * wide) };
                for by in first..last {
                    for bx in 0..c.blocks_wide {
                        let block = &c.coefficients[(by * c.blocks_wide + bx) * 64..][..64];
                        let mut values = [0i32; 64];
                        for k in 0..64 {
                            values[k] = block[k] as i32 * quant[k] as i32;
                        }
                        idct(&values, &mut plane[(by - first) * 8 * wide + bx * 8..], wide);
                    }
                }
            });
        }

        let adobe = self.adobe.is_some();
        if planes.len() == 1 {
            let (wide, _, plane) = &planes[0];
            let mut data = vec![0u8; self.width * self.height];
            for y in 0..self.height {
                data[y * self.width..(y + 1) * self.width].copy_from_slice(&plane[y * wide..y * wide + self.width]);
            }
            return Samples { width: self.width, height: self.height, channels: 1, data, adobe };
        }
        let n = planes.len().min(4);
        // Adobe's transform: none for RGB or CMYK; YCbCr (or YCCK, with K
        // as it is) otherwise, and by default for three components.
        let ycc = match (self.adobe, n) {
            (Some(t), _) => t != 0,
            (None, 3) => true,
            (None, _) => false,
        };
        // Rows at a time: each plane's row at full size (chroma smoothly
        // upsampled), then combined.
        let (width, height) = (self.width, self.height);
        let mut data = vec![0u8; width * height * n];
        const ROWS: usize = 16;
        let out = Shared::new(&mut data);
        run(height.div_ceil(ROWS), &|band| {
            let (first, last) = (band * ROWS, ((band + 1) * ROWS).min(height));
            // SAFETY: each band writes only its own rows.
            let rows = unsafe { out.part(first * width * n, last * width * n) };
            let mut full = [vec![0u8; width], vec![0u8; width], vec![0u8; width], vec![0u8; width]];
            for y in first..last {
                for (k, (c, (wide, high, plane))) in self.components.iter().zip(&planes).take(n).enumerate() {
                    upsample_row(plane, *wide, *high, self.max_h / c.h, self.max_v / c.v, width, height, y, &mut full[k]);
                }
                let row = &mut rows[(y - first) * width * n..(y - first + 1) * width * n];
                for x in 0..width {
                    let (a, b, c) = (full[0][x] as i32, full[1][x] as i32, full[2][x] as i32);
                    let (r, g, b) = if ycc {
                        // JFIF YCbCr, in 16.16 fixed point.
                        let (cb, cr) = (b - 128, c - 128);
                        (a + ((91881 * cr + 32768) >> 16), a + ((-22554 * cb - 46802 * cr + 32768) >> 16), a + ((116130 * cb + 32768) >> 16))
                    } else {
                        (a, b, c)
                    };
                    let pixel = &mut row[x * n..x * n + n];
                    if n == 4 {
                        // YCCK holds the inverse of CMY (libjpeg's convention).
                        let (r, g, b) = if ycc { (255 - r, 255 - g, 255 - b) } else { (r, g, b) };
                        pixel.copy_from_slice(&[r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8, full[3][x]]);
                    } else {
                        pixel.copy_from_slice(&[r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8]);
                    }
                }
            }
        });
        Samples { width, height, channels: n, data, adobe }
    }
}

// The inverse DCT in integers (the Loeffler, Ligtenberg and Moschytz
// factoring, as libjpeg's accurate integer version has it): constants are
// cosines in 13-bit fixed point, the first pass keeps 2 more bits, and the
// second divides out all of that and the transform's factor of 8. It's
// quick with or without floating point (the kernel decodes wallpapers).
const CONST_BITS: u32 = 13;
const PASS1_BITS: u32 = 2;
const FIX_0_298631336: i64 = 2446;
const FIX_0_390180644: i64 = 3196;
const FIX_0_541196100: i64 = 4433;
const FIX_0_765366865: i64 = 6270;
const FIX_0_899976223: i64 = 7373;
const FIX_1_175875602: i64 = 9633;
const FIX_1_501321110: i64 = 12299;
const FIX_1_847759065: i64 = 15137;
const FIX_1_961570560: i64 = 16069;
const FIX_2_053119869: i64 = 16819;
const FIX_2_562915447: i64 = 20995;
const FIX_3_072711026: i64 = 25172;

/// `x` divided by 2^n, rounded.
fn descale(x: i64, n: u32) -> i64 {
    (x + (1 << (n - 1))) >> n
}

/// One 8-point inverse DCT: `get(k)` is input k, `put(k, value)` output
/// k, before descaling by `shift`.
#[inline(always)]
fn idct8(get: impl Fn(usize) -> i64, mut put: impl FnMut(usize, i64), shift: u32) {
    // The even part.
    let (z2, z3) = (get(2), get(6));
    let z1 = (z2 + z3) * FIX_0_541196100;
    let tmp2 = z1 - z3 * FIX_1_847759065;
    let tmp3 = z1 + z2 * FIX_0_765366865;
    let (z2, z3) = (get(0), get(4));
    let tmp0 = (z2 + z3) << CONST_BITS;
    let tmp1 = (z2 - z3) << CONST_BITS;
    let (tmp10, tmp13, tmp11, tmp12) = (tmp0 + tmp3, tmp0 - tmp3, tmp1 + tmp2, tmp1 - tmp2);
    // The odd part.
    let (t0, t1, t2, t3) = (get(7), get(5), get(3), get(1));
    let (z1, z2, z3, z4) = (t0 + t3, t1 + t2, t0 + t2, t1 + t3);
    let z5 = (z3 + z4) * FIX_1_175875602;
    let (t0, t1, t2, t3) = (t0 * FIX_0_298631336, t1 * FIX_2_053119869, t2 * FIX_3_072711026, t3 * FIX_1_501321110);
    let (z1, z2) = (-z1 * FIX_0_899976223, -z2 * FIX_2_562915447);
    let (z3, z4) = (-z3 * FIX_1_961570560 + z5, -z4 * FIX_0_390180644 + z5);
    let (t0, t1, t2, t3) = (t0 + z1 + z3, t1 + z2 + z4, t2 + z2 + z3, t3 + z1 + z4);
    put(0, descale(tmp10 + t3, shift));
    put(7, descale(tmp10 - t3, shift));
    put(1, descale(tmp11 + t2, shift));
    put(6, descale(tmp11 - t2, shift));
    put(2, descale(tmp12 + t1, shift));
    put(5, descale(tmp12 - t1, shift));
    put(3, descale(tmp13 + t0, shift));
    put(4, descale(tmp13 - t0, shift));
}

/// The inverse DCT of one block of dequantized coefficients (columns,
/// then rows), into `out` with rows `stride` apart.
fn idct(block: &[i32; 64], out: &mut [u8], stride: usize) {
    let mut work = [0i64; 64];
    for x in 0..8 {
        // A column with only its DC term is that, everywhere.
        if (1..8).all(|y| block[y * 8 + x] == 0) {
            let dc = (block[x] as i64) << PASS1_BITS;
            for y in 0..8 {
                work[y * 8 + x] = dc;
            }
            continue;
        }
        idct8(|k| block[k * 8 + x] as i64, |k, v| work[k * 8 + x] = v, CONST_BITS - PASS1_BITS);
    }
    for y in 0..8 {
        let row = &work[y * 8..y * 8 + 8];
        let line = &mut out[y * stride..y * stride + 8];
        if row[1..].iter().all(|&v| v == 0) {
            let value = (descale(row[0], PASS1_BITS + 3) + 128).clamp(0, 255) as u8;
            line.fill(value);
            continue;
        }
        idct8(|k| row[k], |k, v| line[k] = (v + 128).clamp(0, 255) as u8, CONST_BITS + PASS1_BITS + 3);
    }
}

/// A plane's row `y` at full size: each sample from the nearest at factors
/// other than 2; at 2 (the usual), a 3:1 blend with the next nearest each
/// way, the way libjpeg's "fancy upsampling" does.
#[allow(clippy::too_many_arguments)]
fn upsample_row(plane: &[u8], wide: usize, high: usize, sx: usize, sy: usize, width: usize, height: usize, y: usize, out: &mut [u8]) {
    let at = |x: usize, y: usize| plane[y.min(high - 1) * wide + x.min(wide - 1)] as u32;
    let (cw, ch) = (width.div_ceil(sx), height.div_ceil(sy));
    {
        let (cy, ny) = if sy == 2 {
            let cy = y / 2;
            (cy, if y % 2 == 0 { cy.saturating_sub(1) } else { (cy + 1).min(ch - 1) })
        } else {
            (y / sy, y / sy)
        };
        for x in 0..width {
            let (cx, nx) = if sx == 2 {
                let cx = x / 2;
                (cx, if x % 2 == 0 { cx.saturating_sub(1) } else { (cx + 1).min(cw - 1) })
            } else {
                (x / sx, x / sx)
            };
            let value = match (sx == 2, sy == 2) {
                (true, true) => (9 * at(cx, cy) + 3 * at(nx, cy) + 3 * at(cx, ny) + at(nx, ny) + 8) / 16,
                (true, false) => (3 * at(cx, cy) + at(nx, cy) + 2) / 4,
                (false, true) => (3 * at(cx, cy) + at(cx, ny) + 2) / 4,
                (false, false) => at(cx, cy),
            };
            out[x] = value as u8;
        }
    }
}

/// A buffer that several threads fill, each its own part.
struct Shared {
    start: *mut u8,
    len: usize,
}

// SAFETY: parts handed out don't overlap (each caller of `part` promises).
unsafe impl Sync for Shared {}

impl Shared {
    fn new(buffer: &mut [u8]) -> Shared {
        Shared { start: buffer.as_mut_ptr(), len: buffer.len() }
    }

    /// Bytes `from..to`.
    ///
    /// # Safety
    /// No other part in use may overlap them, and the buffer must outlive
    /// the part.
    #[allow(clippy::mut_from_ref)]
    unsafe fn part(&self, from: usize, to: usize) -> &mut [u8] {
        assert!(from <= to && to <= self.len);
        unsafe { core::slice::from_raw_parts_mut(self.start.add(from), to - from) }
    }
}

#[cfg(test)]
mod tests {
    use crate::testing::check;

    #[test]
    fn baseline() {
        check("baseline444.jpg", 1.0, 12);
        check("gray.jpg", 1.0, 12);
        check("baseline.jpg", 1.5, 40);
        check("restarts.jpg", 1.5, 40);
    }

    #[test]
    fn progressive() {
        check("progressive444.jpg", 1.0, 12);
        check("progressive.jpg", 1.5, 40);
    }

    #[test]
    fn threads_give_the_same_picture() {
        // Four threads, each taking every fourth part.
        let threads = |count: usize, job: &(dyn Fn(usize) + Sync)| {
            std::thread::scope(|s| {
                for t in 0..4 {
                    s.spawn(move || (t..count).step_by(4).for_each(job));
                }
            })
        };
        for name in ["baseline.jpg", "baseline444.jpg", "gray.jpg", "progressive.jpg", "progressive444.jpg", "restarts.jpg"] {
            let data = std::fs::read(alloc::format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            let alone = super::decode(&data).unwrap();
            let shared = super::decode_with(&data, &threads).unwrap();
            assert_eq!((alone.width, alone.height), (shared.width, shared.height), "{name}");
            assert!(alone.pixels == shared.pixels, "{name} differs on threads");
        }
    }
}
