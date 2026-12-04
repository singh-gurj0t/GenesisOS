//! FLAC, lossless audio (RFC 9639): the stream's facts and tags, and its
//! frames decoded to samples exactly as they went in. Each frame's header
//! and contents are checked against their CRCs; a damaged frame is skipped.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::tags::Tags;

pub type Result<T> = core::result::Result<T, &'static str>;

/// What STREAMINFO says.
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamInfo {
    pub min_block: u32,
    pub max_block: u32,
    pub sample_rate: u32,
    pub channels: usize,
    pub bits: u32,
    /// Samples per channel in the whole stream (0 if unknown).
    pub total_samples: u64,
}

pub struct Flac {
    data: Vec<u8>,
    pub info: StreamInfo,
    pub tags: Tags,
    /// Where the first frame starts, and the next one to decode.
    first_frame: usize,
    next: usize,
    /// (sample, byte offset from the first frame) of SEEKTABLE's points.
    seek_points: Vec<(u64, u64)>,
    /// Each channel's samples of the frame decoded last.
    channels: Vec<Vec<i64>>,
}

/// Reads bits from the most significant down.
struct Bits<'a> {
    data: &'a [u8],
    /// The next byte to load, and bits loaded but not read.
    at: usize,
    cache: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0, cache: 0, count: 0 }
    }

    fn fill(&mut self) {
        while self.count <= 56 {
            let byte = match self.data.get(self.at) {
                Some(&b) => b,
                None => return,
            };
            self.cache |= (byte as u64) << (56 - self.count);
            self.count += 8;
            self.at += 1;
        }
    }

    /// `n` bits (up to 32) as an unsigned number.
    fn read(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if self.count < n {
            self.fill();
            if self.count < n {
                return Err("the frame ends early");
            }
        }
        let value = (self.cache >> (64 - n)) as u32;
        self.cache = if n == 64 { 0 } else { self.cache << n };
        self.count -= n;
        Ok(value)
    }

    /// `n` bits (up to 33) as a signed number.
    fn signed(&mut self, n: u32) -> Result<i64> {
        if n == 0 {
            return Ok(0);
        }
        let value = if n > 32 { ((self.read(n - 32)? as u64) << 32 | self.read(32)? as u64) as i64 } else { self.read(n)? as i64 };
        Ok(value << (64 - n) >> (64 - n))
    }

    /// Zero bits before the next one bit.
    fn unary(&mut self) -> Result<u32> {
        let mut zeros = 0;
        loop {
            if self.count == 0 {
                self.fill();
                if self.count == 0 {
                    return Err("the frame ends early");
                }
            }
            let leading = self.cache.leading_zeros().min(self.count);
            if leading < self.count {
                zeros += leading;
                self.cache = self.cache.checked_shl(leading + 1).unwrap_or(0);
                self.count -= leading + 1;
                return Ok(zeros);
            }
            zeros += self.count;
            (self.cache, self.count) = (0, 0);
            if zeros > 1 << 20 {
                return Err("a damaged residual");
            }
        }
    }

    /// A Rice-coded signed number with parameter `k`.
    fn rice(&mut self, k: u32) -> Result<i64> {
        let q = self.unary()? as u64;
        let value = q << k | self.read(k)? as u64;
        Ok((value >> 1) as i64 ^ -((value & 1) as i64))
    }

    /// Skips to the next whole byte.
    fn align(&mut self) {
        let drop = self.count % 8;
        self.cache <<= drop;
        self.count -= drop;
    }

    /// Bytes read so far (after `align`).
    fn byte_position(&self) -> usize {
        self.at - (self.count / 8) as usize
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { crc << 1 ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    static TABLE: [u16; 256] = {
        let mut table = [0u16; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = (i as u16) << 8;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 0x8000 != 0 { crc << 1 ^ 0x8005 } else { crc << 1 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    data.iter().fold(0u16, |crc, &b| crc << 8 ^ TABLE[((crc >> 8) as u8 ^ b) as usize])
}

/// A frame's header.
struct Header {
    block: usize,
    /// 0-7: that many plus one independent channels; 8 left/side, 9
    /// side/right, 10 mid/side.
    assignment: u32,
    bits: u32,
    /// The frame number (fixed block size) or first sample (variable).
    number: u64,
    variable: bool,
    /// The header's length in bytes.
    len: usize,
}

impl Flac {
    /// Reads the stream's header and metadata; frames are decoded with
    /// `read`.
    pub fn open(data: Vec<u8>) -> Result<Flac> {
        let mut at = skip_id3(&data);
        if data.get(at..at + 4) != Some(b"fLaC") {
            return Err("not a FLAC file");
        }
        at += 4;
        let (mut info, mut tags, mut seek_points) = (None, Tags::default(), Vec::new());
        loop {
            let header = data.get(at..at + 4).ok_or("the metadata ends early")?;
            let (last, kind) = (header[0] & 0x80 != 0, header[0] & 0x7F);
            let len = (header[1] as usize) << 16 | (header[2] as usize) << 8 | header[3] as usize;
            let block = data.get(at + 4..at + 4 + len).ok_or("the metadata ends early")?;
            match kind {
                0 if len >= 34 => {
                    let mut bits = Bits::new(block);
                    let min_block = bits.read(16)?;
                    let max_block = bits.read(16)?;
                    bits.read(24)?;
                    bits.read(24)?;
                    let sample_rate = bits.read(20)?;
                    let channels = bits.read(3)? as usize + 1;
                    let bps = bits.read(5)? + 1;
                    let total_samples = (bits.read(4)? as u64) << 32 | bits.read(32)? as u64;
                    if sample_rate == 0 || bps < 4 {
                        return Err("its STREAMINFO is damaged");
                    }
                    info = Some(StreamInfo { min_block, max_block, sample_rate, channels, bits: bps, total_samples });
                }
                3 => {
                    for point in block.chunks_exact(18) {
                        let sample = u64::from_be_bytes(point[..8].try_into().unwrap());
                        let offset = u64::from_be_bytes(point[8..16].try_into().unwrap());
                        if sample != u64::MAX {
                            seek_points.push((sample, offset));
                        }
                    }
                }
                4 => tags = Tags::from_vorbis_comment(block),
                _ => {}
            }
            at += 4 + len;
            if last {
                break;
            }
        }
        let info = info.ok_or("it has no STREAMINFO")?;
        let channels = vec![Vec::new(); info.channels];
        Ok(Flac { data, info, tags, first_frame: at, next: at, seek_points, channels })
    }

    /// Reads a frame header at `at`, if one is there (its CRC-8 right).
    fn header(&self, at: usize) -> Option<Header> {
        let data = self.data.get(at..)?;
        if data.len() < 6 || data[0] != 0xFF || data[1] & 0xFE != 0xF8 {
            return None;
        }
        let variable = data[1] & 1 != 0;
        let (block_code, rate_code) = (data[2] >> 4, data[2] & 0xF);
        let (assignment, size_code) = ((data[3] >> 4) as u32, (data[3] >> 1) & 7);
        if assignment > 10 || size_code == 3 || data[3] & 1 != 0 || rate_code == 15 || block_code == 0 {
            return None;
        }
        // The frame or sample number, UTF-8 style (up to 7 bytes).
        let first = data[4];
        let extra = match first.leading_ones() {
            0 => 0,
            n @ 2..=7 => n as usize - 1,
            _ => return None,
        };
        // (A first byte of n leading ones keeps 7 - n bits of the number.)
        let mut number = if extra == 0 { first as u64 } else { (first & (0x7F >> (extra + 1))) as u64 };
        let mut at_byte = 5;
        for _ in 0..extra {
            let b = *data.get(at_byte)?;
            if b & 0xC0 != 0x80 {
                return None;
            }
            number = number << 6 | (b & 0x3F) as u64;
            at_byte += 1;
        }
        let block = match block_code {
            1 => 192,
            2..=5 => 576 << (block_code - 2),
            6 => {
                at_byte += 1;
                *data.get(at_byte - 1)? as usize + 1
            }
            7 => {
                at_byte += 2;
                u16::from_be_bytes([*data.get(at_byte - 2)?, *data.get(at_byte - 1)?]) as usize + 1
            }
            _ => 256 << (block_code - 8),
        };
        let sample_rate = match rate_code {
            0 => self.info.sample_rate,
            1 => 88_200,
            2 => 176_400,
            3 => 192_000,
            4 => 8_000,
            5 => 16_000,
            6 => 22_050,
            7 => 24_000,
            8 => 32_000,
            9 => 44_100,
            10 => 48_000,
            11 => 96_000,
            12 => {
                at_byte += 1;
                *data.get(at_byte - 1)? as u32 * 1000
            }
            _ => {
                at_byte += 2;
                let value = u16::from_be_bytes([*data.get(at_byte - 2)?, *data.get(at_byte - 1)?]) as u32;
                if rate_code == 13 { value } else { value * 10 }
            }
        };
        let bits = match size_code {
            0 => self.info.bits,
            1 => 8,
            2 => 12,
            4 => 16,
            5 => 20,
            6 => 24,
            _ => 32,
        };
        if crc8(&data[..at_byte]) != *data.get(at_byte)? {
            return None;
        }
        let channels = if assignment < 8 { assignment as usize + 1 } else { 2 };
        if channels != self.info.channels || sample_rate != self.info.sample_rate {
            return None;
        }
        Some(Header { block, assignment, bits, number, variable, len: at_byte + 1 })
    }

    /// The first sample of the frame `header` begins.
    fn first_sample(&self, header: &Header) -> u64 {
        if header.variable { header.number } else { header.number * self.info.max_block.max(1) as u64 }
    }

    /// The next frame whose header is at or after `at`: its offset and
    /// header.
    fn find_frame(&self, mut at: usize) -> Option<(usize, Header)> {
        while at + 6 <= self.data.len() {
            if self.data[at] == 0xFF
                && let Some(header) = self.header(at)
            {
                return Some((at, header));
            }
            at += 1;
        }
        None
    }

    /// Decodes the next frame: each channel's samples (in `self.channels`),
    /// and its first sample number. None at the end of the stream.
    pub fn decode_frame(&mut self) -> Result<Option<(u64, usize)>> {
        loop {
            let Some((at, header)) = self.find_frame(self.next) else {
                self.next = self.data.len();
                return Ok(None);
            };
            match self.decode_at(at, &header) {
                Ok(end) => {
                    self.next = end;
                    return Ok(Some((self.first_sample(&header), header.block)));
                }
                // A damaged frame: look for the next one.
                Err(_) => self.next = at + 1,
            }
        }
    }

    /// Decodes the frame at `at`; returns where the next one starts.
    fn decode_at(&mut self, at: usize, header: &Header) -> Result<usize> {
        let data = &self.data[at..];
        let mut bits = Bits::new(data);
        for _ in 0..header.len {
            bits.read(8)?;
        }
        let block = header.block;
        let mut channels = core::mem::take(&mut self.channels);
        for (channel, samples) in channels.iter_mut().enumerate() {
            let side = matches!((header.assignment, channel), (8, 1) | (9, 0) | (10, 1));
            samples.clear();
            samples.resize(block, 0);
            let result = subframe(&mut bits, samples, header.bits + side as u32);
            if let Err(why) = result {
                self.channels = channels;
                return Err(why);
            }
        }
        match header.assignment {
            8 => {
                let (left, rest) = channels.split_at_mut(1);
                for (l, s) in left[0].iter().zip(rest[0].iter_mut()) {
                    *s = l - *s;
                }
            }
            9 => {
                let (side, rest) = channels.split_at_mut(1);
                for (s, r) in side[0].iter_mut().zip(rest[0].iter()) {
                    *s += r;
                }
            }
            10 => {
                let (mid, rest) = channels.split_at_mut(1);
                for (m, s) in mid[0].iter_mut().zip(rest[0].iter_mut()) {
                    let full = *m << 1 | (*s & 1);
                    (*m, *s) = ((full + *s) >> 1, (full - *s) >> 1);
                }
            }
            _ => {}
        }
        self.channels = channels;
        bits.align();
        let end = bits.byte_position();
        let crc = data.get(end..end + 2).ok_or("the frame ends early")?;
        if crc16(&data[..end]) != u16::from_be_bytes([crc[0], crc[1]]) {
            return Err("a frame's CRC is wrong");
        }
        Ok(at + end + 2)
    }

    /// The samples of the frame decoded last, channel by channel.
    pub fn channels(&self) -> &[Vec<i64>] {
        &self.channels
    }

    /// Goes to the frame holding sample `target`; returns that frame's
    /// first sample (decode from there and drop what's before `target`).
    pub fn seek(&mut self, target: u64) -> u64 {
        // The seek table's last point at or before it, if there's one...
        let mut low = self.first_frame;
        if let Some(&(_, offset)) = self.seek_points.iter().filter(|&&(sample, _)| sample <= target).max_by_key(|&&(sample, _)| sample) {
            low = (self.first_frame + offset as usize).min(self.data.len());
        }
        // ...then halving the distance to it.
        let mut high = self.data.len();
        let mut best = self.find_frame(low).map(|(at, h)| (at, self.first_sample(&h)));
        while high - low > 4096 {
            let middle = low + (high - low) / 2;
            match self.find_frame(middle) {
                Some((at, header)) if at < high && self.first_sample(&header) <= target => {
                    best = Some((at, self.first_sample(&header)));
                    low = at;
                }
                _ => high = middle,
            }
        }
        // Then frame by frame to the one holding it.
        let (mut at, mut first) = best.unwrap_or((self.first_frame, 0));
        while let Some((next, header)) = self.find_frame(at + 1) {
            let sample = self.first_sample(&header);
            if sample > target || sample <= first {
                break;
            }
            (at, first) = (next, sample);
        }
        self.next = at;
        first
    }
}

/// Skips an ID3v2 tag at the start (some taggers put one before FLAC's).
pub fn skip_id3(data: &[u8]) -> usize {
    if data.len() >= 10 && &data[..3] == b"ID3" {
        let size = data[6..10].iter().fold(0usize, |size, &b| size << 7 | (b & 0x7F) as usize);
        let footer = if data[5] & 0x10 != 0 { 10 } else { 0 };
        return (10 + size + footer).min(data.len());
    }
    0
}

/// Decodes one channel's subframe into `samples` (already the block's
/// length), at `bps` bits per sample.
fn subframe(bits: &mut Bits, samples: &mut [i64], bps: u32) -> Result<()> {
    if bits.read(1)? != 0 {
        return Err("a damaged subframe");
    }
    let kind = bits.read(6)?;
    let wasted = if bits.read(1)? == 1 { bits.unary()? + 1 } else { 0 };
    if wasted >= bps {
        return Err("a damaged subframe");
    }
    let bps = bps - wasted;
    match kind {
        0 => {
            let value = bits.signed(bps)?;
            samples.fill(value);
        }
        1 => {
            for s in samples.iter_mut() {
                *s = bits.signed(bps)?;
            }
        }
        8..=12 => {
            let order = (kind - 8) as usize;
            if order > samples.len() {
                return Err("a damaged subframe");
            }
            for s in samples[..order].iter_mut() {
                *s = bits.signed(bps)?;
            }
            residual(bits, samples, order)?;
            for i in order..samples.len() {
                let prediction = match order {
                    0 => 0,
                    1 => samples[i - 1],
                    2 => 2 * samples[i - 1] - samples[i - 2],
                    3 => 3 * samples[i - 1] - 3 * samples[i - 2] + samples[i - 3],
                    _ => 4 * samples[i - 1] - 6 * samples[i - 2] + 4 * samples[i - 3] - samples[i - 4],
                };
                samples[i] += prediction;
            }
        }
        32..=63 => {
            let order = (kind - 31) as usize;
            if order > samples.len() {
                return Err("a damaged subframe");
            }
            for s in samples[..order].iter_mut() {
                *s = bits.signed(bps)?;
            }
            let precision = bits.read(4)? + 1;
            if precision == 16 {
                return Err("a damaged subframe");
            }
            let shift = bits.signed(5)?;
            if shift < 0 {
                return Err("a negative LPC shift");
            }
            let mut coefficients = [0i64; 32];
            for c in coefficients[..order].iter_mut() {
                *c = bits.signed(precision)?;
            }
            residual(bits, samples, order)?;
            let coefficients = &coefficients[..order];
            for i in order..samples.len() {
                let history = &samples[i - order..i];
                let sum: i64 = coefficients.iter().zip(history.iter().rev()).map(|(c, s)| c * s).sum();
                samples[i] += sum >> shift;
            }
        }
        _ => return Err("a reserved subframe type"),
    }
    if wasted > 0 {
        for s in samples.iter_mut() {
            *s <<= wasted;
        }
    }
    Ok(())
}

/// Reads the Rice-coded residual into `samples[order..]`.
fn residual(bits: &mut Bits, samples: &mut [i64], order: usize) -> Result<()> {
    let method = bits.read(2)?;
    let (parameter_bits, escape) = match method {
        0 => (4, 15),
        1 => (5, 31),
        _ => return Err("a reserved residual coding"),
    };
    let partition_order = bits.read(4)?;
    let partitions = 1usize << partition_order;
    let per = samples.len() >> partition_order;
    if per << partition_order != samples.len() || per < order {
        return Err("a damaged residual");
    }
    let mut at = order;
    for p in 0..partitions {
        let count = if p == 0 { per - order } else { per };
        let k = bits.read(parameter_bits)?;
        let part = &mut samples[at..at + count];
        if k == escape {
            let n = bits.read(5)?;
            for s in part.iter_mut() {
                *s = bits.signed(n)?;
            }
        } else {
            for s in part.iter_mut() {
                *s = bits.rice(k)?;
            }
        }
        at += count;
    }
    Ok(())
}

impl Flac {
    /// The stream's name for logs.
    pub fn describe(&self) -> String {
        alloc::format!("FLAC, {} Hz, {} channels, {} bits", self.info.sample_rate, self.info.channels, self.info.bits)
    }
}
