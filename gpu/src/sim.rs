//! A simulated Gen12 GPU, for the tests and for the render node
//! (`node`) to answer from while no real chip runs programs' work. Its
//! registers sleep unless their
//! forcewake domain is awake (reading 0 and dropping writes, as the real
//! chip does); masked registers, forcewake acknowledgements, ring stopping
//! and resets behave as i915 expects. It has a blitter that takes a context
//! through its execlist submit queue, loads it from the context image
//! (walking the image's MI_LOAD_REGISTER_IMMs), and runs its ring:
//! MI_NOOP, MI_STORE_DWORD_IMM, MI_FLUSH_DW with a store, and XY_COLOR_BLT
//! through the context's 4-level page tables, writing the context status
//! as it goes. And it walks a program's batch ([`Sim::run_batch`]) as a command
//! streamer does: every command's length, chained and nested batches,
//! stores, each address through the page tables; it draws nothing.
//!
//! Memory is behind [`Ram`]. The tests' ([`CachedRam`]) has a processor
//! cache in front of it, so a missing flush shows: the GPU reading what the
//! processor hasn't flushed, or the processor reading an old copy of what
//! the GPU wrote. The kernel's is the computer's own.
//!
//! What a real chip would go wrong on is noted in [`Sim::errors`], and the
//! engine then stops, as a real one would.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::commands::{self, Command};
use crate::forcewake::{self, Domain};
use crate::info::Pci;
use crate::regs::*;
use crate::{Hardware, ggtt, node, ppgtt};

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
}

/// Memory for the tests, with the processor's cache in front of it.
pub struct CachedRam {
    memory: BTreeMap<u64, u32>,
    /// What the processor's cache holds, by dword, and which lines in it
    /// the processor has changed.
    cache: BTreeMap<u64, u32>,
    dirty: BTreeSet<u64>,
    time: u64,
    next_page: u64,
    /// Pages given back.
    pub freed: u32,
    /// Where a flush was missing.
    pub errors: Vec<String>,
}

/// What the processor reads where its cached copy is older than what the
/// GPU wrote.
const OLD_COPY: u32 = 0xBAD0_CAC3;

impl CachedRam {
    pub fn new() -> CachedRam {
        CachedRam { memory: BTreeMap::new(), cache: BTreeMap::new(), dirty: BTreeSet::new(), time: 1_000, next_page: 0x1_0000_0000, freed: 0, errors: Vec::new() }
    }
}

impl Default for CachedRam {
    fn default() -> CachedRam {
        CachedRam::new()
    }
}

impl Ram for CachedRam {
    fn gpu_read(&mut self, address: u64, shared: bool) -> u32 {
        if shared && let Some(&value) = self.cache.get(&address) {
            return value;
        }
        if self.dirty.contains(&(address / 64)) {
            self.errors.push(format!("the GPU read {address:#x}, which the processor hadn't flushed"));
        }
        self.memory.get(&address).copied().unwrap_or(0)
    }

    fn gpu_write(&mut self, address: u64, value: u32, shared: bool) {
        self.memory.insert(address, value);
        if let Some(copy) = self.cache.get_mut(&address) {
            // Past the cache, the processor's copy is now old: reading it
            // would be wrong.
            *copy = if shared { value } else { OLD_COPY };
        }
    }

    fn read(&mut self, address: u64) -> u32 {
        if let Some(&value) = self.cache.get(&address) {
            if value == OLD_COPY {
                self.errors.push(format!("the processor read an old copy of {address:#x}"));
            }
            return value;
        }
        let value = self.memory.get(&address).copied().unwrap_or(0);
        self.cache.insert(address, value);
        value
    }

    fn write(&mut self, address: u64, value: u32) {
        self.cache.insert(address, value);
        self.dirty.insert(address / 64);
    }

    fn flush(&mut self, address: u64, bytes: usize) {
        // (Whole lines, as `clflush` does.)
        let (first, last) = (address / 64, (address + bytes as u64).div_ceil(64));
        let held: Vec<u64> = self.cache.range(first * 64..last * 64).map(|(&at, _)| at).collect();
        for at in held {
            let value = self.cache.remove(&at).unwrap_or(0);
            if self.dirty.contains(&(at / 64)) && value != OLD_COPY {
                self.memory.insert(at, value);
            }
        }
        for line in first..last {
            self.dirty.remove(&line);
        }
    }

    fn allocate(&mut self, pages: usize) -> Option<u64> {
        let start = self.next_page;
        self.next_page += pages as u64 * ggtt::PAGE;
        Some(start)
    }

    fn free(&mut self, _: u64, pages: usize) {
        self.freed += pages as u32;
    }

    fn micros(&mut self) -> u64 {
        self.time += 7;
        self.time
    }
}

pub struct Sim<R: Ram> {
    pub ram: R,
    registers: BTreeMap<u32, u32>,
    ggtt: BTreeMap<u32, u64>,
    /// Forcewake domains whose acknowledgement is held back until the
    /// fallback bit is toggled.
    withheld: BTreeSet<u32>,
    csb_write: u32,
    /// Acknowledgements to hold back.
    pub forcewake_drops: u32,
    /// No acknowledgement ever comes.
    pub forcewake_dead: bool,
    /// Every register reads all ones.
    pub absent: bool,
    /// The blitter never takes the context.
    pub hang: bool,
    /// The blitter refuses XY_COLOR_BLT.
    pub reject_blits: bool,
    pub runs: u32,
    pub resets: u32,
    /// What a real chip would have gone wrong on (or a programming error
    /// it wouldn't tell of).
    pub errors: Vec<String>,
}

const MASKED: &[u32] = &[
    FORCEWAKE_GT,
    FORCEWAKE_RENDER,
    BLITTER_BASE + RING_MI_MODE,
    BLITTER_BASE + RING_MODE,
    BLITTER_BASE + RING_RESET_CTL,
    BLITTER_BASE + RING_CSB_POINTERS,
];

const RENDER_TIMESTAMP: u32 = RENDER_BASE + RING_TIMESTAMP;
const RENDER_TIMESTAMP_UDW: u32 = RENDER_BASE + RING_TIMESTAMP_UDW;

/// What a batch did.
#[derive(Default)]
pub struct Ran {
    /// How many commands ran, and how often each.
    pub commands: u32,
    pub counts: BTreeMap<&'static str, u32>,
}

impl Ran {
    /// How many commands there were, and which, the most frequent first.
    pub fn text(&self) -> String {
        let mut counts: Vec<(&str, u32)> = self.counts.iter().map(|(&name, &count)| (name, count)).collect();
        counts.sort_by_key(|&(_, count)| core::cmp::Reverse(count));
        let names: Vec<String> = counts.iter().map(|(name, count)| format!("{count} {name}")).collect();
        format!("{} commands ({})", self.commands, names.join(", "))
    }
}

/// Why a batch stopped: what a real chip would hang on.
#[derive(Debug)]
pub struct Stuck {
    /// The command's GPU address.
    pub at: u64,
    pub why: String,
}

/// The most commands a batch may run before it counts as hung.
const MOST_COMMANDS: u32 = 4_000_000;
/// How deep batches nest: one inside another (the "second level").
const MOST_NESTED: usize = 2;

/// Whether the GPU reaches a page with cache setting `pat` through the
/// cache it shares with the processor.
fn shares_cache(pat: u32) -> bool {
    ppgtt::PAT[pat as usize] == PAT_WB
}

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
            csb_write: 0,
            forcewake_drops: 0,
            forcewake_dead: false,
            absent: false,
            hang: false,
            reject_blits: false,
            runs: 0,
            resets: 0,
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
            (PLANE_A_CONTROL, 1 << 31),
            (PLANE_A_STRIDE, 7680 / 64),
            (PLANE_A_SURFACE, 0),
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

    fn awake(&self, domain: Domain) -> bool {
        let request = match domain {
            Domain::Gt => FORCEWAKE_GT,
            Domain::Render => FORCEWAKE_RENDER,
            _ => return false,
        };
        self.raw(request) & (FORCEWAKE_KERNEL | FORCEWAKE_KERNEL_FALLBACK) != 0
    }

    fn reachable(&self, register: u32) -> bool {
        // The forcewake registers themselves always answer.
        register == FORCEWAKE_GT || register == FORCEWAKE_RENDER || forcewake::domain_of(register).is_none_or(|domain| self.awake(domain))
    }

    fn raw(&self, register: u32) -> u32 {
        self.registers.get(&register).copied().unwrap_or(0)
    }

    fn wrong(&mut self, what: String) {
        if self.errors.len() < 100 {
            self.errors.push(what);
        }
    }

    // The GPU's side of memory.

    fn translate_ggtt(&self, address: u64) -> Option<u64> {
        let entry = self.ggtt.get(&((address / ggtt::PAGE) as u32)).copied().unwrap_or(0);
        (entry & ggtt::PRESENT != 0).then(|| (entry & !0xFFF) + address % ggtt::PAGE)
    }

    /// Where `address` goes in the page tables at `pml4`, as the GPU walks
    /// them, and the page's cache setting (its PAT index).
    pub fn walk(&mut self, pml4: u64, address: u64) -> Option<(u64, u32)> {
        let mut table = pml4;
        let mut pat = 0;
        for (level, index) in ppgtt::indices(address).into_iter().enumerate() {
            let at = table + index as u64 * 8;
            let entry = self.ram.gpu_read(at, false) as u64 | (self.ram.gpu_read(at + 4, false) as u64) << 32;
            if entry & ppgtt::PRESENT == 0 || entry & ppgtt::WRITABLE == 0 {
                return None;
            }
            if level == 3 {
                pat = ppgtt::pat_of(entry);
            }
            table = entry & 0x3FFF_FFFF_F000;
        }
        Some((table + address % ggtt::PAGE, pat))
    }

    // Programs' batches.

    /// Runs the batch at `address` in the page tables at `pml4`, as the
    /// render engine's command streamer goes over it: every command is
    /// known and its length right, every address it uses is mapped, its
    /// stores happen. Nothing is drawn: 3D state and draws are passed over.
    pub fn run_batch(&mut self, pml4: u64, address: u64) -> Result<Ran, Stuck> {
        let mut ran = Ran::default();
        let mut at = address;
        let mut returns: Vec<u64> = Vec::new();
        let mut registers: BTreeMap<u32, u32> = BTreeMap::new();
        // The page being read, so each command isn't a walk of its own.
        let mut page: Option<(u64, u64, bool)> = None;
        loop {
            let stuck = |why: String| Stuck { at, why };
            let mut fetch = |sim: &mut Sim<R>, n: u32| -> Result<u32, Stuck> {
                let from = at + n as u64 * 4;
                let (base, shared) = match page {
                    Some((of, base, shared)) if of == from / ggtt::PAGE => (base, shared),
                    _ => {
                        let (base, pat) = sim.walk(pml4, from & !0xFFF).ok_or_else(|| stuck(format!("nothing is bound at {from:#x}, where the batch goes on")))?;
                        page = Some((from / ggtt::PAGE, base, shares_cache(pat)));
                        (base, shares_cache(pat))
                    }
                };
                Ok(sim.ram.gpu_read(base + from % ggtt::PAGE, shared))
            };
            if at % 4 != 0 {
                return Err(stuck(format!("a batch isn't at a multiple of 4 bytes: {at:#x}")));
            }
            let head = fetch(self, 0)?;
            let Some(Command { name, length }) = commands::decode(head) else {
                return Err(stuck(format!("{head:#010x} isn't a command")));
            };
            ran.commands += 1;
            *ran.counts.entry(name).or_insert(0) += 1;
            if ran.commands > MOST_COMMANDS {
                return Err(stuck(format!("the batch hasn't ended after {MOST_COMMANDS} commands")));
            }
            // The dwords a store or a jump is made of.
            let mut dwords = [head, 0, 0, 0, 0, 0];
            for n in 1..length.min(6) {
                dwords[n as usize] = fetch(self, n)?;
            }
            let address_at = |n: usize| (dwords[n] as u64 | (dwords[n + 1] as u64) << 32) & 0xFFFF_FFFF_FFFF;
            let (mut stores, mut next): (Vec<(u64, u32)>, u64) = (Vec::new(), at + length as u64 * 4);
            const USE_GGTT: u32 = 1 << 22;
            // A program's batch may not reach the GGTT, which holds the
            // kernel's pages.
            let privileged = match name {
                "MI_STORE_DATA_IMM" | "MI_STORE_REGISTER_MEM" | "MI_LOAD_REGISTER_MEM" | "MI_COPY_MEM_MEM" | "MI_ATOMIC" | "MI_SEMAPHORE_WAIT" => head & USE_GGTT != 0,
                "MI_FLUSH_DW" => head >> 14 & 3 != 0 && dwords[1] & 1 << 2 != 0,
                "PIPE_CONTROL" => dwords[1] >> 14 & 3 != 0 && dwords[1] & 1 << 24 != 0,
                "MI_BATCH_BUFFER_START" => head & 1 << 8 == 0,
                _ => false,
            };
            if privileged {
                return Err(stuck(format!("{name} uses the GGTT, which a program's batch may not")));
            }
            match name {
                "MI_BATCH_BUFFER_END" => match returns.pop() {
                    Some(back) => next = back,
                    None => return Ok(ran),
                },
                "MI_BATCH_BUFFER_START" => {
                    if head & 1 << 22 != 0 {
                        if returns.len() >= MOST_NESTED {
                            return Err(stuck(format!("batches nested more than {MOST_NESTED} deep")));
                        }
                        returns.push(next);
                    }
                    next = address_at(1) & !3;
                }
                "MI_STORE_DATA_IMM" => {
                    stores.extend((3..length).map(|n| (address_at(1) + (n as u64 - 3) * 4, n)));
                    for store in &mut stores {
                        store.1 = fetch(self, store.1)?;
                    }
                }
                "MI_FLUSH_DW" if head >> 14 & 3 != 0 => {
                    let time = self.timestamp();
                    let value = if head >> 14 & 3 == 1 { dwords[3] as u64 | (dwords[4] as u64) << 32 } else { time };
                    let to = address_at(1) & !7;
                    stores.extend([(to, value as u32), (to + 4, (value >> 32) as u32)]);
                }
                "PIPE_CONTROL" if dwords[1] >> 14 & 3 != 0 => {
                    let time = self.timestamp();
                    let value = match dwords[1] >> 14 & 3 {
                        1 => dwords[4] as u64 | (dwords[5] as u64) << 32,
                        // (The depth count: nothing was drawn.)
                        2 => 0,
                        _ => time,
                    };
                    let to = address_at(2) & !7;
                    stores.extend([(to, value as u32), (to + 4, (value >> 32) as u32)]);
                }
                "MI_LOAD_REGISTER_IMM" => {
                    for pair in 0..(length - 1) / 2 {
                        let (register, value) = (fetch(self, 1 + pair * 2)?, fetch(self, 2 + pair * 2)?);
                        registers.insert(register & 0x7F_FFFC, value);
                    }
                }
                "MI_LOAD_REGISTER_REG" => {
                    let value = registers.get(&(dwords[1] & 0x7F_FFFC)).copied().unwrap_or(0);
                    registers.insert(dwords[2] & 0x7F_FFFC, value);
                }
                "MI_LOAD_REGISTER_MEM" => {
                    let from = address_at(2);
                    let (physical, pat) = self.walk(pml4, from).ok_or_else(|| stuck(format!("{name} reads {from:#x}, where nothing is bound")))?;
                    let value = self.ram.gpu_read(physical & !3, shares_cache(pat));
                    registers.insert(dwords[1] & 0x7F_FFFC, value);
                }
                "MI_STORE_REGISTER_MEM" => {
                    let value = match dwords[1] & 0x7F_FFFC {
                        RENDER_TIMESTAMP => self.timestamp() as u32,
                        RENDER_TIMESTAMP_UDW => (self.timestamp() >> 32) as u32,
                        register => registers.get(&register).copied().unwrap_or(0),
                    };
                    stores.push((address_at(2), value));
                }
                "MI_COPY_MEM_MEM" => {
                    let from = dwords[3] as u64 | (dwords[4] as u64 & 0xFFFF) << 32;
                    let (physical, pat) = self.walk(pml4, from).ok_or_else(|| stuck(format!("{name} reads {from:#x}, where nothing is bound")))?;
                    let value = self.ram.gpu_read(physical & !3, shares_cache(pat));
                    stores.push((address_at(1), value));
                }
                // (For a register: iris waits so for 0x4208, once it's asked
                // for what's known of compressed pictures to be forgotten.
                // Here that's done at once.)
                "MI_SEMAPHORE_WAIT" if head & 1 << 16 != 0 => {}
                "MI_SEMAPHORE_WAIT" => {
                    let from = address_at(2);
                    let (physical, pat) = self.walk(pml4, from).ok_or_else(|| stuck(format!("{name} reads {from:#x}, where nothing is bound")))?;
                    let (seen, wanted) = (self.ram.gpu_read(physical & !3, shares_cache(pat)), dwords[1]);
                    let holds = match head >> 12 & 7 {
                        0 => seen > wanted,
                        1 => seen >= wanted,
                        2 => seen < wanted,
                        3 => seen <= wanted,
                        4 => seen == wanted,
                        _ => seen != wanted,
                    };
                    if !holds {
                        return Err(stuck(format!("waiting on {from:#x} for good: it's {seen:#x}, not what {wanted:#x} asks")));
                    }
                }
                _ => {}
            }
            for (to, value) in stores {
                let (physical, pat) = self.walk(pml4, to).ok_or_else(|| stuck(format!("{name} writes to {to:#x}, where nothing is bound")))?;
                self.ram.gpu_write(physical & !3, value, shares_cache(pat));
            }
            at = next;
        }
    }

    /// The command streamer's timestamp: 19.2 MHz.
    fn timestamp(&mut self) -> u64 {
        self.ram.micros() * 192 / 10
    }

    // The blitter.

    fn engine(&self, offset: u32) -> u32 {
        self.raw(BLITTER_BASE + offset)
    }

    fn set_engine(&mut self, offset: u32, value: u32) {
        self.registers.insert(BLITTER_BASE + offset, value);
    }

    fn context_status(&mut self, low: u32, high: u32) {
        self.csb_write = (self.csb_write + 1) % CSB_ENTRIES;
        let Some(page) = self.translate_ggtt(self.engine(RING_HWS_PGA) as u64) else {
            return self.wrong(String::from("the status page isn't in the GGTT"));
        };
        self.ram.gpu_write(page + (STATUS_PAGE_CSB + 2 * self.csb_write) as u64 * 4, low, false);
        self.ram.gpu_write(page + (STATUS_PAGE_CSB + 2 * self.csb_write + 1) as u64 * 4, high, false);
        self.ram.gpu_write(page + STATUS_PAGE_CSB_WRITE as u64 * 4, self.csb_write, false);
    }

    /// The blitter stops where it is, for good, its error status saying
    /// `bits`.
    fn stop(&mut self, bits: u32) {
        let esr = self.engine(RING_ESR);
        self.set_engine(RING_ESR, esr | bits);
        self.set_engine(RING_IPEHR, 0);
    }

    /// Runs what the execlist submit queue holds.
    fn submit(&mut self) {
        if self.hang {
            return;
        }
        if let Err(why) = self.run_context() {
            self.wrong(format!("the blitter: {why}"));
            self.stop(1);
        }
    }

    fn run_context(&mut self) -> Result<(), String> {
        let check = |right: bool, what: &str| if right { Ok(()) } else { Err(String::from(what)) };
        let descriptor = self.engine(RING_EXECLIST_SQ) as u64 | (self.engine(RING_EXECLIST_SQ + 4) as u64) << 32;
        check(self.engine(RING_EXECLIST_SQ + 8) | self.engine(RING_EXECLIST_SQ + 12) == 0, "port 1 should be empty")?;
        check(descriptor & 1 == 1, "the descriptor isn't valid")?;
        check((descriptor >> 3) & 3 == 3, "the descriptor doesn't ask for 4-level addressing")?;
        check((descriptor >> 61) & 7 == COPY_ENGINE_CLASS as u64, "the descriptor is for another engine")?;
        check(self.engine(RING_MODE) & DISABLE_LEGACY_MODE != 0, "execlists aren't on")?;
        check(self.engine(RING_MI_MODE) & STOP_RING == 0, "the ring is stopped")?;
        let id = ((descriptor >> 37) & 0x7FF) as u32;
        let pointers = self.engine(RING_CSB_POINTERS);
        self.csb_write = pointers & 0xF;

        // Load the context: walk its image as the engine does.
        let image = self.translate_ggtt(descriptor & 0xFFFF_F000).ok_or("the context isn't in the GGTT")?;
        let state = image + ggtt::PAGE;
        let mut loaded = BTreeMap::new();
        let mut at = 0;
        loop {
            let dword = self.ram.gpu_read(state + at * 4, false);
            at += 1;
            match dword >> 23 {
                0 => {}
                0x0A => break,
                0x22 => {
                    check(dword & (1 << 19) != 0, "the context's registers aren't relative to the engine")?;
                    for _ in 0..((dword & 0xFF) + 1) / 2 {
                        let register = self.ram.gpu_read(state + at * 4, false);
                        let value = self.ram.gpu_read(state + at * 4 + 4, false);
                        check(register & !0xFFF == BLITTER_BASE, "the context has another engine's register")?;
                        loaded.insert(register - BLITTER_BASE, value);
                        at += 2;
                    }
                }
                _ => return Err(format!("the context image has {dword:#x} at dword {}", at - 1)),
            }
            check(at < 1024, "the context image doesn't end")?;
        }
        let get = |offset: u32| loaded.get(&offset).copied().unwrap_or(0);
        check(get(0x244) & 0x9 == 0x9, "the context should have restore inhibit, and no switching mid-command")?;
        check(get(RING_CTL) & RING_VALID != 0, "the context's ring isn't valid")?;
        let size = (get(RING_CTL) & 0x1F_F000) + 4096;
        let (start, mut head, tail) = (get(RING_START), get(RING_HEAD), get(RING_TAIL));
        check(tail % 8 == 0, "the tail isn't a multiple of 8 bytes")?;
        let pml4 = (get(0x274) as u64) << 32 | get(0x270) as u64;
        self.runs += 1;
        self.context_status(1 | id << 15, 0x7FF << 15);

        let ring = |sim: &mut Sim<R>, offset: u32| {
            let address = sim.translate_ggtt((start + offset % size) as u64).ok_or("the ring isn't in the GGTT")?;
            Ok::<u32, String>(sim.ram.gpu_read(address, false))
        };
        while head != tail {
            let command = ring(self, head)?;
            let length = match command >> 29 {
                0 => match (command >> 23) & 0x3F {
                    0x00 => 1,
                    0x20 => {
                        check(command & 1 << 22 != 0, "a store to the GGTT should say so")?;
                        let address = ring(self, head + 4)? as u64 | (ring(self, head + 8)? as u64) << 32;
                        let value = ring(self, head + 12)?;
                        let target = self.translate_ggtt(address).ok_or("a store outside the GGTT")?;
                        self.ram.gpu_write(target, value, false);
                        (command & 0xFF) + 2
                    }
                    0x26 => {
                        let address = ring(self, head + 4)?;
                        if (command >> 14) & 3 == 1 {
                            check(address & 4 != 0, "MI_FLUSH_DW's store should use the GGTT")?;
                            check(address & 1 << 5 == 0, "MI_FLUSH_DW's store address has bit 5 set")?;
                            let target = self.translate_ggtt((address & !7) as u64).ok_or("a store outside the GGTT")?;
                            let value = ring(self, head + 12)?;
                            self.ram.gpu_write(target, value, false);
                        }
                        (command & 0x3F) + 2
                    }
                    opcode => return Err(format!("MI opcode {opcode:#x}")),
                },
                2 if (command >> 22) & 0x7F == 0x50 => {
                    if self.reject_blits {
                        self.stop(1);
                        return Ok(());
                    }
                    let mut dwords = [0; 6];
                    for (n, dword) in dwords.iter_mut().enumerate() {
                        *dword = ring(self, head + 4 + n as u32 * 4)?;
                    }
                    let [setup, top_left, bottom_right, low, high, color] = dwords;
                    check(setup >> 24 & 3 == 3, "not 32-bit pixels")?;
                    check(setup >> 16 & 0xFF == 0xF0, "not a colour copy")?;
                    let pitch = (setup & 0xFFFF) as u64;
                    let address = low as u64 | (high as u64) << 32;
                    for y in (top_left >> 16)..(bottom_right >> 16) {
                        for x in (top_left & 0xFFFF)..(bottom_right & 0xFFFF) {
                            let at = address + y as u64 * pitch + x as u64 * 4;
                            let Some((target, pat)) = self.walk(pml4, at) else {
                                self.stop(1 << 4);
                                return Err(format!("page fault at {at:#x}"));
                            };
                            check(pat == ppgtt::UNCACHED, "the picture isn't uncached, as the driver means it to be")?;
                            self.ram.gpu_write(target, color, false);
                        }
                    }
                    (command & 0xFF) + 2
                }
                _ => return Err(format!("command {command:#x}")),
            };
            head = (head + length * 4) % size;
        }
        self.set_engine(RING_HEAD, head);
        self.set_engine(RING_TAIL, tail);
        // Save the ring's state into the image, and say the context is done.
        self.ram.gpu_write(state + crate::context::RING_HEAD as u64 * 4, head, false);
        self.context_status(0x7FF << 15, id << 15);
        Ok(())
    }
}

impl<R: Ram> Hardware for Sim<R> {
    fn read(&mut self, offset: u32) -> u32 {
        if self.absent {
            return u32::MAX;
        }
        match offset {
            FORCEWAKE_ACK_GT | FORCEWAKE_ACK_RENDER => {
                let request = if offset == FORCEWAKE_ACK_GT { FORCEWAKE_GT } else { FORCEWAKE_RENDER };
                let mut ack = self.raw(request) & 0xFFFF;
                if self.forcewake_dead {
                    ack = 0;
                } else if self.withheld.contains(&request) {
                    ack &= !FORCEWAKE_KERNEL;
                }
                ack
            }
            GDRST => 0,
            RPSTAT1 => {
                if self.awake(Domain::Gt) {
                    84 << 11
                } else {
                    0
                }
            }
            _ if !self.reachable(offset) => 0,
            RENDER_TIMESTAMP => self.timestamp() as u32,
            RENDER_TIMESTAMP_UDW => (self.timestamp() >> 32) as u32,
            _ if offset == BLITTER_BASE + RING_MI_MODE => {
                let mode = self.raw(offset);
                if mode & STOP_RING != 0 { mode | MODE_IDLE } else { mode }
            }
            _ if offset == BLITTER_BASE + RING_RESET_CTL => {
                let control = self.raw(offset);
                if control & RESET_REQUEST != 0 { control | RESET_READY } else { control }
            }
            _ => self.raw(offset),
        }
    }

    fn write(&mut self, offset: u32, value: u32) {
        if self.absent || !self.reachable(offset) {
            return;
        }
        let value = if MASKED.contains(&offset) {
            let mask = value >> 16;
            (self.raw(offset) & !mask) | (value & mask)
        } else {
            value
        };
        if offset == FORCEWAKE_GT || offset == FORCEWAKE_RENDER {
            let before = self.raw(offset);
            if value & FORCEWAKE_KERNEL != 0 && before & FORCEWAKE_KERNEL == 0 && self.forcewake_drops > 0 {
                self.forcewake_drops -= 1;
                self.withheld.insert(offset);
            }
            if value & FORCEWAKE_KERNEL_FALLBACK != 0 || value & FORCEWAKE_KERNEL == 0 {
                self.withheld.remove(&offset);
            }
        }
        if offset == GDRST {
            if value & GDRST_BLITTER != 0 {
                self.resets += 1;
                let engine: Vec<u32> = self.registers.range(BLITTER_BASE..BLITTER_BASE + 0x1000).map(|(&r, _)| r).collect();
                for register in engine {
                    self.registers.remove(&register);
                }
            }
            return;
        }
        if offset == BLITTER_BASE + RING_EIR {
            // Writing ones clears.
            let eir = self.raw(offset);
            self.registers.insert(offset, eir & !value);
            return;
        }
        self.registers.insert(offset, value);
        if offset == BLITTER_BASE + RING_EXECLIST_CONTROL && value & EXECLIST_LOAD != 0 {
            self.submit();
        }
    }

    fn read_ggtt(&mut self, index: u32) -> u64 {
        self.ggtt.get(&index).copied().unwrap_or(0)
    }

    fn write_ggtt(&mut self, index: u32, entry: u64) {
        self.ggtt.insert(index, entry);
    }

    fn micros(&mut self) -> u64 {
        self.ram.micros()
    }

    fn allocate(&mut self, pages: usize) -> Option<u64> {
        self.ram.allocate(pages)
    }

    fn free(&mut self, address: u64, pages: usize) {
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
}

impl<R: Ram> node::Runner for Sim<R> {
    fn run(&mut self, batch: node::Batch) -> Result<String, String> {
        match self.run_batch(batch.pml4, batch.address) {
            Ok(ran) => Ok(ran.text()),
            Err(stuck) => Err(format!("at {:#x}, {}", stuck.at, stuck.why)),
        }
    }
}
