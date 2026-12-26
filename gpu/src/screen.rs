//! Stage 3: the desktop's picture on the screen by the GPU. The desktop
//! draws in a picture of its own, in ordinary memory; the blitter copies
//! what changed of it to one of two buffers, the one that isn't on the
//! screen, and a page flip shows that one from the next vertical blank on.
//! So nothing half drawn is ever seen, and the processor writes no pixel
//! past its caches to slow screen memory.
//!
//! The picture the firmware left on the screen, which the processor draws
//! in without all this, stays as it is. Whenever anything goes wrong (the
//! blitter doesn't finish, a flip doesn't happen), [`Desk::stop`] flips
//! back to it, and the desktop goes on drawing there: every wait has a
//! time-out, and none is long.
//!
//! What's written: the engine's own registers (see [`engine`]), those of
//! [`interrupts`], and one of the display's, the address of what it shows
//! (see [`display`]).
//!
//! [`engine`]: crate::engine
//! [`interrupts`]: crate::interrupts

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::commands::{self, MI_BATCH_BUFFER_END, MI_NOOP};
use crate::display::{self, Shown};
use crate::engine::{Gt, Kind, Work};
use crate::ggtt::{PAGE, Room};
use crate::info::{Pci, Screen};
use crate::interrupts::Interrupts;
use crate::vm::Vm;
use crate::{Hardware, ppgtt};

/// A part of the picture, in pixels: from (`x1`, `y1`) up to but not
/// including (`x2`, `y2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x1: u32,
    pub y1: u32,
    pub x2: u32,
    pub y2: u32,
}

impl Area {
    fn with(self, other: Area) -> Area {
        Area { x1: self.x1.min(other.x1), y1: self.y1.min(other.y1), x2: self.x2.max(other.x2), y2: self.y2.max(other.y2) }
    }
}

/// Where the blitter sees the desktop's picture, the two buffers, and its
/// commands.
const PICTURE: u64 = 0x1_0000_0000;
const BUFFERS: [u64; 2] = [0x2_0000_0000, 0x3_0000_0000];
const BATCH: u64 = 0x10_0000;
/// The most copies at once (they fit a page); more areas become one.
const MOST_COPIES: usize = 64;
/// Copies start and end at multiples of so many pixels: a cache line.
const STEP: u32 = 16;
/// How long the blitter may take over a copy of everything (it's well under
/// a millisecond's work), and the display over a flip (the slowest panels
/// blank 24 times a second).
const COPY_TIMEOUT_US: u64 = 100_000;
const FLIP_TIMEOUT_US: u64 = 100_000;

struct Buffer {
    memory: u64,
    /// Its GGTT address.
    surface: u32,
    /// What changed in the picture since it was last copied here.
    old: Vec<Area>,
}

impl Buffer {
    fn add(&mut self, area: Area) {
        self.old.push(area);
        if self.old.len() > MOST_COPIES {
            let all = self.old.drain(..).reduce(Area::with);
            self.old.extend(all);
        }
    }
}

/// How it has gone.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    /// Pictures shown, and how much was copied for them.
    pub shown: u32,
    pub pixels: u64,
    /// Microseconds the copies took in all, and the longest.
    pub copying: u64,
    pub longest_copy: u64,
    /// The same of the waits for a flip before the next picture could be
    /// drawn.
    pub waiting: u64,
    pub longest_wait: u64,
}

pub struct Desk {
    gt: Gt,
    vm: Vm,
    context: u32,
    batch: u64,
    /// What the firmware has on the screen.
    firmware: Shown,
    /// The desktop's picture, and how big it and each buffer are.
    picture: u64,
    pages: usize,
    buffers: [Buffer; 2],
    /// Which buffer is on the screen, or will be from the next blank on;
    /// none yet, at first.
    front: Option<usize>,
    /// The display was told to show it, and wasn't seen to yet.
    flipping: bool,
    pub stats: Stats,
}

impl Desk {
    /// Starts the blitter and makes the buffers for the desktop's
    /// `picture` (memory in a row, laid out as the `screen` is). What's on
    /// the screen doesn't change till the first [`Desk::show`]. With
    /// `interrupts`, waits end by the chip's. What it finds goes in `lines`;
    /// on failure all is as it was, but for the settings.
    pub fn start(hw: &mut impl Hardware, room: Room, pci: &Pci, screen: &Screen, picture: u64, interrupts: bool, lines: &mut Vec<String>) -> Option<Desk> {
        let firmware = match display::look(hw, pci, screen) {
            Ok(shown) => shown,
            Err(why) => {
                lines.push(format!("Not touching the screen: {why}"));
                return None;
            }
        };
        let pages = firmware.pages();
        let mut gt = Gt::start_with_pictures(hw, room, &[Kind::Blitter], 2 * Gt::picture_room(pages), lines)?;
        let mut memory = Vec::new();
        let made = Desk::make(hw, &mut gt, picture, pages, &mut memory);
        let Some((vm, context, buffers, batch)) = made else {
            lines.push(format!("No memory for two pictures of {} KiB", pages * 4));
            if gt.stop(hw, lines) {
                memory.into_iter().for_each(|(address, pages)| hw.free(address, pages));
            }
            return None;
        };
        if interrupts {
            gt.interrupts = Some(Interrupts::start(hw));
        }
        lines.push(format!(
            "The screen: {} x {}, {} bytes a row, at GGTT {:#x}; two buffers for it at {:#x} and {:#x}",
            firmware.width, firmware.height, firmware.pitch, firmware.surface, buffers[0].surface, buffers[1].surface
        ));
        let mut desk = Desk { gt, vm, context, batch, firmware, picture, pages, buffers, front: None, flipping: false, stats: Stats::default() };
        desk.changed(Area { x1: 0, y1: 0, x2: firmware.width, y2: firmware.height });
        Some(desk)
    }

    /// The parts that need memory, each noted in `memory` once it's had.
    #[allow(clippy::type_complexity)]
    fn make(hw: &mut impl Hardware, gt: &mut Gt, picture: u64, pages: usize, memory: &mut Vec<(u64, usize)>) -> Option<(Vm, u32, [Buffer; 2], u64)> {
        let mut allocate = |hw: &mut _, pages: usize| {
            let address = Hardware::allocate(hw, pages)?;
            memory.push((address, pages));
            Some(address)
        };
        let batch = allocate(hw, 1)?;
        let first = allocate(hw, pages)?;
        let second = allocate(hw, pages)?;
        let mut buffer = |hw: &mut _, memory: u64| {
            // (What's in the caches of it, zeroes, mustn't come out later.)
            Hardware::flush(hw, memory, pages * PAGE as usize);
            Some(Buffer { memory, surface: gt.show(hw, memory, pages)?, old: Vec::new() })
        };
        let buffers = [buffer(hw, first)?, buffer(hw, second)?];
        let mut vm = Vm::new(hw)?;
        let row = |memory: u64, pages: usize| (0..pages as u64).map(|page| memory + page * PAGE).collect::<Vec<_>>();
        // (All past the caches: the display looks at memory only, and what
        // the processor drew is flushed there.)
        let bound = [(BATCH, batch, 1), (PICTURE, picture, pages), (BUFFERS[0], first, pages), (BUFFERS[1], second, pages)]
            .into_iter()
            .all(|(at, memory, pages)| vm.bind(hw, at, &row(memory, pages), ppgtt::UNCACHED).is_ok());
        let context = if bound { gt.context(hw, Kind::Blitter, vm.pml4) } else { None };
        match context {
            Some(context) => Some((vm, context, buffers, batch)),
            None => {
                vm.free(hw);
                None
            }
        }
    }

    /// Says that `area` of the desktop's picture changed.
    pub fn changed(&mut self, area: Area) {
        let (width, height) = (self.firmware.width, self.firmware.height);
        // (A row's bytes are a multiple of 64, so this never goes past it.)
        let area = Area { x1: area.x1 / STEP * STEP, y1: area.y1, x2: area.x2.min(width).next_multiple_of(STEP), y2: area.y2.min(height) };
        if area.x1 < area.x2 && area.y1 < area.y2 {
            self.buffers.iter_mut().for_each(|buffer| buffer.add(area));
        }
    }

    /// Shows the desktop's picture as it is now, from the next vertical
    /// blank on, if anything of it changed. Waits for the last one to be on
    /// the screen first. After an error, only [`Desk::stop`] is of use.
    pub fn show(&mut self, hw: &mut impl Hardware) -> Result<(), String> {
        self.settle(hw)?;
        let back = self.front.map_or(0, |front| 1 - front);
        let areas = core::mem::take(&mut self.buffers[back].old);
        if areas.is_empty() {
            return Ok(());
        }
        self.copy(hw, back, &areas)?;
        // (Both had it to come; one has it, and the other's next.)
        display::flip(hw, self.buffers[back].surface);
        self.front = Some(back);
        self.flipping = true;
        self.stats.shown += 1;
        Ok(())
    }

    /// Whether anything changed that isn't on its way to the screen.
    pub fn behind(&self) -> bool {
        !self.buffers[self.front.map_or(0, |front| 1 - front)].old.is_empty()
    }

    /// Has the blitter copy the `areas` to a buffer.
    fn copy(&mut self, hw: &mut impl Hardware, to: usize, areas: &[Area]) -> Result<(), String> {
        let pitch = self.firmware.pitch;
        let mut batch = Vec::new();
        for area in areas {
            let (width, height) = (area.x2 - area.x1, area.y2 - area.y1);
            let start = self.picture + area.y1 as u64 * pitch as u64 + area.x1 as u64 * 4;
            if width * 4 * 2 > pitch {
                // (Most of each row: all of it, in one go.)
                hw.flush(start, ((height - 1) * pitch + width * 4) as usize);
            } else {
                (0..height as u64).for_each(|y| hw.flush(start + y * pitch as u64, width as usize * 4));
            }
            batch.extend(commands::copy(PICTURE, BUFFERS[to], pitch, (area.x1, area.y1), (area.x2, area.y2)));
            self.stats.pixels += width as u64 * height as u64;
        }
        batch.extend([MI_BATCH_BUFFER_END, MI_NOOP]);
        for (n, &dword) in batch.iter().enumerate() {
            hw.write_memory(self.batch + n as u64 * 4, dword);
        }
        hw.flush(self.batch, batch.len() * 4);
        let took = self.gt.run(hw, self.context, Work::Batch(BATCH), COPY_TIMEOUT_US).map_err(|stuck| stuck.why)?;
        self.stats.copying += took;
        self.stats.longest_copy = self.stats.longest_copy.max(took);
        Ok(())
    }

    /// Waits for the display to show what it was last told to: till then,
    /// what it shows is the other buffer, which mustn't change.
    fn settle(&mut self, hw: &mut impl Hardware) -> Result<(), String> {
        let (Some(front), true) = (self.front, self.flipping) else { return Ok(()) };
        let took = self.wait_for(hw, self.buffers[front].surface)?;
        self.flipping = false;
        self.stats.waiting += took;
        self.stats.longest_wait = self.stats.longest_wait.max(took);
        Ok(())
    }

    fn wait_for(&mut self, hw: &mut impl Hardware, surface: u32) -> Result<u64, String> {
        let start = hw.micros();
        let mut by_interrupt = None;
        loop {
            let there = display::shows(hw, surface);
            let waited = hw.micros() - start;
            if there {
                if let (Some(interrupts), Some(came)) = (&mut self.gt.interrupts, by_interrupt) {
                    interrupts.over(came);
                }
                return Ok(waited);
            }
            if waited > FLIP_TIMEOUT_US {
                return Err(format!("the display didn't go over to GGTT {surface:#x} within {} ms", FLIP_TIMEOUT_US / 1000));
            }
            match &mut self.gt.interrupts {
                Some(interrupts) => by_interrupt = Some(interrupts.wait(hw, FLIP_TIMEOUT_US - waited)),
                None => hw.rest(1000),
            }
        }
    }

    /// Goes back to the firmware's picture, stops the blitter, and gives
    /// all back. (What the firmware's picture should show is the caller's
    /// to draw there first.) Whether the chip has let go of everything: if
    /// the screen didn't go back, or the blitter couldn't be reset, what
    /// they may still use is kept, and the desktop's picture must be too.
    pub fn stop(mut self, hw: &mut impl Hardware, lines: &mut Vec<String>) -> bool {
        let mut back = true;
        if self.front.is_some() {
            // (If the last flip hangs, this takes its place.)
            if let Err(why) = self.settle(hw) {
                lines.push(format!("Before going back: {why}"));
            }
            display::flip(hw, self.firmware.surface);
            if let Err(why) = self.wait_for(hw, self.firmware.surface).and_then(|_| next_blank(hw)) {
                lines.push(format!("Going back to the firmware's picture: {why}"));
                back = false;
            }
        }
        let Desk { mut gt, vm, buffers, batch, pages, context, .. } = self;
        gt.end(hw, context);
        if !back {
            // The display still looks through the GGTT at a buffer.
            gt.keep_pictures();
        }
        if !gt.stop(hw, lines) {
            return false;
        }
        vm.free(hw);
        hw.free(batch, 1);
        if back {
            buffers.iter().for_each(|buffer| hw.free(buffer.memory, pages));
        }
        back
    }

    pub fn interrupts(&self) -> Option<&Interrupts> {
        self.gt.interrupts.as_ref()
    }

    /// How it has gone, in a line or two.
    pub fn text(&self) -> Vec<String> {
        let Stats { shown, pixels, copying, longest_copy, waiting, longest_wait } = self.stats;
        let each = |all: u64| all / shown.max(1) as u64;
        let mut lines = Vec::from([format!(
            "{shown} pictures shown; copying took {} us each ({} thousand pixels), {longest_copy} us at most; waiting for the display {} us, {longest_wait} us at most",
            each(copying),
            each(pixels) / 1000,
            each(waiting)
        )]);
        if let Some(interrupts) = &self.gt.interrupts {
            lines.push(format!("Interrupts: {}", interrupts.text()));
        }
        lines
    }
}

/// Waits for one more vertical blank: the display has read the last of the
/// picture it showed before.
fn next_blank(hw: &mut impl Hardware) -> Result<(), String> {
    let (before, start) = (display::frames(hw), hw.micros());
    while display::frames(hw) == before {
        if hw.micros() - start > FLIP_TIMEOUT_US {
            return Err(format!("the display showed no other picture within {} ms", FLIP_TIMEOUT_US / 1000));
        }
        hw.rest(1000);
    }
    Ok(())
}

/// How long [`try_out`] shows its pictures.
const TRY_PICTURES: u32 = 120;

/// A test: shows the desktop's `picture` through all this for
/// [`TRY_PICTURES`] pictures (two seconds at 60 Hz), a white line going down
/// it, and goes back to the firmware's. Says how that went in `lines`;
/// whether all went well.
pub fn try_out(hw: &mut impl Hardware, room: Room, pci: &Pci, screen: &Screen, picture: u64, interrupts: bool, lines: &mut Vec<String>) -> bool {
    let Some(mut desk) = Desk::start(hw, room, pci, screen, picture, interrupts, lines) else { return false };
    let (frames, start) = (display::frames(hw), hw.micros());
    let mut problem = None;
    let mut under: Vec<u32> = Vec::new();
    let mut line: Option<u32> = None;
    let row = |y: u32| picture + y as u64 * screen.pitch as u64;
    let area = |y: u32| Area { x1: 0, y1: y, x2: screen.width, y2: (y + LINE).min(screen.height) };
    /// How thick the line is.
    const LINE: u32 = 8;
    for n in 0..=TRY_PICTURES {
        // What was under the line goes back.
        if let Some(y) = line {
            for (at, &pixel) in under.iter().enumerate() {
                hw.write_memory(row(y) + at as u64 * 4, pixel);
            }
            desk.changed(area(y));
        }
        line = (n < TRY_PICTURES).then_some((screen.height - LINE) * n / TRY_PICTURES);
        if let Some(y) = line {
            under = (0..(LINE * screen.pitch / 4) as u64).map(|at| hw.read_memory(row(y) + at * 4)).collect();
            (0..under.len() as u64).for_each(|at| hw.write_memory(row(y) + at * 4, 0x00FF_FFFF));
            desk.changed(area(y));
        }
        if let Err(why) = desk.show(hw) {
            problem = Some(why);
            break;
        }
    }
    let (frames, took) = (display::frames(hw).wrapping_sub(frames), hw.micros() - start);
    lines.extend(desk.text());
    lines.push(format!("The display showed {frames} pictures in {} ms meanwhile ({} a second)", took / 1000, frames as u64 * 1_000_000 / took.max(1)));
    let good = problem.is_none();
    if let Some(why) = problem {
        lines.push(format!("It stopped: {why}"));
    }
    desk.stop(hw, lines) && good
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::*;
    use crate::sim::{CachedRam, Sim};

    const ROOM: Room = Room { from: 512 << 20, size: 4 << 30 };

    struct Set {
        sim: Sim<CachedRam>,
        pci: Pci,
        screen: Screen,
        picture: u64,
        pages: usize,
        ggtt: Vec<u64>,
        registers: Vec<u32>,
    }

    /// Registers that must be as they were afterwards.
    const KEPT: &[u32] = &[
        INTERRUPTS,
        ENGINE_INTERRUPTS,
        RENDER_INTERRUPT_MASK,
        BLITTER_INTERRUPT_MASK,
        DISPLAY_INTERRUPTS,
        PIPE_A_MASK,
        PIPE_A_INTERRUPTS,
        0xC_400C,
        PLANE_A_SURFACE,
        PLANE_A_SURFACE_LIVE,
        PLANE_A_CONTROL,
        PLANE_A_STRIDE,
        PLANE_A_SIZE,
        FORCEWAKE_GT,
    ];

    /// A screen of 320 x 100 pixels, and the desktop's picture for it.
    fn set() -> Set {
        let mut sim = Sim::new();
        sim.set_screen(320, 100);
        let (pci, screen) = (sim.pci(), sim.screen());
        let pages = (screen.pitch * screen.height).div_ceil(4096) as usize;
        let picture = sim.allocate(pages).unwrap();
        let ggtt = (0..20_000).map(|n| sim.read_ggtt((512 << 8) + n)).collect();
        let registers = KEPT.iter().map(|&register| sim.read(register)).collect();
        let mut set = Set { sim, pci, screen, picture, pages, ggtt, registers };
        set.draw(Area { x1: 0, y1: 0, x2: 320, y2: 100 }, 1);
        set
    }

    impl Set {
        fn start(&mut self, interrupts: bool) -> Desk {
            let mut lines = Vec::new();
            let desk = Desk::start(&mut self.sim, ROOM, &self.pci, &self.screen, self.picture, interrupts, &mut lines);
            desk.unwrap_or_else(|| panic!("{lines:#?}\n{:#?}", self.sim.errors))
        }

        fn draw(&mut self, area: Area, color: u32) {
            for y in area.y1..area.y2 {
                for x in area.x1..area.x2 {
                    self.sim.write_memory(self.picture + ((y * 320 + x) * 4) as u64, color << 16 | x + y);
                }
            }
        }

        fn drawn(&mut self) -> Vec<u32> {
            (0..320 * 100).map(|n| self.sim.read_memory(self.picture + n * 4)).collect()
        }

        fn nothing_wrong(&self) {
            assert!(self.sim.errors.is_empty(), "{:#?}", self.sim.errors);
            assert!(self.sim.ram.errors.is_empty(), "{:#?}", self.sim.ram.errors);
        }

        fn all_as_before(&mut self) {
            self.nothing_wrong();
            assert_eq!(self.sim.ram.given - self.sim.ram.freed, self.pages as u32);
            for (n, &entry) in self.ggtt.iter().enumerate() {
                assert_eq!(self.sim.read_ggtt((512 << 8) + n as u32), entry);
            }
            for (&register, &was) in KEPT.iter().zip(&self.registers) {
                assert_eq!(self.sim.read(register), was, "register {register:#x}");
            }
        }
    }

    #[test]
    fn shows_what_the_desktop_draws() {
        let mut set = set();
        let firmware = set.sim.picture();
        let mut desk = set.start(true);
        // Nothing changes on the screen till the first picture.
        assert_eq!(set.sim.picture(), firmware);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as u32
        };
        for n in 0..300 {
            for _ in 0..random(4) {
                let (x1, y1) = (random(320), random(100));
                let area = Area { x1, y1, x2: (x1 + 1 + random(100)).min(320), y2: (y1 + 1 + random(40)).min(100) };
                set.draw(area, n + 2);
                desk.changed(area);
            }
            desk.show(&mut set.sim).unwrap();
            if random(3) == 0 {
                // What's there after the next blank is all of it.
                desk.settle(&mut set.sim).unwrap();
                assert_eq!(set.sim.picture(), set.drawn(), "picture {n}");
            }
        }
        assert!(desk.stats.shown > 200 && set.sim.flips() >= desk.stats.shown - 1, "{:?}", desk.stats);
        // Every wait ended by an interrupt, and none came for nothing.
        let interrupts = desk.interrupts().unwrap();
        assert!(interrupts.given_up.is_none() && interrupts.nothing == 0 && interrupts.flips > 200, "{}", interrupts.text());
        assert!(desk.stop(&mut set.sim, &mut Vec::new()));
        assert_eq!(set.sim.picture(), firmware);
        set.all_as_before();
    }

    #[test]
    fn many_small_changes_become_one() {
        let mut set = set();
        let mut desk = set.start(true);
        desk.show(&mut set.sim).unwrap();
        for n in 0..200 {
            let area = Area { x1: n, y1: n / 4, x2: n + 1, y2: n / 4 + 1 };
            set.draw(area, 9);
            desk.changed(area);
        }
        // (What's off the screen is nothing.)
        desk.changed(Area { x1: 400, y1: 0, x2: 500, y2: 10 });
        desk.changed(Area { x1: 0, y1: 100, x2: 10, y2: 400 });
        desk.show(&mut set.sim).unwrap();
        desk.settle(&mut set.sim).unwrap();
        assert_eq!(set.sim.picture(), set.drawn());
        assert!(!desk.behind() || !desk.buffers[0].old.is_empty());
        // And the other buffer catches up.
        desk.changed(Area { x1: 0, y1: 0, x2: 1, y2: 1 });
        desk.show(&mut set.sim).unwrap();
        desk.settle(&mut set.sim).unwrap();
        assert_eq!(set.sim.picture(), set.drawn());
        // Nothing changed for this one: no flip.
        let shown = desk.stats.shown;
        desk.show(&mut set.sim).unwrap();
        desk.show(&mut set.sim).unwrap();
        assert!(desk.stats.shown <= shown + 1);
        assert!(desk.stop(&mut set.sim, &mut Vec::new()));
        set.all_as_before();
    }

    #[test]
    fn goes_on_without_interrupts() {
        for (interrupts, lost) in [(false, false), (true, true)] {
            let mut set = set();
            set.sim.lose_interrupts = lost;
            let mut desk = set.start(interrupts);
            for n in 0..20 {
                let area = Area { x1: 0, y1: n, x2: 64, y2: n + 1 };
                set.draw(area, n + 5);
                desk.changed(area);
                desk.show(&mut set.sim).unwrap();
            }
            desk.settle(&mut set.sim).unwrap();
            assert_eq!(set.sim.picture(), set.drawn());
            assert_eq!(desk.interrupts().map(|interrupts| interrupts.given_up), interrupts.then_some(Some("they didn't come")));
            assert!(desk.stop(&mut set.sim, &mut Vec::new()));
            set.all_as_before();
        }
    }

    #[test]
    fn a_stuck_copy_ends_it() {
        let mut set = set();
        let firmware = set.sim.picture();
        let mut desk = set.start(true);
        desk.show(&mut set.sim).unwrap();
        set.sim.hang = true;
        desk.changed(Area { x1: 0, y1: 0, x2: 1, y2: 1 });
        let start = set.sim.micros();
        let why = desk.show(&mut set.sim).unwrap_err();
        assert!(why.contains("the blitter didn't finish within 100 ms") && why.contains("the reset finished"), "{why}");
        assert!(set.sim.micros() - start < 200_000);
        assert!(desk.stop(&mut set.sim, &mut Vec::new()));
        assert_eq!(set.sim.picture(), firmware);
        set.all_as_before();
    }

    #[test]
    fn a_failed_reset_keeps_what_the_blitter_may_reach() {
        let mut set = set();
        let firmware = set.sim.picture();
        let mut desk = set.start(true);
        desk.show(&mut set.sim).unwrap();
        set.sim.hang = true;
        set.sim.reset_dead = true;
        desk.changed(Area { x1: 0, y1: 0, x2: 1, y2: 1 });
        assert!(desk.show(&mut set.sim).unwrap_err().contains("restart the computer"));
        let freed = set.sim.ram.freed;
        // The screen goes back all the same.
        assert!(!desk.stop(&mut set.sim, &mut Vec::new()));
        assert_eq!(set.sim.picture(), firmware);
        assert_eq!(set.sim.ram.freed, freed);
        set.nothing_wrong();
    }

    #[test]
    fn a_reset_that_fails_at_the_end_keeps_it_too() {
        let mut set = set();
        let firmware = set.sim.picture();
        let mut desk = set.start(true);
        desk.show(&mut set.sim).unwrap();
        let freed = set.sim.ram.freed;
        set.sim.reset_dead = true;
        assert!(!desk.stop(&mut set.sim, &mut Vec::new()));
        assert_eq!(set.sim.picture(), firmware);
        // (Its context's, which it had let go of before.)
        assert!(set.sim.ram.freed - freed < 16);
        set.nothing_wrong();
    }

    #[test]
    fn a_leftover_interrupt_is_forgotten() {
        let mut set = set();
        set.sim.leave_interrupt();
        let mut desk = set.start(true);
        assert_eq!(set.sim.read(ENGINES_INTERRUPTING), 0);
        desk.show(&mut set.sim).unwrap();
        desk.settle(&mut set.sim).unwrap();
        assert_eq!(desk.interrupts().unwrap().nothing, 0);
        assert!(desk.stop(&mut set.sim, &mut Vec::new()));
        set.all_as_before();
    }

    #[test]
    fn a_flip_that_never_comes_ends_it() {
        let mut set = set();
        let mut desk = set.start(true);
        desk.show(&mut set.sim).unwrap();
        desk.settle(&mut set.sim).unwrap();
        set.sim.no_blanks = true;
        desk.changed(Area { x1: 0, y1: 0, x2: 1, y2: 1 });
        desk.show(&mut set.sim).unwrap();
        desk.changed(Area { x1: 0, y1: 0, x2: 1, y2: 1 });
        let start = set.sim.micros();
        assert!(desk.show(&mut set.sim).unwrap_err().contains("didn't go over"));
        assert!(set.sim.micros() - start < 150_000);
        // The screen can't go back either: it keeps what it shows, and the
        // rest is given back.
        let mut lines = Vec::new();
        assert!(!desk.stop(&mut set.sim, &mut lines));
        assert!(lines.join("\n").contains("Going back"), "{lines:#?}");
        assert_eq!((set.sim.ram.given - set.sim.ram.freed) as usize, 3 * set.pages);
        // (It was told to show another before it showed the last: there was
        // no other way.)
        set.sim.errors.retain(|error| !error.contains("before it showed the last"));
        set.nothing_wrong();
    }

    #[test]
    fn leaves_the_screen_alone_if_it_cant() {
        // Something it can't flip.
        let mut set = set();
        set.sim.change(PLANE_A_CONTROL, 1 << 10);
        let mut lines = Vec::new();
        assert!(Desk::start(&mut set.sim, ROOM, &set.pci, &set.screen, set.picture, true, &mut lines).is_none());
        assert!(lines[0].contains("Not touching the screen"), "{lines:#?}");
        assert_eq!((set.sim.runs, set.sim.resets), (0, 0));
        set.sim.change(PLANE_A_CONTROL, 1 << 10);
        set.all_as_before();
        // The blitter doesn't start.
        let mut set = self::set();
        set.sim.hang = true;
        assert!(Desk::start(&mut set.sim, ROOM, &set.pci, &set.screen, set.picture, true, &mut Vec::new()).is_none());
        assert_eq!(set.sim.flips(), 0);
        set.all_as_before();
    }

    #[test]
    fn tries_it_out() {
        let mut set = set();
        let (firmware, drawn) = (set.sim.picture(), set.drawn());
        let mut lines = Vec::new();
        let good = try_out(&mut set.sim, ROOM, &set.pci, &set.screen, set.picture, true, &mut lines);
        let text = lines.join("\n");
        eprintln!("{text}");
        assert!(good && text.contains("121 pictures shown") && text.contains("(59 a second)") || text.contains("(60 a second)"), "{text}");
        assert_eq!((set.sim.picture(), set.drawn()), (firmware, drawn));
        set.all_as_before();
    }

    #[test]
    fn the_simulator_sees_what_would_go_wrong() {
        let mut set = set();
        let mut desk = set.start(true);
        desk.show(&mut set.sim).unwrap();
        desk.settle(&mut set.sim).unwrap();
        set.nothing_wrong();
        // Drawing in what's on the screen.
        let whole = [Area { x1: 0, y1: 0, x2: 16, y2: 1 }];
        desk.copy(&mut set.sim, 0, &whole).unwrap();
        assert!(set.sim.errors.remove(0).contains("in the picture on the screen"));
        // A row that doesn't start where it must.
        desk.changed(Area { x1: 0, y1: 0, x2: 1, y2: 1 });
        let odd = [Area { x1: 1, y1: 0, x2: 16, y2: 1 }];
        let why = desk.copy(&mut set.sim, 1, &odd).unwrap_err();
        assert!(why.contains("didn't finish"), "{why}");
        assert!(set.sim.what_ran().unwrap().contains("multiples of 16 bytes"));
        // A buffer given back while it's shown.
        let memory = desk.buffers[0].memory;
        set.sim.free(memory, 1);
        assert!(set.sim.errors.iter().any(|error| error.contains("which is on the screen")), "{:?}", set.sim.errors);
        set.sim.errors.clear();
        // What the processor drew and didn't flush.
        set.sim.write_memory(memory, 5);
        display::flip(&mut set.sim, desk.buffers[0].surface);
        assert!(set.sim.errors.remove(0).contains("hasn't flushed"));
    }
}
