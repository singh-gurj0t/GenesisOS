//! The desktop's frames on the screen by the GPU, for as long as someone
//! asks for that (`gpu screen on`): the desktop draws in a picture in
//! ordinary memory, the chip's blitter copies what changed to a buffer that
//! isn't on the screen, and a page flip shows it (see
//! `genesis_gpu::screen`). Otherwise, and whenever any of that fails, the
//! desktop draws on the firmware's screen itself, as without a GPU driver.
//!
//! The shell asks ([`ask`]), and the desktop does it between two frames
//! ([`serve`], [`show`]), since what it draws on changes. The first time is
//! a trial: after [`TRIAL_MS`] the screen goes back by itself unless `gpu
//! screen keep` is typed, so if nothing can be seen, waiting is enough.
//!
//! `gpu screen sim` does the same with the simulated chip, whose screen is
//! copied to the real one: that's how this is tested without the chip.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

use genesis_gpu::info::Pci;
use genesis_gpu::screen::{Area, Desk};
use genesis_gpu::sim::Sim;
use genesis_gpu::writes::Command;
use genesis_gpu::{Hardware, info};

use super::{Chip, Memory, Message};
use crate::gui::surface::Surface;
use crate::sync::Mutex;
use crate::{console, interrupts, memory, scheduler};

/// How long a trial lasts.
const TRIAL_MS: u64 = 15_000;
/// How long the shell waits for the desktop to answer.
const ANSWER_MS: u64 = 6_000;
/// `gpu screen sim stuck`: how many frames till its blitter gets stuck.
const STUCK_AFTER: u32 = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// How it is.
    Say,
    /// A trial, on the chip.
    On,
    /// On the simulated chip, whose blitter gets stuck after a while or
    /// doesn't.
    Simulated { stuck: bool },
    /// The trial has gone well: no end to it.
    Keep,
    Off,
}

static ASKED: Mutex<Option<Ask>> = Mutex::new(None);
static ANSWER: Mutex<Option<Vec<String>>> = Mutex::new(None);
/// How the last time ended.
static ENDED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Asks the desktop, for the shell; what it says.
pub fn ask(what: Ask) -> Vec<String> {
    *ANSWER.lock() = None;
    *ASKED.lock() = Some(what);
    crate::gui::desktop::stir();
    for _ in 0..ANSWER_MS / 10 {
        scheduler::sleep(10);
        if let Some(lines) = ANSWER.lock().take() {
            return lines;
        }
    }
    *ASKED.lock() = None;
    Vec::from([String::from("The desktop didn't answer (is it there?).")])
}

/// How the last time ended, for the hardware report.
pub fn ended() -> Vec<String> {
    ENDED.lock().clone()
}

/// The desktop's frames shown by a chip, for the desktop to hold on to.
pub struct Frames {
    shows: Box<dyn Shows>,
    /// The picture the desktop draws in.
    picture: u64,
    pages: u64,
    simulated: bool,
    /// The tick a trial ends at.
    until: Option<u64>,
}

/// A chip that shows them, the real one or the simulated.
trait Shows {
    fn changed(&mut self, area: Area);
    fn show(&mut self) -> Result<(), String>;
    fn text(&self) -> Vec<String>;
    /// Goes back to the firmware's screen. Whether the chip has let go of
    /// everything.
    fn stop(self: Box<Self>, lines: &mut Vec<String>) -> bool;
}

struct Showing<H> {
    chip: H,
    desk: Desk,
}

impl Shows for Showing<Chip> {
    fn changed(&mut self, area: Area) {
        self.desk.changed(area);
    }
    fn show(&mut self) -> Result<(), String> {
        self.desk.show(&mut self.chip)
    }
    fn text(&self) -> Vec<String> {
        let mut lines = self.desk.text();
        lines.push(format!("The processor was interrupted {} times", super::INTERRUPTED.load(Relaxed)));
        lines.extend(self.chip.refusals());
        lines
    }
    fn stop(mut self: Box<Self>, lines: &mut Vec<String>) -> bool {
        let free = self.desk.stop(&mut self.chip, lines);
        super::SHOWN_AT.store(0, Relaxed);
        self.chip.message = None;
        super::SHOWING.store(false, Relaxed);
        free
    }
}

/// The simulated chip, and which picture of its screen is on the real one.
struct Simulated {
    sim: Sim<Memory>,
    copied: u32,
    stuck_after: Option<u32>,
}

impl Shows for Showing<Simulated> {
    fn changed(&mut self, area: Area) {
        self.desk.changed(area);
    }
    fn show(&mut self) -> Result<(), String> {
        if self.chip.stuck_after.is_some_and(|after| self.desk.stats.shown >= after) {
            self.chip.sim.hang = true;
        }
        self.desk.show(&mut self.chip.sim)?;
        // (Its time goes by as it's looked at.)
        self.chip.sim.micros();
        let flips = self.chip.sim.flips();
        if let (true, Some(from), Some((_, _, height, stride))) = (flips != self.chip.copied, self.chip.sim.shown(), console::screen_memory()) {
            self.chip.copied = flips;
            let mut screen = console::screen_surface();
            let (width, height) = (screen.width, height);
            let shown = unsafe { Surface::from_raw(memory::phys_to_virt(from) as *mut u32, width, height, stride) };
            screen.blit(&shown, 0, 0);
        }
        Ok(())
    }
    fn text(&self) -> Vec<String> {
        let mut lines = self.desk.text();
        lines.push(format!("The simulated chip interrupted {} times (the processor heard {}), and went over to another picture {} times", self.chip.sim.interrupts, super::INTERRUPTED.load(Relaxed), self.chip.sim.flips()));
        lines.extend(self.chip.sim.errors.iter().map(|wrong| format!("Genesis's own mistake, says the simulated chip: {wrong}")));
        lines
    }
    fn stop(mut self: Box<Self>, lines: &mut Vec<String>) -> bool {
        // (The blitter gets stuck; the rest still works.)
        self.chip.sim.hang = false;
        let free = self.desk.stop(&mut self.chip.sim, lines);
        lines.extend(self.chip.sim.errors.iter().map(|wrong| format!("Genesis's own mistake, says the simulated chip: {wrong}")));
        free
    }
}

impl Frames {
    /// The desktop drew in the `w` by `h` pixels at (`x`, `y`).
    pub fn changed(&mut self, (x, y, w, h): (i32, i32, i32, i32)) {
        let at = |n: i32| n.max(0) as u32;
        self.shows.changed(Area { x1: at(x), y1: at(y), x2: at(x + w), y2: at(y + h) });
    }

    /// Starts showing them, by the chip or the simulated one: `screen`
    /// becomes the picture to draw in, all of it.
    fn start(simulated: bool, stuck: bool, screen: &mut Surface, lines: &mut Vec<String>) -> Option<Frames> {
        let (_, width, height, stride) = console::screen_memory()?;
        let pages = (stride * 4 * height).div_ceil(4096) as u64;
        let Some(picture) = memory::allocate_contiguous(pages) else {
            lines.push(format!("No {} KiB of memory in a row for the desktop's picture", pages * 4));
            return None;
        };
        let shows = if simulated { show_simulated(picture, stuck, lines) } else { show_really(picture, lines) };
        let Some(shows) = shows else {
            memory::free_contiguous(picture, pages);
            return None;
        };
        *screen = unsafe { Surface::from_raw(memory::phys_to_virt(picture) as *mut u32, width, height, stride) };
        Some(Frames { shows, picture, pages, simulated, until: Some(interrupts::ticks() + TRIAL_MS * interrupts::TIMER_HZ / 1000) })
    }

    fn stop(self, screen: &mut Surface, why: &str) -> Vec<String> {
        // The firmware's screen shows the same first, so nothing flashes.
        let mut firmware = console::screen_surface();
        firmware.blit(screen, 0, 0);
        *screen = firmware;
        let mut lines = Vec::from([format!("The {} stopped showing the desktop: {why}. The processor draws on the screen itself again.", if self.simulated { "simulated GPU" } else { "GPU" })]);
        lines.extend(self.shows.text());
        if self.shows.stop(&mut lines) {
            memory::free_contiguous(self.picture, self.pages);
        } else {
            lines.push(String::from("The chip may still use the memory it had: it stays the chip's until restart."));
        }
        *ENDED.lock() = lines.clone();
        lines
    }
}

fn show_really(picture: u64, lines: &mut Vec<String>) -> Option<Box<dyn Shows>> {
    let (device, _) = super::chip().map_err(|why| lines.push(why)).ok()?;
    // (Whoever has it is done with it in a moment; the desktop doesn't wait.)
    let Some(_only) = super::CHIP.try_lock() else {
        lines.push(String::from("Another command is using the GPU."));
        return None;
    };
    let facts = super::pci_facts(&device);
    let mut chip = super::open(&facts, Command::Screen, lines)?;
    let screen = super::firmware_screen()?;
    super::let_it_reach_memory(&device, &facts, lines);
    chip.message = Message::new(device, chip.registers);
    let by_message = chip.message.is_some();
    if !by_message {
        lines.push(String::from("It has no interrupts by message (MSI): waiting without them"));
    }
    let desk = Desk::start(&mut chip, super::room(&facts), &facts, &screen, picture, by_message, lines)?;
    // From here on a crash can put the firmware's screen back.
    super::can_give_back(&mut chip);
    super::SHOWING.store(true, Relaxed);
    Some(Box::new(Showing { chip, desk }))
}

fn show_simulated(picture: u64, stuck: bool, lines: &mut Vec<String>) -> Option<Box<dyn Shows>> {
    let (_, width, height, stride) = console::screen_memory()?;
    if stride != width || width % 16 != 0 {
        lines.push(String::from("The simulated chip can't show a screen this wide"));
        return None;
    }
    let mut sim = Sim::with(Memory);
    sim.set_screen(width as u32, height as u32);
    let (pci, screen): (Pci, info::Screen) = (sim.pci(), sim.screen());
    let room = super::room(&pci);
    super::INTERRUPTED.store(0, Relaxed);
    let desk = Desk::start(&mut sim, room, &pci, &screen, picture, true, lines)?;
    Some(Box::new(Showing { chip: Simulated { sim, copied: 0, stuck_after: stuck.then_some(STUCK_AFTER) }, desk }))
}

/// Does what the shell asked, and ends a trial whose time is up: for the
/// desktop, between two frames. Whether it must draw everything again (on
/// `screen`, which is another one now).
pub fn serve(frames: &mut Option<Frames>, screen: &mut Surface) -> bool {
    if frames.as_ref().is_some_and(|frames| frames.until.is_some_and(|until| interrupts::ticks() >= until)) {
        end(frames, screen, "its trial is over, and nobody typed 'gpu screen keep'");
        return true;
    }
    let Some(what) = ASKED.lock().take() else { return false };
    let mut lines = Vec::new();
    let mut again = false;
    match (what, &mut *frames) {
        (Ask::Say, None) => {
            lines.push(String::from("The processor draws on the screen itself."));
            lines.extend(ended());
        }
        (Ask::Say, Some(showing)) => {
            lines.push(format!("The {} shows the desktop{}.", if showing.simulated { "simulated GPU" } else { "GPU" }, if showing.until.is_some() { ", on trial" } else { "" }));
            lines.extend(showing.shows.text());
        }
        (Ask::On | Ask::Simulated { .. }, Some(_)) => lines.push(String::from("A GPU shows the desktop already ('gpu screen off' stops that).")),
        (Ask::On | Ask::Simulated { .. }, None) => {
            let (simulated, stuck) = (what != Ask::On, what == Ask::Simulated { stuck: true });
            *frames = Frames::start(simulated, stuck, screen, &mut lines);
            again = frames.is_some();
            lines.push(match again {
                true => format!("The {} shows the desktop from now on, for {} seconds. If all looks as it should, type 'gpu screen keep'; if not, wait.", if simulated { "simulated GPU" } else { "GPU" }, TRIAL_MS / 1000),
                false => String::from("The processor goes on drawing on the screen itself."),
            });
        }
        (Ask::Keep, Some(showing)) => {
            showing.until = None;
            lines.push(String::from("It stays till 'gpu screen off', a restart, or anything going wrong."));
        }
        (Ask::Off, Some(_)) => {
            end(frames, screen, "'gpu screen off' was typed");
            again = true;
            lines.extend(ended());
        }
        (Ask::Keep | Ask::Off, None) => {
            lines.push(String::from("No GPU shows the desktop now."));
            lines.extend(ended());
        }
    }
    *ANSWER.lock() = Some(lines);
    again
}

/// Shows what the desktop drew, once it's done with a frame. Whether that
/// failed: then the processor draws on the screen itself again, and must
/// draw everything.
pub fn show(frames: &mut Option<Frames>, screen: &mut Surface) -> bool {
    let Some(showing) = frames else { return false };
    match showing.shows.show() {
        Ok(()) => false,
        Err(why) => {
            end(frames, screen, &why);
            true
        }
    }
}

/// Has the processor draw on the screen itself again, if it didn't.
pub fn end(frames: &mut Option<Frames>, screen: &mut Surface, why: &str) {
    if let Some(showing) = frames.take() {
        let lines = showing.stop(screen, why);
        lines.iter().for_each(|line| crate::serial::write_fmt(format_args!("[gpu] {line}\n")));
    }
}
