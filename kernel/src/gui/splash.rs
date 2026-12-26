//! The boot animation. While Genesis starts, the screen is black and the
//! Genesis mark rises: a thin line of light (the horizon), a white disc
//! coming up over it, then its dim reflection below. Under it come the name
//! and a thin bar that fills as each part of the system comes up, with what
//! came up last written small beneath. The boot log itself still goes to the
//! terminal (and the serial port); if Genesis crashes while starting, the
//! log is put on the screen instead (see `console::emergency`).
//!
//! The rise is six pictures (in `kernel/splash`, built into the kernel so
//! they're there from the first moment), cut from a storyboard ChatGPT drew
//! (`docs/concepts/boot-storyboard.png`, cut by `tools/boot-frames.py`),
//! each fading smoothly into the next. Without them, the mark is drawn in
//! code and fades in.
//!
//! It's drawn by a thread of its own once the timer works, so it moves
//! smoothly while drivers take their time. Before that the screen is just
//! black (that's a fraction of a second).

use alloc::vec::Vec;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::sync::Mutex;
use super::surface::{CAPTION, Color, SUBTITLE, Surface, shape};
use crate::{console, interrupts, scheduler};

pub const BACKGROUND: Color = Color(10, 10, 12);
/// The mark drawn in code is white: the same whatever accent colour is
/// chosen.
const MARK: Color = Color(238, 238, 242);
/// The mark's reflection under its horizon.
const REFLECTION: Color = Color(86, 86, 94);
const NAME: Color = Color(196, 196, 204);
const TRACK: Color = Color(40, 40, 46);
const FILL: Color = Color(206, 206, 214);
const SHINE: Color = Color(255, 255, 255);
const STATUS: Color = Color(110, 110, 120);

/// The rise, in order. Each is square, with the horizon across its middle,
/// and fades into `BACKGROUND` at its edges.
const FRAMES: [&[u8]; 6] = [
    include_bytes!("../../splash/frame-1.png"),
    include_bytes!("../../splash/frame-2.png"),
    include_bytes!("../../splash/frame-3.png"),
    include_bytes!("../../splash/frame-4.png"),
    include_bytes!("../../splash/frame-5.png"),
    include_bytes!("../../splash/frame-6.png"),
];

/// The code-drawn mark's size, and the bar's.
const MARK_SIZE: i32 = 92;
const BAR: (i32, i32) = (220, 4);
/// About how many parts of the system come up as Genesis starts (the
/// lines of the boot log): the bar is full after this many.
const EXPECTED_STEPS: i32 = 28;
/// The first picture fades in from black over this long; then each fades
/// into the next over `STEP_MS` (all in milliseconds).
const FIRST_MS: u64 = 350;
const STEP_MS: u64 = 300;
/// The whole rise.
const RISE_MS: u64 = FIRST_MS + STEP_MS * (FRAMES.len() as u64 - 1);
/// The name, then the bar, fade in toward the end of the rise.
const NAME_FROM_MS: u64 = RISE_MS - 600;
const BAR_FROM_MS: u64 = RISE_MS - 400;
const FRAME_MS: u64 = 16;
/// The longest Genesis waits, once everything has come up, for the rise to
/// end and the bar to fill.
const FINISH_MS: u64 = 2500;
const STATUS_LENGTH: usize = 96;

struct Splash {
    /// Parts of the system that have come up so far.
    steps: i32,
    /// What came up last, to show under the bar.
    status: [u8; STATUS_LENGTH],
    status_length: usize,
    status_changed: bool,
    /// Everything has come up: the bar fills all the way.
    done: bool,
    /// How full the bar is drawn, in thousandths.
    drawn: i32,
    /// When the animation started, in timer ticks.
    started: u64,
    /// The rise's pictures, once decoded (none if they couldn't be).
    frames: Vec<Surface>,
    /// The first frame of the animation is still to be drawn.
    first: bool,
    /// The rise and the name are drawn in their final state.
    risen: bool,
}

impl fmt::Write for Splash {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            let mut buffer = [0; 4];
            let bytes = c.encode_utf8(&mut buffer).as_bytes();
            if self.status_length + bytes.len() > STATUS_LENGTH {
                break;
            }
            self.status[self.status_length..self.status_length + bytes.len()].copy_from_slice(bytes);
            self.status_length += bytes.len();
        }
        Ok(())
    }
}

static SPLASH: Mutex<Splash> = Mutex::new(Splash {
    steps: 0,
    status: [0; STATUS_LENGTH],
    status_length: 0,
    status_changed: false,
    done: false,
    drawn: 0,
    started: 0,
    frames: Vec::new(),
    first: true,
    risen: false,
});

/// Whether the animation is on the screen (until the desktop takes over,
/// or a crash puts the log there).
static SHOWING: AtomicBool = AtomicBool::new(true);
/// Whether its thread is running.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// A part of the system came up (a line of the boot log): the bar moves on,
/// and `message` shows under it.
pub fn step(message: fmt::Arguments) {
    if !SHOWING.load(Relaxed) {
        return;
    }
    let mut splash = SPLASH.lock();
    splash.steps += 1;
    splash.status_length = 0;
    let _ = splash.write_fmt(message);
    splash.status_changed = true;
}

/// Starts the animation, once the timer works.
pub fn start() {
    if let Some(id) = scheduler::spawn("boot animation", animate, 0) {
        RUNNING.store(true, Relaxed);
        scheduler::detach(id);
    }
}

/// Everything has come up: lets the rise end and the bar fill, then stops
/// the animation so the desktop can have the screen.
pub fn finish() {
    SPLASH.lock().done = true;
    let until = interrupts::ticks() + FINISH_MS * interrupts::TIMER_HZ / 1000;
    let finished = || {
        let splash = SPLASH.lock();
        splash.drawn >= 1000 && splash.risen
    };
    while RUNNING.load(Relaxed) && !finished() && interrupts::ticks() < until {
        scheduler::sleep(FRAME_MS);
    }
    if RUNNING.load(Relaxed) {
        // A moment complete, before the lock screen.
        scheduler::sleep(300);
    }
    // Taken under the lock, so no frame is half drawn when it goes.
    let _splash = SPLASH.lock();
    SHOWING.store(false, Relaxed);
}

/// Leaves the screen alone from now on (a crash is being shown on it).
pub fn stop() {
    SHOWING.store(false, Relaxed);
}

/// Decodes the rise's pictures; none if any fails.
fn decode_frames() -> Vec<Surface> {
    let mut frames = Vec::with_capacity(FRAMES.len());
    for bytes in FRAMES {
        let Ok(image) = genesis_image::decode(bytes) else { return Vec::new() };
        let mut surface = Surface::new(image.width, image.height);
        for (i, &pixel) in image.pixels.iter().enumerate() {
            let (x, y) = ((i % image.width) as i32, (i / image.width) as i32);
            surface.put_pixel(x, y, Color((pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8));
        }
        frames.push(surface);
    }
    frames
}

fn animate(_: usize) {
    let frames = decode_frames();
    {
        let mut splash = SPLASH.lock();
        splash.frames = frames;
        splash.started = interrupts::ticks();
    }
    loop {
        {
            let mut splash = SPLASH.lock();
            if !SHOWING.load(Relaxed) {
                break;
            }
            draw(&mut splash);
        }
        scheduler::sleep(FRAME_MS);
    }
    RUNNING.store(false, Relaxed);
}

/// 0 to 1000 along a smooth curve (slow, quick, slow).
fn ease(t: i64) -> i64 {
    let t = t.clamp(0, 1000);
    t * t * (3000 - 2 * t) / 1_000_000
}

/// How far `elapsed` is between `from` and `from + length`, 0 to 255.
fn fade(elapsed: u64, from: u64, length: u64) -> u8 {
    (ease((elapsed.saturating_sub(from) * 1000 / length.max(1)) as i64) * 255 / 1000) as u8
}

/// Draws what changed since the last frame.
fn draw(splash: &mut Splash) {
    let mut screen = console::screen_surface();
    let (width, height) = (screen.width as i32, screen.height as i32);
    // The horizon, and the middle of everything.
    let (cx, horizon) = (width / 2, height / 2 - 40);
    if splash.first {
        // Everything that was on the screen goes.
        splash.first = false;
        screen.fill(BACKGROUND);
    }
    let elapsed = interrupts::ticks().saturating_sub(splash.started) * 1000 / interrupts::TIMER_HZ;

    // The rise, and the name under it. (The pictures reach down over the
    // bar and the status line, so those are drawn again after them.)
    let rising = !splash.risen;
    if rising {
        if splash.frames.is_empty() {
            draw_mark(&mut screen, cx, horizon - MARK_SIZE * 6 / 100, fade(elapsed, 0, RISE_MS));
        } else {
            draw_rise(&mut screen, &splash.frames, cx, horizon, elapsed);
        }
        let name = "Genesis";
        let name_y = horizon + 74;
        let name_x = cx - SUBTITLE.width(name) as i32 / 2;
        let shown = fade(elapsed, NAME_FROM_MS, RISE_MS - NAME_FROM_MS);
        screen.fill_rect(name_x - 4, name_y, SUBTITLE.width(name) as i32 + 8, SUBTITLE.height() as i32 + 4, BACKGROUND);
        screen.draw_text(name_x, name_y, name, SUBTITLE, BACKGROUND.mix(NAME, shown), Some(BACKGROUND));
        splash.risen = elapsed >= RISE_MS;
    }

    // The bar, as the rise ends: it eases toward how many parts have come
    // up (never quite full until all have).
    if elapsed < BAR_FROM_MS {
        return;
    }
    let bar_y = horizon + 128;
    let bar_x = cx - BAR.0 / 2;
    let target = if splash.done { 1000 } else { (splash.steps * 1000 / EXPECTED_STEPS).min(940) };
    if splash.drawn < target {
        splash.drawn += ((target - splash.drawn) / 7).max(4);
        splash.drawn = splash.drawn.min(target);
    }
    let appear = fade(elapsed, BAR_FROM_MS, 400);
    let (bw, bh) = BAR;
    screen.fill_rect(bar_x - 2, bar_y - 2, bw + 4, bh + 4, BACKGROUND);
    screen.fill_round_rect(bar_x, bar_y, bw, bh, bh / 2, BACKGROUND.mix(TRACK, appear));
    let filled = bw * splash.drawn / 1000;
    if filled > 0 {
        screen.fill_round_rect(bar_x, bar_y, filled.max(bh), bh, bh / 2, BACKGROUND.mix(FILL, appear));
        // A soft shine travels along the filled part, round and round, so
        // it looks alive even while a driver takes its time.
        let span = 48;
        let travel = filled + span;
        let at = (elapsed as i32 * 220 / 1000) % (travel + 120) - span;
        for i in 0..span {
            let x = at + i;
            if (0..filled).contains(&x) {
                let strength = (255 - (2 * i - span).abs() * 255 / span) as u8;
                let column = BACKGROUND.mix(FILL, appear).mix(SHINE, strength / 2);
                screen.fill_rect(bar_x + x, bar_y + 1, 1, bh - 2, column);
            }
        }
    }

    // What came up last, small and dim under the bar.
    if splash.status_changed || appear < 255 || rising {
        splash.status_changed = false;
        let text = core::str::from_utf8(&splash.status[..splash.status_length]).unwrap_or("");
        let text_y = bar_y + 20;
        screen.fill_rect(0, text_y, width, CAPTION.height() as i32 + 6, BACKGROUND);
        let text = CAPTION.ellipsize(text, (width as usize).min(720));
        let text_x = cx - CAPTION.width(&text) as i32 / 2;
        screen.draw_text(text_x, text_y, &text, CAPTION, BACKGROUND.mix(STATUS, appear), Some(BACKGROUND));
    }
}

/// The rise as it is `elapsed` milliseconds in: the first picture fading in
/// from the background, then each fading into the next, centred on
/// (`cx`, `horizon`).
fn draw_rise(screen: &mut Surface, frames: &[Surface], cx: i32, horizon: i32, elapsed: u64) {
    let (w, h) = (frames[0].width, frames[0].height);
    let (x, y) = (cx - w as i32 / 2, horizon - h as i32 / 2);
    let mut picture = Surface::new(w, h);
    if elapsed < FIRST_MS {
        picture.fill(BACKGROUND);
        picture.mix_part(&frames[0], (0, 0, w as i32, h as i32), fade(elapsed, 0, FIRST_MS) as u32 + 1);
    } else {
        let into = elapsed - FIRST_MS;
        let step = ((into / STEP_MS) as usize).min(frames.len() - 1);
        picture.blit(&frames[step], 0, 0);
        if step + 1 < frames.len() {
            let t = fade(into, step as u64 * STEP_MS, STEP_MS) as u32 + 1;
            picture.mix_part(&frames[step + 1], (0, 0, w as i32, h as i32), t);
        }
    }
    screen.blit(&picture, x, y);
}

/// The Genesis mark at (cx, cy), `brightness` of the way from the
/// background: a disc cut by a horizon, its dimmer reflection below.
fn draw_mark(screen: &mut Surface, cx: i32, cy: i32, brightness: u8) {
    let size = MARK_SIZE;
    let (left, top) = (cx - size / 2, cy - size / 2);
    let at = |v: i32| top + v * size / 100;
    let px = shape::PX;
    let clip = screen.clip_area();
    screen.fill_rect(left - 2, top - 2, size + 4, size + 4, BACKGROUND);
    // The reflection: the lower part of a slightly bigger disc.
    screen.set_clip(left - 2, at(62), size + 4, size);
    screen.fill_circle(cx * px, cy * px, size * 47 / 100 * px, BACKGROUND.mix(REFLECTION, brightness));
    // The disc above the horizon.
    screen.set_clip(left - 2, top - 2, size + 4, at(56) - top + 2);
    screen.fill_circle(cx * px, cy * px, size * 46 / 100 * px, BACKGROUND.mix(MARK, brightness));
    screen.set_clip(clip.0, clip.1, clip.2, clip.3);
}
