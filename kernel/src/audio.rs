//! Sound: a mixer between whatever wants to make a sound (programs, and
//! Genesis's own startup chime) and the sound card. Each program gets a
//! queue of samples; a kernel thread adds the queues together, scales them
//! by the volume, and writes the result just ahead of where the card is
//! playing.
//!
//! Everything is 48,000 stereo samples a second, 16 bits each, left and
//! right interleaved.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use spin::Once;

use crate::bell::Bell;
use crate::hda::{Hda, RING_BYTES};
use crate::sync::Mutex;
use crate::{interrupts, memory, pci, scheduler};

pub const RATE: usize = 48_000;
/// How far ahead of the card the mixer writes, at least: 48 ms.
const AHEAD: usize = 9 * CHUNK;
/// The mixer works in pieces of 256 stereo samples.
const CHUNK: usize = 1024;
/// How often the mixer thread looks while the card's stopped (it's rung for
/// when there's sound).
const REST_MS: u64 = 1000;
/// How much a program may queue before writing more waits: half a second.
pub const MAX_QUEUED: usize = RATE;

struct Mixer {
    hda: Hda,
    /// Where in the ring the next piece goes, in bytes.
    write: usize,
    /// Where the card was playing last time, and the biggest step it has
    /// taken lately.
    last_position: usize,
    biggest_step: usize,
    /// Bytes the card has played since the start, and bytes written: they
    /// differ by how far the mixer is ahead of the card. Pieces of a
    /// program's sound are labelled with where they end in this count, so
    /// it can be told how much of what it queued is still to be heard.
    played: u64,
    written: u64,
    /// The card's stopped, there being nothing to play; and its codec is
    /// asleep too.
    resting: bool,
    codec_asleep: bool,
}

/// One program's sound (or the system's, owner 0): samples still to mix,
/// and the pieces already mixed into the ring but not yet played.
struct Queue {
    owner: usize,
    samples: VecDeque<i16>,
    /// (where the piece ends in `Mixer::written`, how many of its samples
    /// are this program's)
    in_ring: VecDeque<(u64, usize)>,
}

static MIXER: Once<Mutex<Mixer>> = Once::new();
static QUEUES: Mutex<Vec<Queue>> = Mutex::new(Vec::new());
static DESCRIPTION: Once<String> = Once::new();
static VOLUME: AtomicU8 = AtomicU8::new(70);
/// Rung for the mixer thread when there's sound to play, or the volume
/// changed.
static BELL: Bell = Bell::new();
/// How long after the last sound the card goes on playing (silence): then
/// it's stopped, until there's sound again. (A running card keeps the
/// processor and memory from resting.)
const SILENT_MS: u64 = 2000;
/// And after how long its codec (the chip with the amplifiers) goes to
/// sleep too: waking it holds the next sound up for a few milliseconds.
const CODEC_SILENT_MS: u64 = 5000;
/// Whether the mute key's light was last set to muted (1) or not (0); 2
/// before it's been set.
static LIGHT_SHOWS: AtomicU8 = AtomicU8::new(2);
static SYSTEM_SOUNDS: AtomicBool = AtomicBool::new(true);

/// Finds the sound card and starts playing (silence, to begin with).
/// Returns what was found, for the boot log.
pub fn init(devices: &[pci::Device]) -> Option<&'static str> {
    // HD Audio controllers. Intel's own come first: on laptops, theirs has
    // the speakers and headphone jack, while a graphics card's only reaches
    // its HDMI and DisplayPort outputs. Intel's audio DSP ("Smart Sound",
    // class 04:01 rather than 04:03 from Skylake on) works as a plain HD
    // Audio controller too.
    let mut controllers: Vec<&pci::Device> = devices
        .iter()
        .filter(|d| d.class == 0x04 && (d.subclass == 0x03 || (d.vendor == 0x8086 && d.subclass == 0x01)))
        .collect();
    controllers.sort_by_key(|d| d.vendor != 0x8086);
    // The first that plays through speakers, headphones or a line out;
    // failing that, the first that plays at all (HDMI, say).
    let hda = controllers
        .iter()
        .find_map(|controller| Hda::init(controller, true))
        .or_else(|| controllers.iter().find_map(|controller| Hda::init(controller, false)))?;
    let maker = match hda.vendor {
        0x8086 => "Intel",
        0x10DE => "NVIDIA",
        0x1002 | 0x1022 => "AMD",
        _ => "",
    };
    DESCRIPTION.call_once(|| format!("{maker} HD Audio, {}", hda.description).trim_start().into());
    MIXER.call_once(|| Mutex::new(Mixer { hda, write: 0, last_position: 0, biggest_step: 0, played: 0, written: 0, resting: false, codec_asleep: false }));
    let thread = scheduler::spawn("audio", run, 0)?;
    scheduler::detach(thread);
    DESCRIPTION.get().map(String::as_str)
}

/// The sound card, as the boot log described it, if there is one.
pub fn description() -> Option<&'static str> {
    DESCRIPTION.get().map(String::as_str)
}

/// 0 to 100.
pub fn set_volume(percent: u8) {
    VOLUME.store(percent.min(100), Relaxed);
    BELL.ring();
}

/// Whether anything is being played (a program's sound waiting to be
/// heard).
pub fn playing() -> bool {
    QUEUES.lock().iter().any(|q| !q.samples.is_empty() || !q.in_ring.is_empty())
}

/// Whether Genesis plays its own sounds (the startup chime).
pub fn set_system_sounds(on: bool) {
    SYSTEM_SOUNDS.store(on, Relaxed);
}

/// Adds samples to `owner`'s queue.
pub fn queue(owner: usize, samples: &[i16]) {
    let mut queues = QUEUES.lock();
    match queues.iter_mut().find(|q| q.owner == owner) {
        Some(queue) => queue.samples.extend(samples),
        None => queues.push(Queue { owner, samples: samples.iter().copied().collect(), in_ring: VecDeque::new() }),
    }
    drop(queues);
    BELL.ring();
}

/// How many samples `owner` has waiting to be mixed.
pub fn queued(owner: usize) -> usize {
    QUEUES.lock().iter().find(|q| q.owner == owner).map_or(0, |q| q.samples.len())
}

/// How many of `owner`'s samples haven't been heard yet: those waiting to
/// be mixed, and those in the ring ahead of where the card is playing.
/// A player keeps time by this: what it has queued minus this is what has
/// played.
pub fn pending(owner: usize) -> usize {
    let Some(mixer) = MIXER.get() else { return 0 };
    let mixer = mixer.lock();
    let step = (mixer.hda.position() + RING_BYTES - mixer.last_position) % RING_BYTES;
    let played = mixer.played + step as u64;
    let queues = QUEUES.lock();
    let Some(queue) = queues.iter().find(|q| q.owner == owner) else { return 0 };
    queue.samples.len() + queue.in_ring.iter().map(|&(end, count)| unplayed(end, count, played)).sum::<usize>()
}

/// Of `count` samples at the start of the piece ending at `end`, how many
/// the card hasn't reached when it has played `played` bytes.
fn unplayed(end: u64, count: usize, played: u64) -> usize {
    let start = end - CHUNK as u64;
    if played <= start {
        count
    } else {
        count.saturating_sub(((played - start) / 2) as usize)
    }
}

/// Forgets `owner`'s samples that haven't been mixed yet (for seeking);
/// what's already in the ring, a few tens of milliseconds, still plays.
pub fn flush(owner: usize) {
    if let Some(queue) = QUEUES.lock().iter_mut().find(|q| q.owner == owner) {
        queue.samples.clear();
    }
}

/// Takes back up to `count` of the last samples `owner` queued that haven't
/// been mixed yet (a Linux program rewinding): how many it took.
pub fn take_back(owner: usize, count: usize) -> usize {
    let mut queues = QUEUES.lock();
    let Some(queue) = queues.iter_mut().find(|q| q.owner == owner) else { return 0 };
    let taken = count.min(queue.samples.len()) & !1;
    queue.samples.truncate(queue.samples.len() - taken);
    taken
}

/// Genesis's chime: two soft bell tones, rising.
pub fn chime() {
    static CHIME: Once<Vec<i16>> = Once::new();
    if MIXER.get().is_some() {
        queue(0, CHIME.call_once(make_chime));
    }
}

/// The startup chime, if system sounds are on.
pub fn startup() {
    if SYSTEM_SOUNDS.load(Relaxed) {
        chime();
    }
}

/// The mixer thread: tops the ring up every few milliseconds.
fn run(_: usize) {
    let mut last_sound = interrupts::ticks();
    loop {
        BELL.answer();
        let now = interrupts::ticks();
        // Muted is the volume at 0: the mute key's light follows it. (It's
        // the codec's: that has to be awake.)
        let muted = VOLUME.load(Relaxed) == 0;
        let light = LIGHT_SHOWS.swap(muted as u8, Relaxed) != muted as u8;
        let silent = !playing();
        if !silent || light {
            last_sound = now;
        }
        let silent_ms = (now - last_sound) * 1000 / interrupts::TIMER_HZ;
        let rest = silent && silent_ms >= SILENT_MS;
        if let Some(mixer) = MIXER.get() {
            let mut mixer = mixer.lock();
            match (rest, mixer.resting) {
                (true, false) => {
                    mixer.hda.stop_stream();
                    mixer.resting = true;
                }
                (true, true) if silent_ms >= CODEC_SILENT_MS && !mixer.codec_asleep => {
                    mixer.hda.codec_to_d3();
                    mixer.codec_asleep = true;
                }
                (false, true) => mixer.start_again(),
                _ => {}
            }
            if light {
                mixer.hda.show_muted(muted);
            }
            if !rest {
                fill(&mut mixer);
            }
        }
        if rest {
            BELL.wait(REST_MS);
        } else {
            scheduler::sleep(4);
        }
    }
}

impl Mixer {
    /// Has the card play again, from the start of its ring. (Everything
    /// it had was played long ago: it was only silence since.) As when it's
    /// running, there's a little silence ahead of the new sound, which gives
    /// its program that long to queue more than the first piece of it.
    fn start_again(&mut self) {
        if core::mem::take(&mut self.codec_asleep) {
            self.hda.codec_to_d0();
        }
        self.hda.restart_stream();
        let silence = lead(self.biggest_step);
        (self.write, self.last_position, self.written) = (silence, 0, self.played + silence as u64);
        self.resting = false;
    }
}

fn fill(mixer: &mut Mixer) {
    let playing = mixer.hda.position();
    // Some cards (QEMU's) move through the ring in big steps rather than
    // smoothly: stay ahead of the biggest step lately seen.
    let step = (playing + RING_BYTES - mixer.last_position) % RING_BYTES;
    mixer.last_position = playing;
    mixer.played += step as u64;
    mixer.biggest_step = (mixer.biggest_step - mixer.biggest_step / 512).max(step);
    let lead = lead(mixer.biggest_step);
    let mut ahead = (mixer.write + RING_BYTES - playing) % RING_BYTES;
    if ahead > RING_BYTES - 2 * CHUNK {
        // The card caught up with us (we were held up): start again just
        // ahead of it.
        mixer.write = (playing / CHUNK + 1) * CHUNK % RING_BYTES;
        ahead = (mixer.write + RING_BYTES - playing) % RING_BYTES;
        mixer.written = mixer.played + ahead as u64;
    }
    // A squared curve, so the volume steps sound even.
    let volume = VOLUME.load(Relaxed) as i32;
    let scale = volume * volume; // out of 10,000
    while ahead < lead {
        let mut mixed = [0i32; CHUNK / 2];
        {
            let end = mixer.written + CHUNK as u64;
            let played = mixer.played;
            let mut queues = QUEUES.lock();
            for queue in queues.iter_mut() {
                let count = (CHUNK / 2).min(queue.samples.len());
                for (out, sample) in mixed.iter_mut().zip(queue.samples.drain(..count)) {
                    *out += sample as i32;
                }
                if count > 0 {
                    queue.in_ring.push_back((end, count));
                }
                while queue.in_ring.front().is_some_and(|&(end, count)| unplayed(end, count, played) == 0) {
                    queue.in_ring.pop_front();
                }
            }
            queues.retain(|q| !q.samples.is_empty() || !q.in_ring.is_empty());
        }
        let page = memory::phys_to_virt(mixer.hda.ring[mixer.write / 4096]) + (mixer.write % 4096) as u64;
        for (i, &value) in mixed.iter().enumerate() {
            let sample = (value * scale / 10_000).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            unsafe { (page as *mut i16).add(i).write_volatile(sample) };
        }
        mixer.write = (mixer.write + CHUNK) % RING_BYTES;
        mixer.written += CHUNK as u64;
        ahead += CHUNK;
    }
}

/// How far ahead of the card to write, in bytes, for a card that's been
/// seen to move `biggest_step` bytes at once.
fn lead(biggest_step: usize) -> usize {
    (2 * biggest_step + CHUNK).next_multiple_of(CHUNK).clamp(AHEAD, RING_BYTES - 4 * CHUNK)
}

/// How far ahead of the card the mixer writes, in milliseconds: a program
/// that keeps less than this queued is heard with gaps (QEMU's card moves
/// in big steps, so it's longer there).
pub fn lead_ms() -> usize {
    let Some(mixer) = MIXER.get() else { return AHEAD / 4 * 1000 / RATE };
    let biggest_step = mixer.lock().biggest_step;
    lead(biggest_step) / 4 * 1000 / RATE
}

/// sin(2π i / 4096) for i in 0..4096, out of 32767, from the recurrence
/// sin((n+1)x) = 2 cos(x) sin(nx) - sin((n-1)x) in 30-bit fixed point.
fn sine_table() -> Vec<i16> {
    const ONE: i64 = 1 << 30;
    // 2cos(x) and sin(x) for x = 2π/4096 (x² · 2³⁰ = 4π² · 64).
    let two_cos = 2 * ONE - 2527;
    let mut previous: i64 = 0;
    let mut current: i64 = 1_647_099;
    let mut table = Vec::with_capacity(4096);
    table.push(0);
    for _ in 1..4096 {
        table.push((current * 32767 / ONE) as i16);
        let next = (two_cos * current >> 30) - previous;
        (previous, current) = (current, next);
    }
    table
}

fn make_chime() -> Vec<i16> {
    let sine = sine_table();
    let length = RATE * 13 / 10;
    let mut left = alloc::vec![0i32; length];
    let mut right = alloc::vec![0i32; length];
    // (frequency in hundredths of a hertz, start in ms, loudness out of
    // 32767, left and right shares out of 100)
    let notes = [(78_399, 0, 7_000, (100, 78)), (104_650, 120, 6_200, (80, 100))];
    for (frequency, start, loudness, (to_left, to_right)) in notes {
        // The tone and a faint octave above it, like a struck bell.
        for (multiple, share) in [(1, 100), (2, 22), (3, 6)] {
            let step = frequency as u64 * multiple * 4096 * 65536 / (RATE as u64 * 100);
            let mut phase: u64 = 0;
            let first = RATE * start / 1000;
            // Fades by about a third every 0.12 s: higher partials faster.
            let decay: i64 = match multiple {
                1 => 16_775_890,
                2 => 16_774_000,
                _ => 16_771_000,
            };
            let mut envelope: i64 = 1 << 24;
            for (i, (l, r)) in left[first..].iter_mut().zip(&mut right[first..]).enumerate() {
                let attack = (i as i64 * 1000 / (RATE as i64 * 6 / 1000)).min(1000);
                let wave = sine[(phase >> 16) as usize % 4096] as i64;
                let value = wave * loudness as i64 / 32767 * share / 100 * envelope / (1 << 24) * attack / 1000;
                *l += (value * to_left / 100) as i32;
                *r += (value * to_right / 100) as i32;
                phase += step;
                envelope = envelope * decay >> 24;
            }
        }
    }
    let mut samples = Vec::with_capacity(length * 2);
    for (l, r) in left.into_iter().zip(right) {
        samples.push(l.clamp(-32767, 32767) as i16);
        samples.push(r.clamp(-32767, 32767) as i16);
    }
    samples
}