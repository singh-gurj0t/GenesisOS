//! Equal pages of Linux programs' memory, kept once. Wine reads each DLL
//! into every process's own memory (its sections aren't on whole pages in
//! the file, so the page cache's pages can't be used), and programs keep
//! many pages of zeros: so programs running together have a lot of the
//! same pages, each with a copy. A thread of the kernel's looks for them
//! and keeps one, read-only, in all of them; whoever writes to it gets a
//! copy of its own first, as with a page shared after `fork` (see
//! `Process::linux_fill`).
//!
//! It goes round and round the memory of every Linux program, a page table
//! at a time (`look_at`), in small steps with rests between them, more
//! often as memory runs short, and otherwise only while a processor has
//! nothing to do (`Pace`). Each page gets a checksum, kept with its frame
//! until the page is written again (the processor marks its entry in the
//! page table DIRTY then), so a page nobody writes to is read only once. A
//! page that changed each time it was looked at is looked at less and less.
//!
//! A page whose checksum some other page had too (`Twice`), or that a page
//! already kept has (`Table`), may be equal to it, which only comparing
//! both whole can tell; and nobody may write to either meanwhile:
//! 1. The page is made read-only (WATCHED), and every core running the
//!    program forgets it was writable. Whoever writes to it after that
//!    faults, and `linux_fill` takes the mark off: so if the mark's still
//!    there later, nothing was written in between, by a program's thread or
//!    by the kernel for it (which writes through the same page tables, or
//!    with the program's memory locked).
//! 2. It's compared with the page kept, with no locks held.
//! 3. With the program's memory locked, and the mark still there, the
//!    entry is made to point at the page kept. Its own frame is freed only
//!    once every core has forgotten it.
//! With no page kept yet, it becomes that itself, and the next one equal to
//! it finds it.
//!
//! What's kept has a share of each frame in `Table` too (see
//! `memory::keep_frame`): a page nobody has any more goes back at once when
//! memory's short (`shrink`), or with the next round, and one that only one
//! program has after two rounds is just its own again.
//!
//! Only frames that one program has, once, are looked at: never the page
//! cache's (which change with the file), memory shared on purpose, or what
//! a program and its copy still share. Genesis's own programs' memory isn't.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};

use common::layout::PAGE_SIZE;
use common::paging::{self, ADDRESS, BORROWED, COPY_ON_WRITE, DIRTY, HASHED, PRESENT, SHARED, WATCHED, WRITABLE};

use super::Process;
use crate::linux::processes;
use crate::memory::{self, KernelFrames};
use crate::sync::Mutex;
use crate::{cpu, scheduler};

/// Pages a step reads at most (2 MiB: a page table's), and so how long it
/// takes at most: about a millisecond.
const STEP: u64 = 512;

/// How fast to go.
struct Pace {
    /// How long to rest after a step, for each moment it took: so 9 is at
    /// most a tenth of one processor's time.
    rests: u64,
    /// How long to rest between rounds, at first, and at most, after rounds
    /// that found next to nothing (milliseconds).
    round_rest: u64,
    longest_rest: u64,
    /// Only while no thread waits for a processor.
    only_idle: bool,
    /// A page is worth keeping once at once, not only when it stayed the
    /// same for a round.
    eager: bool,
}

/// Memory is plentiful (half of it free, or more), getting less, or short
/// (an eighth free, or less).
const PLENTY: Pace = Pace { rests: 19, round_rest: 10_000, longest_rest: 120_000, only_idle: true, eager: false };
const LESS: Pace = Pace { rests: 9, round_rest: 2_000, longest_rest: 15_000, only_idle: false, eager: false };
const SHORT: Pace = Pace { rests: 1, round_rest: 200, longest_rest: 2_000, only_idle: false, eager: true };
/// A program waits for memory.
const WAITED_FOR: Pace = Pace { rests: 0, round_rest: 0, longest_rest: 0, ..SHORT };
/// A program asked for it (`madvise`).
const ASKED_FOR: Pace = Pace { round_rest: 100, longest_rest: 100, ..LESS };

fn pace() -> &'static Pace {
    let ram = memory::stats();
    if WANTED.load(Relaxed) {
        &WAITED_FOR
    } else if ram.free < ram.total / 8 {
        &SHORT
    } else if ASKED.load(Relaxed) > 0 {
        &ASKED_FOR
    } else if ram.free < ram.total / 2 {
        &LESS
    } else {
        &PLENTY
    }
}

/// A program waits for memory, till a round is done; how many were done so,
/// and when the last was (in ticks).
static WANTED: AtomicBool = AtomicBool::new(false);
static WANTED_ROUNDS: AtomicU64 = AtomicU64::new(0);
static LAST_WANTED: AtomicU64 = AtomicU64::new(0);
/// How long after such a round another isn't worth waiting for.
const WANTED_AGAIN: u64 = 10 * crate::interrupts::TIMER_HZ;
/// How many rounds are still to be done soon, as a program asked.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// The thread, to wake it early (plus one; 0 before it's there).
static THREAD: AtomicU64 = AtomicU64::new(0);

/// What there is to say of it (`stats`).
static KEPT: AtomicU64 = AtomicU64::new(0);
static SAVED: AtomicU64 = AtomicU64::new(0);
static ROUNDS: AtomicU64 = AtomicU64::new(0);
static READ: AtomicU64 = AtomicU64::new(0);
static CYCLES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub struct Stats {
    /// Pages kept once for several, and how many more there would be.
    pub kept: u64,
    pub saved: u64,
    /// Rounds of every program's memory so far, pages read, and how long all
    /// of it took on a processor, in microseconds.
    pub rounds: u64,
    pub read: u64,
    pub time: u64,
}

pub fn stats() -> Stats {
    Stats {
        kept: KEPT.load(Relaxed),
        saved: SAVED.load(Relaxed),
        rounds: ROUNDS.load(Relaxed),
        read: READ.load(Relaxed),
        time: CYCLES.load(Relaxed) / cpu::cycle_counter_mhz(),
    }
}

/// A program says it has pages others have too (`madvise`): the next rounds
/// come soon (what stayed the same is known only with the second).
pub fn asked() {
    ASKED.store(3, Relaxed);
    wake();
}

/// A program waits for memory: a round is wanted at once, with no rests.
/// Returns what to ask `had` with whether it's been done.
pub fn want() -> u64 {
    let done = WANTED_ROUNDS.load(SeqCst);
    if done > 0 && crate::interrupts::ticks() < LAST_WANTED.load(SeqCst) + WANTED_AGAIN {
        return done;
    }
    WANTED.store(true, SeqCst);
    wake();
    done + 1
}

pub fn had(round: u64) -> bool {
    WANTED_ROUNDS.load(SeqCst) >= round
}

/// The round that was wanted is done, or there's nothing to do one with.
fn done_as_wanted() {
    LAST_WANTED.store(crate::interrupts::ticks(), SeqCst);
    WANTED_ROUNDS.fetch_add(1, SeqCst);
    WANTED.store(false, SeqCst);
}

fn wake() {
    if let Some(thread) = THREAD.load(Relaxed).checked_sub(1) {
        scheduler::wake(thread as usize);
    }
}

pub fn start() {
    if let Some(thread) = scheduler::spawn("equal pages", |_| work(), 0) {
        THREAD.store(thread as u64 + 1, Relaxed);
        scheduler::detach(thread);
    }
}

/// Every Linux program there is.
fn programs() -> Vec<Weak<Process>> {
    let running = processes::all().into_iter().filter(|entry| entry.ended.is_none());
    running.filter_map(|entry| scheduler::process_of(entry.thread)).filter(|process| process.linux.is_some()).map(|process| Arc::downgrade(&process)).collect()
}

fn rest(milliseconds: u64) {
    scheduler::block_for(Some(crate::interrupts::ticks() + milliseconds * crate::interrupts::TIMER_HZ / 1000 + 1));
}

fn work() {
    let mut round: Option<Round> = None;
    let mut pause = 0;
    loop {
        let programs = programs();
        if programs.is_empty() && round.take().is_some() {
            // Nobody has any of it any more.
            forget_all();
        }
        if round.is_none() && !programs.is_empty() {
            round = Round::new();
        }
        let Some(this) = &mut round else {
            // Nothing to look at (or no memory for its notes, just now).
            if WANTED.load(SeqCst) {
                done_as_wanted();
            }
            pause = 0;
            rest(2_000);
            continue;
        };
        let (before, wanted) = (SAVED.load(Relaxed), WANTED.load(SeqCst));
        for program in &programs {
            this.look_through(program);
        }
        this.finish();
        if wanted {
            done_as_wanted();
        }
        let _ = ASKED.try_update(Relaxed, Relaxed, |rounds| rounds.checked_sub(1));
        // Rests get longer while rounds find next to nothing new.
        let found = SAVED.load(Relaxed).saturating_sub(before);
        let pace = pace();
        pause = if found > 256 { pace.round_rest } else { (pause * 2).clamp(pace.round_rest, pace.longest_rest) };
        // (Looking now and then whether memory runs short meanwhile, or
        // there are more programs.)
        let mut rested = 0;
        while rested < pause {
            let piece = (pause - rested).min(1_000);
            rest(piece);
            rested += piece;
            let now = self::pace();
            if rested >= now.longest_rest || (rested >= now.round_rest && self::programs().len() > programs.len()) {
                break;
            }
        }
    }
}

/// A page's checksum, of its 512 words: 29 bits (what's left of a frame's
/// note counts how often the page had changed). Four words at a time, each
/// in a sum of its own, so the processor works on all four at once.
fn checksum(frame: u64) -> u32 {
    const MIX: [u64; 4] = [0x9E37_79B9_7F4A_7C15, 0xC2B2_AE3D_27D4_EB4F, 0x1656_67B1_9E37_79F9, 0xD6E8_FEB8_6659_FD93];
    let words = words(frame);
    let mut sums = MIX;
    for four in words.chunks_exact(4) {
        for i in 0..4 {
            sums[i] = (sums[i] ^ four[i].load(Relaxed)).wrapping_mul(MIX[i]).rotate_left(29);
        }
    }
    let mut all = 0u64;
    for sum in sums {
        all = (all ^ sum).wrapping_mul(MIX[0]);
        all ^= all >> 32;
    }
    all as u32 >> CHANGES_BITS
}

fn equal(one: u64, other: u64) -> bool {
    words(one).iter().zip(words(other)).all(|(a, b)| a.load(Relaxed) == b.load(Relaxed))
}

/// A frame's words, through the kernel's map of all memory. (Atomic: a
/// program may be writing to them.)
fn words(frame: u64) -> &'static [AtomicU64; 512] {
    unsafe { &*(memory::phys_to_virt(frame) as *const [AtomicU64; 512]) }
}

/// Of a frame's note, the low bits: how often in a row its page had changed
/// when it was looked at, up to 7. Above them is its checksum.
const CHANGES_BITS: u32 = 3;
const MOST_CHANGES: u32 = (1 << CHANGES_BITS) - 1;

/// Each frame's note: its page's checksum when it was last read (true as
/// long as the page's entry says HASHED and not DIRTY), and how often it
/// had changed. For a page kept, how many rounds it has been. The table's
/// lock isn't needed for them: only the thread writes them.
struct Notes {
    of: Vec<AtomicU32>,
}

impl Notes {
    fn get(&self, frame: u64) -> (u32, u32) {
        let note = self.of.get((frame / PAGE_SIZE) as usize).map_or(0, |note| note.load(Relaxed));
        (note >> CHANGES_BITS, note & MOST_CHANGES)
    }

    fn set(&self, frame: u64, sum: u32, changes: u32) {
        if let Some(note) = self.of.get((frame / PAGE_SIZE) as usize) {
            note.store(sum << CHANGES_BITS | changes.min(MOST_CHANGES), Relaxed);
        }
    }
}

/// The pages kept: the frame's number of each, where its checksum says or
/// the next free place after (0: free), with a share of each.
struct Table {
    places: Vec<u32>,
    count: usize,
    notes: Arc<Notes>,
    /// Where `shrink` goes on.
    next: usize,
    /// The page of zeros, which stays whoever has it (0: none).
    zero: u64,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

impl Table {
    fn mask(&self) -> usize {
        self.places.len() - 1
    }

    /// The place a checksum's page would be at.
    fn home(&self, sum: u32) -> usize {
        (sum as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(32) as usize & self.mask()
    }

    fn find(&self, sum: u32) -> Option<u64> {
        let mut at = self.home(sum);
        while self.places[at] != 0 {
            let frame = self.places[at] as u64 * PAGE_SIZE;
            if self.notes.get(frame).0 == sum {
                return Some(frame);
            }
            at = (at + 1) & self.mask();
        }
        None
    }

    /// Keeps `frame`, whose note says its checksum, if there's room and it
    /// has just the one holder.
    fn insert(&mut self, frame: u64, sum: u32) -> bool {
        if self.count >= self.places.len() / 4 * 3 || !memory::keep_frame(frame) {
            return false;
        }
        self.notes.set(frame, sum, 0);
        let mut at = self.home(sum);
        while self.places[at] != 0 {
            at = (at + 1) & self.mask();
        }
        self.places[at] = (frame / PAGE_SIZE) as u32;
        self.count += 1;
        true
    }

    /// Takes the page at place `at` out. Those after it that could be nearer
    /// where they belong move up (so `at` may have another now).
    fn remove(&mut self, at: usize) {
        self.count -= 1;
        let mask = self.mask();
        let (mut hole, mut next) = (at, (at + 1) & mask);
        while self.places[next] != 0 {
            let home = self.home(self.notes.get(self.places[next] as u64 * PAGE_SIZE).0);
            // It may fill the hole unless its home is after the hole.
            if next.wrapping_sub(home) & mask >= next.wrapping_sub(hole) & mask {
                self.places[hole] = self.places[next];
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.places[hole] = 0;
    }
}

/// Lets go of kept pages no program has any more, at least `most` if there
/// are that many: called when memory is short, perhaps with a program's
/// memory locked. It allocates nothing, and waits for nothing.
pub fn shrink(most: u64) -> u64 {
    if memory::loose_frames() == 0 {
        return 0;
    }
    let Some(mut held) = TABLE.try_lock() else { return 0 };
    let Some(table) = held.as_mut() else { return 0 };
    let (mut freed, mut looked) = (0, 0);
    while freed < most && looked < table.places.len() && memory::loose_frames() > 0 {
        let at = table.next;
        let place = table.places[at];
        if place != 0 && memory::let_go_if_loose(place as u64 * PAGE_SIZE) {
            table.remove(at);
            freed += 1;
            continue;
        }
        table.next = (at + 1) & table.mask();
        looked += 1;
    }
    freed
}

/// No program is left: everything goes back, the notes too.
fn forget_all() {
    let table = TABLE.lock().take();
    if let Some(table) = table {
        for &place in table.places.iter().filter(|&&place| place != 0) {
            memory::let_go(place as u64 * PAGE_SIZE);
        }
        if table.zero != 0 {
            memory::release_frame(table.zero);
        }
    }
    KEPT.store(0, Relaxed);
    SAVED.store(0, Relaxed);
}

/// Checksums seen: two bits each, of a great many (so one that wasn't seen
/// is taken for one that was once in a hundred times: its page is compared
/// for nothing then).
struct Seen(Vec<u64>);

impl Seen {
    fn bits(&self, sum: u32) -> [usize; 2] {
        let all = self.0.len() * 64 - 1;
        [sum as usize & all, (sum as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93).rotate_left(32) as usize & all]
    }

    /// Notes `sum`; whether it had been seen.
    fn note(&mut self, sum: u32) -> bool {
        let had = self.has(sum);
        for bit in self.bits(sum) {
            self.0[bit / 64] |= 1 << (bit % 64);
        }
        had
    }

    fn has(&self, sum: u32) -> bool {
        self.bits(sum).into_iter().all(|bit| self.0[bit / 64] >> (bit % 64) & 1 != 0)
    }
}

/// Room for `count` of something, if there's memory for them.
fn room<T>(count: usize) -> Option<Vec<T>> {
    let mut all = Vec::new();
    all.try_reserve_exact(count).ok()?;
    Some(all)
}

/// `count` zeros, if there's memory for them.
fn zeros<T: Default>(count: usize) -> Option<Vec<T>> {
    let mut all = room(count)?;
    all.resize_with(count, T::default);
    Some(all)
}

/// A page a step may do something with: its address, its frame, its
/// checksum, and (once compared) the page kept that it's equal to.
#[derive(Clone, Copy)]
struct Page {
    address: u64,
    frame: u64,
    sum: u32,
    /// To be read (its checksum isn't known, or it was written to since):
    /// what its note said before, if anything.
    before: Option<(u32, u32)>,
    read: bool,
    found: Found,
}

#[derive(Clone, Copy, PartialEq)]
enum Found {
    /// Not watched: written to just now, or gone.
    Nothing,
    /// Watched: to be compared.
    Watched,
    /// The same as this page kept (which has a share more, for it).
    Same(u64),
    /// Not the same as any kept: to be kept itself.
    New,
}

/// What the thread knows from one round to the next.
struct Round {
    notes: Arc<Notes>,
    /// The checksums met this round, those met twice or more, and those met
    /// twice or more in the round before.
    once: Seen,
    twice: Seen,
    were_twice: Seen,
    number: u64,
    /// A step's pages, and the frames it frees (room for a step's, so it
    /// allocates nothing).
    pages: Vec<Page>,
    freed: Vec<u64>,
    /// The rest it owes for what it did (in the processor's cycles).
    owed: u64,
}

impl Round {
    /// Its notes: a third of a percent of RAM. None if there's no memory for
    /// them.
    fn new() -> Option<Round> {
        let frames = memory::top_of_ram() / PAGE_SIZE;
        let words = (frames * 8).next_power_of_two() as usize / 64;
        let round = Round {
            notes: Arc::new(Notes { of: zeros(frames as usize)? }),
            once: Seen(zeros(words)?),
            twice: Seen(zeros(words)?),
            were_twice: Seen(zeros(words)?),
            number: 0,
            pages: room(STEP as usize)?,
            freed: room(STEP as usize)?,
            owed: 0,
        };
        let places = zeros((frames as usize / 4).next_power_of_two())?;
        let mut table = Table { places, count: 0, notes: round.notes.clone(), next: 0, zero: 0 };
        // A page of zeros is there from the start: most programs have some.
        if let Some(zero) = memory::allocate_zeroed_frame() {
            table.insert(zero, checksum(zero));
            table.zero = zero;
        }
        *TABLE.lock() = Some(table);
        Some(round)
    }

    /// Counts what was done since `began` (in cycles), and rests for it.
    fn took(&mut self, began: u64, pace: &Pace) {
        let cycles = cpu::cycles().saturating_sub(began);
        CYCLES.fetch_add(cycles, Relaxed);
        self.owed += cycles * pace.rests;
        let milliseconds = self.owed / (cpu::cycle_counter_mhz() * 1000);
        if milliseconds > 0 {
            self.owed = 0;
            rest(milliseconds);
        }
    }

    /// Looks through a program's memory, a page table at a time.
    fn look_through(&mut self, program: &Weak<Process>) {
        let mut at = Some(0);
        while let Some(from) = at {
            let pace = pace();
            if pace.only_idle && scheduler::ready_waiting() {
                rest(50);
                continue;
            }
            let began = cpu::cycles();
            // (Held only for a step: the program may end meanwhile.)
            at = program.upgrade().filter(|process| !process.killed()).and_then(|process| self.look_at(&process, from, pace.eager));
            self.took(began, pace);
        }
    }

    /// One step: the first page table of the program's from `from` on.
    /// Returns where the next begins; none if there are no more.
    fn look_at(&mut self, process: &Process, from: u64, eager: bool) -> Option<u64> {
        let (tables, start) = self.gather(process, from)?;
        let next = start + STEP * PAGE_SIZE;
        // What was written to is read again (with no lock held: written to
        // meanwhile, or gone, it's only a wrong note).
        let mut read = 0;
        for page in self.pages.iter_mut().filter(|page| page.read) {
            page.sum = checksum(page.frame);
            read += 1;
            let changes = match page.before {
                Some((sum, _)) if sum == page.sum => 0,
                Some((_, changes)) => changes + 1,
                None => 0,
            };
            self.notes.set(page.frame, page.sum, changes);
        }
        READ.fetch_add(read, Relaxed);
        // Those that may be equal to another, having stayed as they were
        // since the last round (or not, if memory's short).
        {
            let held = TABLE.lock();
            let table = held.as_ref()?;
            let (once, twice, were_twice) = (&mut self.once, &mut self.twice, &self.were_twice);
            self.pages.retain(|page| {
                if once.note(page.sum) {
                    twice.note(page.sum);
                }
                let stayed = !page.read || page.before.is_some_and(|(sum, _)| sum == page.sum);
                (stayed || eager) && (were_twice.has(page.sum) || (eager && twice.has(page.sum)) || table.find(page.sum).is_some())
            });
        }
        if self.pages.is_empty() || !self.watch(process) {
            return Some(next);
        }
        memory::flush_program(tables, start, STEP);
        self.compare();
        if self.replace(process) {
            memory::flush_program(tables, start, STEP);
            self.freed.drain(..).for_each(memory::release_frame);
        }
        Some(next)
    }

    /// Finds the pages to look at in the program's first page table from
    /// `from` on, into `pages`: only frames it alone has, and not those that
    /// keep changing (most rounds). Returns the program's top page table and
    /// where this one's pages begin.
    fn gather(&mut self, process: &Process, from: u64) -> Option<(u64, u64)> {
        self.pages.clear();
        let _held = Stay::new();
        let space = process.memory.lock();
        let (start, entries) = paging::next_page_table(&KernelFrames, space.tables, from)?;
        for (i, entry) in entries.iter().enumerate() {
            let now = entry.load(Relaxed);
            let frame = now & ADDRESS;
            if now & PRESENT == 0 || now & (BORROWED | SHARED) != 0 || memory::is_shared(frame) {
                continue;
            }
            let address = start + i as u64 * PAGE_SIZE;
            let mut page = Page { address, frame, sum: 0, before: None, read: true, found: Found::Nothing };
            if now & HASHED != 0 {
                let note = self.notes.get(frame);
                if now & DIRTY == 0 {
                    (page.sum, page.read) = (note.0, false);
                } else {
                    let changes = note.1;
                    if changes > 0 && !(address / PAGE_SIZE + self.number).is_multiple_of(1 << changes) {
                        continue;
                    }
                    page.before = Some(note);
                }
            }
            if page.read {
                // (Written to from here on, it's DIRTY again; unless a core
                // still remembers it as that, and doesn't say so: then it's
                // found out below, once it's read-only.)
                entry.fetch_or(HASHED, SeqCst);
                entry.fetch_and(!DIRTY, SeqCst);
            }
            self.pages.push(page);
        }
        Some((space.tables, start))
    }

    /// Makes `pages` read-only, but for those written to again already.
    /// Whether there are any; the cores may still remember them writable.
    fn watch(&mut self, process: &Process) -> bool {
        let mut any = false;
        let _held = Stay::new();
        let space = process.memory.lock();
        for page in &mut self.pages {
            let Some(entry) = paging::entry(&KernelFrames, space.tables, page.address) else { continue };
            let now = entry.load(SeqCst);
            if now & (PRESENT | HASHED | DIRTY | BORROWED | SHARED) != PRESENT | HASHED || now & ADDRESS != page.frame || memory::is_shared(page.frame) {
                continue;
            }
            // (If it's written to at this very moment, it's DIRTY.)
            if entry.compare_exchange(now, (now & !WRITABLE) | COPY_ON_WRITE | WATCHED, SeqCst, SeqCst).is_ok() {
                page.found = Found::Watched;
                any = true;
            }
        }
        any
    }

    /// Compares the pages watched with the ones kept that have the same
    /// checksum. (One that's gone meanwhile may be anything by now: then
    /// `replace` finds its mark gone.)
    fn compare(&mut self) {
        for page in self.pages.iter_mut().filter(|page| page.found == Found::Watched) {
            // With a share taken, so it can't go while it's looked at.
            let kept = {
                let held = TABLE.lock();
                let kept = held.as_ref().and_then(|table| table.find(page.sum));
                kept.inspect(|&frame| memory::share_frame(frame))
            };
            page.found = match kept {
                Some(kept) if equal(page.frame, kept) => Found::Same(kept),
                Some(kept) => {
                    memory::release_frame(kept);
                    Found::Nothing
                }
                // (Read again: nothing writes to it now.)
                None if checksum(page.frame) == page.sum => Found::New,
                None => Found::Nothing,
            };
        }
    }

    /// Puts the pages kept in place of those found equal to them, and keeps
    /// the new ones, if nothing wrote to them since `watch`. Whether any was
    /// replaced: its own frame is in `freed`, for when every core has
    /// forgotten it.
    fn replace(&mut self, process: &Process) -> bool {
        {
            let _held = Stay::new();
            let space = process.memory.lock();
            for page in &mut self.pages {
                if !matches!(page.found, Found::Same(_) | Found::New) {
                    continue;
                }
                let entry = paging::entry(&KernelFrames, space.tables, page.address);
                let there = entry.filter(|entry| {
                    let now = entry.load(SeqCst);
                    now & (PRESENT | WATCHED | COPY_ON_WRITE | WRITABLE) == PRESENT | WATCHED | COPY_ON_WRITE && now & ADDRESS == page.frame && !memory::is_shared(page.frame)
                });
                let Some(entry) = there else { continue };
                match core::mem::replace(&mut page.found, Found::Nothing) {
                    Found::Same(kept) => {
                        let flags = entry.load(SeqCst) & !(ADDRESS | WATCHED | HASHED | DIRTY);
                        entry.store(kept | flags, SeqCst);
                        self.freed.push(page.frame);
                        SAVED.fetch_add(1, Relaxed);
                    }
                    _ => {
                        entry.fetch_and(!WATCHED, SeqCst);
                        let mut held = TABLE.lock();
                        // (Another of this step's may be the same page.)
                        if let Some(table) = held.as_mut()
                            && table.find(page.sum).is_none()
                            && table.insert(page.frame, page.sum)
                        {
                            KEPT.fetch_add(1, Relaxed);
                        }
                    }
                }
            }
        }
        // Written to, or gone: the shares taken for them go back.
        for page in &self.pages {
            if let Found::Same(kept) = page.found {
                memory::release_frame(kept);
            }
        }
        !self.freed.is_empty()
    }

    /// Ends a round: lets go of the kept pages no program has any more, and
    /// those that only one has had for two rounds; counts the rest.
    fn finish(&mut self) {
        /// Places looked at with the table locked.
        const PIECE: usize = 1024;
        let (mut kept, mut saved) = (0, 0);
        let (mut at, mut end) = (0, 1);
        while at < end {
            let began = cpu::cycles();
            {
                let mut held = TABLE.lock();
                let Some(table) = held.as_mut() else { return };
                end = table.places.len();
                let stop = (at + PIECE).min(end);
                while at < stop {
                    if table.places[at] != 0 {
                        let frame = table.places[at] as u64 * PAGE_SIZE;
                        let holders = memory::kept_holders(frame);
                        let (sum, rounds) = self.notes.get(frame);
                        if frame != table.zero && (holders == 0 || (holders == 1 && rounds >= 2)) {
                            table.remove(at);
                            memory::let_go(frame);
                            continue;
                        }
                        self.notes.set(frame, sum, rounds + 1);
                        kept += 1;
                        saved += holders - 1;
                    }
                    at += 1;
                }
            }
            self.took(began, pace());
        }
        KEPT.store(kept, Relaxed);
        SAVED.store(saved, Relaxed);
        core::mem::swap(&mut self.were_twice, &mut self.twice);
        self.once.0.fill(0);
        self.twice.0.fill(0);
        self.number += 1;
        ROUNDS.fetch_add(1, Relaxed);
    }
}

/// The thread keeps its processor while it has this, and so while it has a
/// program's memory locked (see `scheduler::stay`): the program's own
/// threads never wait for a whole turn of others'. Made before the lock is
/// taken, so it goes after it.
struct Stay;

impl Stay {
    fn new() -> Stay {
        scheduler::stay();
        Stay
    }
}

impl Drop for Stay {
    fn drop(&mut self) {
        scheduler::leave();
    }
}
