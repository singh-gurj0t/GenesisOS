//! The video's sound: Opus from the WebM, decoded a little ahead and
//! queued to the mixer, and the clock the picture follows.
//!
//! Time is kept by the sound card: the media time of the first sample
//! queued, plus the samples queued since, minus those not heard yet
//! (`genesis::audio::pending`), is the media time being heard now.
//!
//! Each Opus packet's samples start at its block time minus the codec
//! delay (the encoder's pre-skip); samples before the time playback
//! starts from are decoded but dropped. That drops the pre-skip at the
//! start, and after a seek lets the decoder settle on the pre-roll (80 ms
//! of earlier packets) before the first sample that's heard.

use alloc::vec;
use alloc::vec::Vec;

use genesis_audio::opus::{MAX_FRAME, MultistreamDecoder, OpusHead};

use crate::media::{Media, Track};

const RATE: i64 = 48_000;
/// How much sound to keep queued ahead of what's heard.
const AHEAD_FRAMES: usize = 14_400; // 300 ms

pub struct Sound {
    decoder: MultistreamDecoder,
    codec_delay_ns: i64,
    preroll_ns: i64,
    pub channels: usize,
    /// The next packet of the audio track to decode.
    next: u64,
    /// Samples earlier than this media time are dropped.
    keep_from_ns: i64,
    /// The media time of the first sample queued since starting, and the
    /// stereo samples queued since.
    start_ns: Option<i64>,
    queued: u64,
    pcm: Vec<i16>,
    /// False once the sound card turns out not to be there.
    pub working: bool,
    playing: bool,
}

impl Sound {
    pub fn new(codec_private: &[u8], codec_delay_ns: u64, seek_preroll_ns: u64) -> Result<Sound, &'static str> {
        let head = OpusHead::parse(codec_private)?;
        let decoder = MultistreamDecoder::new(&head, 2)?;
        // WebM's CodecDelay is the pre-skip; take OpusHead's if it's missing.
        let codec_delay_ns = if codec_delay_ns > 0 { codec_delay_ns as i64 } else { head.pre_skip as i64 * 1_000_000_000 / RATE };
        Ok(Sound {
            decoder,
            codec_delay_ns,
            preroll_ns: if seek_preroll_ns > 0 { seek_preroll_ns as i64 } else { 80_000_000 },
            channels: head.channels,
            next: 0,
            keep_from_ns: 0,
            start_ns: None,
            queued: 0,
            pcm: vec![0; MAX_FRAME * 2],
            working: true,
            playing: false,
        })
    }

    /// Starts (or restarts) the sound from media time `at_ns`, with the
    /// packets of `audio`.
    pub fn start(&mut self, at_ns: i64, audio: &Track) {
        self.stop();
        self.decoder.reset();
        let from = at_ns - self.preroll_ns;
        self.next = audio.last_at_or_before(from + self.codec_delay_ns).unwrap_or(audio.start());
        self.keep_from_ns = at_ns.max(0);
        self.playing = true;
    }

    /// Stops, dropping what's queued (a few milliseconds already in the
    /// sound card still play).
    pub fn stop(&mut self) {
        if self.playing {
            genesis::audio::flush();
        }
        self.playing = false;
        self.start_ns = None;
        self.queued = 0;
    }

    /// The media time being heard, once sound has started.
    pub fn clock_ns(&self) -> Option<i64> {
        let start = self.start_ns?;
        let pending = (genesis::audio::pending().ok()? / 2) as u64;
        let heard = self.queued.saturating_sub(pending);
        Some(start + (heard as i64) * 1_000_000_000 / RATE)
    }

    /// Whether everything has been decoded and heard.
    pub fn finished(&self, audio: &Track) -> bool {
        audio.done && self.next >= audio.end() && genesis::audio::pending().map_or(true, |p| p == 0)
    }

    /// The next packet it will decode.
    pub fn next(&self) -> u64 {
        self.next
    }

    /// Decodes and queues sound until enough is waiting (or the packets
    /// that have arrived run out). Never waits.
    pub fn feed(&mut self, media: &Media) {
        if !self.playing || !self.working {
            return;
        }
        loop {
            let Ok(pending) = genesis::audio::pending() else {
                self.working = false;
                return;
            };
            if pending / 2 >= AHEAD_FRAMES {
                return;
            }
            self.next = self.next.max(media.audio.start());
            let Some(packet) = media.audio.get(self.next) else { return };
            self.next += 1;
            let n = match self.decoder.decode(Some(media.bytes(packet)), &mut self.pcm) {
                Ok(n) => n,
                // A damaged packet: conceal it.
                Err(_) => self.decoder.decode(None, &mut self.pcm).unwrap_or(0),
            };
            let first_ns = packet.time_ns - self.codec_delay_ns;
            let skip = if first_ns < self.keep_from_ns {
                (((self.keep_from_ns - first_ns) * RATE + 999_999_999) / 1_000_000_000).min(n as i64) as usize
            } else {
                0
            };
            if skip >= n {
                continue;
            }
            if self.start_ns.is_none() {
                self.start_ns = Some(first_ns + skip as i64 * 1_000_000_000 / RATE);
            }
            if genesis::audio::play(&self.pcm[skip * 2..n * 2]).is_err() {
                self.working = false;
                return;
            }
            self.queued += (n - skip) as u64;
        }
    }
}
