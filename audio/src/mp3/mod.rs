//! MP3: MPEG-1 Audio Layer III (ISO/IEC 11172-3), at 32, 44.1 and 48 kHz,
//! decoded in whole numbers: 64-bit fixed point with 28 fraction bits.
//!
//! A frame's side information says how its two granules (576 lines each,
//! per channel) were coded; their main data (scalefactors, then Huffman
//! codes) may start in earlier frames (the bit reservoir). Each granule's
//! lines are requantized, joint stereo undone, short blocks reordered,
//! aliasing between subbands taken out, turned back into time by the IMDCT
//! (overlapping the granule before), and the 32 subbands joined by the
//! polyphase synthesis filterbank.
//!
//! The tables that can only be copied from the standard are in `tables`
//! (from pdmp3, public domain); everything else is worked out when a file
//! is opened. A Xing/Info frame gives the length, and LAME's encoder delay
//! and padding make playback gapless; the ID3v2 (or v1) tag gives the name.

mod tables;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::resample::{cos, sin};
use crate::tags::Tags;
use tables::{LONG_BANDS, SHORT_BANDS, TABLES, WINDOW};

pub type Result<T> = core::result::Result<T, &'static str>;

const BITRATES: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const RATES: [u32; 3] = [44_100, 48_000, 32_000];
/// Long bands raised by `preflag`.
const PRETAB: [i32; 22] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0];
/// Scalefactor lengths (slen1, slen2) by scalefac_compress.
const SLEN: [(u32, u32); 16] = [(0, 0), (0, 1), (0, 2), (0, 3), (3, 0), (1, 1), (1, 2), (1, 3), (2, 1), (2, 2), (2, 3), (3, 1), (3, 2), (3, 3), (4, 2), (4, 3)];
/// Samples a frame makes, per channel.
pub const FRAME: usize = 1152;
/// MP3's own delay (the filterbank's), which LAME's delay leaves out.
const DECODER_DELAY: u64 = 529;
/// The fraction bits of the fixed-point lines, and of the coefficients.
const Q: u32 = 28;
const C: u32 = 24;
/// Frames decoded (and dropped) before a place seeked to: the bit
/// reservoir reaches back at most 511 bytes, and the overlap one granule.
const PREROLL: usize = 10;

#[derive(Clone, Copy, Debug)]
struct Header {
    rate: usize,
    crc: bool,
    /// 0 stereo, 1 joint stereo, 2 dual channel, 3 mono.
    mode: u8,
    mode_extension: u8,
    length: usize,
}

impl Header {
    fn channels(&self) -> usize {
        if self.mode == 3 { 1 } else { 2 }
    }

    fn side_info_len(&self) -> usize {
        if self.channels() == 1 { 17 } else { 32 }
    }
}

/// A frame header at the start of `data`, if one is there.
fn header(data: &[u8]) -> Option<Header> {
    // 11 sync bits, MPEG-1 (11), Layer III (01).
    if data.len() < 4 || data[0] != 0xFF || data[1] & 0xFE != 0xFA {
        return None;
    }
    let (bitrate, rate) = ((data[2] >> 4) as usize, ((data[2] >> 2) & 3) as usize);
    if bitrate == 0 || bitrate == 15 || rate == 3 || data[3] & 3 == 2 {
        return None;
    }
    let padding = ((data[2] >> 1) & 1) as usize;
    let length = 144 * BITRATES[bitrate] as usize * 1000 / RATES[rate] as usize + padding;
    Some(Header { rate, crc: data[1] & 1 == 0, mode: data[3] >> 6, mode_extension: (data[3] >> 4) & 3, length })
}

/// Whether `data` starts like an MP3 of a kind this doesn't play (MPEG-2
/// or 2.5 Layer III, at 24 kHz and under).
pub fn is_lower_rate_mp3(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0xFF && data[1] & 0xE0 == 0xE0 && data[1] & 0x18 != 0x18 && data[1] & 0x06 == 0x02
}

/// Bits from the most significant down; past the end, zeros.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> u32 {
        let bit = self.data.get(self.at / 8).map_or(0, |b| (b >> (7 - self.at % 8)) & 1);
        self.at += 1;
        bit as u32
    }

    fn read(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.bit())
    }
}

/// How a granule of one channel was coded.
#[derive(Clone, Copy, Default, Debug)]
struct Granule {
    part2_3_length: usize,
    big_values: usize,
    global_gain: i32,
    scalefac_compress: usize,
    window_switching: bool,
    block_type: u32,
    mixed: bool,
    table_select: [usize; 3],
    subblock_gain: [i32; 3],
    region0_count: usize,
    region1_count: usize,
    preflag: bool,
    scalefac_scale: bool,
    count1table: bool,
}

/// The tables worked out when a file opens.
struct Tables {
    /// n^(4/3), n up to 8206, with 20 fraction bits.
    pow43: Vec<u64>,
    /// The IMDCT's cosines (36 x 18, and 12 x 6) and the four windows.
    cos36: Vec<i64>,
    cos12: Vec<i64>,
    windows: [[i64; 36]; 4],
    /// The synthesis matrix: cos((16 + i)(2k + 1) pi / 64), 64 x 32.
    synth: Vec<i64>,
    /// Antialias butterflies.
    cs: [i64; 8],
    ca: [i64; 8],
}

fn fixed(x: f64, bits: u32) -> i64 {
    let scaled = x * (1u64 << bits) as f64;
    if scaled >= 0.0 { (scaled + 0.5) as i64 } else { (scaled - 0.5) as i64 }
}

/// The whole number cube root of `n` (rounded down).
fn cube_root(n: u128) -> u64 {
    let (mut low, mut high) = (0u64, 1u64 << 42);
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        if (middle as u128).pow(3) <= n { low = middle } else { high = middle - 1 }
    }
    low
}

fn square_root(n: f64) -> f64 {
    // (Newton's method; only for a few constants.)
    let mut x = if n > 1.0 { n } else { 1.0 };
    for _ in 0..60 {
        x = 0.5 * (x + n / x);
    }
    x
}

impl Tables {
    fn new() -> Tables {
        let pow43 = (0..8207u128).map(|n| cube_root(n.pow(4) << 60)).collect();
        let pi = core::f64::consts::PI;
        let mut cos36 = Vec::with_capacity(36 * 18);
        for i in 0..36 {
            for k in 0..18 {
                cos36.push(fixed(cos(pi / 72.0 * (2 * i + 1 + 18) as f64 * (2 * k + 1) as f64), C));
            }
        }
        let mut cos12 = Vec::with_capacity(12 * 6);
        for i in 0..12 {
            for k in 0..6 {
                cos12.push(fixed(cos(pi / 24.0 * (2 * i + 1 + 6) as f64 * (2 * k + 1) as f64), C));
            }
        }
        let mut windows = [[0i64; 36]; 4];
        for i in 0..36 {
            windows[0][i] = fixed(sin(pi / 36.0 * (i as f64 + 0.5)), C);
        }
        for i in 0..36 {
            windows[1][i] = match i {
                0..18 => windows[0][i],
                18..24 => 1 << C,
                24..30 => fixed(sin(pi / 12.0 * (i as f64 - 18.0 + 0.5)), C),
                _ => 0,
            };
            windows[3][i] = match i {
                0..6 => 0,
                6..12 => fixed(sin(pi / 12.0 * (i as f64 - 6.0 + 0.5)), C),
                12..18 => 1 << C,
                _ => windows[0][i],
            };
        }
        for i in 0..12 {
            windows[2][i] = fixed(sin(pi / 12.0 * (i as f64 + 0.5)), C);
        }
        let mut synth = Vec::with_capacity(64 * 32);
        for i in 0..64 {
            for k in 0..32 {
                synth.push(fixed(cos((16 + i) as f64 * (2 * k + 1) as f64 * pi / 64.0), C));
            }
        }
        let ci = [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037];
        let (mut cs, mut ca) = ([0i64; 8], [0i64; 8]);
        for i in 0..8 {
            let d = square_root(1.0 + ci[i] * ci[i]);
            cs[i] = fixed(1.0 / d, Q);
            ca[i] = fixed(ci[i] / d, Q);
        }
        Tables { pow43, cos36, cos12, windows, synth, cs, ca }
    }
}

/// 2^(r/4) for r of 0 to 3, with 30 fraction bits.
const QUARTER_ROOTS: [u128; 4] = [1_073_741_824, 1_276_901_417, 1_518_500_250, 1_805_811_301];
/// 1/sqrt(2), and intensity stereo's (left, right) by position, Q28.
const HALF_ROOT2: i64 = 189_812_531;
const INTENSITY: [(i64, i64); 7] = [
    (0, 268_435_456),
    (56_727_212, 211_708_244),
    (98_254_210, 170_181_246),
    (134_217_728, 134_217_728),
    (170_181_246, 98_254_210),
    (211_708_244, 56_727_212),
    (268_435_456, 0),
];

/// One channel's synthesis filterbank: its last 16 sets of 64 values.
struct Synthesis {
    v: Vec<i64>,
    at: usize,
}

impl Synthesis {
    fn new() -> Synthesis {
        Synthesis { v: vec![0; 1024], at: 0 }
    }
}

pub struct Mp3 {
    data: Vec<u8>,
    /// Where each audio frame starts.
    frames: Vec<usize>,
    pub sample_rate: u32,
    pub channels: usize,
    pub bitrate_kbps: u32,
    pub tags: Tags,
    /// Samples to drop from the start (LAME's delay and the decoder's),
    /// and how many the song has after that (when LAME's padding is known).
    skip_start: u64,
    pub total: u64,
    tables: Tables,
    next: usize,
    /// Main data of frames gone by: the bit reservoir.
    reservoir: Vec<u8>,
    /// Each channel's last granule's second halves, for the overlap.
    overlap: [[[i64; 18]; 32]; 2],
    synthesis: [Synthesis; 2],
    scalefactors: [[i32; 22]; 2],
    /// Samples still to drop (at the start, and after seeking), and the
    /// next sample's place in the song.
    drop: u64,
    position: u64,
}

impl Mp3 {
    pub fn open(data: Vec<u8>) -> Result<Mp3> {
        let start = crate::flac::skip_id3(&data);
        let (tags, itunes) = id3_tags(&data);
        // The frames: from the first header followed by another, on to
        // where they stop (an ID3v1 tag, or junk).
        let mut at = start;
        let first = loop {
            if at + 4 > data.len() {
                return Err(if is_lower_rate_mp3(&data[start..]) { "MPEG-2 MP3s (24 kHz and under) aren't ones Genesis plays yet" } else { "no MP3 frames in it" });
            }
            if let Some(h) = header(&data[at..])
                && (at + h.length >= data.len() || header(&data[at + h.length..]).is_some_and(|n| n.rate == h.rate))
            {
                break h;
            }
            at += 1;
        };
        let mut frames = Vec::new();
        while let Some(h) = header(&data[at.min(data.len())..]) {
            if h.rate != first.rate || at + h.length > data.len() + 4 {
                break;
            }
            frames.push(at);
            at += h.length;
        }
        // A Xing/Info frame first: no sound, but the length, and LAME's
        // delay and padding.
        let (mut skip_start, mut padding) = (0, 0);
        let side = 4 + if first.crc { 2 } else { 0 } + first.side_info_len();
        let f = &data[frames[0]..];
        if f.len() > side + 8 && (&f[side..side + 4] == b"Xing" || &f[side..side + 4] == b"Info") {
            let flags = u32::from_be_bytes(f[side + 4..side + 8].try_into().unwrap());
            let mut lame = side + 8;
            for (bit, size) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
                if flags & bit != 0 {
                    lame += size;
                }
            }
            if f.get(lame..lame + 4) == Some(b"LAME") || f.get(lame..lame + 4) == Some(b"Lavc") {
                if let Some(d) = f.get(lame + 21..lame + 24) {
                    let delay = (d[0] as u64) << 4 | (d[1] >> 4) as u64;
                    padding = ((d[1] & 0xF) as u64) << 8 | d[2] as u64;
                    skip_start = delay + DECODER_DELAY;
                }
            }
            frames.remove(0);
        }
        if frames.is_empty() {
            return Err("no MP3 frames in it");
        }
        let mut total = (frames.len() as u64 * FRAME as u64).saturating_sub(skip_start + padding.saturating_sub(DECODER_DELAY.min(padding)));
        // No LAME tag, but iTunes' gapless note (Windows' encoder writes
        // one): its delay, and the song's length.
        if skip_start == 0
            && let Some((delay, length)) = itunes
            && delay + length <= frames.len() as u64 * FRAME as u64
        {
            (skip_start, total) = (delay, length);
        }
        let bitrate_kbps = ((data.len() - start) as u64 * 8 * RATES[first.rate] as u64 / 1000 / (frames.len() as u64 * FRAME as u64).max(1)) as u32;
        Ok(Mp3 {
            data,
            frames,
            sample_rate: RATES[first.rate],
            channels: first.channels(),
            bitrate_kbps,
            tags,
            skip_start,
            total,
            tables: Tables::new(),
            next: 0,
            reservoir: Vec::new(),
            overlap: [[[0; 18]; 32]; 2],
            synthesis: [Synthesis::new(), Synthesis::new()],
            scalefactors: [[0; 22]; 2],
            drop: skip_start,
            position: 0,
        })
    }

    /// Decodes on: appends stereo 16-bit samples (at the file's rate) to
    /// `out`. False at the end.
    pub fn read(&mut self, out: &mut Vec<i16>) -> bool {
        let mut pcm = vec![0i16; FRAME * 2];
        loop {
            if self.next >= self.frames.len() || self.position >= self.total {
                return false;
            }
            let index = self.next;
            self.next += 1;
            self.decode_frame(index, &mut pcm);
            let dropped = (self.drop as usize).min(FRAME);
            self.drop -= dropped as u64;
            let kept = (FRAME - dropped).min((self.total - self.position) as usize);
            if kept > 0 {
                out.extend_from_slice(&pcm[dropped * 2..(dropped + kept) * 2]);
                self.position += kept as u64;
                return true;
            }
        }
    }

    /// Goes to sample `target`: the next `read` starts there.
    pub fn seek(&mut self, target: u64) {
        let target = target.min(self.total);
        let place = target + self.skip_start;
        let frame = (place / FRAME as u64) as usize;
        let start = frame.saturating_sub(PREROLL);
        self.next = start;
        self.drop = place - start as u64 * FRAME as u64;
        self.position = target;
        self.reservoir.clear();
        self.overlap = [[[0; 18]; 32]; 2];
        self.synthesis = [Synthesis::new(), Synthesis::new()];
    }

    /// Decodes frame `index` into `pcm` (stereo); silence if its main data
    /// reaches back before what the reservoir has (just after a seek).
    fn decode_frame(&mut self, index: usize, pcm: &mut [i16]) {
        let at = self.frames[index];
        let Some(h) = header(&self.data[at..]) else {
            pcm.fill(0);
            return;
        };
        let channels = h.channels();
        let side_at = at + 4 + if h.crc { 2 } else { 0 };
        let main_at = side_at + h.side_info_len();
        let end = (at + h.length).min(self.data.len());
        if main_at > end {
            pcm.fill(0);
            return;
        }
        // Side information.
        let mut side = Bits { data: &self.data[side_at..main_at], at: 0 };
        let main_data_begin = side.read(9) as usize;
        side.read(if channels == 1 { 5 } else { 3 });
        let mut scfsi = [[false; 4]; 2];
        for ch in scfsi.iter_mut().take(channels) {
            for band in ch.iter_mut() {
                *band = side.read(1) == 1;
            }
        }
        let mut granules = [[Granule::default(); 2]; 2];
        for gr in 0..2 {
            for g in granules[gr].iter_mut().take(channels) {
                g.part2_3_length = side.read(12) as usize;
                g.big_values = (side.read(9) as usize).min(288);
                g.global_gain = side.read(8) as i32;
                g.scalefac_compress = side.read(4) as usize;
                g.window_switching = side.read(1) == 1;
                if g.window_switching {
                    g.block_type = side.read(2);
                    g.mixed = side.read(1) == 1;
                    for t in g.table_select.iter_mut().take(2) {
                        *t = side.read(5) as usize;
                    }
                    for s in g.subblock_gain.iter_mut() {
                        *s = side.read(3) as i32;
                    }
                    g.region0_count = if g.block_type == 2 && !g.mixed { 8 } else { 7 };
                    g.region1_count = 20 - g.region0_count;
                } else {
                    for t in g.table_select.iter_mut() {
                        *t = side.read(5) as usize;
                    }
                    g.region0_count = side.read(4) as usize;
                    g.region1_count = side.read(3) as usize;
                }
                g.preflag = side.read(1) == 1;
                g.scalefac_scale = side.read(1) == 1;
                g.count1table = side.read(1) == 1;
            }
        }
        // Main data: from the reservoir, then this frame's.
        let available = self.reservoir.len();
        let mut main = Vec::with_capacity(main_data_begin + end - main_at);
        let usable = main_data_begin <= available;
        if usable {
            main.extend_from_slice(&self.reservoir[available - main_data_begin..]);
        }
        main.extend_from_slice(&self.data[main_at..end]);
        self.reservoir.extend_from_slice(&self.data[main_at..end]);
        if self.reservoir.len() > 4096 {
            self.reservoir.drain(..self.reservoir.len() - 2048);
        }
        if !usable {
            pcm.fill(0);
            return;
        }
        let rate = h.rate;
        let mut bits = Bits { data: &main, at: 0 };
        for gr in 0..2 {
            let mut lines = [[0i64; 576]; 2];
            let mut nonzero = [0usize; 2];
            let mut short_scalefactors = [[[0i32; 3]; 13]; 2];
            for ch in 0..channels {
                let g = granules[gr][ch];
                let part2_start = bits.at;
                let mut long = self.scalefactors[ch];
                read_scalefactors(&mut bits, &g, gr, &scfsi[ch], &mut long, &mut short_scalefactors[ch]);
                self.scalefactors[ch] = long;
                let mut quantized = [0i32; 576];
                nonzero[ch] = huffman(&mut bits, &g, rate, part2_start + g.part2_3_length, &mut quantized);
                bits.at = part2_start + g.part2_3_length;
                self.requantize(&g, rate, &long, &short_scalefactors[ch], &quantized, &mut lines[ch]);
            }
            if h.mode == 1 && channels == 2 {
                let right = granules[gr][1];
                stereo(&mut lines, h.mode_extension, &right, rate, &self.scalefactors[1], &short_scalefactors[1], nonzero[1]);
            }
            for ch in 0..channels {
                let g = granules[gr][ch];
                let x = &mut lines[ch];
                if g.window_switching && g.block_type == 2 {
                    reorder(x, &g, rate);
                }
                self.antialias(x, &g);
                let mut samples = [[0i64; 18]; 32];
                self.imdct(x, &g, ch, &mut samples);
                for sb in (1..32).step_by(2) {
                    for t in (1..18).step_by(2) {
                        samples[sb][t] = -samples[sb][t];
                    }
                }
                for t in 0..18 {
                    let mut slot = [0i64; 32];
                    for sb in 0..32 {
                        slot[sb] = samples[sb][t];
                    }
                    let mut out = [0i16; 32];
                    synthesize(&self.tables, &mut self.synthesis[ch], &slot, &mut out);
                    for (j, &s) in out.iter().enumerate() {
                        let i = gr * 576 + t * 32 + j;
                        pcm[i * 2 + ch] = s;
                        if channels == 1 {
                            pcm[i * 2 + 1] = s;
                        }
                    }
                }
            }
        }
    }

    /// Lines to fixed point: |q|^(4/3), scaled by the gains and
    /// scalefactors.
    fn requantize(&self, g: &Granule, rate: usize, long: &[i32; 22], short: &[[i32; 3]; 13], q: &[i32; 576], out: &mut [i64; 576]) {
        let multiplier = if g.scalefac_scale { 4 } else { 2 };
        let value = |n: i32, e: i32| -> i64 {
            if n == 0 {
                return 0;
            }
            let k = e.div_euclid(4);
            let m = self.tables.pow43[(n.unsigned_abs() as usize).min(8206)] as u128 * QUARTER_ROOTS[e.rem_euclid(4) as usize];
            // pow43 has 20 fraction bits and the root 30: 50, less the
            // gain's whole powers of 2, to Q28.
            let shift = 22 - k;
            let v = if shift >= 0 { if shift >= 127 { 0 } else { (m >> shift) as i64 } } else { (m << (-shift).min(40)).min(1 << 40) as i64 };
            if n < 0 { -v } else { v }
        };
        let base = g.global_gain - 210;
        let bands = &LONG_BANDS[rate];
        let short_bands = &SHORT_BANDS[rate];
        let long_end = if g.window_switching && g.block_type == 2 { if g.mixed { 36 } else { 0 } } else { 576 };
        let mut sfb = 0;
        for i in 0..long_end {
            while i >= bands[sfb + 1] as usize {
                sfb += 1;
            }
            let pre = if g.preflag { PRETAB[sfb] } else { 0 };
            out[i] = value(q[i], base - multiplier * (long[sfb.min(21)] + pre));
        }
        if long_end < 576 {
            let first = if g.mixed { 3 } else { 0 };
            for sfb in first..13 {
                let (start, width) = (short_bands[sfb] as usize, (short_bands[sfb + 1] - short_bands[sfb]) as usize);
                for w in 0..3 {
                    let e = base - 8 * g.subblock_gain[w] - multiplier * short[sfb][w];
                    for j in 0..width {
                        let i = 3 * start + w * width + j;
                        out[i] = value(q[i], e);
                    }
                }
            }
        }
    }

    fn antialias(&self, x: &mut [i64; 576], g: &Granule) {
        let subbands = match (g.window_switching && g.block_type == 2, g.mixed) {
            (true, false) => return,
            (true, true) => 2,
            _ => 32,
        };
        for sb in 1..subbands {
            for i in 0..8 {
                let (lo, hi) = (18 * sb - 1 - i, 18 * sb + i);
                let (a, b) = (x[lo], x[hi]);
                x[lo] = (a * self.tables.cs[i] - b * self.tables.ca[i]) >> Q;
                x[hi] = (b * self.tables.cs[i] + a * self.tables.ca[i]) >> Q;
            }
        }
    }

    /// Each subband's 18 lines back into time, windowed and overlapped.
    fn imdct(&mut self, x: &[i64; 576], g: &Granule, ch: usize, out: &mut [[i64; 18]; 32]) {
        let t = &self.tables;
        for sb in 0..32 {
            let input = &x[sb * 18..sb * 18 + 18];
            let block = if g.window_switching { if g.mixed && sb < 2 { 0 } else { g.block_type as usize } } else { 0 };
            let mut y = [0i64; 36];
            if block == 2 {
                for w in 0..3 {
                    for i in 0..12 {
                        let mut sum = 0i64;
                        for k in 0..6 {
                            sum += input[3 * k + w] * t.cos12[i * 6 + k];
                        }
                        y[6 + 6 * w + i] += ((sum >> C) * t.windows[2][i]) >> C;
                    }
                }
            } else {
                for (i, out) in y.iter_mut().enumerate() {
                    let mut sum = 0i64;
                    for k in 0..18 {
                        sum += input[k] * t.cos36[i * 18 + k];
                    }
                    *out = ((sum >> C) * t.windows[block][i]) >> C;
                }
            }
            let overlap = &mut self.overlap[ch][sb];
            for i in 0..18 {
                out[sb][i] = y[i] + overlap[i];
                overlap[i] = y[i + 18];
            }
        }
    }
}

/// Reads a granule's scalefactors (MPEG-1): long blocks' 21 (reusing the
/// first granule's where scfsi says), or short blocks' 12 per window.
fn read_scalefactors(bits: &mut Bits, g: &Granule, gr: usize, scfsi: &[bool; 4], long: &mut [i32; 22], short: &mut [[i32; 3]; 13]) {
    let (slen1, slen2) = SLEN[g.scalefac_compress];
    if g.window_switching && g.block_type == 2 {
        if g.mixed {
            for sf in long.iter_mut().take(8) {
                *sf = bits.read(slen1) as i32;
            }
            for (sfb, row) in short.iter_mut().enumerate().take(12).skip(3) {
                let len = if sfb < 6 { slen1 } else { slen2 };
                for s in row.iter_mut() {
                    *s = bits.read(len) as i32;
                }
            }
        } else {
            for (sfb, row) in short.iter_mut().enumerate().take(12) {
                let len = if sfb < 6 { slen1 } else { slen2 };
                for s in row.iter_mut() {
                    *s = bits.read(len) as i32;
                }
            }
        }
        short[12] = [0; 3];
        return;
    }
    let groups = [(0usize, 6usize), (6, 11), (11, 16), (16, 21)];
    for (group, &(from, to)) in groups.iter().enumerate() {
        if gr == 1 && scfsi[group] {
            continue; // the first granule's
        }
        let len = if group < 2 { slen1 } else { slen2 };
        for sf in long[from..to].iter_mut() {
            *sf = bits.read(len) as i32;
        }
    }
    long[21] = 0;
}

/// One Huffman code from `tree`: (x, y), or for the quad tables, the
/// 4-bit value in y.
fn decode_tree(bits: &mut Bits, tree: &[u16]) -> (i32, i32) {
    let mut point = 0usize;
    for _ in 0..32 {
        let node = tree[point];
        if node & 0xFF00 == 0 {
            return (((node >> 4) & 0xF) as i32, (node & 0xF) as i32);
        }
        if bits.bit() == 1 {
            while point < tree.len() && (tree[point] & 0xFF) >= 250 {
                point += (tree[point] & 0xFF) as usize;
            }
            point += (tree.get(point).copied().unwrap_or(0) & 0xFF) as usize;
        } else {
            while point < tree.len() && (tree[point] >> 8) >= 250 {
                point += (tree[point] >> 8) as usize;
            }
            point += (tree.get(point).copied().unwrap_or(0) >> 8) as usize;
        }
        if point >= tree.len() {
            break;
        }
    }
    (0, 0)
}

/// Decodes a granule's Huffman-coded lines, up to bit `end`; returns
/// where the nonzero ones end.
fn huffman(bits: &mut Bits, g: &Granule, rate: usize, end: usize, out: &mut [i32; 576]) -> usize {
    let bands = &LONG_BANDS[rate];
    let (region1, region2) = if g.window_switching {
        (36, 576)
    } else {
        (bands[(g.region0_count + 1).min(22)] as usize, bands[(g.region0_count + g.region1_count + 2).min(22)] as usize)
    };
    let mut i = 0;
    while i < g.big_values * 2 {
        let table = g.table_select[if i < region1 { 0 } else if i < region2 { 1 } else { 2 }];
        let (tree, linbits) = TABLES[table];
        let Some(tree) = tree else {
            out[i] = 0;
            out[i + 1] = 0;
            i += 2;
            continue;
        };
        let (mut x, mut y) = decode_tree(bits, tree);
        if linbits > 0 && x == 15 {
            x += bits.read(linbits) as i32;
        }
        if x != 0 && bits.bit() == 1 {
            x = -x;
        }
        if linbits > 0 && y == 15 {
            y += bits.read(linbits) as i32;
        }
        if y != 0 && bits.bit() == 1 {
            y = -y;
        }
        out[i] = x;
        out[i + 1] = y;
        i += 2;
    }
    let (tree, _) = TABLES[if g.count1table { 33 } else { 32 }];
    let tree = tree.unwrap_or(&[]);
    while bits.at < end && i + 4 <= 576 {
        let (_, value) = decode_tree(bits, tree);
        let mut quad = [(value >> 3) & 1, (value >> 2) & 1, (value >> 1) & 1, value & 1];
        for v in quad.iter_mut() {
            if *v != 0 && bits.bit() == 1 {
                *v = -*v;
            }
        }
        if bits.at > end {
            break; // the last quad ran past: it isn't one
        }
        out[i..i + 4].copy_from_slice(&quad);
        i += 4;
    }
    // (Intensity stereo starts above the right channel's last line.)
    out[..i].iter().rposition(|&v| v != 0).map_or(0, |p| p + 1)
}

/// Joint stereo: mid/side back to left and right, and intensity stereo's
/// bands (where only the left has lines) shared out by position.
fn stereo(lines: &mut [[i64; 576]; 2], extension: u8, right: &Granule, rate: usize, long: &[i32; 22], short: &[[i32; 3]; 13], right_nonzero: usize) {
    let (ms, intensity) = (extension & 2 != 0, extension & 1 != 0);
    // Which lines are intensity coded (none unless it's on).
    let mut is_lines = [None::<usize>; 576];
    if intensity {
        if right.window_switching && right.block_type == 2 {
            let bands = &SHORT_BANDS[rate];
            let first = if right.mixed { 3 } else { 0 };
            for w in 0..3 {
                // Above the last band with lines in this window.
                let mut bound = first;
                for sfb in first..13 {
                    let (start, width) = (bands[sfb] as usize, (bands[sfb + 1] - bands[sfb]) as usize);
                    if (0..width).any(|j| lines[1][3 * start + w * width + j] != 0) {
                        bound = sfb + 1;
                    }
                }
                for sfb in bound..13 {
                    let pos = short[sfb.min(11)][w] as usize;
                    let (start, width) = (bands[sfb] as usize, (bands[sfb + 1] - bands[sfb]) as usize);
                    for j in 0..width {
                        is_lines[3 * start + w * width + j] = Some(pos);
                    }
                }
            }
        } else {
            let bands = &LONG_BANDS[rate];
            let first = (0..22).find(|&sfb| bands[sfb] as usize >= right_nonzero).unwrap_or(22);
            for sfb in first..22 {
                let pos = long[sfb.min(20)] as usize;
                for slot in is_lines.iter_mut().take(bands[sfb + 1] as usize).skip(bands[sfb] as usize) {
                    *slot = Some(pos);
                }
            }
        }
    }
    let [left, right_lines] = lines;
    for i in 0..576 {
        match is_lines[i] {
            Some(pos) if pos < 7 => {
                let (kl, kr) = INTENSITY[pos];
                let x = left[i];
                left[i] = (x * kl) >> Q;
                right_lines[i] = (x * kr) >> Q;
            }
            _ if ms => {
                let (m, s) = (left[i], right_lines[i]);
                left[i] = ((m + s) * HALF_ROOT2) >> Q;
                right_lines[i] = ((m - s) * HALF_ROOT2) >> Q;
            }
            _ => {}
        }
    }
}

/// Short blocks' lines come band by band, window by window; the IMDCT
/// wants each subband's windows interleaved.
fn reorder(x: &mut [i64; 576], g: &Granule, rate: usize) {
    let bands = &SHORT_BANDS[rate];
    let copy = *x;
    for sfb in if g.mixed { 3 } else { 0 }..13 {
        let (start, width) = (bands[sfb] as usize, (bands[sfb + 1] - bands[sfb]) as usize);
        for w in 0..3 {
            for j in 0..width {
                x[3 * start + 3 * j + w] = copy[3 * start + w * width + j];
            }
        }
    }
}

/// The polyphase synthesis filterbank: 32 subband samples to 32 PCM ones.
fn synthesize(t: &Tables, s: &mut Synthesis, slot: &[i64; 32], out: &mut [i16; 32]) {
    s.at = (s.at + 1024 - 64) % 1024;
    for i in 0..64 {
        let row = &t.synth[i * 32..i * 32 + 32];
        let sum: i64 = row.iter().zip(slot.iter()).map(|(&n, &x)| n * x).sum();
        s.v[(s.at + i) % 1024] = sum >> C;
    }
    for (j, o) in out.iter_mut().enumerate() {
        let mut sum = 0i64;
        for i in 0..8 {
            // U's two halves of each 64: V[128i + j] and V[128i + 96 + j].
            let a = s.v[(s.at + 128 * i + j) % 1024];
            let b = s.v[(s.at + 128 * i + 96 + j) % 1024];
            sum += a * WINDOW[64 * i + j] as i64 + b * WINDOW[64 * i + 32 + j] as i64;
        }
        // V is Q28 and the window 2^-16 units: Q44, to 16 bits (Q15).
        *o = ((sum + (1 << 28)) >> 29).clamp(-32768, 32767) as i16;
    }
}

/// The song's name, artist and album from an ID3v2.3/2.4 tag at the
/// start, or an ID3v1 one at the end; and iTunes' gapless note (its
/// "iTunSMPB" comment), if there's one: the delay and the length.
fn id3_tags(data: &[u8]) -> (Tags, Option<(u64, u64)>) {
    let mut tags = Tags::default();
    let mut itunes = None;
    if data.len() >= 10 && &data[..3] == b"ID3" && (data[3] == 3 || data[3] == 4) {
        let size = data[6..10].iter().fold(0usize, |s, &b| s << 7 | (b & 0x7F) as usize);
        let end = (10 + size).min(data.len());
        let mut at = 10;
        if data[5] & 0x40 != 0 && at + 4 <= end {
            // An extended header: skip it.
            let len = if data[3] == 4 { data[at..at + 4].iter().fold(0usize, |s, &b| s << 7 | (b & 0x7F) as usize) } else { u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize + 4 };
            at += len;
        }
        while at + 10 <= end && data[at] != 0 {
            let id = &data[at..at + 4];
            let raw = &data[at + 4..at + 8];
            let len = if data[3] == 4 { raw.iter().fold(0usize, |s, &b| s << 7 | (b & 0x7F) as usize) } else { u32::from_be_bytes(raw.try_into().unwrap()) as usize };
            let body = &data[(at + 10).min(end)..(at + 10 + len).min(end)];
            if id == b"COMM" {
                itunes = itunes.or_else(|| itunes_gapless(body));
            }
            let slot = match id {
                b"TIT2" => &mut tags.title,
                b"TPE1" => &mut tags.artist,
                b"TALB" => &mut tags.album,
                _ => {
                    at += 10 + len;
                    continue;
                }
            };
            if slot.is_none()
                && let Some(text) = id3_text(body)
            {
                *slot = Some(text);
            }
            at += 10 + len;
        }
    }
    if tags.title.is_none() && data.len() >= 128 && &data[data.len() - 128..data.len() - 125] == b"TAG" {
        let v1 = &data[data.len() - 128..];
        let field = |range: core::ops::Range<usize>| {
            let text: String = v1[range].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
            Some(String::from(text.trim())).filter(|t| !t.is_empty())
        };
        (tags.title, tags.artist, tags.album) = (field(3..33), field(33..63), field(63..93));
    }
    (tags, itunes)
}

/// iTunes' gapless note, in a Latin-1 COMM frame described "iTunSMPB":
/// hexadecimal numbers, the second the delay, the fourth the length.
fn itunes_gapless(body: &[u8]) -> Option<(u64, u64)> {
    let (&encoding, rest) = body.split_first()?;
    if encoding != 0 || rest.len() < 3 {
        return None;
    }
    let rest = &rest[3..];
    let split = rest.iter().position(|&b| b == 0)?;
    if &rest[..split] != b"iTunSMPB" {
        return None;
    }
    let text = core::str::from_utf8(&rest[split + 1..]).ok()?;
    let fields: Vec<u64> = text.split_whitespace().filter_map(|f| u64::from_str_radix(f.trim_end_matches('\0'), 16).ok()).collect();
    Some((*fields.get(1)?, *fields.get(3)?)).filter(|&(_, length)| length > 0)
}

/// A text frame's text, by its encoding byte.
fn id3_text(body: &[u8]) -> Option<String> {
    let (&encoding, text) = body.split_first()?;
    let utf16 = |bytes: &[u8], big: bool| {
        let units = bytes.chunks_exact(2).map(|p| if big { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) });
        char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).take_while(|&c| c != '\0').collect::<String>()
    };
    let text = match encoding {
        0 => text.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect(),
        1 => match text {
            [0xFF, 0xFE, rest @ ..] => utf16(rest, false),
            [0xFE, 0xFF, rest @ ..] => utf16(rest, true),
            _ => utf16(text, false),
        },
        2 => utf16(text, true),
        _ => String::from_utf8_lossy(text.split(|&b| b == 0).next().unwrap_or(&[])).into_owned(),
    };
    Some(String::from(text.trim())).filter(|t| !t.is_empty())
}
