//! Running work on the render engine and the blitter through execlists, one
//! context at a time: what i915 does with `gt/intel_execlists_submission.c`,
//! `gt/intel_lrc.c`, `gt/gen8_engine_cs.c` and `gt/intel_reset.c`, cut down
//! to an engine that has one thing to do.
//!
//! A [`Context`] is what the engine keeps of a program between its batches:
//! its registers and 3D state, a ring of commands, and a fence. [`Gt::run`]
//! puts commands in the ring (drop what may be old, say it started, start
//! the program's batch, flush, write the fence), gives the context to the
//! engine's submit queue, and waits for the fence and then for the engine
//! to have saved the context. Every wait has a time-out. A context that
//! doesn't finish in time has its engine reset, alone, set up again, and
//! its state made anew; if even the reset fails, nothing more is run, and
//! no memory the engine could still reach is given back.
//!
//! The chip is kept awake from [`Gt::start`] to [`Gt::stop`], unless its
//! sleep was turned on ([`sleep`]): then it's woken for each job and told to
//! sleep after it, and keeps what the engines were set to meanwhile. Each
//! time it's looked at whether it did.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::commands::{self, MI_NOOP};
use crate::context::{self, Given, Ring, Status};
use crate::ggtt::{PAGE, Room};
use crate::interrupts::Interrupts;
use crate::regs::*;
use crate::vm::Vm;
use crate::{Hardware, forcewake, ggtt, node, ppgtt, settings, sleep};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Render,
    Blitter,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Render => "render engine",
            Kind::Blitter => "blitter",
        }
    }

    /// Where its registers start.
    pub fn base(self) -> u32 {
        match self {
            Kind::Render => RENDER_BASE,
            Kind::Blitter => BLITTER_BASE,
        }
    }

    fn class(self) -> u32 {
        match self {
            Kind::Render => RENDER_ENGINE_CLASS,
            Kind::Blitter => COPY_ENGINE_CLASS,
        }
    }

    fn reset_bit(self) -> u32 {
        match self {
            Kind::Render => GDRST_RENDER,
            Kind::Blitter => GDRST_BLITTER,
        }
    }

    fn message_idle(self) -> u32 {
        match self {
            Kind::Render => RENDER_MESSAGE_IDLE,
            Kind::Blitter => BLITTER_MESSAGE_IDLE,
        }
    }

    fn tlb_invalidate(self) -> u32 {
        match self {
            Kind::Render => RENDER_TLB_INVALIDATE,
            Kind::Blitter => BLITTER_TLB_INVALIDATE,
        }
    }

    fn aux_invalidate(self) -> u32 {
        match self {
            Kind::Render => RENDER_AUX_INVALIDATE,
            Kind::Blitter => BLITTER_AUX_INVALIDATE,
        }
    }

    /// The pages the engine loads and saves, its own status page first.
    fn saved_pages(self) -> usize {
        match self {
            Kind::Render => context::RENDER_SAVED_PAGES,
            Kind::Blitter => context::COPY_SAVED_PAGES,
        }
    }

    /// How many slices of the engine a context has powered (Xe-LP has one).
    fn slices(self) -> u32 {
        (self == Kind::Render) as u32
    }
}

/// How a reset went.
#[derive(Clone, Copy, Debug)]
pub struct Reset {
    /// The ring stopped before it.
    pub stopped: bool,
    /// The engine said it was ready for it.
    pub ready: bool,
    /// It finished: the engine is as at power-on.
    pub done: bool,
}

impl Reset {
    pub fn text(&self, name: &str) -> String {
        format!(
            "the ring {}, the {name} {} for a reset, and {}",
            if self.stopped { "stopped" } else { "didn't stop within 100 ms" },
            if self.ready { "was ready" } else { "wasn't ready within 700 us" },
            if self.done {
                format!("the reset finished: the {name} is as it was at power-on")
            } else if !self.ready {
                String::from("so it wasn't reset: restart the computer before trying the GPU again")
            } else {
                String::from("the reset didn't finish within 2 ms: restart the computer before trying the GPU again")
            }
        )
    }
}

/// Stops an engine's ring and resets that engine alone: i915's
/// `intel_engine_stop_cs`, `intel_engine_wait_for_pending_mi_fw`,
/// `gen8_engine_reset_prepare` and `gen6_hw_domain_reset`, each wait with
/// its time-out. An engine that doesn't say it's ready isn't reset: i915 goes
/// on to reset the whole chip then, and notes that a reset in the middle of a
/// batch can hang the computer (on some chips). The render and GT domains
/// must be awake.
pub fn reset(hw: &mut impl Hardware, kind: Kind) -> Reset {
    let reg = |offset: u32| kind.base() + offset;
    hw.write(reg(RING_MI_MODE), masked_enable(STOP_RING));
    // Wa_22011802037: it must stop reading ahead too...
    hw.write(reg(RING_MODE), masked_enable(PREFETCH_DISABLE));
    let (_, stopped) = hw.wait(reg(RING_MI_MODE), 100_000, |mode| mode & MODE_IDLE != 0);
    // ...and have the power domains it asked for.
    let messages = hw.read(kind.message_idle());
    let pending = (messages & messages >> 16 & 0x3E00) >> 9;
    if pending != 0 {
        hw.delay(1);
        hw.wait(POWER_DOMAIN_STATUS, 5000, |awake| awake & pending == pending);
        hw.delay(1);
    }
    let control = hw.read(reg(RING_RESET_CTL));
    let ready = if control & RESET_CATASTROPHIC != 0 {
        hw.write(reg(RING_RESET_CTL), masked_enable(RESET_CATASTROPHIC));
        hw.wait(reg(RING_RESET_CTL), 700, |c| c & RESET_CATASTROPHIC == 0).1
    } else if control & RESET_READY == 0 {
        hw.write(reg(RING_RESET_CTL), masked_enable(RESET_REQUEST));
        hw.wait(reg(RING_RESET_CTL), 700, |c| c & RESET_READY != 0).1
    } else {
        true
    };
    // Twice, as i915 does before Meteor Lake.
    let bit = kind.reset_bit();
    let mut done = ready;
    for _ in 0..2 {
        if done {
            hw.write(GDRST, bit);
            done = hw.wait(GDRST, 2000, |value| value & bit == 0).1;
        }
    }
    hw.delay(50);
    hw.write(reg(RING_RESET_CTL), masked_disable(RESET_REQUEST));
    Reset { stopped, ready, done }
}

/// Makes the engine's status page (at `memory`) say no context status was
/// written yet: the last entry the twelfth, so the next is the first.
pub fn clear_status_page(hw: &mut impl Hardware, memory: u64) {
    for n in 0..CSB_ENTRIES as u64 * 2 {
        hw.write_memory(memory + (STATUS_PAGE_CSB as u64 + n) * 4, u32::MAX);
    }
    hw.write_memory(memory + STATUS_PAGE_CSB_WRITE as u64 * 4, CSB_ENTRIES - 1);
    hw.flush(memory, PAGE as usize);
}

/// Turns execlists on for the engine at `base`, as i915's
/// `enable_execlists` and `reset_csb_pointers`, its status page at GGTT
/// address `status`. Returns where the engine says that is, and errors it
/// still has.
pub fn enable(hw: &mut impl Hardware, base: u32, status: u32) -> (u32, u32) {
    let reg = |offset: u32| base + offset;
    hw.write(reg(RING_HWSTAM), u32::MAX);
    hw.write(reg(RING_MODE), masked_enable(DISABLE_LEGACY_MODE));
    hw.write(reg(RING_MI_MODE), masked_disable(STOP_RING));
    hw.write(reg(RING_HWS_PGA), status);
    let there = hw.read(reg(RING_HWS_PGA));
    // No error interrupts (Genesis looks for itself); clear old errors.
    hw.write(reg(RING_EMR), u32::MAX);
    hw.write(reg(RING_EIR), u32::MAX);
    let errors = hw.read(reg(RING_ESR));
    let last = CSB_ENTRIES - 1;
    // Twice, as i915 does: the pointers have been seen not to take it.
    for _ in 0..2 {
        hw.write(reg(RING_CSB_POINTERS), 0xFFFF << 16 | last << 8 | last);
        hw.read(reg(RING_CSB_POINTERS));
    }
    (there, errors)
}

/// What an engine's registers say, for a person to read.
pub fn state(hw: &mut impl Hardware, base: u32) -> String {
    let [head, tail, acthd_high, acthd, ipehr, ipeir, instdone, esr, eir, status_high, status_low, mi_mode, mode] = [
        RING_HEAD,
        RING_TAIL,
        RING_ACTHD_UDW,
        RING_ACTHD,
        RING_IPEHR,
        RING_IPEIR,
        RING_INSTDONE,
        RING_ESR,
        RING_EIR,
        RING_EXECLIST_STATUS_HI,
        RING_EXECLIST_STATUS_LO,
        RING_MI_MODE,
        RING_MODE,
    ]
    .map(|offset| hw.read(base + offset));
    format!(
        "head {head:#x}, tail {tail:#x}, ACTHD {acthd_high:#x}:{acthd:#x}, IPEHR {ipehr:#x}, IPEIR {ipeir:#x}, INSTDONE {instdone:#x}, ESR {esr:#x}, \
         EIR {eir:#x}, execlist status {status_high:#x}:{status_low:#x}, MI_MODE {mi_mode:#x}, RING_MODE {mode:#x}"
    )
}

/// The last page fault, if there was one, forgotten once read.
pub fn take_fault(hw: &mut impl Hardware) -> Option<String> {
    let fault = hw.read(RING_FAULT);
    if fault & RING_FAULT_VALID == 0 {
        return None;
    }
    let (low, high) = (hw.read(FAULT_ADDRESS_LOW), hw.read(FAULT_ADDRESS_HIGH));
    hw.write(RING_FAULT, fault & !RING_FAULT_VALID);
    hw.read(RING_FAULT);
    let address = (high as u64 & 0xF) << 44 | (low as u64) << 12;
    Some(format!(
        "a page fault at {address:#x} in {} (engine {}, asked by {:#x}, kind {})",
        if high & FAULT_IN_GGTT != 0 { "the GGTT" } else { "the program's page tables" },
        fault >> 12 & 0x1F,
        fault >> 3 & 0xFF,
        fault >> 1 & 3
    ))
}

/// A stretch of the GGTT nobody uses, borrowed for the driver's pages.
struct Window {
    first: u32,
    /// What its entries said before, all the same.
    before: u64,
    taken: Vec<bool>,
}

/// 32 MiB of addresses: 450 render contexts. (Pictures to show are
/// besides.)
const WINDOW_PAGES: u32 = 8192;

impl Window {
    fn open(hw: &mut impl Hardware, room: Room, pages: u32) -> Option<Window> {
        let first = ggtt::find_unused(hw, room.from, room.size, pages)?;
        Some(Window { first, before: hw.read_ggtt(first), taken: vec![false; pages as usize] })
    }

    /// Puts `pages` pages from `memory` in it; their GGTT address.
    fn put(&mut self, hw: &mut impl Hardware, memory: u64, pages: usize) -> Option<u32> {
        self.put_each(hw, pages, 1, |page| memory + page as u64 * PAGE)
    }

    /// Puts the pages `page_at` says in it, one after another, the first at a
    /// multiple of `align` pages.
    fn put_each(&mut self, hw: &mut impl Hardware, pages: usize, align: usize, page_at: impl Fn(u32) -> u64) -> Option<u32> {
        let from = (self.first as usize).next_multiple_of(align) - self.first as usize;
        let at = (from..=self.taken.len().checked_sub(pages)?).step_by(align).find(|&at| !self.taken[at..at + pages].contains(&true))?;
        let first = self.first + at as u32;
        for page in 0..pages as u32 {
            hw.write_ggtt(first + page, ggtt::entry(page_at(page)));
        }
        self.taken[at..at + pages].fill(true);
        let address = first * PAGE as u32;
        // (Read back: the writes have arrived once the last is seen.)
        let right = (0..pages as u32).all(|page| hw.read_ggtt(first + page) == ggtt::entry(page_at(page)));
        if !right {
            self.remove(hw, address, pages);
            self.untake(address, pages);
            return None;
        }
        Some(address)
    }

    /// Has the entries say what they did before. An engine may hold what
    /// they said till it's told to forget ([`Gt::forget`]).
    fn remove(&self, hw: &mut impl Hardware, address: u32, pages: usize) {
        let first = address / PAGE as u32;
        for page in 0..pages as u32 {
            hw.write_ggtt(first + page, self.before);
        }
        hw.read_ggtt(first);
    }

    /// Lets the entries be used again.
    fn untake(&mut self, address: u32, pages: usize) {
        let at = (address / PAGE as u32 - self.first) as usize;
        self.taken[at..at + pages].fill(false);
    }
}

/// Pages both the processor and the GPU (by the GGTT) reach.
#[derive(Clone, Copy, Debug)]
struct Block {
    memory: u64,
    ggtt: u32,
    pages: usize,
}

struct Engine {
    kind: Kind,
    /// Its status page.
    status: Block,
    /// The last context status entry read.
    read: u32,
    /// What a new context's registers and 3D state start as: what the
    /// engine saved of the first one. (Its own status page isn't here.)
    fresh: Vec<u32>,
    resets: u32,
}

// After the pages the engine saves, a context has:
const INDIRECT: usize = 0;
const PER_CONTEXT: usize = 1;
const RING: usize = 2;
const FENCE: usize = 3;
const OTHER_PAGES: usize = 4;

const RING_SIZE: u32 = PAGE as u32;

/// What the engine keeps of one program.
struct Context {
    kind: Kind,
    block: Block,
    pml4: u64,
    /// Where in its ring the next commands go.
    tail: u32,
    /// The last fence value.
    fence: u32,
}

impl Context {
    fn memory(&self, page: usize) -> u64 {
        self.block.memory + (self.kind.saved_pages() + page) as u64 * PAGE
    }

    fn gpu(&self, page: usize) -> u32 {
        self.block.ggtt + (self.kind.saved_pages() + page) as u32 * PAGE as u32
    }

    fn state(&self) -> u64 {
        self.block.memory + context::STATE_PAGE as u64 * PAGE
    }

    fn ring(&self, head: u32) -> Ring {
        Ring { start: self.gpu(RING), size: RING_SIZE, head, tail: self.tail }
    }
}

/// What to run.
#[derive(Clone, Copy)]
pub enum Work<'a> {
    /// The batch at this address in the context's page tables.
    Batch(u64),
    /// These commands, in the ring, with the driver's rights.
    Commands(&'a [u32]),
}

/// Why something didn't run to its end.
#[derive(Debug)]
pub struct Stuck {
    pub why: String,
    /// The engine goes on, and the context may run again (as a new one).
    pub recovered: bool,
}

/// How long the engine may take to save a context whose work is done.
const SAVE_TIMEOUT_US: u64 = 50_000;
/// How long the driver's own commands may take.
const OWN_TIMEOUT_US: u64 = 500_000;

pub struct Gt {
    window: Window,
    engines: Vec<Engine>,
    contexts: BTreeMap<u32, Context>,
    next: u32,
    /// The ID the engine knows the next context by.
    next_id: u32,
    /// Page tables with nothing in them.
    nothing: Vm,
    /// To wait by, if they're on.
    pub interrupts: Option<Interrupts>,
    keep_pictures: bool,
    /// The chip sleeps between jobs, and how many now need it awake.
    naps: bool,
    awake: u32,
    /// A reset failed: nothing more is run, or given back.
    dead: bool,
}

/// How far beyond a picture, on both sides, the display may read ahead (i915's
/// `vtd_guard`, in pages): something must be there.
const READ_AHEAD: usize = 168;
/// What a picture's address there is a multiple of, in pages: i915 has seen
/// page faults on this chip otherwise (`tgl_plane_min_alignment`).
const PICTURE_ALIGN: usize = 4;
const _: () = assert!(READ_AHEAD.is_multiple_of(PICTURE_ALIGN));

impl Gt {
    /// Wakes the chip, sets it up as i915 does, and starts the `kinds` of
    /// engine. What it finds goes in `lines`. On failure all is as it was,
    /// but for the settings.
    pub fn start(hw: &mut impl Hardware, room: Room, kinds: &[Kind], lines: &mut Vec<String>) -> Option<Gt> {
        Gt::start_with_pictures(hw, room, kinds, 0, lines)
    }

    /// The same, with room in the GGTT for pictures of `pages` pages in all
    /// (see [`Gt::show`]).
    pub fn start_with_pictures(hw: &mut impl Hardware, room: Room, kinds: &[Kind], pages: usize, lines: &mut Vec<String>) -> Option<Gt> {
        if let Err((domain, problem)) = forcewake::get_render_and_gt(hw) {
            lines.push(format!("Forcewake: the {} domain didn't wake: {}", domain.name(), problem.text()));
            return None;
        }
        let window_pages = WINDOW_PAGES + pages as u32;
        let Some(window) = Window::open(hw, room, window_pages) else {
            lines.push(format!("No {window_pages} unused GGTT entries in a row between {} MiB and {} MiB", room.from >> 20, room.size >> 20));
            forcewake::put_render_and_gt(hw);
            return None;
        };
        let Some(nothing) = Vm::new(hw) else {
            lines.push(String::from("No memory for page tables"));
            forcewake::put_render_and_gt(hw);
            return None;
        };
        let naps = hw.sleeps();
        if naps {
            sleep::unpark(hw);
        }
        let mut gt = Gt {
            window,
            engines: Vec::new(),
            contexts: BTreeMap::new(),
            next: 1,
            next_id: 1,
            nothing,
            interrupts: None,
            keep_pictures: false,
            naps,
            awake: 1,
            dead: false,
        };
        lines.push(format!("GGTT: {window_pages} unused entries from {:#x} (they said {:#x})", gt.window.first as u64 * PAGE, gt.window.before));
        if let Some(fault) = take_fault(hw) {
            lines.push(format!("There had been {fault}"));
        }
        lines.extend(settings::set_chip(hw).into_iter().map(|wrong| format!("Didn't take: {wrong}")));
        for &kind in kinds {
            if let Err(why) = gt.start_engine(hw, kind, lines) {
                lines.push(format!("The {}: {why}", kind.name()));
                let _ = gt.stop(hw, lines);
                return None;
            }
        }
        if naps {
            gt.rest(hw);
        }
        Some(gt)
    }

    /// Has the chip awake till [`Gt::rest`]. (Without naps it always is.)
    fn wake(&mut self, hw: &mut impl Hardware) -> Result<(), String> {
        if self.awake == 0 {
            forcewake::get_render_and_gt(hw).map_err(|(domain, problem)| format!("the {} domain didn't wake: {}", domain.name(), problem.text()))?;
            sleep::unpark(hw);
        }
        self.awake += 1;
        Ok(())
    }

    /// Lets it sleep, if nothing else needs it awake.
    fn rest(&mut self, hw: &mut impl Hardware) {
        self.awake -= 1;
        if self.awake == 0 {
            sleep::park(hw);
            forcewake::put_render_and_gt(hw);
        }
    }

    /// Whether the engine still knows what it was set to, after the chip
    /// slept.
    fn remembers(&self, hw: &mut impl Hardware, which: usize) -> bool {
        let engine = &self.engines[which];
        !self.naps || hw.read(engine.kind.base() + RING_HWS_PGA) == engine.status.ggtt
    }

    fn start_engine(&mut self, hw: &mut impl Hardware, kind: Kind, lines: &mut Vec<String>) -> Result<(), String> {
        lines.push(format!("The {} before: {}", kind.name(), state(hw, kind.base())));
        // Whatever the firmware left it doing.
        let how = reset(hw, kind);
        if !how.done {
            self.dead = true;
            return Err(how.text(kind.name()));
        }
        let status = self.block(hw, 1).ok_or("no memory for its status page")?;
        self.engines.push(Engine { kind, status, read: 0, fresh: Vec::new(), resets: 0 });
        let which = self.engines.len() - 1;
        lines.extend(self.resume(hw, which));
        // The first context: the workarounds that go with a context, then
        // what the engine saves of it is what the others start from.
        let first = self.context(hw, kind, self.nothing.pml4).ok_or("no memory for a context")?;
        let mut registers = commands::load_registers(&settings::context_registers(hw, kind.base()));
        registers.extend(invalidate(kind));
        let ran = self.run(hw, first, Work::Commands(&registers), OWN_TIMEOUT_US);
        if let Ok(micros) = ran {
            let context = &self.contexts[&first];
            let (state, dwords) = (context.state(), (kind.saved_pages() - 1) * 1024);
            hw.flush(state, dwords * 4);
            self.engines[which].fresh = (0..dwords as u64).map(|n| hw.read_memory(state + n * 4)).collect();
            lines.push(format!("The {} ran its first context in {micros} us, and saved {} KiB of it", kind.name(), dwords * 4 / 1024));
        }
        self.end(hw, first);
        ran.map(|_| ()).map_err(|stuck| stuck.why)
    }

    /// Sets up an engine that's as at power-on. Returns what didn't take.
    fn resume(&mut self, hw: &mut impl Hardware, which: usize) -> Vec<String> {
        let engine = &mut self.engines[which];
        let (base, name) = (engine.kind.base(), engine.kind.name());
        let mut wrong: Vec<String> = settings::set_engine(hw, base).into_iter().map(|wrong| format!("Didn't take ({name}): {wrong}")).collect();
        clear_status_page(hw, engine.status.memory);
        engine.read = CSB_ENTRIES - 1;
        let (there, errors) = enable(hw, base, engine.status.ggtt);
        if there != engine.status.ggtt {
            wrong.push(format!("The {name} says its status page is at {there:#x}, not {:#x}", engine.status.ggtt));
        }
        if errors != 0 {
            wrong.push(format!("The {name} still has errors ({errors:#x})"));
        }
        wrong
    }

    fn block(&mut self, hw: &mut impl Hardware, pages: usize) -> Option<Block> {
        let memory = hw.allocate(pages)?;
        match self.window.put(hw, memory, pages) {
            Some(ggtt) => Some(Block { memory, ggtt, pages }),
            None => {
                hw.free(memory, pages);
                None
            }
        }
    }

    /// Puts a picture, `pages` pages from `memory`, where the display can
    /// show it. Returns its GGTT address.
    pub fn show(&mut self, hw: &mut impl Hardware, memory: u64, pages: usize) -> Option<u32> {
        // (Its first and last pages again, on both sides.)
        let page_at = |page: u32| memory + (page as usize).saturating_sub(READ_AHEAD).min(pages - 1) as u64 * PAGE;
        let first = self.window.put_each(hw, pages + 2 * READ_AHEAD, PICTURE_ALIGN, page_at)?;
        Some(first + (READ_AHEAD as u64 * PAGE) as u32)
    }

    /// Has [`Gt::stop`] leave the pictures where they are.
    pub fn keep_pictures(&mut self) {
        self.keep_pictures = true;
    }

    /// How much room a picture of `pages` pages needs there.
    pub const fn picture_room(pages: usize) -> usize {
        (pages + 2 * READ_AHEAD).next_multiple_of(PICTURE_ALIGN) + PICTURE_ALIGN
    }

    /// (If the engines don't say they've forgotten it, it's kept.)
    fn give_back(&mut self, hw: &mut impl Hardware, block: Block) {
        self.window.remove(hw, block.ggtt, block.pages);
        if self.forget(hw) {
            self.window.untake(block.ggtt, block.pages);
            hw.free(block.memory, block.pages);
        }
    }

    /// A new context for the `kind` of engine, its work seeing memory
    /// through the page tables at `pml4`. Returns its number.
    pub fn context(&mut self, hw: &mut impl Hardware, kind: Kind, pml4: u64) -> Option<u32> {
        if self.dead {
            return None;
        }
        let block = self.block(hw, kind.saved_pages() + OTHER_PAGES)?;
        let mut context = Context { kind, block, pml4, tail: 0, fence: 0 };
        self.make(hw, &mut context);
        let number = self.next;
        self.next += 1;
        self.contexts.insert(number, context);
        Some(number)
    }

    /// Fills in all of a context's pages, as a new one's.
    fn make(&self, hw: &mut impl Hardware, context: &mut Context) {
        let kind = context.kind;
        context.tail = 0;
        context.fence = 0;
        let fresh: &[u32] = self.engines.iter().find(|engine| engine.kind == kind).map_or(&[], |engine| &engine.fresh);
        let indirect = context::indirect_batch(context.block.ggtt + context::STATE_PAGE as u32 * PAGE as u32, kind.aux_invalidate(), kind == Kind::Render);
        let given = Given {
            ring: context.ring(0),
            pml4: context.pml4,
            indirect: (context.gpu(INDIRECT), indirect.len() as u32 * 4),
            per_context: context.gpu(PER_CONTEXT),
            slices: kind.slices(),
        };
        let mut state = if fresh.is_empty() { vec![0; (kind.saved_pages() - 1) * 1024] } else { fresh.to_vec() };
        context::fill_in(&mut state[..1024], kind.base(), &given, fresh.is_empty());
        let mut write = |address: u64, dwords: &[u32]| {
            for (n, &dword) in dwords.iter().enumerate() {
                hw.write_memory(address + n as u64 * 4, dword);
            }
        };
        write(context.block.memory, &[0; 1024]);
        write(context.state(), &state);
        write(context.memory(INDIRECT), &indirect);
        write(context.memory(PER_CONTEXT), &[commands::MI_BATCH_BUFFER_END]);
        write(context.memory(FENCE), &[0; 16]);
        hw.flush(context.block.memory, context.block.pages * PAGE as usize);
    }

    /// Runs `work` in the context `number`, to its end or for `timeout`
    /// microseconds. Returns how many it took.
    pub fn run(&mut self, hw: &mut impl Hardware, number: u32, work: Work, timeout: u64) -> Result<u64, Stuck> {
        if self.dead {
            return Err(Stuck { why: String::from("the GPU can't be used till the computer is restarted: a reset failed"), recovered: false });
        }
        let refuse = |why: &str| Err(Stuck { why: String::from(why), recovered: true });
        let Some(mut context) = self.contexts.remove(&number) else { return refuse("there's no such context") };
        let Some(which) = self.engines.iter().position(|engine| engine.kind == context.kind) else {
            self.contexts.insert(number, context);
            return refuse("its engine isn't on");
        };
        let commands = ring_commands(&context, work);
        let result = if commands.len() as u32 * 4 > RING_SIZE / 2 {
            refuse("too many commands for its ring")
        } else if let Err(why) = self.wake(hw) {
            Err(Stuck { why, recovered: false })
        } else {
            let result = if self.remembers(hw, which) {
                self.submit(hw, which, &mut context, &commands);
                self.finish(hw, which, &context, timeout).map_err(|why| self.recover(hw, which, &mut context, why))
            } else {
                let name = context.kind.name();
                Err(Stuck { why: format!("the {name} forgot what it was set to while the chip slept: 'gpu sleep off' keeps it awake"), recovered: false })
            };
            self.rest(hw);
            result
        };
        self.contexts.insert(number, context);
        result
    }

    /// Puts `commands` in the context's ring and gives it to its engine.
    fn submit(&mut self, hw: &mut impl Hardware, which: usize, context: &mut Context, commands: &[u32]) {
        let ring = context.memory(RING);
        let head = context.tail;
        let bytes = commands.len() as u32 * 4;
        let mut at = head;
        if at + bytes > RING_SIZE {
            // Round to the start.
            for offset in (at..RING_SIZE).step_by(4) {
                hw.write_memory(ring + offset as u64, MI_NOOP);
            }
            at = 0;
        }
        for (n, &dword) in commands.iter().enumerate() {
            hw.write_memory(ring + at as u64 + n as u64 * 4, dword);
        }
        hw.flush(ring, RING_SIZE as usize);
        context.tail = (at + bytes) % RING_SIZE;

        // (The engine wrote here last: drop old copies before writing.)
        let state = context.state();
        hw.flush(state, 256);
        let ring = context.ring(head);
        for (index, value) in [(context::RING_HEAD, ring.head), (context::RING_TAIL, ring.tail)] {
            hw.write_memory(state + index as u64 * 4, value);
        }
        hw.flush(state, 256);

        // No two in a row by the same ID, so the engine never takes one for
        // the other.
        let id = self.next_id;
        self.next_id = id % (context::IDLE_ID - 1) + 1;
        let kind = self.engines[which].kind;
        let descriptor = context::descriptor(context.block.ggtt, id, kind.class(), 0);
        let reg = |offset: u32| kind.base() + offset;
        // Port 1 empty, then port 0, then load the queue.
        hw.write(reg(RING_EXECLIST_SQ + 8), 0);
        hw.write(reg(RING_EXECLIST_SQ + 12), 0);
        hw.write(reg(RING_EXECLIST_SQ), descriptor as u32);
        hw.write(reg(RING_EXECLIST_SQ + 4), (descriptor >> 32) as u32);
        hw.write(reg(RING_EXECLIST_CONTROL), EXECLIST_LOAD);
        context.fence += 2;
    }

    /// Waits for the context's fence, then for the engine to have saved it.
    fn finish(&mut self, hw: &mut impl Hardware, which: usize, context: &Context, timeout: u64) -> Result<u64, String> {
        let fence = context.memory(FENCE);
        let start = hw.micros();
        let mut by_interrupt = None;
        let value = loop {
            hw.flush(fence, 64);
            let value = hw.read_memory(fence);
            let waited = hw.micros() - start;
            if value == context.fence || waited > timeout {
                break value;
            }
            match &mut self.interrupts {
                Some(interrupts) => by_interrupt = Some(interrupts.wait(hw, timeout - waited)),
                // Often, at first; most work is done in no time.
                None => hw.rest((waited / 8).clamp(2, 1000)),
            }
        };
        if let (Some(interrupts), Some(came), true) = (&mut self.interrupts, by_interrupt, value == context.fence) {
            interrupts.over(came);
        }
        let took = hw.micros() - start;
        let name = self.engines[which].kind.name();
        if value != context.fence {
            let how_far = if value == context.fence - 1 { "it started on its work" } else { "it never started" };
            return Err(format!("the {name} didn't finish within {} ms ({how_far})", timeout / 1000));
        }
        let until = hw.micros() + SAVE_TIMEOUT_US;
        while !self.idle(hw, which) {
            if hw.micros() > until {
                return Err(format!("the {name} finished but didn't save the context within {} ms", SAVE_TIMEOUT_US / 1000));
            }
            hw.rest(5);
        }
        Ok(took)
    }

    /// Reads what context status entries there are; whether the last says
    /// that the engine has nothing to run.
    fn idle(&mut self, hw: &mut impl Hardware, which: usize) -> bool {
        let engine = &mut self.engines[which];
        let page = engine.status.memory;
        hw.flush(page, 256);
        let written = (hw.read_memory(page + STATUS_PAGE_CSB_WRITE as u64 * 4) & 0xFF) % CSB_ENTRIES;
        let mut idle = false;
        while engine.read != written {
            let next = (engine.read + 1) % CSB_ENTRIES;
            let at = page + (STATUS_PAGE_CSB + 2 * next) as u64 * 4;
            let read = |hw: &mut _| (Hardware::read_memory(hw, at), Hardware::read_memory(hw, at + 4));
            let mut entry = read(hw);
            // The pointer may be there before the entry (HSDES#22011327657):
            // then a little later, and at last from the engine's registers.
            for _ in 0..5 {
                if entry != (u32::MAX, u32::MAX) {
                    break;
                }
                hw.delay(2);
                hw.flush(at, 8);
                entry = read(hw);
            }
            if entry == (u32::MAX, u32::MAX) {
                let slot = engine.kind.base() + if next < 6 { RING_CSB_0 + next * 8 } else { RING_CSB_6 + (next - 6) * 8 };
                entry = (hw.read(slot), hw.read(slot + 4));
            }
            hw.write_memory(at, u32::MAX);
            hw.write_memory(at + 4, u32::MAX);
            hw.flush(at, 8);
            engine.read = next;
            idle = Status::decode(entry.0, entry.1).to.is_none();
        }
        idle
    }

    /// The context's engine is stuck: resets it, and makes both anew.
    fn recover(&mut self, hw: &mut impl Hardware, which: usize, context: &mut Context, why: String) -> Stuck {
        let kind = self.engines[which].kind;
        let mut why = format!("{why}; {}", state(hw, kind.base()));
        if let Some(fault) = take_fault(hw) {
            why += &format!("; {fault}");
        }
        let how = reset(hw, kind);
        why += &format!("; {}", how.text(kind.name()));
        if !how.done {
            self.dead = true;
            return Stuck { why, recovered: false };
        }
        self.engines[which].resets += 1;
        for wrong in self.resume(hw, which) {
            why += &format!("; {wrong}");
        }
        self.make(hw, context);
        Stuck { why, recovered: true }
    }

    /// Has the engines drop every translation they hold (i915's
    /// `mmio_invalidate_full`): after unbinding pages, and before giving
    /// them back. Whether they said they had.
    pub fn forget(&mut self, hw: &mut impl Hardware) -> bool {
        if self.dead || self.wake(hw).is_err() {
            return false;
        }
        for engine in &self.engines {
            hw.write(engine.kind.tlb_invalidate(), 1);
        }
        // Wa_2207587034.
        hw.write(COUNTERS_TLB_INVALIDATE, 1);
        let forgot = self.engines.iter().all(|engine| hw.wait(engine.kind.tlb_invalidate(), 4000, |value| value & 1 == 0).1);
        self.rest(hw);
        forgot
    }

    /// Whether a reset failed, and with it everything.
    pub fn dead(&self) -> bool {
        self.dead
    }

    /// How often the engines were reset for something that didn't finish.
    pub fn resets(&self) -> u32 {
        self.engines.iter().map(|engine| engine.resets).sum()
    }

    /// Ends the context `number`.
    pub fn end(&mut self, hw: &mut impl Hardware, number: u32) {
        // (After a failed reset its engine may still be writing there.)
        if !self.dead
            && let Some(context) = self.contexts.remove(&number)
        {
            self.give_back(hw, context.block);
        }
    }

    /// Resets the engines, has them forget all memory, gives it back, and
    /// lets the chip sleep. Whether the engines let go of it: if not, it's
    /// kept, and whatever else they were given to use must be too.
    #[must_use]
    pub fn stop(mut self, hw: &mut impl Hardware, lines: &mut Vec<String>) -> bool {
        if let Some(interrupts) = self.interrupts.take() {
            interrupts.stop(hw);
        }
        if let Err(why) = self.wake(hw) {
            lines.push(format!("Stopping the engines: {why}. What they had is kept: restart the computer before trying the GPU again"));
            return false;
        }
        for engine in 0..self.engines.len() {
            let kind = self.engines[engine].kind;
            let how = reset(hw, kind);
            if !how.done {
                self.dead = true;
                lines.push(format!("Stopping the {}: {}", kind.name(), how.text(kind.name())));
            }
        }
        if !self.dead {
            let blocks: Vec<Block> = self.contexts.values().map(|context| context.block).chain(self.engines.iter().map(|engine| engine.status)).collect();
            for block in &blocks {
                self.window.remove(hw, block.ggtt, block.pages);
                self.window.untake(block.ggtt, block.pages);
            }
            // (Pictures, if there were any.)
            for page in (0..self.window.taken.len()).filter(|&page| self.window.taken[page] && !self.keep_pictures) {
                hw.write_ggtt(self.window.first + page as u32, self.window.before);
            }
            hw.read_ggtt(self.window.first);
            if self.forget(hw) {
                blocks.iter().for_each(|block| hw.free(block.memory, block.pages));
                self.nothing.free(hw);
            } else {
                self.dead = true;
                lines.push(String::from("The engines didn't say that they forgot their memory: it's kept till the computer is restarted"));
            }
        }
        if self.naps {
            sleep::park(hw);
        }
        forcewake::put_render_and_gt(hw);
        !self.dead
    }
}

/// The commands that drop whatever an engine may hold an old copy of.
fn invalidate(kind: Kind) -> Vec<u32> {
    match kind {
        Kind::Render => commands::render_invalidate(),
        Kind::Blitter => {
            let mut commands = Vec::from([commands::read_ahead(false)]);
            commands.extend(commands::flush_and_invalidate());
            commands.extend(commands::invalidate_aux(kind.aux_invalidate()));
            commands.push(commands::read_ahead(true));
            commands
        }
    }
}

/// What goes in the ring for `work`: `execlists_request_alloc`,
/// `gen8_emit_init_breadcrumb`, `gen8_emit_bb_start` and
/// `gen12_emit_fini_breadcrumb_rcs` or `_xcs`.
fn ring_commands(context: &Context, work: Work) -> Vec<u32> {
    let (fence, done) = (context.gpu(FENCE), context.fence + 2);
    let mut ring = invalidate(context.kind);
    ring.extend(commands::store(fence, done - 1));
    ring.extend([MI_NOOP, commands::MI_ARB_CHECK]);
    match work {
        Work::Batch(address) => {
            ring.push(commands::ARBITRATION_ON);
            ring.extend(commands::start_batch(address));
            ring.extend([commands::ARBITRATION_OFF, MI_NOOP]);
        }
        Work::Commands(commands) => ring.extend(commands),
    }
    match context.kind {
        Kind::Render => ring.extend(commands::render_flush_then_store(fence, done)),
        Kind::Blitter => {
            ring.extend(commands::flush());
            ring.extend(commands::flush_then_store(fence, done));
        }
    }
    ring.extend([commands::MI_USER_INTERRUPT, commands::ARBITRATION_ON]);
    // The tail must be a multiple of 8 bytes.
    if ring.len() % 2 != 0 {
        ring.push(MI_NOOP);
    }
    ring
}

/// The chip with its engines on, running programs' batches for the render
/// node ([`node::Node`]).
pub struct Driver<H: Hardware> {
    pub chip: H,
    gt: Gt,
    /// How long a program's batch may take, in microseconds.
    pub timeout: u64,
}

/// What that is unless it's told otherwise. (i915 gives one two and a half
/// seconds, and more if nothing else wants the engine.)
const BATCH_TIMEOUT_US: u64 = 5_000_000;

impl<H: Hardware> Driver<H> {
    /// Starts both engines of `chip`, or gives it back; what was found is in
    /// `lines`.
    pub fn start(mut chip: H, room: Room, lines: &mut Vec<String>) -> Result<Driver<H>, H> {
        match Gt::start(&mut chip, room, &[Kind::Render, Kind::Blitter], lines) {
            Some(gt) => Ok(Driver { chip, gt, timeout: BATCH_TIMEOUT_US }),
            None => Err(chip),
        }
    }

    /// Stops the engines.
    pub fn stop(mut self, lines: &mut Vec<String>) -> H {
        // (Programs' memory is the node's, which gives it back as they end.)
        let _ = self.gt.stop(&mut self.chip, lines);
        self.chip
    }

    /// The engines, for the driver's own work, and the chip.
    pub fn parts(&mut self) -> (&mut Gt, &mut H) {
        (&mut self.gt, &mut self.chip)
    }
}

impl<H: Hardware> Hardware for Driver<H> {
    fn read(&mut self, offset: u32) -> u32 {
        self.chip.read(offset)
    }
    fn write(&mut self, offset: u32, value: u32) {
        self.chip.write(offset, value);
    }
    fn read_ggtt(&mut self, index: u32) -> u64 {
        self.chip.read_ggtt(index)
    }
    fn write_ggtt(&mut self, index: u32, entry: u64) {
        self.chip.write_ggtt(index, entry);
    }
    fn micros(&mut self) -> u64 {
        self.chip.micros()
    }
    fn allocate(&mut self, pages: usize) -> Option<u64> {
        self.chip.allocate(pages)
    }
    fn free(&mut self, address: u64, pages: usize) {
        self.chip.free(address, pages);
    }
    fn read_memory(&mut self, address: u64) -> u32 {
        self.chip.read_memory(address)
    }
    fn write_memory(&mut self, address: u64, value: u32) {
        self.chip.write_memory(address, value);
    }
    fn flush(&mut self, address: u64, bytes: usize) {
        self.chip.flush(address, bytes);
    }
    fn delay(&mut self, micros: u64) {
        self.chip.delay(micros);
    }
    fn rest(&mut self, micros: u64) {
        self.chip.rest(micros);
    }
    fn wait_interrupt(&mut self, micros: u64) -> bool {
        self.chip.wait_interrupt(micros)
    }
    fn sleeps(&self) -> bool {
        self.chip.sleeps()
    }
    fn what_ran(&mut self) -> Option<String> {
        self.chip.what_ran()
    }
}

impl<H: Hardware> node::Runner for Driver<H> {
    fn context(&mut self, class: u16, pml4: u64) -> Option<u32> {
        let kind = if class == node::i915::COPY { Kind::Blitter } else { Kind::Render };
        self.gt.context(&mut self.chip, kind, pml4)
    }

    fn run(&mut self, number: u32, address: u64) -> Result<String, String> {
        let result = self.gt.run(&mut self.chip, number, Work::Batch(address), self.timeout);
        let did = self.chip.what_ran();
        match result {
            Ok(micros) => Ok(did.unwrap_or_else(|| format!("{micros} us"))),
            Err(stuck) => Err(did.map(|did| format!("{did}; ")).unwrap_or_default() + &stuck.why),
        }
    }

    fn end(&mut self, number: u32) {
        self.gt.end(&mut self.chip, number);
    }

    fn forget(&mut self) -> bool {
        self.gt.forget(&mut self.chip)
    }
}

/// How long [`try_out`]'s batches may take: those that end, and the one
/// that doesn't.
const TRY_TIMEOUT_US: u64 = 500_000;
const STUCK_TIMEOUT_US: u64 = 100_000;

/// A test: on each engine, a program's batch that sets a register and
/// stores it and a number, then one that waits for good, which the engine
/// has to be reset out of, then the first again. Says how that went in
/// `lines`; whether all was as it should be.
pub fn try_out(hw: &mut impl Hardware, room: Room, lines: &mut Vec<String>) -> bool {
    let kinds = [Kind::Render, Kind::Blitter];
    let Some(mut gt) = Gt::start(hw, room, &kinds, lines) else { return false };
    let mut memory = None;
    let good = match give_program(hw, &mut memory) {
        Some((vm, page)) => kinds.into_iter().all(|kind| try_engine(hw, &mut gt, kind, vm, page, lines)),
        None => {
            lines.push(String::from("No memory for a program"));
            false
        }
    };
    let let_go = gt.stop(hw, lines);
    if let (Some((vm, page)), true) = (memory, let_go) {
        vm.free(hw);
        hw.free(page, 1);
    }
    good && let_go
}

/// Where the test's page is for the engines: its commands, and from half
/// way what they store.
const TRY_AT: u64 = 0x10_0000;
const TRY_STORED: u64 = 2048;

/// Page tables with a page in them, for [`try_out`].
fn give_program(hw: &mut impl Hardware, memory: &mut Option<(Vm, u64)>) -> Option<(u64, u64)> {
    let page = hw.allocate(1)?;
    let Some(mut vm) = Vm::new(hw) else {
        hw.free(page, 1);
        return None;
    };
    let bound = vm.bind(hw, TRY_AT, &[page], ppgtt::UNCACHED).is_ok();
    let pml4 = vm.pml4;
    *memory = Some((vm, page));
    bound.then_some((pml4, page))
}

/// Runs `commands` from the test's page, and what the engine stored there.
fn try_batch(hw: &mut impl Hardware, gt: &mut Gt, context: u32, page: u64, commands: &[u32], timeout: u64) -> (Result<u64, Stuck>, [u32; 2]) {
    for offset in (TRY_STORED..TRY_STORED + 64).step_by(4) {
        hw.write_memory(page + offset, 0);
    }
    for (n, &dword) in commands.iter().enumerate() {
        hw.write_memory(page + n as u64 * 4, dword);
    }
    hw.flush(page, PAGE as usize);
    let result = gt.run(hw, context, Work::Batch(TRY_AT), timeout);
    hw.flush(page + TRY_STORED, 64);
    (result, [0, 4].map(|n| hw.read_memory(page + TRY_STORED + n)))
}

fn try_engine(hw: &mut impl Hardware, gt: &mut Gt, kind: Kind, pml4: u64, page: u64, lines: &mut Vec<String>) -> bool {
    let name = kind.name();
    let Some(context) = gt.context(hw, kind, pml4) else {
        lines.push(format!("No memory for a context on the {name}"));
        return false;
    };
    let stored = (TRY_AT + TRY_STORED) as u32;
    let register = kind.base() + RING_GPR0;
    let mut good = true;
    for (n, number) in [0x1234_5678, 0x8765_4321].into_iter().enumerate() {
        // The register set, stored, and a number stored; all by the
        // program's own page tables.
        let mut ends = commands::load_registers(&[(register, number)]);
        ends.extend(commands::store_register(register, stored));
        ends.extend(commands::store_for_program(stored + 4, !number));
        ends.push(commands::MI_BATCH_BUFFER_END);
        let (result, found) = try_batch(hw, gt, context, page, &ends, TRY_TIMEOUT_US);
        let after = if n == 0 { "" } else { ", after the reset," };
        match result {
            Ok(micros) if found == [number, !number] => lines.push(format!("The {name} ran a program's batch{after} in {micros} us, and it stored what it should")),
            Ok(_) => {
                lines.push(format!("The {name} ran a program's batch{after}, which stored {found:x?}, not {:x?}", [number, !number]));
                good = false;
            }
            Err(stuck) => {
                lines.push(format!("A program's batch{after}: {}", stuck.why));
                return false;
            }
        }
        if n == 0 {
            let waits = commands::wait_for_good(stored);
            match try_batch(hw, gt, context, page, &waits, STUCK_TIMEOUT_US).0 {
                Ok(_) => {
                    lines.push(format!("A batch that waits for good ended on the {name}"));
                    good = false;
                }
                Err(stuck) => {
                    lines.push(format!("A batch that waits for good, as it should: {}", stuck.why));
                    if !stuck.recovered {
                        return false;
                    }
                }
            }
        }
    }
    gt.end(hw, context);
    good
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::MI_BATCH_BUFFER_END;
    use crate::sim::{CachedRam, Sim};

    const ROOM: Room = Room { from: 512 << 20, size: 4 << 30 };
    const BOTH: &[Kind] = &[Kind::Render, Kind::Blitter];
    const SECOND: u64 = 1_000_000;
    const BATCH: u64 = 0x10_0000;
    const DATA: u64 = 0x20_0000;

    fn start(sim: &mut Sim<CachedRam>) -> Gt {
        let mut lines = Vec::new();
        let gt = Gt::start(sim, ROOM, BOTH, &mut lines);
        let text = lines.join("\n");
        assert!(!text.contains("Didn't take"), "{text}");
        gt.unwrap_or_else(|| panic!("{text}\n{:?}", sim.errors))
    }

    fn nothing_wrong(sim: &Sim<CachedRam>) {
        assert!(sim.errors.is_empty(), "{:#?}", sim.errors);
        assert!(sim.ram.errors.is_empty(), "{:#?}", sim.ram.errors);
    }

    /// A program: its page tables, a page of commands and one of data.
    struct Program {
        vm: Vm,
        batch: u64,
        data: u64,
    }

    impl Program {
        fn new(sim: &mut Sim<CachedRam>) -> Program {
            let mut vm = Vm::new(sim).unwrap();
            let (batch, data) = (sim.allocate(1).unwrap(), sim.allocate(1).unwrap());
            vm.bind(sim, BATCH, &[batch], ppgtt::WRITE_BACK).unwrap();
            vm.bind(sim, DATA, &[data], ppgtt::WRITE_BACK).unwrap();
            Program { vm, batch, data }
        }

        fn write(&self, sim: &mut Sim<CachedRam>, commands: &[u32]) {
            for (n, &dword) in commands.iter().enumerate() {
                sim.write_memory(self.batch + n as u64 * 4, dword);
            }
        }

        fn free(mut self, sim: &mut Sim<CachedRam>, gt: &mut Gt) {
            self.vm.unbind(sim, BATCH, 1);
            self.vm.unbind(sim, DATA, 1);
            assert!(gt.forget(sim));
            self.vm.free(sim);
            sim.free(self.batch, 1);
            sim.free(self.data, 1);
        }
    }

    /// MI_STORE_DATA_IMM through the program's own page tables.
    fn store(address: u64, value: u32) -> [u32; 4] {
        [0x1000_0002, address as u32, (address >> 32) as u32, value]
    }

    /// MI_STORE_REGISTER_MEM, the same way.
    fn store_register(register: u32, address: u64) -> [u32; 4] {
        [0x1200_0002, register, address as u32, (address >> 32) as u32]
    }

    #[test]
    fn runs_batches_on_both_engines() {
        let mut sim = Sim::new();
        let before: Vec<u64> = (0..200).map(|n| sim.read_ggtt((512 << 8) + n)).collect();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        for (kind, value) in [(Kind::Render, 7), (Kind::Blitter, 8)] {
            let context = gt.context(&mut sim, kind, program.vm.pml4).unwrap();
            let mut batch = Vec::from(store(DATA + 0x40, value));
            batch.push(MI_BATCH_BUFFER_END);
            program.write(&mut sim, &batch);
            gt.run(&mut sim, context, Work::Batch(BATCH), SECOND).unwrap();
            assert_eq!(sim.read_memory(program.data + 0x40), value);
            assert_eq!(sim.what_ran().unwrap(), "2 commands (1 MI_BATCH_BUFFER_END, 1 MI_STORE_DATA_IMM)");
            gt.end(&mut sim, context);
        }
        program.free(&mut sim, &mut gt);
        assert!(gt.stop(&mut sim, &mut Vec::new()));
        nothing_wrong(&sim);
        // All is given back, the GGTT as it was, and the chip may sleep.
        assert_eq!(sim.ram.freed, sim.ram.given);
        assert_eq!(before, (0..200).map(|n| sim.read_ggtt((512 << 8) + n)).collect::<Vec<_>>());
        assert_eq!(sim.read(FORCEWAKE_GT) & FORCEWAKE_KERNEL, 0);
        assert_eq!(sim.read(FORCEWAKE_RENDER) & FORCEWAKE_KERNEL, 0);
    }

    #[test]
    fn contexts_keep_their_state_to_themselves() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        let [first, second] = [0; 2].map(|_| gt.context(&mut sim, Kind::Render, program.vm.pml4).unwrap());
        // One sets a register; after the other ran, it still has it, and
        // the other never saw it.
        let mut batch = commands::load_registers(&[(0x7010, 0x40_0040)]);
        batch.push(MI_BATCH_BUFFER_END);
        program.write(&mut sim, &batch);
        gt.run(&mut sim, first, Work::Batch(BATCH), SECOND).unwrap();
        let mut batch = Vec::from(store_register(0x7010, DATA));
        batch.push(MI_BATCH_BUFFER_END);
        program.write(&mut sim, &batch);
        gt.run(&mut sim, second, Work::Batch(BATCH), SECOND).unwrap();
        assert_eq!(sim.read_memory(program.data), 0);
        gt.run(&mut sim, first, Work::Batch(BATCH), SECOND).unwrap();
        assert_eq!(sim.read_memory(program.data), 0x40);
        nothing_wrong(&sim);
    }

    #[test]
    fn goes_round_its_ring() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        let context = gt.context(&mut sim, Kind::Render, program.vm.pml4).unwrap();
        // (More than the context status buffer's twelve entries, too.)
        for value in 1..100 {
            let mut batch = Vec::from(store(DATA, value));
            batch.push(MI_BATCH_BUFFER_END);
            program.write(&mut sim, &batch);
            gt.run(&mut sim, context, Work::Batch(BATCH), SECOND).unwrap();
            assert_eq!(sim.read_memory(program.data), value);
        }
        assert_eq!(gt.resets(), 0);
        nothing_wrong(&sim);
    }

    #[test]
    fn a_stuck_batch_is_reset() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        let resets = sim.resets;
        let [bad, good] = [0; 2].map(|_| gt.context(&mut sim, Kind::Render, program.vm.pml4).unwrap());
        // It waits for something that never comes: MI_SEMAPHORE_WAIT till
        // the data is 1.
        program.write(&mut sim, &[0x0E00_C002, 1, DATA as u32, 0, MI_BATCH_BUFFER_END]);
        let stuck = gt.run(&mut sim, bad, Work::Batch(BATCH), 10_000).unwrap_err();
        assert!(stuck.recovered && stuck.why.contains("it started on its work") && stuck.why.contains("the reset finished"), "{}", stuck.why);
        assert!(sim.what_ran().unwrap().contains("waiting on 0x200000"));
        // One that goes where nothing is.
        let mut batch = Vec::from(store(0x1234_5000, 1));
        batch.push(MI_BATCH_BUFFER_END);
        program.write(&mut sim, &batch);
        let stuck = gt.run(&mut sim, bad, Work::Batch(BATCH), 10_000).unwrap_err();
        assert!(stuck.recovered && stuck.why.contains("a page fault at 0x12345000 in the program's page tables"), "{}", stuck.why);
        assert_eq!((gt.resets(), sim.resets), (2, resets + 2));
        // Both contexts go on, workarounds and all.
        let mut batch = Vec::from(store(DATA, 5));
        batch.push(MI_BATCH_BUFFER_END);
        program.write(&mut sim, &batch);
        for context in [bad, good] {
            sim.write_memory(program.data, 0);
            gt.run(&mut sim, context, Work::Batch(BATCH), SECOND).unwrap();
            assert_eq!(sim.read_memory(program.data), 5);
        }
        nothing_wrong(&sim);
    }

    #[test]
    fn whatever_a_batch_holds_nothing_breaks() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        let contexts = [Kind::Render, Kind::Blitter].map(|kind| gt.context(&mut sim, kind, program.vm.pml4).unwrap());
        let mut finished = 0;
        sim.most_commands = 1000;
        for _ in 0..3000 {
            // Commands' first dwords (MI, 2D and 3D), registers, addresses
            // near what's there, and anything at all.
            let mut batch = Vec::new();
            for _ in 0..random(12) {
                batch.push(match random(5) {
                    0 => (random(64) << 23 | random(6) | random(2) << 22 | random(2) << 21 | random(4) << 14 | random(4) << 18) as u32,
                    1 => [0x5430_0005, 0x7A00_0004, 0x7900_0000, 0x7800_0001, 0x1000_0002, 0x1880_0101][random(6) as usize],
                    2 => (DATA + random(1024) * 4) as u32,
                    3 => random(1 << 32) as u32,
                    _ => 0,
                });
            }
            batch.extend([0, 0, MI_BATCH_BUFFER_END]);
            batch.resize(32, 0);
            program.write(&mut sim, &batch);
            finished += gt.run(&mut sim, contexts[random(2) as usize], Work::Batch(BATCH), 2000).is_ok() as u32;
        }
        // Whatever they did, an ordinary one still runs, and no batch got at
        // what isn't its program's.
        let mut batch = Vec::from(store(DATA, 5));
        batch.push(MI_BATCH_BUFFER_END);
        program.write(&mut sim, &batch);
        for context in contexts {
            sim.write_memory(program.data, 0);
            gt.run(&mut sim, context, Work::Batch(BATCH), SECOND).unwrap();
            assert_eq!(sim.read_memory(program.data), 5);
        }
        assert!(finished > 300 && gt.resets() > 300, "{finished} finished, {} resets", gt.resets());
        nothing_wrong(&sim);
    }

    #[test]
    fn nothing_goes_on_after_a_failed_reset() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        let context = gt.context(&mut sim, Kind::Render, program.vm.pml4).unwrap();
        program.write(&mut sim, &[MI_BATCH_BUFFER_END]);
        sim.hang = true;
        sim.reset_dead = true;
        let stuck = gt.run(&mut sim, context, Work::Batch(BATCH), 10_000).unwrap_err();
        assert!(!stuck.recovered && stuck.why.contains("it never started") && stuck.why.contains("restart the computer"), "{}", stuck.why);
        assert!(gt.dead());
        let runs = sim.runs;
        assert!(gt.run(&mut sim, context, Work::Batch(BATCH), 10_000).is_err());
        assert!(gt.context(&mut sim, Kind::Render, program.vm.pml4).is_none());
        // What the engine may still reach isn't given back.
        let freed = sim.ram.freed;
        gt.end(&mut sim, context);
        assert!(!gt.stop(&mut sim, &mut Vec::new()));
        assert_eq!((sim.runs, sim.ram.freed), (runs, freed));
        nothing_wrong(&sim);
    }

    #[test]
    fn an_engine_that_isnt_ready_isnt_reset() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let program = Program::new(&mut sim);
        let context = gt.context(&mut sim, Kind::Blitter, program.vm.pml4).unwrap();
        program.write(&mut sim, &commands::wait_for_good((BATCH + 2048) as u32));
        let (resets, freed) = (sim.resets, sim.ram.freed);
        sim.never_ready = true;
        let stuck = gt.run(&mut sim, context, Work::Batch(BATCH), 10_000).unwrap_err();
        assert!(!stuck.recovered && stuck.why.contains("so it wasn't reset"), "{}", stuck.why);
        assert!(!gt.stop(&mut sim, &mut Vec::new()));
        assert_eq!((sim.resets, sim.ram.freed), (resets, freed));
        nothing_wrong(&sim);
    }

    #[test]
    fn gives_back_only_what_the_engines_let_go_of() {
        // They don't say that they've forgotten where it was.
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let context = gt.context(&mut sim, Kind::Render, gt.nothing.pml4).unwrap();
        gt.run(&mut sim, context, Work::Commands(&[MI_NOOP]), 10_000).unwrap();
        let freed = sim.ram.freed;
        sim.never_forgets = true;
        gt.end(&mut sim, context);
        assert_eq!(sim.ram.freed, freed);
        let mut lines = Vec::new();
        assert!(!gt.stop(&mut sim, &mut lines));
        assert!(lines.join("\n").contains("it's kept"), "{lines:?}");
        assert_eq!(sim.ram.freed, freed);
        nothing_wrong(&sim);
        // Only the last reset fails.
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let context = gt.context(&mut sim, Kind::Render, gt.nothing.pml4).unwrap();
        gt.run(&mut sim, context, Work::Commands(&[MI_NOOP]), 10_000).unwrap();
        let freed = sim.ram.freed;
        sim.reset_dead = true;
        assert!(!gt.dead() && !gt.stop(&mut sim, &mut Vec::new()));
        assert_eq!(sim.ram.freed, freed);
        nothing_wrong(&sim);
    }

    #[test]
    fn starts_only_if_all_is_well() {
        // The chip doesn't wake.
        let mut sim = Sim::new();
        sim.forcewake_dead = true;
        let mut lines = Vec::new();
        assert!(Gt::start(&mut sim, ROOM, BOTH, &mut lines).is_none());
        assert!(lines[0].contains("didn't wake"), "{lines:?}");
        assert_eq!(sim.runs, 0);
        // The engines take nothing: all is given back.
        let mut sim = Sim::new();
        sim.hang = true;
        let mut lines = Vec::new();
        assert!(Gt::start(&mut sim, ROOM, BOTH, &mut lines).is_none());
        assert!(lines.join("\n").contains("it never started"), "{lines:?}");
        assert_eq!(sim.ram.freed, sim.ram.given);
        assert_eq!(sim.read(FORCEWAKE_RENDER) & FORCEWAKE_KERNEL, 0);
        nothing_wrong(&sim);
        // There's no room in the GGTT.
        let mut sim = Sim::new();
        assert!(Gt::start(&mut sim, Room { from: 512 << 20, size: 520 << 20 }, BOTH, &mut Vec::new()).is_none());
        assert_eq!(sim.runs, 0);
    }

    #[test]
    fn tries_the_engines_out() {
        let mut sim = Sim::new();
        let resets = sim.resets;
        let mut lines = Vec::new();
        let good = try_out(&mut sim, ROOM, &mut lines);
        let text = lines.join("\n");
        eprintln!("{text}");
        assert!(good && text.matches("it stored what it should").count() == 4, "{text}");
        assert!(text.matches("didn't finish within 100 ms (it started on its work)").count() == 2, "{text}");
        // (Before each engine starts, out of each wait, and at the end.)
        assert_eq!(sim.resets - resets, 6, "{text}");
        nothing_wrong(&sim);
        assert_eq!(sim.ram.freed, sim.ram.given);
        // Nothing answers, or a reset fails: it says so and stops.
        for dead in [false, true] {
            let mut sim = Sim::new();
            sim.hang = true;
            sim.reset_dead = dead;
            let mut lines = Vec::new();
            assert!(!try_out(&mut sim, ROOM, &mut lines), "{lines:?}");
            nothing_wrong(&sim);
        }
    }

    #[test]
    fn the_simulator_sees_what_would_go_wrong() {
        let mut sim = Sim::new();
        let mut gt = start(&mut sim);
        let mut program = Program::new(&mut sim);
        let context = gt.context(&mut sim, Kind::Render, program.vm.pml4).unwrap();
        program.write(&mut sim, &[MI_BATCH_BUFFER_END]);
        gt.run(&mut sim, context, Work::Batch(BATCH), SECOND).unwrap();
        nothing_wrong(&sim);
        // Pages given back with their translations still held.
        program.vm.unbind(&mut sim, BATCH, 1);
        sim.free(program.batch, 1);
        assert!(sim.errors.remove(0).contains("which an engine may still reach"));
        gt.forget(&mut sim);
        sim.free(program.batch, 1);
        nothing_wrong(&sim);
        // A workaround gone.
        program.vm.bind(&mut sim, BATCH, &[program.batch], ppgtt::WRITE_BACK).unwrap();
        sim.write(ROW_CHICKEN4, masked_disable(DISABLE_TDL_PUSH));
        gt.run(&mut sim, context, Work::Batch(BATCH), SECOND).unwrap();
        assert!(sim.errors.remove(0).contains("register 0xe48c is 0x0"));
        sim.write(ROW_CHICKEN4, masked_enable(DISABLE_TDL_PUSH));
        // A batch with no invalidation before it.
        let bare = [commands::start_batch(BATCH).as_slice(), &[MI_NOOP]].concat();
        gt.engines[0].kind = Kind::Render;
        let mut taken = gt.contexts.remove(&context).unwrap();
        let fence = taken.gpu(FENCE);
        let ring = [bare.as_slice(), &commands::render_flush_then_store(fence, taken.fence + 2)].concat();
        gt.submit(&mut sim, 0, &mut taken, &ring);
        gt.finish(&mut sim, 0, &taken, SECOND).unwrap();
        assert!(sim.errors.remove(0).contains("old translations and caches"));
        // A fence before the flush.
        let mut early = commands::render_invalidate();
        early.extend(commands::start_batch(BATCH));
        early.extend(&commands::render_flush_then_store(fence, taken.fence + 2)[6..]);
        if early.len() % 2 != 0 {
            early.push(MI_NOOP);
        }
        gt.submit(&mut sim, 0, &mut taken, &early);
        gt.finish(&mut sim, 0, &taken, SECOND).unwrap();
        assert!(sim.errors.remove(0).contains("still in the caches"));
        nothing_wrong(&sim);
    }
}
