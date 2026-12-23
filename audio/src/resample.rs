//! Changing a stereo stream's sample rate (44.1 kHz to the sound card's 48
//! kHz, say): a polyphase filter, windowed sinc (Blackman), its taps
//! worked out once at the start and then used in whole numbers.

use alloc::vec::Vec;

const PI: f64 = core::f64::consts::PI;

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// sin(x), to about 1e-13, without a maths library.
pub(crate) fn sin(x: f64) -> f64 {
    let turns = (x / (2.0 * PI)) as i64;
    let mut x = x - turns as f64 * 2.0 * PI;
    if x > PI {
        x -= 2.0 * PI;
    } else if x < -PI {
        x += 2.0 * PI;
    }
    let (x2, mut term, mut sum) = (x * x, x, x);
    for n in 1..14 {
        term *= -x2 / ((2 * n) * (2 * n + 1)) as f64;
        sum += term;
    }
    sum
}

pub(crate) fn cos(x: f64) -> f64 {
    sin(x + PI / 2.0)
}

pub struct Resampler {
    up: u64,
    down: u64,
    taps: usize,
    /// For each phase, its taps (Q15), summing to 1.
    coefficients: Vec<i32>,
    /// Input frames (stereo) not yet used up; `base` is the first's place
    /// in the whole input.
    buffer: Vec<i16>,
    base: u64,
    /// The next output frame.
    next: u64,
}

impl Resampler {
    /// From `from` Hz to `to` Hz.
    pub fn new(from: u32, to: u32) -> Resampler {
        let g = gcd(from as u64, to as u64);
        let (up, down) = (to as u64 / g, from as u64 / g);
        // Wider when shrinking, to cut what the lower rate can't carry.
        let taps = (32 * down.div_ceil(up).max(1) as usize).min(128);
        // The cut-off, as a fraction of the input rate (a little under the
        // smaller rate's half, leaving room for the filter to fall).
        let cutoff = 0.5 * 0.92 * if up >= down { 1.0 } else { up as f64 / down as f64 };
        let half = taps as f64 / 2.0;
        let mut coefficients = Vec::with_capacity(up as usize * taps);
        for phase in 0..up {
            let mut row = [0f64; 128];
            let mut sum = 0.0;
            for (j, h) in row[..taps].iter_mut().enumerate() {
                // How far this tap's input is from the output's moment.
                let d = half - 1.0 - j as f64 + phase as f64 / up as f64;
                let x = 2.0 * cutoff * d;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { sin(PI * x) / (PI * x) };
                let window = if d.abs() >= half { 0.0 } else { 0.42 + 0.5 * cos(2.0 * PI * d / taps as f64) + 0.08 * cos(4.0 * PI * d / taps as f64) };
                *h = sinc * window;
                sum += *h;
            }
            for h in &row[..taps] {
                let scaled = h / sum * 32768.0;
                coefficients.push(if scaled >= 0.0 { (scaled + 0.5) as i32 } else { (scaled - 0.5) as i32 });
            }
        }
        // Silence before the start, so the first outputs have their taps.
        let buffer = alloc::vec![0i16; taps * 2];
        Resampler { up, down, taps, coefficients, buffer, base: 0, next: 0 }
    }

    /// At the end: what the last input still makes (its taps reach past
    /// it, into silence).
    pub fn finish(&mut self, out: &mut Vec<i16>) {
        let silence = alloc::vec![0i16; self.taps * 2];
        let end = self.base + (self.buffer.len() / 2) as u64 - self.taps as u64;
        // Only outputs up to the input's end.
        let last = end * self.up / self.down;
        let mut more = Vec::new();
        self.process(&silence, &mut more);
        let wanted = (last.saturating_sub(self.next - (more.len() / 2) as u64) as usize).min(more.len() / 2);
        out.extend_from_slice(&more[..wanted * 2]);
    }

    /// Takes stereo `input`; appends what it makes to `out`.
    pub fn process(&mut self, input: &[i16], out: &mut Vec<i16>) {
        self.buffer.extend_from_slice(input);
        let frames = (self.buffer.len() / 2) as u64;
        let half = self.taps as u64 / 2;
        loop {
            let position = self.next * self.down;
            // In the buffer (which starts `taps` frames of silence early).
            let centre = position / self.up + self.taps as u64 - self.base;
            let phase = (position % self.up) as usize;
            if centre + half >= frames {
                break;
            }
            let first = (centre + 1 - half) as usize;
            let taps = &self.coefficients[phase * self.taps..(phase + 1) * self.taps];
            let (mut left, mut right) = (0i64, 0i64);
            for (j, &c) in taps.iter().enumerate() {
                let at = (first + j) * 2;
                left += c as i64 * self.buffer[at] as i64;
                right += c as i64 * self.buffer[at + 1] as i64;
            }
            out.push(((left + 16384) >> 15).clamp(-32768, 32767) as i16);
            out.push(((right + 16384) >> 15).clamp(-32768, 32767) as i16);
            self.next += 1;
        }
        // Drop what no output needs any more.
        let position = self.next * self.down;
        let centre = position / self.up + self.taps as u64 - self.base;
        let keep_from = (centre + 1).saturating_sub(half) as usize;
        if keep_from > 4096 {
            self.buffer.drain(..keep_from * 2);
            self.base += keep_from as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 kHz tone at 44.1 kHz comes out as the same tone at 48 kHz.
    #[test]
    fn sine_stays_a_sine() {
        let tone = |rate: f64, n: usize| (0..n).map(|i| (16000.0 * sin(2.0 * PI * 1000.0 * i as f64 / rate)) as i64).collect::<Vec<i64>>();
        let input: Vec<i16> = tone(44_100.0, 44_100).iter().flat_map(|&s| [s as i16, s as i16]).collect();
        let mut out = Vec::new();
        let mut r = Resampler::new(44_100, 48_000);
        r.process(&input, &mut out);
        r.finish(&mut out);
        assert_eq!(out.len() / 2, 48_000);
        let want = tone(48_000.0, 48_000);
        let (mut signal, mut noise) = (0f64, 0f64);
        for i in 100..47_900 {
            let (w, g) = (want[i] as f64, out[2 * i] as f64);
            signal += w * w;
            noise += (g - w) * (g - w);
        }
        let snr = 10.0 * (signal / noise).log10();
        assert!(snr > 70.0, "SNR {snr} dB");
    }
}
