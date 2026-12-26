//! How long the desktop spends drawing, part by part: each part of a frame
//! is timed with the processor's cycle counter, and added up over the
//! frames since the terminal's `frames` command last asked (which prints
//! them and starts again). Costs a few cycles a part; nothing is kept but
//! sums.

use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::cpu;
use crate::sync::Mutex;

/// Apps opened since last asked: their names, and how long from being
/// asked for to their window being on screen, in cycles.
static OPENED: Mutex<alloc::vec::Vec<(String, u64)>> = Mutex::new(alloc::vec::Vec::new());

/// App `name` took `cycles` to open.
pub fn opened(name: &str, cycles: u64) {
    let mut opened = OPENED.lock();
    if opened.len() < 32 {
        opened.push((String::from(name), cycles));
    }
}

/// The parts of a frame.
#[derive(Clone, Copy)]
pub enum Part {
    Wallpaper,
    Icons,
    Shadows,
    Windows,
    Moving,
    Top,
    Shelf,
    Launcher,
    Popup,
    Island,
    Present,
}

pub const PARTS: [(Part, &str); 11] = [
    (Part::Wallpaper, "Wallpaper"),
    (Part::Icons, "Desktop icons"),
    (Part::Shadows, "Window shadows"),
    (Part::Windows, "Windows"),
    (Part::Moving, "Moving windows"),
    (Part::Top, "Top capsules"),
    (Part::Shelf, "Shelf"),
    (Part::Launcher, "Launcher"),
    (Part::Popup, "Popups"),
    (Part::Island, "Island"),
    (Part::Present, "Copy to screen"),
];
const COUNT: usize = PARTS.len();

/// This frame's cycles so far, by part.
static NOW: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
/// The sums, and each part's longest in one frame.
static TOTAL: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
static LONGEST: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
/// Frames drawn, their pixels, the longest frame and how many took longer
/// than a 60 Hz frame (all in cycles but the counts).
static FRAMES: AtomicU64 = AtomicU64::new(0);
static PIXELS: AtomicU64 = AtomicU64::new(0);
static WORST: AtomicU64 = AtomicU64::new(0);
static SLOW: AtomicU64 = AtomicU64::new(0);
static ALL: AtomicU64 = AtomicU64::new(0);
/// Frames that took longer than a 144 Hz screen's refresh (6.9 ms).
static MISSED: AtomicU64 = AtomicU64::new(0);
/// While things move (frames less than 100 ms apart): the waits from one
/// frame's end to the next's, their sum, the longest, and how many were
/// over 20 ms (a hitch you can see), in cycles but the counts.
static LAST_END: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static WAIT_TOTAL: AtomicU64 = AtomicU64::new(0);
static WAIT_LONGEST: AtomicU64 = AtomicU64::new(0);
static HITCHES: AtomicU64 = AtomicU64::new(0);

/// Times what happens until it's dropped, as `part`.
pub struct Span {
    part: Part,
    start: u64,
}

impl Drop for Span {
    fn drop(&mut self) {
        NOW[self.part as usize].fetch_add(cpu::cycles().wrapping_sub(self.start), Relaxed);
    }
}

pub fn span(part: Part) -> Span {
    Span { part, start: cpu::cycles() }
}

/// A frame of `pixels` was drawn: its parts' times go into the sums.
pub fn end_frame(pixels: u64) {
    let mut frame = 0;
    for i in 0..COUNT {
        let cycles = NOW[i].swap(0, Relaxed);
        frame += cycles;
        TOTAL[i].fetch_add(cycles, Relaxed);
        LONGEST[i].fetch_max(cycles, Relaxed);
    }
    FRAMES.fetch_add(1, Relaxed);
    PIXELS.fetch_add(pixels, Relaxed);
    ALL.fetch_add(frame, Relaxed);
    WORST.fetch_max(frame, Relaxed);
    let mhz = cpu::cycle_counter_mhz();
    if frame > mhz * 16_667 {
        SLOW.fetch_add(1, Relaxed);
    }
    if frame > mhz * 6_944 {
        MISSED.fetch_add(1, Relaxed);
    }
    let now = cpu::cycles();
    let wait = now.wrapping_sub(LAST_END.swap(now, Relaxed)).saturating_sub(frame);
    if wait < mhz * 100_000 {
        WAITS.fetch_add(1, Relaxed);
        WAIT_TOTAL.fetch_add(wait, Relaxed);
        WAIT_LONGEST.fetch_max(wait, Relaxed);
        if wait > mhz * 20_000 {
            HITCHES.fetch_add(1, Relaxed);
        }
    }
}

fn screen_pixels() -> u64 {
    let screen = crate::console::screen_surface();
    (screen.width * screen.height).max(1) as u64
}

/// What the sums say, as lines of text, and starts them again.
pub fn report() -> alloc::vec::Vec<alloc::string::String> {
    use alloc::format;
    let mhz = cpu::cycle_counter_mhz().max(1);
    let frames = FRAMES.swap(0, Relaxed);
    let pixels = PIXELS.swap(0, Relaxed);
    let all = ALL.swap(0, Relaxed);
    let worst = WORST.swap(0, Relaxed);
    let slow = SLOW.swap(0, Relaxed);
    let missed = MISSED.swap(0, Relaxed);
    let (waits, wait_total, wait_longest, hitches) = (WAITS.swap(0, Relaxed), WAIT_TOTAL.swap(0, Relaxed), WAIT_LONGEST.swap(0, Relaxed), HITCHES.swap(0, Relaxed));
    let micros = |cycles: u64| cycles / mhz;
    let ms = |micros: u64| format!("{}.{:02} ms", micros / 1000, micros % 1000 / 10);
    let mut lines = alloc::vec::Vec::new();
    for (name, cycles) in core::mem::take(&mut *OPENED.lock()) {
        lines.push(format!("Opened {name} in {}", ms(micros(cycles))));
    }
    if frames == 0 {
        for i in 0..COUNT {
            TOTAL[i].store(0, Relaxed);
            LONGEST[i].store(0, Relaxed);
        }
        lines.push(format!("No frames drawn since last asked."));
        return lines;
    }
    lines.push(format!(
        "{frames} frames, {} on average, longest {}, {missed} over 6.9 ms (a 144 Hz refresh), {slow} over 16.7 ms; each redrew {}% of the screen on average (timed by a {mhz} MHz cycle counter)",
        ms(micros(all) / frames),
        ms(micros(worst)),
        pixels * 100 / frames / screen_pixels(),
    ));
    if waits > 0 {
        lines.push(format!(
            "While things moved, between frames: {} on average, the longest {}, {hitches} over 20 ms",
            ms(micros(wait_total) / waits),
            ms(micros(wait_longest)),
        ));
    }
    lines.push(format!("  {:<18}{:>12}{:>12}{:>8}", "Part", "Average", "Longest", "Share"));
    for (i, (_, name)) in PARTS.iter().enumerate() {
        let total = TOTAL[i].swap(0, Relaxed);
        let longest = LONGEST[i].swap(0, Relaxed);
        if total == 0 {
            continue;
        }
        lines.push(format!("  {name:<18}{:>12}{:>12}{:>7}%", ms(micros(total) / frames), ms(micros(longest)), total * 100 / all.max(1)));
    }
    lines
}
