//! WAV (RIFF WAVE): uncompressed samples, 8, 16, 24 or 32 bits, whole
//! numbers or floating point (WAVE_FORMAT_EXTENSIBLE too).

use alloc::vec::Vec;

pub type Result<T> = core::result::Result<T, &'static str>;

pub struct Wav {
    data: Vec<u8>,
    /// Where the samples are in `data`.
    start: usize,
    end: usize,
    pub sample_rate: u32,
    pub channels: usize,
    pub bits: u32,
    pub float: bool,
    /// The next frame (a sample of every channel) to read.
    next: u64,
}

impl Wav {
    pub fn open(data: Vec<u8>) -> Result<Wav> {
        if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
            return Err("not a WAV file");
        }
        let (mut format, mut samples) = (None, None);
        let mut at = 12;
        while at + 8 <= data.len() {
            let id = &data[at..at + 4];
            let len = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
            let body = at + 8;
            match id {
                b"fmt " if len >= 16 && body + 16 <= data.len() => {
                    let f = &data[body..];
                    let mut tag = u16::from_le_bytes([f[0], f[1]]);
                    let channels = u16::from_le_bytes([f[2], f[3]]) as usize;
                    let rate = u32::from_le_bytes(f[4..8].try_into().unwrap());
                    let bits = u16::from_le_bytes([f[14], f[15]]) as u32;
                    // WAVE_FORMAT_EXTENSIBLE: the real format is the first two
                    // bytes of its sub-format GUID.
                    if tag == 0xFFFE && len >= 40 && body + 26 <= data.len() {
                        tag = u16::from_le_bytes([f[24], f[25]]);
                    }
                    format = Some((tag, channels, rate, bits));
                }
                b"data" => {
                    // (A file still being written can say 0 or too much.)
                    let end = if len == 0 || body + len > data.len() { data.len() } else { body + len };
                    samples = Some((body, end));
                    break;
                }
                _ => {}
            }
            at = body + len + (len & 1);
        }
        let (tag, channels, sample_rate, bits) = format.ok_or("it has no format chunk")?;
        let (start, end) = samples.ok_or("it has no samples")?;
        let float = match (tag, bits) {
            (1, 8 | 16 | 24 | 32) => false,
            (3, 32 | 64) => true,
            _ => return Err("its sample format isn't one Genesis plays"),
        };
        if channels == 0 || sample_rate == 0 {
            return Err("its format chunk is damaged");
        }
        Ok(Wav { data, start, end, sample_rate, channels, bits, float, next: 0 })
    }

    fn frame_bytes(&self) -> usize {
        self.channels * self.bits as usize / 8
    }

    /// How many frames there are.
    pub fn frames(&self) -> u64 {
        ((self.end - self.start) / self.frame_bytes()) as u64
    }

    pub fn seek(&mut self, frame: u64) {
        self.next = frame.min(self.frames());
    }

    /// Reads up to `count` frames as 16-bit stereo, appended to `out`.
    /// Returns how many.
    pub fn read(&mut self, count: usize, out: &mut Vec<i16>) -> usize {
        let count = count.min((self.frames() - self.next) as usize);
        let size = self.bits as usize / 8;
        let frame = self.frame_bytes();
        let mut at = self.start + self.next as usize * frame;
        for _ in 0..count {
            let left = self.sample(at);
            let right = if self.channels > 1 { self.sample(at + size) } else { left };
            out.push(left);
            out.push(right);
            at += frame;
        }
        self.next += count as u64;
        count
    }

    /// The sample at `at`, as 16 bits.
    fn sample(&self, at: usize) -> i16 {
        let d = &self.data[at..];
        match (self.bits, self.float) {
            (8, _) => ((d[0] as i16) - 128) << 8,
            (16, _) => i16::from_le_bytes([d[0], d[1]]),
            (24, _) => i16::from_le_bytes([d[1], d[2]]),
            (32, false) => i16::from_le_bytes([d[2], d[3]]),
            (32, true) => float_to_i16(f32::from_le_bytes([d[0], d[1], d[2], d[3]]) as f64),
            _ => float_to_i16(f64::from_le_bytes(d[..8].try_into().unwrap())),
        }
    }
}

fn float_to_i16(x: f64) -> i16 {
    let scaled = x * 32768.0;
    if scaled >= 32767.0 {
        32767
    } else if scaled <= -32768.0 {
        -32768
    } else {
        scaled as i16
    }
}
