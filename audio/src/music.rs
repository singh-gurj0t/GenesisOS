//! A song, whatever its format (MP3, FLAC, WAV, or Opus in Ogg), decoded to
//! what the sound card plays: 48 kHz, 16-bit stereo.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::flac::Flac;
use crate::mp3::Mp3;
use crate::ogg::OggOpus;
use crate::resample::Resampler;
use crate::tags::Tags;
use crate::wav::Wav;

pub type Result<T> = core::result::Result<T, &'static str>;

/// The sound card's rate.
pub const RATE: u32 = 48_000;

enum Format {
    Wav(Wav),
    Flac(Flac),
    Opus(OggOpus),
    Mp3(Mp3),
}

pub struct Song {
    format: Format,
    pub tags: Tags,
    /// The file's own rate, and its length in frames at that rate.
    rate: u32,
    total: Option<u64>,
    /// Frames (at the file's rate) decoded so far, from the start.
    position: u64,
    /// After a seek: frames still to drop (FLAC starts at a frame's start).
    skip: u64,
    resampler: Option<Resampler>,
    /// Decoded, before resampling.
    decoded: Vec<i16>,
}

/// Whether `name` looks like a song this plays (or might: MP3 and M4A are
/// listed so the player can say it can't play them yet).
pub fn is_song(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".flac", ".wav", ".opus", ".ogg", ".oga", ".mp3", ".m4a", ".aac"].iter().any(|e| name.ends_with(e))
}

impl Song {
    pub fn open(data: Vec<u8>) -> Result<Song> {
        let after_id3 = crate::flac::skip_id3(&data);
        let head = &data[after_id3..data.len().min(after_id3 + 12)];
        let format = if data.starts_with(b"RIFF") {
            Format::Wav(Wav::open(data)?)
        } else if head.starts_with(b"fLaC") {
            Format::Flac(Flac::open(data)?)
        } else if data.starts_with(b"OggS") {
            Format::Opus(OggOpus::open(data)?)
        } else if head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0 {
            Format::Mp3(Mp3::open(data)?)
        } else if data.get(4..8) == Some(b"ftyp") {
            return Err("M4A (AAC) isn't one Genesis plays yet");
        } else {
            return Err("it isn't a kind of song Genesis knows");
        };
        let (rate, total, tags) = match &format {
            Format::Wav(w) => (w.sample_rate, Some(w.frames()), Tags::default()),
            Format::Flac(f) => (f.info.sample_rate, Some(f.info.total_samples).filter(|&t| t > 0), f.tags.clone()),
            Format::Opus(o) => (RATE, o.total, o.tags.clone()),
            Format::Mp3(m) => (m.sample_rate, Some(m.total), m.tags.clone()),
        };
        let resampler = (rate != RATE).then(|| Resampler::new(rate, RATE));
        Ok(Song { format, tags, rate, total, position: 0, skip: 0, resampler, decoded: Vec::new() })
    }

    /// "FLAC, 44.1 kHz, 16-bit", say.
    pub fn describe(&self) -> String {
        let khz = if self.rate % 1000 == 0 { format!("{}", self.rate / 1000) } else { format!("{}.{}", self.rate / 1000, self.rate % 1000 / 100) };
        match &self.format {
            Format::Wav(w) => format!("WAV, {khz} kHz, {}-bit{}", w.bits, if w.float { " float" } else { "" }),
            Format::Flac(f) => format!("FLAC, {khz} kHz, {}-bit", f.info.bits),
            Format::Opus(o) => format!("Opus, {} channel{}", o.channels(), if o.channels() == 1 { "" } else { "s" }),
            Format::Mp3(m) => format!("MP3, {khz} kHz, {} kbit/s", m.bitrate_kbps),
        }
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.total.map(|t| t * 1000 / self.rate as u64)
    }

    /// How far decoding has got (not what's being heard: that's behind by
    /// what's queued).
    pub fn position_ms(&self) -> u64 {
        self.position * 1000 / self.rate as u64
    }

    /// Decodes on: appends 48 kHz stereo to `out`. False at the end.
    pub fn decode(&mut self, out: &mut Vec<i16>) -> bool {
        let more = self.decode_some(out);
        if !more && let Some(mut r) = self.resampler.take() {
            r.finish(out);
        }
        more
    }

    fn decode_some(&mut self, out: &mut Vec<i16>) -> bool {
        self.decoded.clear();
        let more = match &mut self.format {
            Format::Wav(w) => w.read(4096, &mut self.decoded) > 0,
            Format::Opus(o) => o.read(&mut self.decoded),
            Format::Mp3(m) => m.read(&mut self.decoded),
            Format::Flac(f) => match f.decode_frame() {
                Ok(Some(_)) => {
                    let bits = f.info.bits;
                    let channels = f.channels();
                    let to16 = |s: i64| if bits >= 16 { (s >> (bits - 16)) as i16 } else { (s << (16 - bits)) as i16 };
                    let (left, right) = (&channels[0], channels.get(1).unwrap_or(&channels[0]));
                    for (l, r) in left.iter().zip(right.iter()) {
                        self.decoded.push(to16(*l));
                        self.decoded.push(to16(*r));
                    }
                    true
                }
                _ => false,
            },
        };
        if !more {
            return false;
        }
        // After a seek, drop up to the place asked for.
        let frames = (self.decoded.len() / 2) as u64;
        let dropped = self.skip.min(frames);
        self.skip -= dropped;
        let kept = &self.decoded[dropped as usize * 2..];
        self.position += frames - dropped;
        match &mut self.resampler {
            Some(r) => r.process(kept, out),
            None => out.extend_from_slice(kept),
        }
        true
    }

    /// Goes to `ms` into the song.
    pub fn seek_ms(&mut self, ms: u64) {
        let target = (ms * self.rate as u64 / 1000).min(self.total.unwrap_or(u64::MAX));
        match &mut self.format {
            Format::Wav(w) => {
                w.seek(target);
                self.skip = 0;
            }
            Format::Flac(f) => {
                let first = f.seek(target);
                self.skip = target.saturating_sub(first);
            }
            Format::Opus(o) => {
                o.seek(target);
                self.skip = 0;
            }
            Format::Mp3(m) => {
                m.seek(target);
                self.skip = 0;
            }
        }
        self.position = target;
        self.resampler = (self.rate != RATE).then(|| Resampler::new(self.rate, RATE));
    }
}
