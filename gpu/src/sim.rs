//! A simulated Gen12 GPU, for the tests and for the render node
//! (`node`) to answer from while no real chip runs programs' work. Its
//! registers sleep unless their forcewake domain is awake (reading 0 and
//! dropping writes, as the real chip does); masked registers, forcewake
//! acknowledgements, ring stopping and resets behave as i915 expects. Its GT
//! sleeps (RC6) when that's set up and nothing keeps it awake, counts how
//! long, and takes a while to wake.
//!
//! It has a render engine and a blitter. Each takes a context through its
//! execlist submit queue, loads it from the context's image (walking the
//! image's MI_LOAD_REGISTER_IMMs, and the batches i915 has run there), and
//! goes over the commands in its ring and in the batches it starts: every
//! command known and its length right, each address through the page
//! tables, stores done, fills and copies drawn, the context saved and its
//! status written at the end. Of 3D it checks the commands and draws
//! nothing.
//!
//! Memory is behind [`Ram`]. The tests' ([`CachedRam`]) has a processor
//! cache in front of it, so a missing flush shows: the GPU reading what the
//! processor hasn't flushed, or the processor reading an old copy of what
//! the GPU wrote. The kernel's is the computer's own.
//!
//! Its display shows a picture out of the GGTT, 60 times a second, and goes
//! over to another at the vertical blank after it's told to; the engines
//! and the display interrupt as the real chip's do.
//!
//! What a real chip would go wrong on, and mostly not tell of, is noted in
//! [`Sim::errors`]: translations used that are no longer true, memory given
//! back that an engine or the display may still reach, a fence before what
//! was drawn is out of the caches, drawing in the picture on the screen,
//! workarounds not there. What it would stop on, it
//! stops on, till it's reset. A program's own mistakes are in
//! [`Sim::last`].

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::commands::{self, Command};
use crate::forcewake::{self, Domain};
use crate::info::{Pci, Screen};
use crate::regs::*;
use crate::{Hardware, context, ggtt, ppgtt, vm};

const BAR2: u64 = 0x40_0000_0000;
const STOLEN: u64 = 0x7C00_0000;

/// The memory the simulated GPU shares with the processor, seen from both
/// sides, and a clock.
pub trait Ram {
    /// 32 bits as the GPU reads and writes them: through the cache it
    /// shares with the processor (`shared`), or past it.
    fn gpu_read(&mut self, address: u64, shared: bool) -> u32;
    fn gpu_write(&mut self, address: u64, value: u32, shared: bool);
    /// The processor's side: what [`Hardware`] asks for.
    fn read(&mut self, address: u64) -> u32;
    fn write(&mut self, address: u64, value: u32);
    fn flush(&mut self, address: u64, bytes: usize);
    fn allocate(&mut self, pages: usize) -> Option<u64>;
    fn free(&mut self, address: u64, pages: usize);
    fn micros(&mut self) -> u64;
    /// Lets `micros` microseconds go by.
    fn rest(&mut self, micros: u64) {
        let until = self.micros() + micros;
        while self.micros() < until {
            core::hint::spin_loop();
        }
    }
    /// Whether the processor has written anything in the page at `address`
    /// that's in its caches only, where that can be told.
    fn unflushed(&mut self, _address: u64) -> bool {
        false
    }
    /// The simulated chip interrupts (it hears of it by itself: this is for
    /// whoever wants to).
    fn interrupt(&mut self) {}
}

/// Memory for the tests, with the processor's cache in front of it.
pub struct CachedRam {
    pages: BTreeMap<u64, Box<Page>>,
    time: u64,
    next_page: u64,
    /// Pages handed out, and given back.
    pub given: u32,
    pub freed: u32,
    /// Where a flush was missing.
    pub errors: Vec<String>,
}

/// A page of it, and what the processor's cache holds of that.
struct Page {
    memory: [u32; 1024],
    cached: [u32; 1024],
    /// By cache line, which of its 16 dwords the cache holds.
    held: [u16; 64],
    /// The lines the processor has changed.
    dirty: u64,
}

/// What the processor reads where its cached copy is older than what the
/// GPU wrote.
const OLD_COPY: u32 = 0xBAD0_CAC3;

impl CachedRam {
    pub fn new() -> CachedRam {
        CachedRam { pages: BTreeMap::new(), time: 1_000, next_page: 0x1_0000_0000, given: 0, freed: 0, errors: Vec::new() }
    }

    /// The page `address` is in, which dword of it that is, its line, and
    /// its bit there.
    fn at(&mut self, address: u64) -> (&mut Page, usize, usize, u16) {
        let page = self.pages.entry(address / ggtt::PAGE).or_insert_with(|| Box::new(Page { memory: [0; 1024], cached: [0; 1024], held: [0; 64], dirty: 0 }));
        let dword = (address % ggtt::PAGE / 4) as usize;
        (page, dword, dword / 16, 1 << (dword % 16))
    }
}

impl Default for CachedRam {
    fn default() -> CachedRam {
        CachedRam::new()
    }
}

impl Ram for CachedRam {
    fn gpu_read(&mut self, address: u64, shared: bool) -> u32 {
        let (page, dword, line, bit) = self.at(address);
        if shared && page.held[line] & bit != 0 {
            return page.cached[dword];
        }
        let (value, dirty) = (page.memory[dword], page.dirty >> line & 1 != 0);
        if dirty {
            self.errors.push(format!("the GPU read {address:#x}, which the processor hadn't flushed"));
        }
        value
    }

    fn gpu_write(&mut self, address: u64, value: u32, shared: bool) {
        let (page, dword, line, bit) = self.at(address);
        page.memory[dword] = value;
        if page.held[line] & bit != 0 {
            // Past the cache, the processor's copy is now old: reading it
            // would be wrong.
            page.cached[dword] = if shared { value } else { OLD_COPY };
        }
    }

    fn read(&mut self, address: u64) -> u32 {
        let (page, dword, line, bit) = self.at(address);
        if page.held[line] & bit == 0 {
            page.held[line] |= bit;
            page.cached[dword] = page.memory[dword];
            return page.cached[dword];
        }
        let value = page.cached[dword];
        if value == OLD_COPY {
            self.errors.push(format!("the processor read an old copy of {address:#x}"));
        }
        value
    }

    fn write(&mut self, address: u64, value: u32) {
        let (page, dword, line, bit) = self.at(address);
        page.cached[dword] = value;
        page.held[line] |= bit;
        page.dirty |= 1 << line;
    }

    fn flush(&mut self, address: u64, bytes: usize) {
        // (Whole lines, as `clflush` does.)
        for start in (address / 64 * 64..address + bytes as u64).step_by(64) {
            let (page, dword, line, _) = self.at(start);
            if page.dirty >> line & 1 != 0 {
                for n in 0..16 {
                    let value = page.cached[dword + n];
                    if page.held[line] >> n & 1 != 0 && value != OLD_COPY {
                        page.memory[dword + n] = value;
                    }
                }
            }
            page.held[line] = 0;
            page.dirty &= !(1 << line);
        }
    }

    fn allocate(&mut self, pages: usize) -> Option<u64> {
        let start = self.next_page;
        self.next_page += pages as u64 * ggtt::PAGE;
        self.given += pages as u32;
        Some(start)
    }

    fn free(&mut self, _: u64, pages: usize) {
        self.freed += pages as u32;
    }

    fn micros(&mut self) -> u64 {
        self.time += 7;
        self.time
    }

    fn rest(&mut self, micros: u64) {
        self.time += micros;
    }

    fn unflushed(&mut self, address: u64) -> bool {
        self.at(address).0.dirty != 0
    }
}

/// What an engine has in it.
#[derive(Default)]
struct Engine {
    /// The last context status entry written.
    csb_write: u32,
    /// The registers saved with a context, by their offset in BAR0, as
    /// they are now.
    state: BTreeMap<u32, u32>,
    /// The translations it holds, by page table and page: the page's
    /// physical address, and its cache setting.
    held: BTreeMap<(u64, u64), (u64, u32)>,
    /// Every page it went to for those, tables too, and in the GGTT, since it
    /// was last told to forget them from outside: a flush in its own ring drops what it
    /// holds, but it reads ahead, so it may hold them again.
    reached: BTreeSet<u64>,
    /// It's on a command it can't get past.
    stuck: bool,
    /// When it's ready for the reset it was told of.
    ready: Option<u64>,
}

pub struct Sim<R: Ram> {
    pub ram: R,
    registers: BTreeMap<u32, u32>,
    ggtt: BTreeMap<u32, u64>,
    /// Forcewake domains whose acknowledgement is held back until the
    /// fallback bit is toggled.
    withheld: BTreeSet<u32>,
    render: Engine,
    blitter: Engine,
    /// Acknowledgements to hold back.
    pub forcewake_drops: u32,
    /// No acknowledgement ever comes.
    pub forcewake_dead: bool,
    /// Every register reads all ones.
    pub absent: bool,
    /// The most commands a batch may run before it counts as hung.
    pub most_commands: u32,
    /// The engines never take a context.
    pub hang: bool,
    /// Resets never finish.
    pub reset_dead: bool,
    /// Engines never say they're ready for one.
    pub never_ready: bool,
    /// Engines never say they've forgotten their translations.
    pub never_forgets: bool,
    /// The blitter refuses XY_COLOR_BLT.
    pub reject_blits: bool,
    /// Pictures never change over: vertical blanks don't come.
    pub no_blanks: bool,
    /// Interrupts get lost on the way.
    pub lose_interrupts: bool,
    /// Whether RC6 was turned on, as the driver is told ([`Hardware::sleeps`]).
    pub sleeps: bool,
    /// The GT never sleeps when it's told to, or only by its timers.
    pub sleepless: bool,
    pub sleeps_by_timers_only: bool,
    /// It forgets its registers as it sleeps: the firmware gave it no memory
    /// to keep them in.
    pub forgetful: bool,
    /// A register that stays as it is, whatever is written (0: none).
    pub stubborn: u32,
    nap: Nap,
    /// The processor's power controller refuses what it's asked, or never
    /// answers.
    pub mailbox_refuses: bool,
    pub mailbox_dead: bool,
    /// When it answers.
    answers: u64,
    pub runs: u32,
    pub resets: u32,
    display: Display,
    /// It interrupted, and nobody has heard yet; and how often it did.
    interrupting: bool,
    pub interrupts: u32,
    /// Whether anything that interrupts is there, when last looked at (it's
    /// sent when that begins).
    waiting: bool,
    /// The engines (bits, as in ENGINES_INTERRUPTING) that haven't said yet
    /// what they interrupted for, and the last one asked.
    untold: u32,
    asked: u32,
    /// Every register the driver has written, itself or by commands in its
    /// rings (not a program's batches).
    pub wrote: BTreeSet<u32>,
    /// What the last program's batch did, or where it got stuck.
    pub last: Option<Result<Ran, Stuck>>,
    /// What a real chip would have gone wrong on (or a programming error
    /// it wouldn't tell of).
    pub errors: Vec<String>,
}

/// How long the processor's power controller takes to answer, in
/// microseconds.
const ANSWER_US: u64 = 30;

/// The GT's sleep (RC6).
#[derive(Default)]
struct Nap {
    /// When it fell asleep, or will, if nothing comes in between.
    from: Option<u64>,
    /// How long it slept before that, in microseconds.
    slept: u64,
    /// It's waking, till then: nobody has seen it awake yet.
    waking: Option<u64>,
    /// The firmware's values of what has to do with it, if it left it on.
    firmware: Vec<(u32, u32)>,
}

/// How long the GT takes to wake, and to fall asleep once it's told to and
/// let go, in microseconds.
const WAKE_US: u64 = 100;
const DOZE_US: u64 = 50;

/// What must be set before the GT may sleep, as i915 sets it...
const SLEEP_MUST_HAVE: &[(u32, u32)] = &[
    (0xA09C, 54 << 16 | 85),
    (0xA0A0, 150),
    (0xA0A8, 125_000),
    (0xA0AC, 25),
    (0x2054, 10),
    (0x2_2054, 10),
    (0x1C_0054, 10),
    (0x1D_0054, 10),
    (0x1C_8054, 10),
    (0xC3E4, 10),
    (0xA0B0, 0),
    (0xA0B8, 50_000),
    (0xA0C4, 60),
    (0xA0C8, 60),
];
/// ...and which of its parts may lose their power alone: render, media, its
/// sampler, and both halves of video decode engines 0 and 2.
const SLEEP_GATING: u32 = 0x19F;
/// The domains there are, all to be awake as that's set.
const DOMAINS: [Domain; 5] = [Domain::Gt, Domain::Render, Domain::Video(0), Domain::Video(2), Domain::VideoEnhance(0)];

/// What the simulated screen does.
#[derive(Default)]
struct Display {
    /// When the next vertical blank is.
    blank: u64,
    /// The pages of the picture it shows, and of the one it's told to show
    /// next.
    shown: BTreeSet<u64>,
    /// Those of the one before, which it may be reading the last of till the
    /// blank after.
    before: BTreeSet<u64>,
    next: Option<(u32, BTreeSet<u64>)>,
    /// How often it went over to another.
    flips: u32,
}

/// Between two vertical blanks, in microseconds.
const FRAME_US: u64 = 16_667;
/// How long an engine takes to be ready for a reset, in microseconds.
const READY_US: u64 = 20;
/// How many pages before and after a picture the display may look at (i915's
/// `vtd_guard`).
const DISPLAY_READ_AHEAD: u64 = 168;

/// Registers whose top half says which bits of the bottom one a write
/// changes: by their offset from an engine, then in BAR0.
const MASKED_OF_ENGINE: &[u32] = &[RING_PSMI_CTL, RING_MI_MODE, RING_CMD_CCTL, RING_RESET_CTL, RING_MODE, RING_CSB_POINTERS];
const MASKED: &[u32] = &[
    FORCEWAKE_GT,
    FORCEWAKE_RENDER,
    forcewake_video(0),
    forcewake_video(2),
    forcewake_video_enhance(0),
    CS_DEBUG_MODE1,
    CS_DEBUG_MODE2,
    FF_SLICE_CS_CHICKEN1,
    CS_CHICKEN1,
    COMMON_SLICE_CHICKEN1,
    HIZ_CHICKEN,
    COMMON_SLICE_CHICKEN3,
    COMMON_SLICE_CHICKEN4,
    ROW_CHICKEN2,
    ROW_CHICKEN4,
    SAMPLER_MODE,
];

/// Where a power domain is asked to be awake.
fn request_of(domain: Domain) -> u32 {
    match domain {
        Domain::Gt => FORCEWAKE_GT,
        Domain::Render => FORCEWAKE_RENDER,
        Domain::Video(n) => forcewake_video(n),
        Domain::VideoEnhance(n) => forcewake_video_enhance(n),
    }
}

/// The domain whose acknowledgement `register` is.
fn acknowledges(register: u32) -> Option<Domain> {
    match register {
        FORCEWAKE_ACK_GT => Some(Domain::Gt),
        FORCEWAKE_ACK_RENDER => Some(Domain::Render),
        0x0D50 => Some(Domain::Video(0)),
        0x0D58 => Some(Domain::Video(2)),
        0x0D70 => Some(Domain::VideoEnhance(0)),
        _ => None,
    }
}

/// What a write of `value` leaves in a register that said `before`.
fn written(register: u32, before: u32, value: u32) -> u32 {
    let of_engine = matches!(register & !0xFFF, RENDER_BASE | BLITTER_BASE) && MASKED_OF_ENGINE.contains(&(register & 0xFFF));
    if of_engine || MASKED.contains(&register) {
        let mask = value >> 16;
        before & !mask | value & mask
    } else {
        value
    }
}

/// The settings without which the render engine now and then hangs or
/// draws wrong: bits that must be on in its registers...
const RENDER_MUST_HAVE: &[(u32, u32)] = &[
    (0x20EC, 1 << 1),
    (0xE4F4, 1 << 14 | 1 << 8),
    (0x20A0, 1 << 19),
    (0xE18C, 1 << 15),
    (0xE48C, 1 << 9),
    (0x2050, 1 << 7 | 1 << 12),
    (0x20E0, 1 << 14),
    (0x9550, 1 << 9),
    // The cache settings i915 has programs count on: two and three (cached
    // and not), for the last-level cache and the L3.
    (0x4008, 0x37),
    (0x400C, 0x05),
    (0xB024, 0x10_0030),
];
/// ...and in a program's context (those it can't set itself).
const CONTEXT_MUST_HAVE: &[(u32, u32)] = &[(0x5584, 1 << 5), (0x6604, 0xE004_0000)];
const BLITTER_CONTEXT_MUST_HAVE: &[(u32, u32)] = &[(0x2_2204, 0x0606)];

/// What a batch did.
#[derive(Default)]
pub struct Ran {
    /// How many commands ran, and how often each.
    pub commands: u32,
    pub counts: BTreeMap<&'static str, u32>,
    /// The registers it set.
    pub registers: BTreeSet<u32>,
}

impl Ran {
    /// How many commands there were, and which, the most frequent first.
    pub fn text(&self) -> String {
        let mut counts: Vec<(&str, u32)> = self.counts.iter().map(|(&name, &count)| (name, count)).collect();
        counts.sort_by_key(|&(_, count)| core::cmp::Reverse(count));
        let names: Vec<String> = counts.iter().map(|(name, count)| format!("{count} {name}")).collect();
        let mut text = format!("{} commands ({})", self.commands, names.join(", "));
        if !self.registers.is_empty() {
            let registers: Vec<String> = self.registers.iter().map(|register| format!("{register:#x}")).collect();
            text += &format!(", registers set: {}", registers.join(" "));
        }
        text
    }
}

/// Why an engine stopped.
#[derive(Debug)]
pub struct Stuck {
    /// The command's GPU address.
    pub at: u64,
    pub why: String,
}

/// How many commands that is, unless it's told otherwise.
const MOST_COMMANDS: u32 = 4_000_000;
/// How deep batches nest: one inside another (the "second level").
const MOST_NESTED: usize = 2;

/// Whether the GPU reaches a page with cache setting `pat` through the
/// cache it shares with the processor.
fn shares_cache(pat: u32) -> bool {
    ppgtt::PAT[pat as usize] == PAT_WB
}

/// Where commands come from: the ring (which goes round), a batch of the
/// driver's in the GGTT, or a program's batch in its own page tables,
/// which may not do all the others may.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Ring { start: u32, size: u32 },
    Ggtt,
    Program,
}

/// A context being run.
struct Run {
    /// Where its engine's registers start.
    base: u32,
    pml4: u64,
    /// The GGTT address of its own status page.
    status_page: u32,
    ran: Ran,
    /// The page of the program's commands being read, so each isn't looked
    /// up anew: its number, where it is, whether through the shared cache.
    page: Option<(u64, u64, bool)>,
    /// What the engine held from before this has been dropped.
    invalidated: bool,
    /// Something was drawn that may still be in the engine's caches.
    unflushed: bool,
    /// Whether the interrupt was asked for.
    interrupted: bool,
}

/// Where a command leads.
enum Next {
    On,
    End,
    Batch { address: u64, returns: bool },
}

/// The magic number of what the simulated engine saves in an image, in the
/// place of a real one's own 3D state.
const SAVED: u32 = 0x5AFE_D000;

impl Sim<CachedRam> {
    pub fn new() -> Sim<CachedRam> {
        Sim::with(CachedRam::new())
    }
}

impl Default for Sim<CachedRam> {
    fn default() -> Self {
        Sim::new()
    }
}

impl<R: Ram> Sim<R> {
    /// A chip as the Victus's is, just after the firmware, with `ram`.
    pub fn with(ram: R) -> Sim<R> {
        let mut sim = Sim {
            ram,
            registers: BTreeMap::new(),
            ggtt: BTreeMap::new(),
            withheld: BTreeSet::new(),
            render: Engine::default(),
            blitter: Engine::default(),
            forcewake_drops: 0,
            forcewake_dead: false,
            absent: false,
            most_commands: MOST_COMMANDS,
            hang: false,
            reset_dead: false,
            never_ready: false,
            never_forgets: false,
            reject_blits: false,
            no_blanks: false,
            lose_interrupts: false,
            sleeps: false,
            sleepless: false,
            sleeps_by_timers_only: false,
            forgetful: false,
            stubborn: 0,
            nap: Nap::default(),
            mailbox_refuses: false,
            mailbox_dead: false,
            answers: 0,
            runs: 0,
            resets: 0,
            display: Display::default(),
            interrupting: false,
            interrupts: 0,
            waiting: false,
            untold: 0,
            asked: 0,
            wrote: BTreeSet::new(),
            last: None,
            errors: Vec::new(),
        };
        // The firmware's state: the display showing the start of stolen
        // memory, which the GGTT's first 64 MiB map.
        for (register, value) in [
            // A 38.4 MHz crystal, the timestamps counting at half that.
            (RPM_CONFIG0, 2 << 3 | 2 << 1),
            (RP_STATE_CAP, 2 << 16 | 6 << 8 | 28),
            (SLICE_ENABLE, 1),
            (DSS_ENABLE, 0x0F),
            (EU_DISABLE, 0),
            (VIDEO_DISABLE, 0b1010),
            (PIPE_A_CONFIG, 1 << 31),
            (PIPE_A_SOURCE, 1919 << 16 | 1079),
            (PLANE_A_CONTROL, PLANE_ENABLE | PLANE_FORMAT_XRGB_8888),
            (PLANE_A_SIZE, 1079 << 16 | 1919),
            (PLANE_A_STRIDE, 7680 / 64),
            (PLANE_A_SURFACE, 0),
            // Its timing, and only one watermark, for a buffer of 1024
            // blocks.
            (TRANSCODER_HORIZONTAL, 2199 << 16 | 1919),
            (TRANSCODER_VERTICAL, 1124 << 16 | 1079),
            (plane_a_watermark(0), 1 << 31 | 1 << 14 | 160),
            (PLANE_A_BUFFER, 1023 << 16),
            // Some of what the workarounds change.
            (MISCCPCTL, 0b11),
            (GARBCNTL, 0x4_0080),
            (WM_CHICKEN2, 0x8000),
            // Where the GT's registers are kept while it sleeps, and some of
            // what was set for that.
            (RC6_LOCATION, 1),
            (RC6_CONTEXT_BASE, STOLEN as u32 + 0x10_0000),
            (RC_IDLE_HYSTERESIS, 0x19),
            (RENDER_BASE + RING_MAX_IDLE, 0x80),
            (BLITTER_BASE + RING_MAX_IDLE, 0x80),
            // Interrupts the firmware may have left on, and kept out.
            (0xC_400C, 0x200),
            (PIPE_A_MASK, u32::MAX),
            (RENDER_INTERRUPT_MASK, u32::MAX),
            (BLITTER_INTERRUPT_MASK, u32::MAX),
        ] {
            sim.registers.insert(register, value);
        }
        for n in 0..(64 << 20) / ggtt::PAGE as u32 {
            sim.ggtt.insert(n, ggtt::entry(STOLEN + n as u64 * ggtt::PAGE));
        }
        sim
    }

    pub fn pci(&self) -> Pci {
        Pci { device: 0x46A3, revision: 0x0C, command: 0x7, bar0: 0x61_0200_0000, bar2: BAR2, gmch_control: 2 << 8 | 3 << 6, bdsm: STOLEN }
    }

    /// The screen, as the bootloader tells of it.
    pub fn screen(&self) -> Screen {
        let size = self.raw(PLANE_A_SIZE);
        Screen { address: BAR2, width: (size & 0xFFFF) + 1, height: (size >> 16) + 1, pitch: self.raw(PLANE_A_STRIDE) * 64 }
    }

    /// Has the firmware set a screen `width` (a multiple of 16) by `height`
    /// pixels.
    pub fn set_screen(&mut self, width: u32, height: u32) {
        for (register, value) in [(PIPE_A_SOURCE, (width - 1) << 16 | (height - 1)), (PLANE_A_SIZE, (height - 1) << 16 | (width - 1)), (PLANE_A_STRIDE, width * 4 / 64)] {
            self.registers.insert(register, value);
        }
    }

    /// Turns `bits` of a register over, as if the firmware had.
    pub fn change(&mut self, register: u32, bits: u32) {
        let value = self.raw(register);
        self.registers.insert(register, value ^ bits);
    }

    /// Leaves an interrupt of the render engine's that nobody was told of, as
    /// the firmware might.
    pub fn leave_interrupt(&mut self) {
        self.registers.insert(ENGINES_INTERRUPTING, 1 << RENDER_INTERRUPT_BIT);
        self.untold = 1 << RENDER_INTERRUPT_BIT;
    }

    /// What's on the screen.
    pub fn picture(&mut self) -> Vec<u32> {
        let (surface, screen) = (self.raw(PLANE_A_SURFACE_LIVE) as u64, self.screen());
        (0..(screen.pitch / 4 * screen.height) as u64)
            .map(|n| match self.translate_ggtt(surface + n * 4) {
                Some(address) => self.ram.gpu_read(address, false),
                None => 0xBAD,
            })
            .collect()
    }

    /// Where in memory what's on the screen begins, if it isn't the
    /// firmware's picture.
    pub fn shown(&self) -> Option<u64> {
        if self.display.flips == 0 { None } else { self.translate_ggtt(self.raw(PLANE_A_SURFACE_LIVE) as u64) }
    }

    /// How often the screen went over to another picture.
    pub fn flips(&self) -> u32 {
        self.display.flips
    }

    // Sleep.

    /// Has the firmware leave RC6 on, with settings of its own.
    pub fn leave_sleeping(&mut self) {
        let mut values: Vec<(u32, u32)> = SLEEP_MUST_HAVE.iter().map(|&(register, value)| (register, value / 2 + 1)).collect();
        values.extend([(POWER_GATING, 0b11), (RC_STATE, 0), (RC_CONTROL, 1 << 31 | 1 << 27 | 1 << 18)]);
        self.registers.extend(values.iter().copied());
        self.nap.firmware = values;
        self.nap();
    }

    /// How long after nothing keeps it awake the GT sleeps, if it does, by
    /// what its registers say.
    fn dozes_off_after(&self) -> Option<u64> {
        let control = self.raw(RC_CONTROL);
        if control & 1 << 18 == 0 || self.sleepless || self.render.stuck || self.blitter.stuck || DOMAINS.iter().any(|&domain| self.requested(domain)) {
            None
        } else if control & 1 << 31 != 0 {
            Some(self.raw(RC6_THRESHOLD) as u64 * 128 / 100)
        } else {
            (self.raw(RC_STATE) >> 16 & 7 == 4 && !self.sleeps_by_timers_only).then_some(DOZE_US)
        }
    }

    /// Has it fall asleep or wake, after a register that says which was
    /// written.
    fn nap(&mut self) {
        let now = self.ram.micros();
        match (self.nap.from, self.dozes_off_after()) {
            (None, Some(after)) => self.nap.from = Some(now + after),
            (Some(from), None) => {
                self.nap.from = None;
                if now > from {
                    self.nap.slept += now - from;
                    self.nap.waking = Some(now + WAKE_US);
                    if self.forgetful {
                        let forcewake = DOMAINS.map(request_of);
                        self.registers.retain(|&register, _| forcewake.contains(&register) || forcewake::domain_of(register).is_none());
                    }
                }
            }
            _ => {}
        }
    }

    /// How long the GT has slept, and whether it does now.
    fn slept(&mut self) -> (u64, bool) {
        let now = self.ram.micros();
        let since = self.nap.from.map_or(0, |from| now.saturating_sub(from));
        (self.nap.slept + since, since > 0)
    }

    /// Looks a write over that has to do with sleep: nothing a real chip
    /// would tell of.
    fn check_sleep(&mut self, register: u32, value: u32) {
        let firmware = |register: u32, value: u32| self.nap.firmware.iter().any(|&its| its == (register, value));
        let before = self.raw(register);
        let on = self.raw(RC_CONTROL) & 1 << 18 != 0;
        let mut wrong = Vec::new();
        match register {
            RC_CONTROL if value != 0 && !firmware(register, value) => {
                if !matches!(value, 0x4_0000 | 0x8804_0000) {
                    wrong.push(format!("RC_CONTROL set to {value:#x}, which i915 never does here"));
                }
                if !on {
                    for &(register, value) in SLEEP_MUST_HAVE.iter().chain(&[(POWER_GATING, SLEEP_GATING)]) {
                        if self.raw(register) != value && register != self.stubborn {
                            wrong.push(format!("RC6 turned on with register {register:#x} at {:#x}, not {value:#x}", self.raw(register)));
                        }
                    }
                }
            }
            RC_STATE if value != 0 && !firmware(register, value) => {
                if value != 4 << 16 || self.raw(RC_CONTROL) != 1 << 18 {
                    wrong.push(format!("RC_STATE set to {value:#x} with RC_CONTROL {:#x}", self.raw(RC_CONTROL)));
                }
            }
            POWER_GATING if value != 0 && !firmware(register, value) => {
                if self.raw(MEDIA_IDLE_HYSTERESIS) != 60 || self.raw(RENDER_IDLE_HYSTERESIS) != 60 {
                    wrong.push(String::from("parts let lose their power before how long they must be idle is set"));
                }
            }
            RC_CONTROL | RC_STATE | POWER_GATING => {}
            _ if on && before != value => wrong.push(format!("register {register:#x} changed while RC6 is on")),
            _ if self.raw(POWER_GATING) != 0 && before != value => wrong.push(format!("register {register:#x} changed while parts may lose their power")),
            _ => {}
        }
        // (Between jobs, the engines' two domains are enough.)
        let between = matches!(register, RC_CONTROL | RC_STATE) && on;
        if !between && !DOMAINS.iter().all(|&domain| self.awake(domain)) {
            wrong.push(format!("register {register:#x} set, of the GT's sleep, while some of it may be asleep"));
        }
        wrong.into_iter().for_each(|wrong| self.wrong(wrong));
    }

    // Time, and interrupts.

    /// Lets happen what has by now: vertical blanks.
    fn pass(&mut self) -> u64 {
        let now = self.ram.micros();
        if self.display.blank == 0 {
            self.display.blank = now + FRAME_US;
        }
        if now < self.display.blank || self.no_blanks {
            return now;
        }
        let blanks = (now - self.display.blank) / FRAME_US + 1;
        self.display.blank += blanks * FRAME_US;
        let frames = self.raw(PIPE_A_FRAMES).wrapping_add(blanks as u32);
        self.registers.insert(PIPE_A_FRAMES, frames);
        let flips = self.display.next.is_some();
        if let Some((surface, pages)) = self.display.next.take() {
            self.registers.insert(PLANE_A_SURFACE_LIVE, surface);
            self.display.before = core::mem::replace(&mut self.display.shown, pages);
            self.display.flips += 1;
            self.happened(PIPE_FLIP_DONE);
        }
        if blanks > flips as u64 {
            self.display.before.clear();
        }
        self.tell();
        now
    }

    fn happened(&mut self, what: u32) {
        let (happened, mask) = (self.raw(PIPE_A_HAPPENED), self.raw(PIPE_A_MASK));
        self.registers.insert(PIPE_A_HAPPENED, happened | what & !mask);
    }

    /// What there is that interrupts, as INTERRUPTS says.
    fn interrupting(&self) -> u32 {
        let display = self.raw(DISPLAY_INTERRUPTS) & DISPLAY_INTERRUPTS_ON != 0 && self.raw(PIPE_A_HAPPENED) & self.raw(PIPE_A_INTERRUPTS) != 0;
        let others = OTHER_INTERRUPTS.iter().any(|&register| self.raw(register) != 0);
        (self.raw(ENGINES_INTERRUPTING) != 0) as u32 | if display { INTERRUPTS_OF_DISPLAY } else { 0 } | if others { 1 << 30 } else { 0 }
    }

    /// Sends an interrupt if there's just begun to be something to send
    /// one for.
    fn tell(&mut self) {
        let waiting = self.raw(INTERRUPTS) & INTERRUPTS_ON != 0 && self.interrupting() != 0;
        if waiting && !self.waiting && !self.lose_interrupts {
            self.interrupting = true;
            self.interrupts += 1;
            self.ram.interrupt();
        }
        self.waiting = waiting;
    }

    /// An engine came to an MI_USER_INTERRUPT.
    fn user_interrupt(&mut self, base: u32) {
        let (bit, mask) = if base == RENDER_BASE { (RENDER_INTERRUPT_BIT, RENDER_INTERRUPT_MASK) } else { (BLITTER_INTERRUPT_BIT, BLITTER_INTERRUPT_MASK) };
        if self.raw(ENGINE_INTERRUPTS) & USER_INTERRUPT != 0 && self.raw(mask) & USER_INTERRUPT << 16 == 0 {
            let engines = self.raw(ENGINES_INTERRUPTING);
            self.registers.insert(ENGINES_INTERRUPTING, engines | 1 << bit);
            self.untold |= 1 << bit;
            self.tell();
        }
    }

    /// The pages of the picture at GGTT address `surface`, told to the
    /// display.
    fn picture_pages(&mut self, surface: u32) -> BTreeSet<u64> {
        let bytes = self.raw(PLANE_A_STRIDE) as u64 * 64 * ((self.raw(PLANE_A_SIZE) >> 16) + 1) as u64;
        if surface % 0x4000 != 0 {
            self.wrong(format!("the display is to show {surface:#x}, not a multiple of 16 KiB"));
        }
        let mut pages = BTreeSet::new();
        for at in (surface as u64..surface as u64 + bytes).step_by(ggtt::PAGE as usize) {
            let Some(page) = self.translate_ggtt(at) else {
                self.wrong(format!("the display is to show {at:#x}, where nothing is"));
                break;
            };
            if self.ram.unflushed(page) {
                self.wrong(format!("the display is to show {at:#x}, which the processor hasn't flushed"));
            }
            pages.insert(page);
        }
        // (The firmware's, at 0, is the firmware's to have looked after.)
        let (first, last) = (surface as u64 / ggtt::PAGE, (surface as u64 + bytes).div_ceil(ggtt::PAGE));
        if surface != 0
            && let Some(page) = (first.saturating_sub(DISPLAY_READ_AHEAD)..first).chain(last..last + DISPLAY_READ_AHEAD).find(|page| self.translate_ggtt(page * ggtt::PAGE).is_none())
        {
            self.wrong(format!("the display may read ahead to {:#x}, where nothing is", page * ggtt::PAGE));
        }
        pages
    }

    fn on_screen(&self, page: u64) -> bool {
        let page = page & !0xFFF;
        self.display.shown.contains(&page) || self.display.next.as_ref().is_some_and(|(_, pages)| pages.contains(&page))
    }

    /// Whether `domain` was asked to be awake.
    fn requested(&self, domain: Domain) -> bool {
        DOMAINS.contains(&domain) && self.raw(request_of(domain)) & (FORCEWAKE_KERNEL | FORCEWAKE_KERNEL_FALLBACK) != 0
    }

    /// Whether it is. (From sleep, that's once it has said so.)
    fn awake(&self, domain: Domain) -> bool {
        self.requested(domain) && self.nap.waking.is_none()
    }

    fn reachable(&self, register: u32) -> bool {
        // The forcewake registers themselves always answer.
        DOMAINS.iter().any(|&domain| request_of(domain) == register) || forcewake::domain_of(register).is_none_or(|domain| self.awake(domain))
    }

    fn raw(&self, register: u32) -> u32 {
        self.registers.get(&register).copied().unwrap_or(0)
    }

    fn wrong(&mut self, what: String) {
        if self.errors.len() < 100 {
            self.errors.push(what);
        }
    }

    fn engine(&mut self, base: u32) -> &mut Engine {
        if base == RENDER_BASE { &mut self.render } else { &mut self.blitter }
    }

    // The GPU's side of memory.

    fn translate_ggtt(&self, address: u64) -> Option<u64> {
        let entry = self.ggtt.get(&((address / ggtt::PAGE) as u32)).copied().unwrap_or(0);
        (entry & ggtt::PRESENT != 0).then(|| (entry & !0xFFF) + address % ggtt::PAGE)
    }

    /// The same for the engine at `base`, which may hold on to it.
    fn through_ggtt(&mut self, base: u32, address: u64) -> Option<u64> {
        let physical = self.translate_ggtt(address)?;
        self.engine(base).reached.insert(physical & !0xFFF);
        Some(physical)
    }

    /// Where `address` goes in the page tables at `pml4`, as the GPU walks
    /// them, and the page's cache setting (its PAT index); noting the
    /// tables walked in `tables`.
    fn go_through(&mut self, pml4: u64, address: u64, tables: &mut BTreeSet<u64>) -> Option<(u64, u32)> {
        let mut table = pml4;
        let mut pat = 0;
        for (level, index) in ppgtt::indices(address).into_iter().enumerate() {
            tables.insert(table);
            let at = table + index as u64 * 8;
            let entry = self.ram.gpu_read(at, false) as u64 | (self.ram.gpu_read(at + 4, false) as u64) << 32;
            if entry & ppgtt::PRESENT == 0 || entry & ppgtt::WRITABLE == 0 {
                return None;
            }
            if level == 3 {
                pat = ppgtt::pat_of(entry);
            }
            table = ppgtt::address_of(entry);
        }
        Some((table + address % ggtt::PAGE, pat))
    }

    /// Where `address` goes in the page tables at `pml4`, if something is
    /// bound there (not the scratch page that stands for nothing).
    pub fn walk(&mut self, pml4: u64, address: u64) -> Option<(u64, u32)> {
        self.find(pml4, address, &mut BTreeSet::new())
    }

    fn find(&mut self, pml4: u64, address: u64, tables: &mut BTreeSet<u64>) -> Option<(u64, u32)> {
        let (found, pat) = self.go_through(pml4, address, tables)?;
        let nothing = self.go_through(pml4, vm::NEVER_BOUND, tables).map(|(page, _)| page);
        (nothing != Some(found & !0xFFF)).then_some((found, pat))
    }

    /// The same for the engine at `base`, which holds on to what it found
    /// till it's told to drop it.
    fn look_up(&mut self, base: u32, pml4: u64, address: u64) -> Option<(u64, bool)> {
        let (page, offset) = (address & !0xFFF, address & 0xFFF);
        let mut tables = BTreeSet::new();
        let now = self.find(pml4, page, &mut tables);
        let held = self.engine(base).held.get(&(pml4, page)).copied();
        let (found, pat) = match held {
            Some(held) => {
                if now != Some(held) {
                    self.wrong(format!("an engine used an old translation of {page:#x}: to {:#x}, where the page tables now have {now:x?}", held.0));
                }
                held
            }
            None => now?,
        };
        let engine = self.engine(base);
        engine.held.insert((pml4, page), (found, pat));
        engine.reached.append(&mut tables);
        engine.reached.insert(found);
        Some((found + offset, shares_cache(pat)))
    }

    fn drop_held(&mut self, base: u32) {
        self.engine(base).held.clear();
    }

    /// The command streamer's timestamp: 19.2 MHz.
    fn timestamp(&mut self) -> u64 {
        self.ram.micros() * 192 / 10
    }

    // Commands.

    /// The `n`th dword of the command at `at`.
    fn fetch(&mut self, run: &mut Run, place: Place, at: u64, n: u32) -> Result<u32, String> {
        let from = at + n as u64 * 4;
        match place {
            Place::Ring { start, size } => {
                let address = self.through_ggtt(run.base, start as u64 + from % size as u64).ok_or("the ring isn't in the GGTT")?;
                Ok(self.ram.gpu_read(address, false))
            }
            Place::Ggtt => {
                let address = self.through_ggtt(run.base, from).ok_or("a batch isn't in the GGTT")?;
                Ok(self.ram.gpu_read(address, false))
            }
            Place::Program => {
                let (base, shared) = match run.page {
                    Some((of, base, shared)) if of == from / ggtt::PAGE => (base, shared),
                    _ => {
                        let (base, shared) = self.look_up(run.base, run.pml4, from & !0xFFF).ok_or_else(|| format!("nothing is bound at {from:#x}, where the batch goes on"))?;
                        run.page = Some((from / ggtt::PAGE, base, shared));
                        (base, shared)
                    }
                };
                Ok(self.ram.gpu_read(base + from % ggtt::PAGE, shared))
            }
        }
    }

    /// Where a command named `name` reaches memory at `address`, in the
    /// GGTT or the context's page tables.
    fn reach(&mut self, run: &Run, place: Place, name: &str, address: u64, in_ggtt: bool) -> Result<(u64, bool), String> {
        if in_ggtt {
            if place == Place::Program {
                return Err(format!("{name} uses the GGTT, which a program's batch may not"));
            }
            return self.through_ggtt(run.base, address & !3).map(|address| (address, false)).ok_or_else(|| format!("{name} reaches {address:#x} in the GGTT, where nothing is"));
        }
        if let Some((physical, shared)) = self.look_up(run.base, run.pml4, address & !3) {
            return Ok((physical, shared));
        }
        // (As the chip says which address it was.)
        self.registers.insert(FAULT_ADDRESS_LOW, (address >> 12) as u32);
        self.registers.insert(FAULT_ADDRESS_HIGH, (address >> 44) as u32 & 0xF);
        self.registers.insert(RING_FAULT, RING_FAULT_VALID);
        Err(format!("{name} reaches {address:#x}, where nothing is bound"))
    }

    fn load(&mut self, run: &Run, place: Place, name: &str, address: u64, in_ggtt: bool) -> Result<u32, String> {
        let (physical, shared) = self.reach(run, place, name, address, in_ggtt)?;
        Ok(self.ram.gpu_read(physical, shared))
    }

    fn store(&mut self, run: &Run, place: Place, name: &str, address: u64, in_ggtt: bool, value: u32) -> Result<(), String> {
        let (physical, shared) = self.reach(run, place, name, address, in_ggtt)?;
        self.ram.gpu_write(physical, value, shared);
        Ok(())
    }

    fn register(&mut self, base: u32, register: u32) -> u32 {
        match register {
            _ if register == base + RING_TIMESTAMP => self.timestamp() as u32,
            _ if register == base + RING_TIMESTAMP_UDW => (self.timestamp() >> 32) as u32,
            _ => match self.engine(base).state.get(&register) {
                Some(&value) => value,
                None => self.raw(register),
            },
        }
    }

    fn set_register(&mut self, base: u32, register: u32, value: u32) {
        match register {
            // (Done at once.)
            RENDER_AUX_INVALIDATE | BLITTER_AUX_INVALIDATE => {}
            _ => {
                let before = self.register(base, register);
                self.engine(base).state.insert(register, written(register, before, value));
            }
        }
    }

    /// Runs the command at `at`; how many dwords it has, and what's next.
    fn command(&mut self, run: &mut Run, place: Place, at: u64) -> Result<(u32, Next), String> {
        let head = self.fetch(run, place, at, 0)?;
        let Command { name, length } = commands::decode(head).ok_or_else(|| format!("{head:#010x} isn't a command"))?;
        let render = run.base == RENDER_BASE;
        // Which engines know it, by the command's client.
        match head >> 29 {
            2 if render => return Err(format!("the render engine has no 2D commands ({head:#010x})")),
            3 if !render => return Err(format!("the blitter has no {name}")),
            3 if place != Place::Program && name != "PIPE_CONTROL" => return Err(format!("{name} isn't in a batch")),
            _ => {}
        }
        if place == Place::Program {
            run.ran.commands += 1;
            *run.ran.counts.entry(name).or_insert(0) += 1;
            if run.ran.commands > self.most_commands {
                return Err(format!("the batch hasn't ended after {} commands", self.most_commands));
            }
        }
        // The dwords a store or a jump is made of.
        let mut dwords = [head, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for n in 1..length.min(dwords.len() as u32) {
            dwords[n as usize] = self.fetch(run, place, at, n)?;
        }
        let address_at = |n: usize| (dwords[n] as u64 | (dwords[n + 1] as u64) << 32) & 0xFFFF_FFFF_FFFF;
        const USE_GGTT: u32 = 1 << 22;
        let in_ggtt = head & USE_GGTT != 0;
        // A register named by its offset from the engine's.
        let base = run.base;
        let engines = |register: u32, relative: bool| if relative { base + (register & 0xFFC) } else { register & 0x7F_FFFC };
        match name {
            "MI_BATCH_BUFFER_END" => return Ok((length, Next::End)),
            "MI_BATCH_BUFFER_START" => {
                if head & 1 << 8 == 0 {
                    return Err(format!("{name} runs a batch in the GGTT, with the driver's rights"));
                }
                return Ok((length, Next::Batch { address: address_at(1) & !3, returns: in_ggtt || place != Place::Program }));
            }
            "MI_STORE_DATA_IMM" => {
                for n in 3..length {
                    let value = self.fetch(run, place, at, n)?;
                    self.store(run, place, name, address_at(1) + (n as u64 - 3) * 4, in_ggtt, value)?;
                }
            }
            "MI_FLUSH_DW" => {
                run.unflushed = false;
                if head & 1 << 18 != 0 {
                    self.drop_held(base);
                    run.invalidated = true;
                }
                let value = match head >> 14 & 3 {
                    0 => None,
                    1 => Some(dwords[3] as u64),
                    _ => Some(self.timestamp()),
                };
                if let Some(value) = value {
                    let to = self.after_flush(run, place, name, address_at(1) & !7, dwords[1] & 1 << 2 != 0, head & commands::STORE_IN_STATUS_PAGE != 0)?;
                    if dwords[1] & 1 << 5 != 0 {
                        self.wrong(format!("{name}'s store address has bit 5 set"));
                    }
                    self.store(run, place, name, to.0, to.1, value as u32)?;
                }
            }
            "PIPE_CONTROL" => {
                use commands::*;
                let flags = dwords[1];
                if flags & FLUSH_ALL == FLUSH_ALL && head & FLUSH_HDC_PIPELINE != 0 {
                    run.unflushed = false;
                }
                if flags & INVALIDATE_TLB != 0 {
                    if flags & STALL == 0 && place != Place::Program {
                        self.wrong(String::from("PIPE_CONTROL drops translations without waiting for what uses them"));
                    }
                    self.drop_held(base);
                    run.page = None;
                }
                if flags & INVALIDATE_ALL == INVALIDATE_ALL {
                    run.invalidated = true;
                }
                let value = match flags >> 14 & 3 {
                    0 => None,
                    1 => Some(dwords[4] as u64 | (dwords[5] as u64) << 32),
                    // (The depth count: nothing was drawn.)
                    2 => Some(0),
                    _ => Some(self.timestamp()),
                };
                if let Some(value) = value {
                    let (to, in_ggtt) = self.after_flush(run, place, name, address_at(2) & !7, flags & STORE_IN_GGTT != 0, flags & STORE_IN_STATUS_PAGE != 0)?;
                    self.store(run, place, name, to, in_ggtt, value as u32)?;
                    self.store(run, place, name, to + 4, in_ggtt, (value >> 32) as u32)?;
                }
            }
            "MI_LOAD_REGISTER_IMM" => {
                for pair in 0..(length - 1) / 2 {
                    let (register, value) = (self.fetch(run, place, at, 1 + pair * 2)?, self.fetch(run, place, at, 2 + pair * 2)?);
                    let register = engines(register, head & 1 << 19 != 0);
                    if place == Place::Program {
                        run.ran.registers.insert(register);
                    } else {
                        self.wrote.insert(register);
                    }
                    self.set_register(base, register, value);
                }
            }
            "MI_LOAD_REGISTER_REG" => {
                let value = self.register(base, engines(dwords[1], head & 1 << 18 != 0));
                self.set_register(base, engines(dwords[2], head & 1 << 19 != 0), value);
            }
            "MI_LOAD_REGISTER_MEM" => {
                let value = self.load(run, place, name, address_at(2), in_ggtt)?;
                self.set_register(base, engines(dwords[1], head & 1 << 19 != 0), value);
            }
            "MI_STORE_REGISTER_MEM" => {
                let value = self.register(base, engines(dwords[1], head & 1 << 19 != 0));
                self.store(run, place, name, address_at(2), in_ggtt, value)?;
            }
            "MI_COPY_MEM_MEM" => {
                let value = self.load(run, place, name, address_at(3), in_ggtt)?;
                self.store(run, place, name, address_at(1), in_ggtt, value)?;
            }
            "MI_ATOMIC" if in_ggtt => return Err(format!("{name} uses the GGTT, which a program's batch may not")),
            "MI_SEMAPHORE_WAIT" => {
                let (from, wanted) = (address_at(2), dwords[1]);
                let seen = if head & 1 << 16 != 0 { self.register(base, from as u32 & 0x7F_FFFC) } else { self.load(run, place, name, from, in_ggtt)? };
                let holds = match head >> 12 & 7 {
                    0 => seen > wanted,
                    1 => seen >= wanted,
                    2 => seen < wanted,
                    3 => seen <= wanted,
                    4 => seen == wanted,
                    _ => seen != wanted,
                };
                if !holds {
                    return Err(format!("waiting on {from:#x} for good: it's {seen:#x}, not what {wanted:#x} asks"));
                }
            }
            "MI_USER_INTERRUPT" => run.interrupted = true,
            "2D" => self.blit(run, dwords)?,
            _ => {}
        }
        Ok((length, Next::On))
    }

    /// Where a flush's store goes, in the GGTT or not; and if it's one of
    /// the driver's that tells it the work is done, that it's true.
    fn after_flush(&mut self, run: &Run, place: Place, name: &str, address: u64, in_ggtt: bool, in_status_page: bool) -> Result<(u64, bool), String> {
        if in_status_page {
            if place == Place::Program {
                return Err(format!("{name} stores in the context's status page, which a program's batch may not"));
            }
            return Ok((run.status_page as u64 + address, true));
        }
        if in_ggtt && run.unflushed && place != Place::Program {
            self.wrong(format!("{name} says the work is done, with what it drew still in the caches"));
        }
        Ok((address, in_ggtt))
    }

    /// Counts a blit of `width` by `height` pixels: every 64 count as a
    /// command, so there's an end to it.
    fn count_pixels(&mut self, run: &mut Run, width: u32, height: u32) -> Result<(), String> {
        run.ran.commands = run.ran.commands.saturating_add((width as u64 * height as u64 / 64) as u32);
        if run.ran.commands > self.most_commands {
            return Err(String::from("blits bigger than any picture"));
        }
        Ok(())
    }

    /// `count` pixels at `address`, up to the end of the page they're on:
    /// where they are, and how many.
    fn pixels(&mut self, run: &mut Run, what: &str, address: u64, count: u32) -> Result<(u64, bool, u32), String> {
        let count = count.min(((ggtt::PAGE - address % ggtt::PAGE) / 4) as u32);
        let (physical, shared) = self.reach(run, Place::Ggtt, what, address & 0xFFFF_FFFF_FFFF, false)?;
        Ok((physical, shared, count))
    }

    /// Notes drawing in what the screen shows.
    fn drawn(&mut self, physical: u64) {
        if self.on_screen(physical) {
            self.wrong(format!("the blitter drew at {physical:#x}, in the picture on the screen"));
        }
    }

    /// A fill or a copy of the blitter's.
    fn blit(&mut self, run: &mut Run, dwords: [u32; 10]) -> Result<(), String> {
        if dwords[0] >> 22 & 0x7F == 0x42 {
            return self.copy(run, dwords);
        }
        if dwords[0] >> 22 & 0x7F != 0x50 {
            return Err(format!("command {:#010x}", dwords[0]));
        }
        if self.reject_blits {
            return Err(String::from("no fills today"));
        }
        let [_, setup, top_left, bottom_right, .., color, _, _, _] = dwords;
        if setup >> 24 & 3 != 3 || setup >> 16 & 0xFF != 0xF0 {
            return Err(format!("a fill that isn't a plain one of 32-bit pixels ({setup:#010x})"));
        }
        let pitch = (setup & 0xFFFF) as u64;
        let address = (dwords[4] as u64 | (dwords[5] as u64) << 32) & 0xFFFF_FFFF_FFFF;
        run.unflushed = true;
        self.count_pixels(run, (bottom_right & 0xFFFF).saturating_sub(top_left & 0xFFFF), (bottom_right >> 16).saturating_sub(top_left >> 16))?;
        for y in (top_left >> 16)..(bottom_right >> 16) {
            let (mut x, end) = (top_left & 0xFFFF, bottom_right & 0xFFFF);
            while x < end {
                let (to, shared, count) = self.pixels(run, "a fill", address + y as u64 * pitch + x as u64 * 4, end - x)?;
                self.drawn(to);
                (0..count as u64).for_each(|n| self.ram.gpu_write(to + n * 4, color, shared));
                x += count;
            }
        }
        Ok(())
    }

    fn copy(&mut self, run: &mut Run, dwords: [u32; 10]) -> Result<(), String> {
        let [head, setup, top_left, bottom_right, _, _, from_top_left, from_pitch, _, _] = dwords;
        if head & 0xFF != 8 || head & (3 << 20 | 3 << 13) != 0 || setup >> 24 & 7 != 3 {
            return Err(format!("a copy that isn't a plain one of rows of 32-bit pixels ({head:#010x}, {setup:#010x})"));
        }
        let address = |n: usize| (dwords[n] as u64 | (dwords[n + 1] as u64) << 32) & 0xFFFF_FFFF_FFFF;
        let place = |address: u64, pitch: u32, corner: u32| address + (corner >> 16) as u64 * (pitch & 0xFFFF) as u64 + (corner & 0xFFFF) as u64 * 4;
        let (to, from) = (place(address(4), setup, top_left), place(address(8), from_pitch, from_top_left));
        if (to | from | setup as u64 & 0xFFFF | from_pitch as u64 & 0xFFFF) % 16 != 0 {
            return Err(format!("a copy whose rows don't start at multiples of 16 bytes ({from:#x} to {to:#x})"));
        }
        run.unflushed = true;
        let (width, height) = ((bottom_right & 0xFFFF).saturating_sub(top_left & 0xFFFF), (bottom_right >> 16).saturating_sub(top_left >> 16));
        self.count_pixels(run, width, height)?;
        for y in 0..height as u64 {
            let mut x = 0;
            while x < width {
                let (source, source_shared, count) = self.pixels(run, "a copy", from + y * (from_pitch & 0xFFFF) as u64 + x as u64 * 4, width - x)?;
                let (target, target_shared, count) = self.pixels(run, "a copy", to + y * (setup & 0xFFFF) as u64 + x as u64 * 4, count)?;
                self.drawn(target);
                for n in 0..count as u64 {
                    let pixel = self.ram.gpu_read(source + n * 4, source_shared);
                    self.ram.gpu_write(target + n * 4, pixel, target_shared);
                }
                x += count;
            }
        }
        Ok(())
    }

    /// Goes over a program's batch at `address`, to its end.
    fn run_batch(&mut self, run: &mut Run, address: u64) -> Result<(), Stuck> {
        let mut at = address;
        let mut returns: Vec<u64> = Vec::new();
        loop {
            let stuck = |why: String| Stuck { at, why };
            let (length, next) = self.command(run, Place::Program, at).map_err(stuck)?;
            let after = at + length as u64 * 4;
            at = match next {
                Next::On => after,
                Next::Batch { address, returns: back } => {
                    if back {
                        if returns.len() >= MOST_NESTED {
                            return Err(stuck(format!("batches nested more than {MOST_NESTED} deep")));
                        }
                        returns.push(after);
                    }
                    address
                }
                Next::End => match returns.pop() {
                    Some(back) => back,
                    None => return Ok(()),
                },
            };
        }
    }

    // Execlists.

    fn of(&self, base: u32, offset: u32) -> u32 {
        self.raw(base + offset)
    }

    fn set(&mut self, base: u32, offset: u32, value: u32) {
        self.registers.insert(base + offset, value);
    }

    fn context_status(&mut self, base: u32, low: u32, high: u32) {
        let engine = self.engine(base);
        engine.csb_write = (engine.csb_write + 1) % CSB_ENTRIES;
        let written = engine.csb_write;
        let slot = if written < 6 { RING_CSB_0 + written * 8 } else { RING_CSB_6 + (written - 6) * 8 };
        self.set(base, slot, low);
        self.set(base, slot + 4, high);
        let Some(page) = self.through_ggtt(base, self.of(base, RING_HWS_PGA) as u64) else {
            return self.wrong(String::from("the status page isn't in the GGTT"));
        };
        self.ram.gpu_write(page + (STATUS_PAGE_CSB + 2 * written) as u64 * 4, low, false);
        self.ram.gpu_write(page + (STATUS_PAGE_CSB + 2 * written + 1) as u64 * 4, high, false);
        self.ram.gpu_write(page + STATUS_PAGE_CSB_WRITE as u64 * 4, written, false);
    }

    /// Runs what the execlist submit queue of the engine at `base` holds.
    fn submit(&mut self, base: u32) {
        if self.engine(base).stuck {
            return self.wrong(String::from("a context submitted to an engine that's stuck"));
        }
        if self.raw(RC_CONTROL) & (1 << 31 | 1 << 18) == 1 << 18 {
            self.wrong(String::from("a context submitted while the GT is told to sleep"));
        }
        if self.hang {
            self.engine(base).stuck = true;
            return;
        }
        if let Err(why) = self.run_context(base) {
            // (A program's own mistake is no error of the driver's.)
            if let Some(why) = why {
                self.wrong(format!("the {}: {why}", if base == RENDER_BASE { "render engine" } else { "blitter" }));
            }
            self.engine(base).stuck = true;
            let esr = self.of(base, RING_ESR);
            self.set(base, RING_ESR, esr | 1);
        }
    }

    /// The registers a context's image has the engine load, checked as they
    /// are gone over.
    fn image_registers(&mut self, base: u32, state: u64) -> Result<BTreeMap<u32, (u32, u64)>, String> {
        let mut loaded = BTreeMap::new();
        let mut at = 0;
        loop {
            let dword = self.ram.gpu_read(state + at * 4, false);
            at += 1;
            match dword >> 23 {
                0 => {}
                0x0A => return Ok(loaded),
                0x22 => {
                    if dword & 1 << 19 == 0 {
                        return Err(String::from("the context's registers aren't relative to the engine"));
                    }
                    for _ in 0..((dword & 0xFF) + 1) / 2 {
                        let register = self.ram.gpu_read(state + at * 4, false);
                        let value = self.ram.gpu_read(state + at * 4 + 4, false);
                        if register & !0xFFF != base {
                            return Err(String::from("the context has another engine's register"));
                        }
                        loaded.insert(register - base, (value, state + at * 4 + 4));
                        at += 2;
                    }
                }
                _ => return Err(format!("the context image has {dword:#x} at dword {}", at - 1)),
            }
            if at >= 1024 {
                return Err(String::from("the context image doesn't end"));
            }
        }
    }

    /// Where the simulated engine saves the registers a context has set, in
    /// the image from `state` on: a second page of it, if it has one.
    fn saved_place(base: u32, state: u64) -> u64 {
        if base == RENDER_BASE { state + ggtt::PAGE } else { state + ggtt::PAGE / 2 }
    }

    fn check_settings(&mut self, base: u32, wanted: &[(u32, u32)], of_context: bool) {
        for &(register, bits) in wanted {
            let now = if of_context { self.register(base, register) } else { self.raw(register) };
            if now & bits != bits {
                self.wrong(format!("register {register:#x} is {now:#x}, without {bits:#x} on, as an engine runs"));
            }
        }
    }

    /// Err(None): stuck on a program's own mistake.
    fn run_context(&mut self, base: u32) -> Result<(), Option<String>> {
        let check = |right: bool, what: &str| if right { Ok(()) } else { Err(Some(String::from(what))) };
        let render = base == RENDER_BASE;
        let descriptor = self.of(base, RING_EXECLIST_SQ) as u64 | (self.of(base, RING_EXECLIST_SQ + 4) as u64) << 32;
        check(self.of(base, RING_EXECLIST_SQ + 8) | self.of(base, RING_EXECLIST_SQ + 12) == 0, "port 1 should be empty")?;
        check(descriptor & 1 == 1, "the descriptor isn't valid")?;
        check((descriptor >> 3) & 3 == 3, "the descriptor doesn't ask for 4-level addressing")?;
        check((descriptor >> 61) & 7 == if render { RENDER_ENGINE_CLASS } else { COPY_ENGINE_CLASS } as u64, "the descriptor is for another engine")?;
        check(self.of(base, RING_MODE) & DISABLE_LEGACY_MODE != 0, "execlists aren't on")?;
        check(self.of(base, RING_MODE) & PREFETCH_DISABLE == 0, "reading ahead is still off")?;
        check(self.of(base, RING_MI_MODE) & STOP_RING == 0, "the ring is stopped")?;
        let id = ((descriptor >> 37) & 0x7FF) as u32;
        check((1..0x7FF).contains(&id), "the context's ID is none a context can have")?;
        if render {
            self.check_settings(base, RENDER_MUST_HAVE, false);
        }

        // Load the context: walk its image as the engine does.
        let status_page = descriptor as u32 & 0xFFFF_F000;
        let nowhere = || Some(String::from("the context isn't in the GGTT"));
        let pages = if render { context::RENDER_SAVED_PAGES } else { context::COPY_SAVED_PAGES } as u64;
        let image = self.through_ggtt(base, status_page as u64).ok_or_else(nowhere)?;
        for page in 0..pages {
            check(self.through_ggtt(base, status_page as u64 + page * ggtt::PAGE) == Some(image + page * ggtt::PAGE), "not all of the context is in the GGTT")?;
        }
        let state = image + ggtt::PAGE;
        let loaded = self.image_registers(base, state).map_err(Some)?;
        let get = |offset: u32| loaded.get(&offset).map_or(0, |&(value, _)| value);
        let control = get(0x244);
        check(control & 0x9_0008 == 0x9_0008, "the context should say whether it's to be loaded, and that no switching happens mid-command")?;
        check(get(RING_CTL) & RING_VALID != 0, "the context's ring isn't valid")?;
        if render {
            check(get(RING_POWER_STATE) == POWER_STATE_ENABLE | 1 << POWER_STATE_SLICES_SHIFT, "the context doesn't have the slice powered")?;
            check(get(RING_MI_MODE) & STOP_RING == 0, "the context's ring is stopped")?;
        }
        let place = Self::saved_place(base, state);
        if control & 1 == 0 {
            // All of it, then: what the engine itself saved, on each page.
            for page in 1..pages - 1 {
                check(self.ram.gpu_read(state + page * ggtt::PAGE + 4092, false) == SAVED + page as u32, "the context's 3D state isn't any the engine saved")?;
            }
            check(self.ram.gpu_read(place, false) == SAVED, "the context's registers aren't any the engine saved")?;
            let count = self.ram.gpu_read(place + 4, false) as u64;
            let state = (0..count).map(|n| (self.ram.gpu_read(place + 8 + n * 8, false), self.ram.gpu_read(place + 12 + n * 8, false))).collect();
            self.engine(base).state = state;
        }
        // (The first pages it uses are its own.)
        let size = (get(RING_CTL) & 0x1F_F000) + 4096;
        let (start, mut head, tail) = (get(RING_START), get(RING_HEAD), get(RING_TAIL));
        check(tail % 8 == 0 && tail < size && head < size, "the tail isn't a multiple of 8 bytes in the ring")?;
        let pml4 = (get(0x274) as u64) << 32 | get(0x270) as u64;
        self.runs += 1;
        self.context_status(base, 1 | id << 15, 0x7FF << 15);
        let mut run = Run { base, pml4, status_page, ran: Ran::default(), page: None, invalidated: false, unflushed: false, interrupted: false };

        // The batches run as it's loaded.
        let indirect = get(0x1C4);
        if indirect != 0 {
            check(get(0x1C8) == 0xD << 6, "the indirect batch isn't where it can be")?;
            let (mut at, end) = ((indirect & !0x3F) as u64, (indirect & !0x3F) as u64 + (indirect & 0x3F) as u64 * 64);
            while at < end {
                let (length, next) = self.command(&mut run, Place::Ggtt, at).map_err(Some)?;
                check(matches!(next, Next::On), "the indirect batch goes elsewhere")?;
                at += length as u64 * 4;
            }
            check(at == end, "the indirect batch ends inside a command")?;
        }
        let per_context = get(0x1C0);
        if per_context != 0 {
            check(per_context & 1 == 1, "the batch for each context isn't valid")?;
            let mut at = (per_context & !0xFFF) as u64;
            loop {
                let (length, next) = self.command(&mut run, Place::Ggtt, at).map_err(Some)?;
                match next {
                    Next::On => at += length as u64 * 4,
                    Next::End => break,
                    Next::Batch { .. } => return Err(Some(String::from("the batch for each context starts another"))),
                }
            }
        }

        // The ring.
        let ring = Place::Ring { start, size };
        while head != tail {
            let (length, next) = self.command(&mut run, ring, head as u64).map_err(Some)?;
            check(length * 4 <= if tail > head { tail - head } else { tail + size - head }, "a command goes past the tail")?;
            head = (head + length * 4) % size;
            match next {
                Next::On => {}
                Next::End => return Err(Some(String::from("the ring ends a batch"))),
                Next::Batch { address, .. } => {
                    if !run.invalidated {
                        self.wrong(String::from("a batch started with old translations and caches still held"));
                    }
                    self.check_settings(base, if render { CONTEXT_MUST_HAVE } else { BLITTER_CONTEXT_MUST_HAVE }, true);
                    run.unflushed = true;
                    run.ran = Ran::default();
                    let result = self.run_batch(&mut run, address);
                    let ran = core::mem::take(&mut run.ran);
                    self.set(base, RING_HEAD, head);
                    if let Err(stuck) = result {
                        self.set(base, RING_ACTHD, stuck.at as u32);
                        self.set(base, RING_ACTHD_UDW, (stuck.at >> 32) as u32);
                        self.last = Some(Err(stuck));
                        return Err(None);
                    }
                    self.last = Some(Ok(ran));
                }
            }
        }
        self.set(base, RING_HEAD, head);
        self.set(base, RING_TAIL, tail);
        // Save the context into its image: where it is in the ring, that
        // all of it can be loaded, and what it has set.
        for (offset, value) in [(RING_HEAD, head), (0x244, 0x9_0008)] {
            if let Some(&(_, at)) = loaded.get(&offset) {
                self.ram.gpu_write(at, value, false);
            }
        }
        for page in 1..pages - 1 {
            self.ram.gpu_write(state + page * ggtt::PAGE + 4092, SAVED + page as u32, false);
        }
        let saved: Vec<(u32, u32)> = self.engine(base).state.iter().map(|(&register, &value)| (register, value)).take(200).collect();
        self.ram.gpu_write(place, SAVED, false);
        self.ram.gpu_write(place + 4, saved.len() as u32, false);
        for (n, (register, value)) in saved.into_iter().enumerate() {
            self.ram.gpu_write(place + 8 + n as u64 * 8, register, false);
            self.ram.gpu_write(place + 12 + n as u64 * 8, value, false);
        }
        self.context_status(base, 0x7FF << 15, id << 15);
        if run.interrupted {
            self.user_interrupt(base);
        }
        Ok(())
    }

    /// Resets the engine at `base`: its registers are as at power-on, and
    /// it holds nothing.
    fn reset(&mut self, base: u32) {
        self.resets += 1;
        if self.of(base, RING_MI_MODE) & STOP_RING == 0 {
            self.wrong(String::from("an engine reset while its ring runs"));
        }
        let now = self.ram.micros();
        if self.never_ready || self.engine(base).ready.is_none_or(|ready| now < ready) {
            self.wrong(String::from("an engine reset before it was ready to be"));
        }
        // (A reset isn't said to drop translations.)
        let reached = core::mem::take(&mut self.engine(base).reached);
        *self.engine(base) = Engine { reached, ..Engine::default() };
        let render = base == RENDER_BASE;
        self.registers.retain(|&register, _| {
            let gone = register & !0xFFF == base || render && matches!(register, 0x5000..=0x7FFF | 0xB000..=0xB1FF | 0xE000..=0xEFFF);
            !gone
        });
        if render {
            // (On after a reset, and the driver's to turn off.)
            self.registers.insert(GARBCNTL, BUS_HASH_CONTROL_EXCLUSION);
        }
    }
}

impl<R: Ram> Hardware for Sim<R> {
    fn read(&mut self, offset: u32) -> u32 {
        if self.absent {
            return u32::MAX;
        }
        if let Some(domain) = acknowledges(offset) {
            let request = request_of(domain);
            let ack = self.raw(request) & 0xFFFF;
            if self.nap.waking.is_some_and(|until| self.ram.micros() >= until) {
                self.nap.waking = None;
            }
            return if self.forcewake_dead || self.nap.waking.is_some() {
                0
            } else if self.withheld.contains(&request) {
                ack & !FORCEWAKE_KERNEL
            } else {
                ack
            };
        }
        match offset {
            MAILBOX if self.raw(MAILBOX) & 1 << 31 != 0 && !self.mailbox_dead && self.ram.micros() >= self.answers => {
                let answer = match (self.raw(MAILBOX) & 0xFF, self.raw(MAILBOX_DATA_0)) {
                    _ if self.mailbox_refuses => Err(1),
                    (0x6, 0) => Ok(54 << 24 | 54 << 16 | 54 << 8 | 4),
                    (0x6, 1) => Ok(110 << 24 | 110 << 16 | 103 << 8 | 73),
                    (0x23, 0) => Ok(20),
                    (what, of) => {
                        self.wrong(format!("the power controller asked for {what:#x} of {of:#x}"));
                        Err(1)
                    }
                };
                self.registers.insert(MAILBOX, answer.err().unwrap_or(0));
                self.registers.insert(MAILBOX_DATA_0, answer.unwrap_or(0));
                self.raw(MAILBOX)
            }
            RC6_RESIDENCY => (self.slept().0 * 1000 / 1280) as u32,
            GT_CORE_STATUS => {
                if self.slept().1 { 3 } else { 0 }
            }
            RPSTAT1 => {
                if self.awake(Domain::Gt) {
                    84 << 11
                } else {
                    0
                }
            }
            INTERRUPTS => self.raw(INTERRUPTS) & INTERRUPTS_ON | self.interrupting(),
            DISPLAY_INTERRUPTS => {
                let happened = self.raw(PIPE_A_HAPPENED) & self.raw(PIPE_A_INTERRUPTS) != 0;
                self.raw(offset) | if happened { INTERRUPTS_OF_PIPE_A } else { 0 }
            }
            PLANE_A_SURFACE_LIVE | PIPE_A_FRAMES | PIPE_A_HAPPENED => {
                self.pass();
                self.raw(offset)
            }
            _ if !self.reachable(offset) => 0,
            _ if matches!(offset, 0x2358 | 0x2_2358) => self.timestamp() as u32,
            _ if matches!(offset, 0x235C | 0x2_235C) => (self.timestamp() >> 32) as u32,
            _ if matches!(offset & !0xFFF, RENDER_BASE | BLITTER_BASE) => {
                let value = self.raw(offset);
                let now = self.ram.micros();
                let ready = self.engine(offset & !0xFFF).ready.is_some_and(|ready| now >= ready);
                match offset & 0xFFF {
                    RING_MI_MODE if value & STOP_RING != 0 => value | MODE_IDLE,
                    RING_RESET_CTL if ready && !self.never_ready => value | RESET_READY,
                    _ => value,
                }
            }
            _ => self.raw(offset),
        }
    }

    fn write(&mut self, offset: u32, value: u32) {
        self.wrote.insert(offset);
        if self.absent || !self.reachable(offset) || offset == self.stubborn {
            return;
        }
        let value = written(offset, self.raw(offset), value);
        if SLEEP_MUST_HAVE.iter().any(|&(register, _)| register == offset) || matches!(offset, RC_CONTROL | RC_STATE | POWER_GATING) {
            self.check_sleep(offset, value);
        }
        if DOMAINS.iter().any(|&domain| request_of(domain) == offset) {
            let before = self.raw(offset);
            if value & FORCEWAKE_KERNEL != 0 && before & FORCEWAKE_KERNEL == 0 && self.forcewake_drops > 0 {
                self.forcewake_drops -= 1;
                self.withheld.insert(offset);
            }
            if value & FORCEWAKE_KERNEL_FALLBACK != 0 || value & FORCEWAKE_KERNEL == 0 {
                self.withheld.remove(&offset);
            }
        }
        match offset {
            GDRST => {
                if self.reset_dead {
                    // (The bits stay on.)
                    self.registers.insert(GDRST, value);
                    return;
                }
                for (bit, base) in [(GDRST_RENDER, RENDER_BASE), (GDRST_BLITTER, BLITTER_BASE)] {
                    // (The second reset, right after the first, finds it
                    // as reset.)
                    let again = self.registers.range(base..base + 0x1000).next().is_none();
                    if value & bit != 0 && !again {
                        self.reset(base);
                    }
                }
                return;
            }
            RENDER_TLB_INVALIDATE | BLITTER_TLB_INVALIDATE => {
                if self.never_forgets {
                    self.registers.insert(offset, value);
                    return;
                }
                let base = if offset == RENDER_TLB_INVALIDATE { RENDER_BASE } else { BLITTER_BASE };
                self.drop_held(base);
                self.engine(base).reached.clear();
                return;
            }
            COUNTERS_TLB_INVALIDATE => return,
            MAILBOX | MAILBOX_DATA_0 | MAILBOX_DATA_1 => {
                if self.raw(MAILBOX) & 1 << 31 != 0 {
                    self.wrong(String::from("the power controller's mailbox written to while it's in use"));
                }
                self.answers = self.ram.micros() + ANSWER_US;
            }
            PLANE_A_SURFACE => {
                self.pass();
                if self.display.next.is_some() {
                    self.wrong(String::from("the display told to show another picture before it showed the last"));
                }
                let pages = self.picture_pages(value);
                self.display.next = Some((value, pages));
            }
            // Writing ones clears.
            PIPE_A_HAPPENED | ENGINES_INTERRUPTING | INTERRUPT_IDENTITY => {
                let before = self.raw(offset);
                // (Not an engine's that hasn't been asked what for.)
                let kept = if offset == ENGINES_INTERRUPTING { self.untold } else { 0 };
                self.registers.insert(offset, if offset == INTERRUPT_IDENTITY { 0 } else { before & (!value | kept) });
                if offset == INTERRUPT_IDENTITY {
                    self.untold &= !self.asked;
                }
                return self.tell();
            }
            INTERRUPT_SELECTOR => {
                let class = match value {
                    0x1 => RENDER_ENGINE_CLASS,
                    0x8000 => COPY_ENGINE_CLASS,
                    _ => return self.wrong(format!("asked what engine {value:#x} wants")),
                };
                self.asked = value;
                if self.untold & value != 0 {
                    self.registers.insert(INTERRUPT_IDENTITY, IDENTITY_VALID | class << 16 | USER_INTERRUPT);
                }
                return;
            }
            _ => {}
        }
        let (base, of_engine) = (offset & !0xFFF, offset & 0xFFF);
        if !matches!(base, RENDER_BASE | BLITTER_BASE) {
            self.registers.insert(offset, value);
            if matches!(offset, RC_CONTROL | RC_STATE) || DOMAINS.iter().any(|&domain| request_of(domain) == offset) {
                self.nap();
            }
            return self.tell();
        }
        match of_engine {
            // Writing ones clears.
            RING_EIR => {
                let eir = self.raw(offset);
                self.registers.insert(offset, eir & !value);
            }
            RING_CSB_POINTERS => {
                self.registers.insert(offset, value);
                self.engine(base).csb_write = value & 0xF;
            }
            RING_EXECLIST_CONTROL if value & EXECLIST_LOAD != 0 => self.submit(base),
            RING_RESET_CTL => {
                let ready = self.ram.micros() + READY_US;
                self.engine(base).ready = (value & RESET_REQUEST != 0).then_some(ready);
                self.registers.insert(offset, value);
            }
            _ => {
                self.registers.insert(offset, value);
            }
        }
    }

    fn read_ggtt(&mut self, index: u32) -> u64 {
        self.ggtt.get(&index).copied().unwrap_or(0)
    }

    fn write_ggtt(&mut self, index: u32, entry: u64) {
        let before = self.ggtt.insert(index, entry).unwrap_or(0);
        let live = self.raw(PLANE_A_SURFACE_LIVE) / ggtt::PAGE as u32;
        if before != entry && before & ggtt::PRESENT != 0 && self.on_screen(before) && (live..live + self.display.shown.len() as u32).contains(&index) {
            self.wrong(format!("GGTT entry {index} changed, of the picture on the screen"));
        }
    }

    fn micros(&mut self) -> u64 {
        self.pass()
    }

    fn sleeps(&self) -> bool {
        self.sleeps
    }

    fn rest(&mut self, micros: u64) {
        self.ram.rest(micros);
    }

    fn wait_interrupt(&mut self, micros: u64) -> bool {
        let until = self.pass() + micros;
        loop {
            if core::mem::take(&mut self.interrupting) {
                // (As the kernel's handler does.)
                self.write(INTERRUPTS, 0);
                return true;
            }
            let now = self.pass();
            if now >= until {
                return false;
            }
            self.ram.rest(self.display.blank.saturating_sub(now).clamp(1, until - now));
        }
    }

    fn allocate(&mut self, pages: usize) -> Option<u64> {
        self.ram.allocate(pages)
    }

    fn free(&mut self, address: u64, pages: usize) {
        for page in (0..pages as u64).map(|n| address + n * ggtt::PAGE) {
            let reached = [&self.render, &self.blitter].iter().any(|engine| engine.stuck || engine.reached.contains(&page));
            if reached {
                self.wrong(format!("page {page:#x} given back, which an engine may still reach"));
            }
            if self.on_screen(page) || self.display.before.contains(&page) {
                self.wrong(format!("page {page:#x} given back, which is on the screen"));
            }
        }
        self.ram.free(address, pages);
    }

    fn read_memory(&mut self, address: u64) -> u32 {
        self.ram.read(address)
    }

    fn write_memory(&mut self, address: u64, value: u32) {
        self.ram.write(address, value);
    }

    fn flush(&mut self, address: u64, bytes: usize) {
        self.ram.flush(address, bytes);
    }

    fn what_ran(&mut self) -> Option<String> {
        Some(match self.last.take()? {
            Ok(ran) => ran.text(),
            Err(stuck) => format!("at {:#x}, {}", stuck.at, stuck.why),
        })
    }
}
