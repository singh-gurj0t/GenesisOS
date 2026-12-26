//! Processes: programs running in user mode, each in an address space of
//! its own, where they can't touch the kernel or each other.
//!
//! A program file is copied into a fresh address space, and a thread drops
//! into user mode at its entry point. The process also has its own open
//! files, command-line arguments and current folder. It may start more
//! threads (`start_thread`), each with a stack of its own.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Relaxed, SeqCst}};

use common::boot_info::Module;
use common::elf::{Elf, PF_EXECUTE, PF_WRITE};
use common::layout::{PAGE_SIZE, USER_END};
use common::paging::{self, ADDRESS, BORROWED, COPY_ON_WRITE, HASHED, NO_EXECUTE, PRESENT, SHARED, USER, WATCHED, WRITABLE};
use spin::Once;

use crate::files::FileTable;
use crate::fs::cache::Mapped;
use crate::gdt::{USER_CODE, USER_DATA};
use crate::linux::{Filled, InitialArea};
use crate::gui::client::{self, AppWindow};
use crate::memory::{self, KernelFrames};
use crate::scheduler::{self, ThreadId};
use crate::sync::Mutex;
use crate::syscall::Registers;
use crate::vectors::VectorState;

pub mod merge;

/// A running program.
pub struct Process {
    /// The program's name, such as "paint".
    pub name: String,
    /// The program's memory, freed along with the process.
    memory: Mutex<AddressSpace>,
    /// The folder relative paths start from.
    cwd: Mutex<String>,
    /// A Linux program's own state (`None` for Genesis's programs): it
    /// makes Linux's system calls (see `linux`).
    pub linux: Option<crate::linux::State>,
    /// Everything typed after the program's name.
    pub args: String,
    pub files: Mutex<FileTable>,
    /// The program's windows; a window's handle is its place here. They
    /// stay until the process ends, even once closed, because their pixels
    /// stay mapped into the program's memory until then.
    windows: Mutex<Vec<Option<Arc<AppWindow>>>>,
    /// Someone ended the program ("End task"); it stops at its next chance.
    killed: AtomicBool,
    /// Where the program's heap ends: it grows upward from `HEAP_AREA`.
    heap_end: Mutex<u64>,
    /// Its blocks of memory of their own (`map`): where each starts, and
    /// how many pages it has.
    blocks: Mutex<BTreeMap<u64, Block>>,
    /// What went wrong in the last system call that failed.
    last_error: Mutex<String>,
    /// Pages of memory the program has (code, data, stack and heap), and
    /// pages of its windows' pixels: counted for Task Manager.
    own_pages: AtomicU64,
    window_pages: AtomicU64,
    /// The stacks of threads the program started, a slot each: the thread
    /// using it, or `None` once free. A slot's pages stay mapped for the
    /// next thread (until the program ends), so another thread can't pull
    /// memory out from under a system call.
    thread_stacks: Mutex<[Option<ThreadId>; MAX_STARTED_THREADS]>,
    /// What its threads that have ended had of a processor (see
    /// `scheduler::Ran`).
    ended: [AtomicU64; 4],
    /// Its HTTP(S) streams, and connections kept open for its next
    /// requests; closed when it ends.
    pub streams: Mutex<crate::net::stream::Streams>,
}

impl Process {
    /// The folder relative paths start from.
    pub fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    pub fn set_cwd(&self, folder: String) {
        *self.cwd.lock() = folder;
    }

    /// Records why a system call failed (the first 200 characters), and
    /// returns the failure value.
    pub fn fail(&self, problem: &str) -> u64 {
        *self.last_error.lock() = problem.chars().take(200).collect();
        u64::MAX
    }

    pub fn last_error(&self) -> String {
        self.last_error.lock().clone()
    }

    /// How much memory the program has, its windows included, in bytes.
    /// (Only counters: safe to call while holding the scheduler's lock.)
    pub fn memory(&self) -> u64 {
        (self.own_pages.load(Relaxed) + self.window_pages.load(Relaxed)) * PAGE_SIZE
    }

    /// Maps a new window's pixels into the program's memory. Returns the
    /// window's handle and where the program finds its pixels.
    pub fn add_window(&self, window: Arc<AppWindow>) -> Result<(u64, u64), &'static str> {
        let mut windows = self.windows.lock();
        let slot = match windows.iter().position(Option::is_none) {
            Some(free) => free,
            None if windows.len() < MAX_WINDOWS => {
                windows.push(None);
                windows.len() - 1
            }
            None => return Err("a program can have at most 16 windows open"),
        };
        let address = WINDOW_AREA + slot as u64 * WINDOW_SLOT;
        let flags = WRITABLE | memory::no_execute();
        self.memory.lock().share(address, &window.frames(), flags).ok_or(OUT_OF_MEMORY)?;
        self.window_pages.fetch_add(window.frames().len() as u64, Relaxed);
        windows[slot] = Some(window);
        Ok((slot as u64, address))
    }

    /// Changes a window's size, once the user has resized it: its pixels
    /// grow or shrink to `width` by `height`, where they were in the
    /// program's memory.
    pub fn resize_window(&self, handle: u64, width: u64, height: u64) -> Result<(), &'static str> {
        let window = self.window(handle)?;
        let address = WINDOW_AREA + handle * WINDOW_SLOT;
        let (old_pages, new_pages) = (window.frames().len(), client::pages_for(width, height)?);
        let (width, height) = (width as usize, height as usize);
        if new_pages >= old_pages {
            let mut added = Vec::with_capacity(new_pages - old_pages);
            for _ in old_pages..new_pages {
                match memory::allocate_zeroed_frame() {
                    Some(frame) => added.push(frame),
                    None => break,
                }
            }
            let start = address + old_pages as u64 * PAGE_SIZE;
            let flags = WRITABLE | memory::no_execute();
            if added.len() < new_pages - old_pages || self.memory.lock().share(start, &added, flags).is_none() {
                for frame in added {
                    memory::free_frame(frame);
                }
                return Err(OUT_OF_MEMORY);
            }
            self.window_pages.fetch_add(added.len() as u64, Relaxed);
            window.set_size(width, height, added, 0);
        } else {
            // The desktop stops reading the frames that go, then the
            // program loses them, and once every core has forgotten them
            // they're freed.
            let removed = window.set_size(width, height, Vec::new(), old_pages - new_pages);
            self.window_pages.fetch_sub(removed.len() as u64, Relaxed);
            let start = address + new_pages as u64 * PAGE_SIZE;
            self.memory.lock().unshare(start, removed.len() as u64);
            memory::flush_everywhere(start, removed.len() as u64);
            for frame in removed {
                memory::free_frame(frame);
            }
        }
        Ok(())
    }

    pub fn window(&self, handle: u64) -> Result<Arc<AppWindow>, &'static str> {
        self.windows.lock().get(handle as usize).and_then(Option::clone).ok_or("there's no such window")
    }

    /// Closes a window, taking its pixels out of the program's memory so
    /// they can be freed and its slot used again.
    pub fn close_window(&self, handle: u64) -> Result<(), &'static str> {
        let window = self.windows.lock().get_mut(handle as usize).and_then(Option::take).ok_or("there's no such window")?;
        let (address, pages) = (WINDOW_AREA + handle * WINDOW_SLOT, window.frames().len() as u64);
        self.memory.lock().unshare(address, pages);
        self.window_pages.fetch_sub(pages, Relaxed);
        // Every core must forget the pages before the frames can go.
        memory::flush_everywhere(address, pages);
        window.close();
        Ok(())
    }

    /// Ends the program at its next chance: its windows close now, and its
    /// thread stops the next time it calls the kernel or is interrupted.
    pub fn kill(&self) {
        if !self.killed.swap(true, Relaxed) {
            KILLED.fetch_add(1, Relaxed);
        }
        for window in self.windows.lock().iter().flatten() {
            window.close();
        }
    }

    pub fn killed(&self) -> bool {
        self.killed.load(Relaxed)
    }

    /// Counts the processor time of a thread of the program that has ended.
    /// (Only counters: safe under the scheduler's lock.)
    pub fn add_ended(&self, ran: scheduler::Ran) {
        for (counter, more) in self.ended.iter().zip([ran.time, ran.program_ticks, ran.kernel_ticks, ran.turns]) {
            counter.fetch_add(more, Relaxed);
        }
    }

    pub fn ended(&self) -> scheduler::Ran {
        let [time, program_ticks, kernel_ticks, turns] = self.ended.each_ref().map(|counter| counter.load(Relaxed));
        scheduler::Ran { time, program_ticks, kernel_ticks, turns }
    }

    /// Starts another thread in the program, at `entry` with `arg` in its
    /// first argument register (RDI), on a stack of its own `stack_size`
    /// bytes (rounded up to whole pages, 16 KiB to 8 MiB), below which at
    /// least 8 MiB is left unmapped to catch it overflowing. `entry` must
    /// never return (there's nothing to return to): the thread ends with
    /// THREAD_EXIT. Returns the thread.
    pub fn start_thread(self: &Arc<Process>, entry: u64, arg: u64, stack_size: u64) -> Result<ThreadId, &'static str> {
        if !(PAGE_SIZE..USER_END).contains(&entry) {
            return Err("a thread can't start there");
        }
        if self.killed() {
            return Err("the program is ending");
        }
        let size = stack_size.clamp(MIN_THREAD_STACK, MAX_THREAD_STACK).next_multiple_of(PAGE_SIZE);
        self.may_have(size / PAGE_SIZE)?;
        // The slot stays locked until the thread's id is in it, so the
        // thread can't exit (and free a slot it isn't in yet) before then.
        let mut stacks = self.thread_stacks.lock();
        let slot = stacks.iter().position(Option::is_none).ok_or("a program can start at most 32 threads of its own")?;
        let top = THREAD_STACK_AREA + (slot as u64 + 1) * THREAD_STACK_SLOT;
        let tables = {
            let mut memory = self.memory.lock();
            let mapped = (top - size..top).step_by(PAGE_SIZE as usize).try_for_each(|page| memory.page(page, WRITABLE | memory::no_execute()).map(drop));
            self.own_pages.store(memory.pages, Relaxed);
            mapped.ok_or(OUT_OF_MEMORY)?;
            memory.tables
        };
        // As if `entry` had been called (with nowhere to return to).
        let launch = Box::into_raw(Box::new(Launch { entry, stack: top - 8, arg })) as usize;
        let id = scheduler::spawn_worker(self.clone(), tables, enter_user_mode, launch).ok_or_else(|| {
            drop(unsafe { Box::from_raw(launch as *mut Launch) });
            "no room for another thread"
        })?;
        stacks[slot] = Some(id);
        Ok(id)
    }

    /// Frees the stack of thread `id`, which is exiting, for another thread.
    pub fn release_stack(&self, id: ThreadId) {
        if let Some(slot) = self.thread_stacks.lock().iter_mut().find(|slot| **slot == Some(id)) {
            *slot = None;
        }
    }
}

/// How many processes were ended but haven't stopped yet; while it's zero,
/// nothing need be checked.
static KILLED: AtomicUsize = AtomicUsize::new(0);

pub fn any_killed() -> bool {
    KILLED.load(Relaxed) > 0
}

impl Process {

    /// Gives the program at least `bytes` more memory at the end of its
    /// heap, zero-filled, and returns where the new memory starts.
    pub fn grow_heap(&self, bytes: u64) -> Result<u64, &'static str> {
        const TOO_MUCH: &str = "a program can have at most 1 GiB of memory";
        let mut end = self.heap_end.lock();
        if bytes > MAX_HEAP {
            return Err(TOO_MUCH);
        }
        let size = bytes.div_ceil(PAGE_SIZE).max(1) * PAGE_SIZE;
        if end.checked_add(size).is_none_or(|new_end| new_end > HEAP_AREA + MAX_HEAP) {
            return Err(TOO_MUCH);
        }
        self.may_have(size / PAGE_SIZE)?;
        let mut memory = self.memory.lock();
        let grown = (*end..*end + size).step_by(PAGE_SIZE as usize).try_for_each(|page| memory.page(page, WRITABLE | memory::no_execute()).map(drop));
        self.own_pages.store(memory.pages, Relaxed);
        grown.ok_or(OUT_OF_MEMORY)?;
        let start = *end;
        *end += size;
        Ok(start)
    }
}

impl Drop for Process {
    /// The program has ended: its windows go too.
    fn drop(&mut self) {
        for window in self.windows.get_mut().iter().flatten() {
            window.close();
        }
        if *self.killed.get_mut() {
            KILLED.fetch_sub(1, Relaxed);
        }
    }
}

/// A block of memory of a program's own.
#[derive(Clone, Copy)]
struct Block {
    pages: u64,
    /// Being given back: its pages stay out of use until every core has
    /// forgotten them.
    going: bool,
}

impl Process {
    /// Checks the program may have `pages` more pages of memory: no more
    /// than three quarters of the computer's, leaving the kernel its own.
    fn may_have(&self, pages: u64) -> Result<(), &'static str> {
        if self.memory() / PAGE_SIZE + pages > memory::stats().total / PAGE_SIZE / 4 * 3 {
            return Err("a program can have at most three quarters of the computer's memory");
        }
        let room = if self.linux.is_some() { memory::room_for_linux(pages) } else { memory::room_for_program(pages) };
        if room { Ok(()) } else { Err(OUT_OF_MEMORY) }
    }

    /// Whether it has all the memory that one program may.
    pub fn has_its_share(&self) -> bool {
        self.memory() / PAGE_SIZE + 1 > memory::stats().total / PAGE_SIZE / 4 * 3
    }

    /// Whether a page that a Linux program touched may be given to it: also
    /// (`reserve`) one of those left for the kernel and Genesis's programs.
    fn may_touch(&self, reserve: bool) -> bool {
        !self.has_its_share() && if reserve { memory::room_for_program(1) } else { memory::room_for_linux(1) }
    }

    /// Gives the program a block of `bytes` of zero-filled memory of its
    /// own, which goes straight back to the computer when the program gives
    /// it back (`unmap`). Returns where it is.
    pub fn map(&self, bytes: u64) -> Result<u64, &'static str> {
        let pages = bytes.div_ceil(PAGE_SIZE).max(1);
        if pages > (MAP_AREA_END - MAP_AREA) / PAGE_SIZE / 2 {
            return Err(OUT_OF_MEMORY);
        }
        self.may_have(pages)?;
        let mut blocks = self.blocks.lock();
        // The first gap it fits in, with an unmapped page after it, so
        // running off its end faults rather than reaching the next block.
        let mut start = MAP_AREA;
        for (&at, block) in blocks.iter() {
            if at >= start + (pages + 1) * PAGE_SIZE {
                break;
            }
            start = at + (block.pages + 1) * PAGE_SIZE;
        }
        if start + (pages + 1) * PAGE_SIZE > MAP_AREA_END {
            return Err("the program's memory is too broken up for a block that big");
        }
        self.fill(start, pages)?;
        blocks.insert(start, Block { pages, going: false });
        Ok(start)
    }

    /// Maps zero-filled pages at `start` on. All or nothing.
    fn fill(&self, start: u64, pages: u64) -> Result<(), &'static str> {
        let flags = WRITABLE | memory::no_execute();
        let mut space = self.memory.lock();
        let mut done = 0;
        while done < pages && space.page(start + done * PAGE_SIZE, flags).is_some() {
            done += 1;
        }
        self.own_pages.store(space.pages, Relaxed);
        if done == pages {
            return Ok(());
        }
        // Out of memory part way: what was mapped goes (a thread of the
        // program could have touched it already).
        let frames = space.take(start, done);
        self.own_pages.store(space.pages, Relaxed);
        let tables = space.tables;
        drop(space);
        memory::flush_program(tables, start, done);
        frames.into_iter().for_each(memory::release_frame);
        Err(OUT_OF_MEMORY)
    }

    /// Gives back the block at `address` of `bytes` (as `map` gave it): its
    /// memory goes back to the computer.
    pub fn unmap(&self, address: u64, bytes: u64) -> Result<(), &'static str> {
        let pages = bytes.div_ceil(PAGE_SIZE).max(1);
        self.shrink(address, pages, 0)?;
        self.blocks.lock().remove(&address);
        Ok(())
    }

    /// Changes the size of the block at `address` from `old_bytes` to
    /// `new_bytes` where it is: smaller always works; bigger, only if nothing
    /// is in the way. Returns where it is (the same place).
    pub fn resize(&self, address: u64, old_bytes: u64, new_bytes: u64) -> Result<u64, &'static str> {
        let (old, new) = (old_bytes.div_ceil(PAGE_SIZE).max(1), new_bytes.div_ceil(PAGE_SIZE).max(1));
        if new <= old {
            if new < old {
                self.shrink(address, old, new)?;
                if let Some(block) = self.blocks.lock().get_mut(&address) {
                    *block = Block { pages: new, going: false };
                }
            }
            return Ok(address);
        }
        let mut blocks = self.blocks.lock();
        match blocks.get(&address) {
            Some(block) if block.pages == old && !block.going => {}
            _ => return Err("that isn't a block of memory the program has"),
        }
        let end = address + (new + 1) * PAGE_SIZE;
        let next = blocks.range(address + 1..).next().map_or(MAP_AREA_END, |(&at, _)| at);
        if end > next {
            return Err("there's something in the way");
        }
        self.may_have(new - old)?;
        self.fill(address + old * PAGE_SIZE, new - old)?;
        blocks.insert(address, Block { pages: new, going: false });
        Ok(address)
    }

    /// Takes the pages of the block at `address` (of `pages`) from `keep`
    /// on out of the program and gives them back: once every core has
    /// forgotten them, so no thread of the program can reach them after.
    fn shrink(&self, address: u64, pages: u64, keep: u64) -> Result<(), &'static str> {
        {
            let mut blocks = self.blocks.lock();
            match blocks.get_mut(&address) {
                Some(block) if block.pages == pages && !block.going => block.going = true,
                _ => return Err("that isn't a block of memory the program has"),
            }
        }
        let start = address + keep * PAGE_SIZE;
        let mut space = self.memory.lock();
        let frames = space.take(start, pages - keep);
        self.own_pages.store(space.pages, Relaxed);
        let tables = space.tables;
        drop(space);
        memory::flush_program(tables, start, pages - keep);
        frames.into_iter().for_each(memory::release_frame);
        Ok(())
    }
}

/// A Linux program's memory, a page at a time: linux/memory.rs keeps which
/// areas it has and what may be done with each, and calls these.
impl Process {
    /// Puts `data` into the pages from `start` on, each with exactly
    /// `flags`; the rest of the last page is zero. On failure the pages put
    /// there stay, for the caller to take back.
    pub(crate) fn linux_install(&self, start: u64, data: &[u8], flags: u64) -> Result<(), &'static str> {
        let pages = (data.len() as u64).div_ceil(PAGE_SIZE);
        self.may_have(pages)?;
        let mut space = self.memory.lock();
        let (mut changed, mut result) = (false, Ok(()));
        let mut replaced = Vec::new();
        for (i, piece) in data.chunks(PAGE_SIZE as usize).enumerate() {
            let Some((frame, was)) = space.set_page(start + i as u64 * PAGE_SIZE, flags, &mut replaced) else {
                result = Err(OUT_OF_MEMORY);
                break;
            };
            changed |= was;
            let page = unsafe { core::slice::from_raw_parts_mut(memory::phys_to_virt(frame) as *mut u8, PAGE_SIZE as usize) };
            page[..piece.len()].copy_from_slice(piece);
            page[piece.len()..].fill(0);
        }
        self.own_pages.store(space.pages, Relaxed);
        let tables = space.tables;
        drop(space);
        if changed {
            memory::flush_program(tables, start, pages);
        }
        replaced.into_iter().for_each(memory::release_frame);
        result
    }

    /// Maps `frames` (memory it shares: see linux/memfd.rs, which took a
    /// share of each for it) one page after another from `start` on, where
    /// nothing is, with `flags`. On failure (no memory) the shares not used
    /// go back, and the pages mapped stay, for the caller to take back.
    pub(crate) fn linux_share(&self, start: u64, frames: &[u64], flags: u64, reserve: bool) -> Filled {
        // (Shared, unless it's to be copied once written: then it's as a
        // page shared with a copy of the program after `fork`.)
        let flags = if flags & COPY_ON_WRITE != 0 { flags } else { flags | SHARED };
        let mut result = if self.may_touch(reserve) { Filled::Yes } else { Filled::NoMemory };
        let mut space = self.memory.lock();
        let mut mapped = 0;
        if result == Filled::Yes {
            for (i, &frame) in frames.iter().enumerate() {
                if paging::map(&mut KernelFrames, space.tables, start + i as u64 * PAGE_SIZE, frame, flags, false).is_none() {
                    result = Filled::NoMemory;
                    break;
                }
                space.pages += 1;
                mapped += 1;
            }
        }
        self.own_pages.store(space.pages, Relaxed);
        drop(space);
        frames[mapped..].iter().copied().for_each(memory::release_frame);
        result
    }

    /// Takes the pages from `start` on (`pages` of them) out of the program
    /// and gives them back.
    pub(crate) fn linux_drop(&self, start: u64, pages: u64) {
        let mut space = self.memory.lock();
        let frames = space.take(start, pages);
        self.own_pages.store(space.pages, Relaxed);
        let tables = space.tables;
        drop(space);
        if !frames.is_empty() {
            memory::flush_program(tables, start, pages);
            frames.into_iter().for_each(memory::release_frame);
        }
    }

    /// The frame at `page`, if there's one, and its flags.
    pub(crate) fn linux_page(&self, page: u64) -> Option<(u64, u64)> {
        paging::lookup(&KernelFrames, self.memory.lock().tables, page)
    }

    /// Gives the pages there are from `start` on (of `pages`) exactly `flags`.
    pub(crate) fn linux_protect(&self, start: u64, pages: u64, flags: u64) {
        let mut space = self.memory.lock();
        let (end, mut at, mut changed) = (start + pages * PAGE_SIZE, start, false);
        while let Some(page) = space.next_present(at, end) {
            changed |= space.protect_page(page, flags);
            at = page + PAGE_SIZE;
        }
        let tables = space.tables;
        drop(space);
        if changed {
            memory::flush_program(tables, start, pages);
        }
    }

    /// The program (or a system call for it) touched `page`, which it may
    /// use with `flags` (and is `write`ing to): a zero-filled page goes
    /// there if there's none yet (memory it has but hadn't used); a page it
    /// shares with a copy of itself (see `linux_fork_memory`) becomes its
    /// own, copied if the other still has it. Returns whether it may go on.
    pub(crate) fn linux_fill(&self, page: u64, flags: u64, write: bool, reserve: bool) -> Filled {
        let mut space = self.memory.lock();
        let Some((frame, existing)) = paging::lookup(&KernelFrames, space.tables, page) else {
            let there = self.may_touch(reserve) && space.set_page(page, flags, &mut Vec::new()).is_some();
            self.own_pages.store(space.pages, Relaxed);
            return if there { Filled::Yes } else { Filled::NoMemory };
        };
        if !write || existing & COPY_ON_WRITE == 0 {
            return Filled::from(!write || existing & WRITABLE != 0);
        }
        let own = if memory::is_shared(frame) {
            let Some(copy) = self.may_touch(reserve).then(memory::allocate_frame).flatten() else { return Filled::NoMemory };
            unsafe { core::ptr::copy_nonoverlapping(memory::phys_to_virt(frame) as *const u8, memory::phys_to_virt(copy) as *mut u8, PAGE_SIZE as usize) };
            copy
        } else {
            frame
        };
        paging::unmap(&KernelFrames, space.tables, page);
        // (Its page tables are there, so this can't fail.)
        let _ = paging::map(&mut KernelFrames, space.tables, page, own, flags, false);
        let tables = space.tables;
        drop(space);
        memory::flush_program(tables, page, 1);
        // (Only now may it be reused: a core could still read it.)
        if own != frame {
            memory::release_frame(frame);
        }
        Filled::Yes
    }

    /// Copies `bytes` from the program's memory at `address` (or there, if
    /// `write`), for another program: all in one page. Through the kernel's
    /// own map of all memory, so it doesn't matter whose memory the caller
    /// sees. Returns whether the page was there, and the program's to read
    /// (or write).
    pub(crate) fn linux_copy(&self, address: u64, bytes: &mut [u8], write: bool) -> bool {
        debug_assert!(address % PAGE_SIZE + bytes.len() as u64 <= PAGE_SIZE);
        // (Held, so the page can't go meanwhile, or be shared by `fork`.)
        let space = self.memory.lock();
        let Some((place, flags)) = paging::lookup(&KernelFrames, space.tables, address) else { return false };
        if flags & USER == 0 || (write && flags & WRITABLE == 0) {
            return false;
        }
        let there = memory::phys_to_virt(place) as *mut u8;
        // (The program may be using it at the same moment, as it may its
        // own from two threads: it's copied as it's found.)
        unsafe {
            if write {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), there, bytes.len());
            } else {
                core::ptr::copy_nonoverlapping(there, bytes.as_mut_ptr(), bytes.len());
            }
        }
        true
    }

    /// A copy of a Linux program's memory, for the copy of it `fork` makes:
    /// the same frames, which both then share, each page read-only in both
    /// until one of them writes to it (and gets a copy of its own: see
    /// `linux_fill`). So a program that's copied, then runs another program
    /// in the copy (as a shell does), costs next to nothing.
    fn linux_fork_memory(&self) -> Result<AddressSpace, &'static str> {
        let mut copy = AddressSpace::new().ok_or(OUT_OF_MEMORY)?;
        let space = self.memory.lock();
        let mut failed = false;
        paging::for_each_page(&KernelFrames, space.tables, |page, entry| {
            if failed || *entry & BORROWED != 0 {
                return;
            }
            let frame = *entry & ADDRESS;
            // Memory shared on purpose stays shared, as it is.
            let flags = *entry & !(ADDRESS | HASHED | WATCHED);
            let flags = if flags & SHARED != 0 { flags } else { (flags & !WRITABLE) | COPY_ON_WRITE };
            if paging::map(&mut KernelFrames, copy.tables, page, frame, flags, false).is_none() {
                failed = true;
                return;
            }
            *entry = frame | flags;
            copy.pages += 1;
            memory::share_frame(frame);
        });
        let tables = space.tables;
        drop(space);
        // Its pages are read-only now: every core it runs on must know.
        memory::flush_program(tables, 0, 1 << 30);
        // (Dropping the copy lets go of what it has.)
        if failed { Err(OUT_OF_MEMORY) } else { Ok(copy) }
    }

    /// Moves the pages there are from `from` on (of `pages`) to `to`, where
    /// nothing is yet. All or nothing.
    pub(crate) fn linux_move(&self, from: u64, to: u64, pages: u64) -> Result<(), &'static str> {
        const KEPT: u64 = USER | WRITABLE | NO_EXECUTE | COPY_ON_WRITE | SHARED;
        let space = self.memory.lock();
        let tables = space.tables;
        let (end, mut at) = (from + pages * PAGE_SIZE, from);
        let mut moved: Vec<(u64, u64)> = Vec::new();
        let mut result = Ok(());
        while let Some(page) = space.next_present(at, end) {
            at = page + PAGE_SIZE;
            let Some((frame, flags)) = paging::lookup(&KernelFrames, tables, page) else { continue };
            paging::unmap(&KernelFrames, tables, page);
            if paging::map(&mut KernelFrames, tables, to + (page - from), frame, flags & KEPT, false).is_none() {
                // Out of memory for a page table: everything goes back
                // (where page tables are, so that can't fail).
                let _ = paging::map(&mut KernelFrames, tables, page, frame, flags & KEPT, false);
                for &(back, flags) in &moved {
                    if let Some(frame) = paging::unmap(&KernelFrames, tables, to + (back - from)) {
                        let _ = paging::map(&mut KernelFrames, tables, back, frame, flags, false);
                    }
                }
                result = Err(OUT_OF_MEMORY);
                break;
            }
            moved.push((page, flags & KEPT));
        }
        drop(space);
        if !moved.is_empty() {
            memory::flush_program(tables, from, pages);
            if result.is_err() {
                memory::flush_program(tables, to, pages);
            }
        }
        result
    }
}

/// Where position-independent programs are loaded.
const PROGRAM_BASE: u64 = 0x40_0000;
/// Where a Linux program that's position-independent is: high, as Linux
/// puts one (its 0x5555_5555_4000, scaled to fit below the heap), not
/// in the low memory Wine reserves for Windows (its preloader takes
/// everything from 64 KiB to 1.6 GiB).
const LINUX_PROGRAM_BASE: u64 = 0x0555_5555_4000;
/// The program's heap grows upward from here, up to `MAX_HEAP`; the program
/// itself must fit below.
pub(crate) const HEAP_AREA: u64 = 0x1000_0000_0000;
const MAX_HEAP: u64 = 1 << 30;
/// The most memory a program's own segments may take.
const MAX_PROGRAM: u64 = 256 << 20;
/// Blocks of memory of a program's own (`Process::map`) are between these.
pub(crate) const MAP_AREA: u64 = 0x2000_0000_0000;
pub(crate) const MAP_AREA_END: u64 = 0x4000_0000_0000;
/// Windows' pixels appear from here on in a program's memory, a slot each.
const WINDOW_AREA: u64 = 0x5000_0000_0000;
/// Room for the biggest window, 2048 by 2048 pixels, with space between.
const WINDOW_SLOT: u64 = 32 * 1024 * 1024;
const MAX_WINDOWS: usize = 16;
/// Each program's stack ends here, just below the top of the lower half.
pub(crate) const STACK_TOP: u64 = 0x7FFF_FFFF_0000;
/// A Linux program's stack: 8 MiB, as Linux gives, its pages given as it
/// first touches them.
pub(crate) const LINUX_STACK: u64 = 8 << 20;
/// The stacks of threads a program starts: slot `n` ends at the top of
/// the `n`th piece of this size from `THREAD_STACK_AREA` up, and what's
/// below its stack in the piece stays unmapped.
const THREAD_STACK_AREA: u64 = 0x6000_0000_0000;
const THREAD_STACK_SLOT: u64 = 16 << 20;
const MIN_THREAD_STACK: u64 = 16 * 1024;
const MAX_THREAD_STACK: u64 = 8 << 20;
/// The most threads a program may start, besides its first.
const MAX_STARTED_THREADS: usize = 32;
/// 1 MiB: room for deep calls (the JavaScript engine runs a script's
/// calls on it, one Rust call nested in another).
pub(crate) const STACK_SIZE: u64 = 1024 * 1024;
/// Flags a program starts with: interrupts on.
const USER_FLAGS: u64 = 0x202;

const OUT_OF_MEMORY: &str = "out of memory";
const TRUNCATED: &str = "the program file is truncated";

static PROGRAMS: Once<Vec<Module>> = Once::new();

/// Remembers the programs the bootloader loaded.
pub fn init(modules: &[Module]) {
    PROGRAMS.call_once(|| modules.to_vec());
}

pub fn programs() -> &'static [Module] {
    PROGRAMS.get().map_or(&[], Vec::as_slice)
}

pub fn find(name: &str) -> Option<&'static Module> {
    programs().iter().find(|p| p.name() == name)
}

/// The file of a program the bootloader loaded.
pub fn module_file(program: &Module) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(memory::phys_to_virt(program.phys_start) as *const u8, program.len as usize) }
}

/// A program's page tables. The upper half is shared with the kernel (and
/// out of reach in user mode); the lower half is the program's own.
pub struct AddressSpace {
    tables: u64,
    /// How many pages of its own it has mapped (not borrowed ones).
    pages: u64,
}

impl AddressSpace {
    fn new() -> Option<AddressSpace> {
        let tables = memory::allocate_zeroed_frame()?;
        let kernel = paging::table_at(&KernelFrames, memory::kernel_tables());
        paging::table_at(&KernelFrames, tables)[256..].copy_from_slice(&kernel[256..]);
        Some(AddressSpace { tables, pages: 0 })
    }

    /// The frame backing `page`. Maps a fresh zeroed one if there's none
    /// yet; if there is, widens its permissions to include `flags`.
    fn page(&mut self, page: u64, flags: u64) -> Option<u64> {
        let Some((frame, existing)) = paging::lookup(&KernelFrames, self.tables, page) else {
            let frame = memory::allocate_zeroed_frame()?;
            if paging::map(&mut KernelFrames, self.tables, page, frame, flags | USER, false).is_none() {
                memory::free_frame(frame);
                return None;
            }
            self.pages += 1;
            return Some(frame);
        };
        // Two segments share this page: it needs what both of them need.
        let merged = ((existing | flags) & WRITABLE) | (existing & flags & NO_EXECUTE);
        if merged != existing & (WRITABLE | NO_EXECUTE) {
            paging::unmap(&KernelFrames, self.tables, page)?;
            paging::map(&mut KernelFrames, self.tables, page, frame, merged | USER, false)?;
        }
        Some(frame)
    }

    /// Maps `frames`, which belong to someone else, one page after another
    /// from `address` on. They aren't freed with the address space.
    fn share(&mut self, address: u64, frames: &[u64], flags: u64) -> Option<()> {
        for (i, &frame) in frames.iter().enumerate() {
            let page = address + i as u64 * PAGE_SIZE;
            if paging::map(&mut KernelFrames, self.tables, page, frame, flags | USER | BORROWED, false).is_none() {
                // Nothing has touched these pages yet, so no other core
                // can have them cached.
                for done in 0..i as u64 {
                    paging::unmap(&KernelFrames, self.tables, address + done * PAGE_SIZE);
                }
                return None;
            }
        }
        Some(())
    }

    /// Takes `pages` pages of its own from `address` on out of the address
    /// space and returns their frames, to be freed once every core has
    /// forgotten them. (Pages that aren't there are skipped.)
    fn take(&mut self, address: u64, pages: u64) -> Vec<u64> {
        let mut frames = Vec::new();
        let end = address + pages * PAGE_SIZE;
        let mut at = address;
        while let Some(page) = self.next_present(at, end) {
            at = page + PAGE_SIZE;
            match paging::lookup(&KernelFrames, self.tables, page) {
                Some((_, flags)) if flags & BORROWED == 0 => {}
                _ => continue,
            }
            if let Some(frame) = paging::unmap(&KernelFrames, self.tables, page) {
                frames.push(frame);
                self.pages -= 1;
            }
        }
        frames
    }

    /// The first page from `at` on, before `end`, that's mapped (skipping
    /// what has no page tables a table at a time).
    fn next_present(&self, mut at: u64, end: u64) -> Option<u64> {
        while at < end {
            let next = paging::skip_unmapped(&KernelFrames, self.tables, at);
            if next > at {
                at = next;
                continue;
            }
            if paging::lookup(&KernelFrames, self.tables, at).is_some() {
                return Some(at);
            }
            at += PAGE_SIZE;
        }
        None
    }

    /// Gives `page` exactly `flags` (USER among them if the program may
    /// reach it at all; a Linux program's memory it may not touch is kept
    /// without): a fresh zero-filled frame if there's none yet. Returns the
    /// frame, and whether a page that was there changed (cores may still
    /// remember it as it was).
    ///
    /// A page it shares with a copy of the program (after `fork`) becomes
    /// its own first, copied if the other still has it, as the caller may
    /// write to it. The frame it had before is then in `replaced`, for the
    /// caller to release once the cores have forgotten it.
    fn set_page(&mut self, page: u64, flags: u64, replaced: &mut Vec<u64>) -> Option<(u64, bool)> {
        const KEPT: u64 = USER | WRITABLE | NO_EXECUTE | COPY_ON_WRITE;
        let Some((frame, existing)) = paging::lookup(&KernelFrames, self.tables, page) else {
            let frame = memory::allocate_zeroed_frame()?;
            if paging::map(&mut KernelFrames, self.tables, page, frame, flags, false).is_none() {
                memory::free_frame(frame);
                return None;
            }
            self.pages += 1;
            return Some((frame, false));
        };
        if existing & BORROWED != 0 {
            return None;
        }
        let own = if existing & COPY_ON_WRITE != 0 && memory::is_shared(frame) {
            let copy = memory::allocate_frame()?;
            unsafe { core::ptr::copy_nonoverlapping(memory::phys_to_virt(frame) as *const u8, memory::phys_to_virt(copy) as *mut u8, PAGE_SIZE as usize) };
            copy
        } else {
            frame
        };
        if own == frame && existing & KEPT == flags & KEPT {
            return Some((frame, false));
        }
        paging::unmap(&KernelFrames, self.tables, page)?;
        if own != frame {
            replaced.push(frame);
        }
        if paging::map(&mut KernelFrames, self.tables, page, own, flags, false).is_none() {
            // (Can't happen: its page tables are there.)
            memory::release_frame(own);
            self.pages -= 1;
            return None;
        }
        Some((own, true))
    }

    /// Gives `page`, if it's there, `flags`, but a page shared with a copy
    /// of the program stays read-only (written to, it becomes the
    /// program's own: see `Process::linux_fill`). Returns whether it
    /// changed.
    fn protect_page(&mut self, page: u64, flags: u64) -> bool {
        const KEPT: u64 = USER | WRITABLE | NO_EXECUTE | COPY_ON_WRITE | SHARED;
        let Some((frame, existing)) = paging::lookup(&KernelFrames, self.tables, page) else { return false };
        let flags = if existing & COPY_ON_WRITE != 0 { (flags & !WRITABLE) | COPY_ON_WRITE } else { flags | (existing & SHARED) };
        if existing & BORROWED != 0 || existing & KEPT == flags & KEPT {
            return false;
        }
        paging::unmap(&KernelFrames, self.tables, page);
        let _ = paging::map(&mut KernelFrames, self.tables, page, frame, flags, false);
        true
    }

    /// Takes `pages` borrowed pages from `address` on out of the address
    /// space (their frames aren't freed: they belong to someone else).
    fn unshare(&mut self, address: u64, pages: u64) {
        for page in 0..pages {
            paging::unmap(&KernelFrames, self.tables, address + page * PAGE_SIZE);
        }
    }

    /// Copies `data` into the program's memory at `address`, which must
    /// already be mapped there. Only the program's own memory: never the
    /// kernel's (whose tables the upper half shares).
    fn write(&self, address: u64, data: &[u8]) -> Option<()> {
        self.write_below(address, data, HEAP_AREA)
    }

    /// The same, for the top of the stack (a Linux program's arguments).
    fn write_stack(&self, address: u64, data: &[u8]) -> Option<()> {
        (address >= STACK_TOP - STACK_SIZE).then_some(())?;
        self.write_below(address, data, STACK_TOP)
    }

    fn write_below(&self, address: u64, data: &[u8], limit: u64) -> Option<()> {
        let mut done = 0;
        while done < data.len() {
            let at = address.checked_add(done as u64)?;
            if at >= limit {
                return None;
            }
            let (phys, flags) = paging::lookup(&KernelFrames, self.tables, at)?;
            if flags & USER == 0 {
                return None;
            }
            let chunk = ((PAGE_SIZE - at % PAGE_SIZE) as usize).min(data.len() - done);
            unsafe {
                core::ptr::copy_nonoverlapping(data[done..].as_ptr(), memory::phys_to_virt(phys) as *mut u8, chunk)
            };
            done += chunk;
        }
        Some(())
    }
}

impl Drop for AddressSpace {
    /// Frees every page and table in the lower half; the upper half is the
    /// kernel's. Must not run while these tables are active.
    fn drop(&mut self) {
        free_tables(&paging::table_at(&KernelFrames, self.tables)[..256], 3);
        memory::free_frame(self.tables);
    }
}

/// Frees what `entries` point to: pages at level 0 (unless borrowed),
/// tables (and everything below them) above that.
fn free_tables(entries: &[u64], level: u32) {
    for &entry in entries.iter().filter(|&&e| e & PRESENT != 0) {
        let frame = entry & ADDRESS;
        if level > 0 {
            free_tables(paging::table_at(&KernelFrames, frame), level - 1);
        } else if entry & BORROWED != 0 {
            continue;
        } else {
            // (A page shared with a copy of the program stays for it.)
            memory::release_frame(frame);
            continue;
        }
        memory::free_frame(frame);
    }
}

/// What `load` made: the program's memory, where its thread starts and its
/// stack pointer, and (a Linux program's) the areas of memory it has, each
/// with what may be done with it (see linux/memory.rs).
struct Loaded {
    space: AddressSpace,
    entry: u64,
    stack: u64,
    areas: Vec<InitialArea>,
}

/// What a Linux program is started with: its arguments (the first its name,
/// as it was asked for), its environment's variables, where its file is
/// (as Linux programs see it), and the page cache's handle on its file, if
/// it could be cached (see `read_program`).
pub struct LinuxStart<'a> {
    pub argv: &'a [String],
    pub env: &'a [String],
    pub path: &'a str,
    pub file: Option<Arc<Mapped>>,
}

/// A segment placed in memory: where it starts and ends, its flags, and
/// the whole pages of it that show the file's pages in the page cache (a
/// Linux program's, mapped private as they're touched, as Linux maps
/// them): where they start and end, the cache's handle, and the place in
/// the file they start at. The rest of it is copied in.
struct Placed {
    start: u64,
    end: u64,
    flags: u32,
    cached: Option<(u64, u64, Arc<Mapped>, u64)>,
}

/// Copies a program into a new address space. A Linux program (`linux`:
/// what it's started with) isn't relocated (one built to run anywhere
/// relocates itself), and finds its arguments, environment and what it's
/// told about itself on its stack, as Linux leaves them; the whole pages
/// of its file's it has are the page cache's, if it could be cached. One
/// that uses shared libraries names its loader (Linux's "interpreter",
/// such as "/lib/ld-musl-x86_64.so.1"): that's loaded too, the same way,
/// and starts first, to load the libraries and then start the program.
fn load(file: &[u8], linux: Option<&LinuxStart>) -> Result<Loaded, &'static str> {
    let elf = Elf::parse(file)?;
    let bias = match (elf.is_position_independent(), linux.is_some()) {
        (true, true) => LINUX_PROGRAM_BASE,
        (true, false) => PROGRAM_BASE,
        (false, _) => 0,
    };
    let mut space = AddressSpace::new().ok_or(OUT_OF_MEMORY)?;

    // Where each segment went, and how it may be used: relocations may
    // only write inside the program's own segments, and it must start in
    // code.
    let mut segments = Vec::new();
    let mut total = 0u64;
    let cached = linux.and_then(|start| start.file.as_ref());
    place_segments(&mut space, &elf, bias, PAGE_SIZE..HEAP_AREA, cached, &mut segments, &mut total)?;

    let Some(start) = linux else {
        let mut relocated = true;
        elf.relocate(bias, |address, value| {
            let inside = segments.iter().any(|placed| address >= placed.start && address.checked_add(8).is_some_and(|last| last <= placed.end));
            relocated &= inside && space.write(address, &value.to_le_bytes()).is_some();
        })?;
        if !relocated {
            return Err("the program has a relocation outside its memory");
        }
        // The stack, with an unmapped guard page below it.
        for page in (STACK_TOP - STACK_SIZE..STACK_TOP).step_by(PAGE_SIZE as usize) {
            space.page(page, WRITABLE | memory::no_execute()).ok_or(OUT_OF_MEMORY)?;
        }
        let entry = bias.checked_add(elf.entry()).ok_or("the program is malformed")?;
        starts_in_code(&segments, entry)?;
        // As if the entry point had been called: the ABI wants RSP + 8 to
        // be 16-byte aligned at the start of a function.
        return Ok(Loaded { space, entry, stack: STACK_TOP - 8, areas: Vec::new() });
    };

    let program_entry = bias.checked_add(elf.entry()).ok_or("the program is malformed")?;
    let (mut entry, mut loader_base) = (program_entry, 0);
    if let Some(path) = elf.interpreter() {
        let program = crate::linux::read_loader(path)?;
        let loader = Elf::parse(&program.bytes)?;
        if !loader.is_position_independent() || loader.interpreter().is_some() {
            return Err("the program's loader isn't one Genesis can start");
        }
        // At the start of the area for blocks of memory, before anything
        // the program maps itself.
        let low = loader.loadable().map(|s| s.vaddr / PAGE_SIZE * PAGE_SIZE).min().ok_or("the program's loader is malformed")?;
        loader_base = MAP_AREA.checked_sub(low).ok_or("the program's loader is malformed")?;
        place_segments(&mut space, &loader, loader_base, MAP_AREA..MAP_AREA_END, program.cached.as_ref(), &mut segments, &mut total)?;
        entry = loader_base.checked_add(loader.entry()).ok_or("the program's loader is malformed")?;
    }
    starts_in_code(&segments, entry)?;

    // The stack: its pages come as the program touches them, besides those
    // its arguments are put in now.
    let (image, stack) = crate::linux::initial_stack(&elf, bias, program_entry, loader_base, start, STACK_TOP)?;
    for page in (stack / PAGE_SIZE * PAGE_SIZE..STACK_TOP).step_by(PAGE_SIZE as usize) {
        space.page(page, WRITABLE | memory::no_execute()).ok_or(OUT_OF_MEMORY)?;
    }
    space.write_stack(STACK_TOP - image.len() as u64, &image).ok_or("the program's arguments don't fit on its stack")?;

    // Its areas: a page two segments share is in the first one's, which
    // may then be used as both may; the pages that are the cache's are
    // areas of their own.
    let mut areas: Vec<InitialArea> = Vec::new();
    for placed in &segments {
        let prot = crate::linux::prot_of_segment(placed.flags);
        let (mut first, last) = (placed.start / PAGE_SIZE * PAGE_SIZE, placed.end.next_multiple_of(PAGE_SIZE));
        if let Some(previous) = areas.last_mut().filter(|previous| previous.end > first) {
            previous.prot |= prot;
            first = previous.end;
        }
        let mut add = |start: u64, end: u64, file: Option<(Arc<dyn crate::linux::Pages>, u64)>| {
            if start < end {
                areas.push(InitialArea { start, end, prot, file });
            }
        };
        match &placed.cached {
            Some((shown_from, shown_to, cached, offset)) => {
                let from = (*shown_from).max(first);
                add(first, from, None);
                add(from, *shown_to, Some((cached.clone() as Arc<dyn crate::linux::Pages>, offset + (from - shown_from))));
                add(*shown_to, last, None);
            }
            None => add(first, last, None),
        }
    }
    areas.push(InitialArea { start: STACK_TOP - LINUX_STACK, end: STACK_TOP, prot: crate::linux::PROT_READ | crate::linux::PROT_WRITE, file: None });
    Ok(Loaded { space, entry, stack, areas })
}

/// Copies `elf`'s segments into `space`, `bias` bytes above where they
/// were linked to run, which must be within `room`. Notes each one's
/// start, end and flags in `segments`, and their size in `total`. With
/// the page cache's handle on the file (`cached`), a segment's whole pages
/// of the file aren't copied, but left to show the cache's (see `Placed`):
/// all but a page another segment has part of too, and the last part of
/// the file's (the rest of that page is zeros: the segment's "bss").
fn place_segments(space: &mut AddressSpace, elf: &Elf, bias: u64, room: core::ops::Range<u64>, cached: Option<&Arc<Mapped>>, segments: &mut Vec<Placed>, total: &mut u64) -> Result<(), &'static str> {
    // Where the last segment's pages end.
    let mut previous_end = 0;
    for segment in elf.loadable() {
        let start = bias.checked_add(segment.vaddr).ok_or("the program is malformed")?;
        let end = start.checked_add(segment.mem_size).ok_or("the program is malformed")?;
        if start < room.start || end > room.end {
            return Err("the program wants memory outside the program area");
        }
        if segment.file_size > segment.mem_size {
            return Err("the program is malformed");
        }
        *total = total.saturating_add(segment.mem_size);
        if *total > MAX_PROGRAM {
            return Err("the program is too big (at most 256 MiB)");
        }
        let in_file = segment.offset.checked_add(segment.file_size).ok_or("the program is malformed")?;
        if elf.segment_data(&segment).is_none() && cached.is_none_or(|cached| in_file > cached.size()) {
            return Err(TRUNCATED);
        }
        let first = start / PAGE_SIZE * PAGE_SIZE;
        // (Only where its place in memory and in the file are as far into
        // a page, as a linker puts them so a segment can be mapped.)
        let shown = cached.filter(|_| start % PAGE_SIZE == segment.offset % PAGE_SIZE).and_then(|cached| {
            let from = if first < previous_end { first + PAGE_SIZE } else { first };
            let to = (start + segment.file_size) / PAGE_SIZE * PAGE_SIZE;
            (from < to).then(|| (from, to, cached.clone(), (segment.offset + from).wrapping_sub(start)))
        });
        let mut flags = 0;
        if segment.flags & PF_WRITE != 0 {
            flags |= WRITABLE;
        }
        if segment.flags & PF_EXECUTE == 0 {
            flags |= memory::no_execute();
        }
        let (from, to) = shown.as_ref().map_or((0, 0), |shown| (shown.0, shown.1));
        for page in (first..end).step_by(PAGE_SIZE as usize) {
            if !(from..to).contains(&page) {
                space.page(page, flags).ok_or(OUT_OF_MEMORY)?;
            }
        }
        // What isn't shown is copied: before those pages, and after.
        let copy = |from: u64, to: u64| -> Result<(), &'static str> {
            let data = file_bytes(elf, cached, segment.offset + from, to - from)?;
            space.write_below(start + from, &data, room.end).ok_or("the program is malformed")
        };
        if shown.is_none() {
            copy(0, segment.file_size)?;
        } else {
            copy(0, from.saturating_sub(start).min(segment.file_size))?;
            copy((to - start).min(segment.file_size), segment.file_size)?;
        }
        segments.push(Placed { start, end, flags: segment.flags, cached: shown });
        previous_end = end.next_multiple_of(PAGE_SIZE);
    }
    Ok(())
}

/// `count` bytes of a program's file from `offset` on: from what was read
/// of it, or else from the page cache.
fn file_bytes<'a>(elf: &Elf<'a>, cached: Option<&Arc<Mapped>>, offset: u64, count: u64) -> Result<Cow<'a, [u8]>, &'static str> {
    if let Some(data) = elf.bytes(offset, count) {
        return Ok(Cow::Borrowed(data));
    }
    let cached = cached.ok_or(TRUNCATED)?;
    let mut data = Vec::new();
    data.try_reserve_exact(count as usize).map_err(|_| OUT_OF_MEMORY)?;
    data.resize(count as usize, 0);
    if cached.read_at(offset, &mut data)? != count as usize {
        return Err(TRUNCATED);
    }
    Ok(Cow::Owned(data))
}

/// A program must start somewhere in its own code.
fn starts_in_code(segments: &[Placed], entry: u64) -> Result<(), &'static str> {
    if segments.iter().any(|placed| placed.flags & PF_EXECUTE != 0 && (placed.start..placed.end).contains(&entry)) {
        Ok(())
    } else {
        Err("the program's starting point isn't in its code")
    }
}

/// Where a program's thread starts, before it drops into user mode, and
/// the value it gets in RDI.
struct Launch {
    entry: u64,
    stack: u64,
    arg: u64,
}

/// A program's file, as far as a loader needs (see `read_program`), and
/// the page cache's handle on it, if it could be cached: a Linux program's
/// pages are then the cache's, shared with every process running it.
pub struct Program {
    pub bytes: Vec<u8>,
    pub cached: Option<Arc<Mapped>>,
}

/// Reads a program file only as far as a loader needs: its headers and
/// segments, not the debug information that may follow (most of a
/// development build). Through the page cache, if it can be: read once
/// for every process that runs it. Of a Linux program in the cache, only
/// the start is copied out: its pages are shown from there, and what's
/// between them read from there too (see `file_bytes`).
pub fn read_program(path: &str) -> Result<Program, &'static str> {
    const FIRST: u64 = 64 * 1024;
    const START: u64 = PAGE_SIZE;
    let Some(cached) = crate::files::cached(path)? else {
        let mut bytes = crate::files::read_start(path, FIRST)?;
        let needed = Elf::parse(&bytes)?.loaded_size()?;
        if needed <= bytes.len() as u64 {
            bytes.truncate(needed as usize);
        } else {
            bytes = crate::files::read_start(path, needed)?;
        }
        return Ok(Program { bytes, cached: None });
    };
    let read = |most: u64| -> Result<Vec<u8>, &'static str> {
        let wanted = usize::try_from(cached.size().min(most)).map_err(|_| "the program is too big")?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(wanted).map_err(|_| "there isn't enough memory to open that file")?;
        bytes.resize(wanted, 0);
        if cached.read_at(0, &mut bytes)? != wanted {
            return Err("the filesystem is damaged (a file is shorter than it says)");
        }
        Ok(bytes)
    };
    let mut bytes = read(START)?;
    let mut described = Elf::parse(&bytes)?.described_size();
    if described.is_err() {
        // (The program headers mostly follow the file's own, but a tool that
        // changes programs may have put them further on.)
        bytes = read(FIRST)?;
        described = Elf::parse(&bytes)?.described_size();
    }
    let described = described?;
    if described > bytes.len() as u64 {
        bytes = read(described)?;
    }
    let elf = Elf::parse(&bytes)?;
    if !elf.has_note(b"Genesis") {
        return Ok(Program { bytes, cached: Some(cached) });
    }
    let needed = elf.loaded_size()?;
    if needed <= bytes.len() as u64 {
        bytes.truncate(needed as usize);
    } else {
        bytes = read(needed)?;
    }
    Ok(Program { bytes, cached: Some(cached) })
}

/// Starts the program in `file` as a new process, with command-line
/// arguments `args`, in the folder `cwd`. Returns its thread.
pub fn spawn(name: &str, file: &[u8], args: &str, cwd: &str) -> Result<ThreadId, &'static str> {
    spawn_with(name, file, args, cwd, FileTable::new())
}

/// The same, with `files` as its open files (for a program in a pipe: see
/// `FileTable::piped`).
pub fn spawn_with(name: &str, file: &[u8], args: &str, cwd: &str, files: FileTable) -> Result<ThreadId, &'static str> {
    spawn_program(name, name, file, None, args, cwd, files, false)
}

/// The same, for a program the terminal runs, from the file at `path`.
///
/// A program without Genesis's note (see user/src/lib.rs) is a Linux
/// program: it makes Linux's system calls, and starts as Linux starts one.
/// It's a process of its own, in a group and session of its own, and if
/// it's run in the terminal (`terminal`), the terminal is its: Ctrl+C
/// interrupts it, and it may set how the terminal behaves (see
/// linux/terminal.rs). `cached` is the page cache's handle on the file, if
/// it could be cached (see `read_program`).
#[allow(clippy::too_many_arguments)]
pub fn spawn_program(name: &str, path: &str, file: &[u8], cached: Option<Arc<Mapped>>, args: &str, cwd: &str, files: FileTable, terminal: bool) -> Result<ThreadId, &'static str> {
    let linux = !Elf::parse(file)?.has_note(b"Genesis");
    if !linux {
        let Loaded { space, entry, stack, .. } = load(file, None)?;
        let tables = space.tables;
        let process = Arc::new(Process::new(name, space, cwd, None, args, files));
        return start(name, tables, process, enter_user_mode, Box::new(Launch { entry, stack, arg: 0 }));
    }
    let argv: Vec<String> = core::iter::once(String::from(name)).chain(crate::linux::split_arguments(args)).collect();
    let env = crate::linux::environment();
    let Loaded { space, entry, stack, areas } = load(file, Some(&LinuxStart { argv: &argv, env: &env, path, file: cached }))?;
    let tables = space.tables;
    let state = crate::linux::State::first(name, path, &areas, terminal)?;
    let slot = state.slot();
    let process = Arc::new(Process::new(name, space, cwd, Some(state), args, files));
    let started = start(name, tables, process, enter_user_mode, Box::new(Launch { entry, stack, arg: 0 }));
    crate::linux::started(slot, started.ok());
    started
}

impl Process {
    fn new(name: &str, memory: AddressSpace, cwd: &str, linux: Option<crate::linux::State>, args: &str, files: FileTable) -> Process {
        Process {
            name: String::from(name),
            own_pages: AtomicU64::new(memory.pages),
            memory: Mutex::new(memory),
            cwd: Mutex::new(String::from(cwd)),
            linux,
            args: String::from(args),
            files: Mutex::new(files),
            windows: Mutex::new(Vec::new()),
            killed: AtomicBool::new(false),
            heap_end: Mutex::new(HEAP_AREA),
            blocks: Mutex::new(BTreeMap::new()),
            last_error: Mutex::new(String::new()),
            window_pages: AtomicU64::new(0),
            thread_stacks: Mutex::new([None; MAX_STARTED_THREADS]),
            ended: [const { AtomicU64::new(0) }; 4],
            streams: Mutex::new(crate::net::stream::Streams::default()),
        }
    }
}

/// Starts `process`'s first thread, named `name`, in the address space whose
/// page tables are at `tables`: `entry(launch)` drops into the program.
fn start<T>(name: &str, tables: u64, process: Arc<Process>, entry: fn(usize), launch: Box<T>) -> Result<ThreadId, &'static str> {
    let launch = Box::into_raw(launch) as usize;
    scheduler::spawn_in(name, entry, launch, tables, Some(process)).ok_or_else(|| {
        drop(unsafe { Box::from_raw(launch as *mut T) });
        "no room for another thread"
    })
}

/// Starts a copy of the running Linux program (its `fork`): a process with
/// a copy of its memory (shared until written: see `linux_fork_memory`),
/// `files` (the program's, shared) and `state`, whose thread goes on from
/// where the program's did, with `registers`, the same vector registers and
/// FS base `fs_base` (and its number put where `child_tid` says, if it
/// does). Nobody waits for the thread: the Linux program's parent hears
/// when it ends (see linux/processes.rs). Returns the thread.
pub fn fork_linux(parent: &Process, state: crate::linux::State, files: FileTable, registers: Registers, fs_base: u64, child_tid: Option<(u64, u32)>, thread: crate::linux::NewThread) -> Result<ThreadId, &'static str> {
    let memory = parent.linux_fork_memory()?;
    let tables = memory.tables;
    let vectors = VectorState::new().ok_or(OUT_OF_MEMORY)?;
    // (The program's own, still in this core's registers: the kernel uses
    // none of them.)
    unsafe { crate::vectors::save(vectors.as_ptr()) };
    let process = Arc::new(Process::new(&parent.name, memory, &parent.cwd(), Some(state), &parent.args, files));
    start_linux(process, tables, false, Resume { registers, fs_base, gs_base: scheduler::gs_base(), tls: scheduler::tls(), data_selectors: crate::cpu::read_data_selectors(), vectors: Some(vectors), child_tid }, thread)
}

/// Starts another thread in the running Linux program (`clone` with
/// CLONE_THREAD): in the same process, its memory and everything else
/// shared, going on from `registers` (its own stack among them), the same
/// vector registers, FS base `fs_base` (its thread-local storage), and
/// `thread` as its Linux self. Nobody joins it: it says when it ends (see
/// linux/threads.rs). Returns it.
pub fn start_linux_thread(process: &Arc<Process>, registers: Registers, fs_base: u64, thread: crate::linux::NewThread) -> Result<ThreadId, &'static str> {
    if process.killed() {
        return Err("the program is ending");
    }
    let tables = process.memory.lock().tables;
    let vectors = VectorState::new().ok_or(OUT_OF_MEMORY)?;
    unsafe { crate::vectors::save(vectors.as_ptr()) };
    start_linux(process.clone(), tables, true, Resume { registers, fs_base, gs_base: scheduler::gs_base(), tls: scheduler::tls(), data_selectors: crate::cpu::read_data_selectors(), vectors: Some(vectors), child_tid: None }, thread)
}

/// Starts a Linux thread of `process`, going on from `resume`: its first,
/// or another (`worker`). Nobody joins it.
fn start_linux(process: Arc<Process>, tables: u64, worker: bool, resume: Resume, thread: crate::linux::NewThread) -> Result<ThreadId, &'static str> {
    let resume = Box::into_raw(Box::new(resume)) as usize;
    let id = scheduler::spawn_linux(process, tables, worker, resume_user_mode, resume, |id| crate::linux::thread_starts(id, &thread)).ok_or_else(|| {
        drop(unsafe { Box::from_raw(resume as *mut Resume) });
        "no room for another thread"
    })?;
    scheduler::detach(id);
    Ok(id)
}

/// A Linux program's next program (`execve`), loaded and ready: see
/// `prepare_exec`.
pub struct Exec {
    pub process: Arc<Process>,
    tables: u64,
    pub entry: u64,
    pub stack: u64,
}

/// Loads `file` to replace the running Linux program `old` (its
/// `execve`), started with `start`, its state made by `state` from its
/// areas of memory. It keeps `old`'s open files (but those marked to close
/// on exec) and folder. Nothing changes yet: `finish_exec` switches to it,
/// once the system call has let go of the old program.
pub fn prepare_exec(old: &Process, name: &str, file: &[u8], start: &LinuxStart, state: impl FnOnce(&[InitialArea]) -> crate::linux::State) -> Result<Exec, &'static str> {
    if Elf::parse(file)?.has_note(b"Genesis") {
        return Err("that's one of Genesis's own programs, which a Linux program can't run");
    }
    let Loaded { space, entry, stack, areas } = load(file, Some(start))?;
    let tables = space.tables;
    let state = state(&areas);
    let mut files = core::mem::replace(&mut *old.files.lock(), FileTable::empty());
    crate::linux::files_closed(files.close_on_exec());
    let args = start.argv.get(1..).unwrap_or_default().join(" ");
    let process = Arc::new(Process::new(name, space, &old.cwd(), Some(state), &args, files));
    Ok(Exec { process, tables, entry, stack })
}

/// Switches the running thread to the program `prepare_exec` loaded, and
/// lets go of the old one (its memory, once this core no longer uses it).
/// The thread's registers start afresh: the vector registers as a new
/// thread's, no FS base. Returns where the program starts and its stack.
pub fn finish_exec(exec: Exec) -> (u64, u64) {
    let Exec { process, tables, entry, stack } = exec;
    let name = process.name.clone();
    let old = scheduler::replace_process(process, tables, &name);
    drop(old);
    scheduler::set_fs_base(0);
    scheduler::set_gs_base(0);
    scheduler::set_all_tls([0; crate::gdt::TLS_ENTRIES]);
    scheduler::set_data_selectors([0; 2]);
    if let Some(fresh) = VectorState::new() {
        crate::cpu::without_interrupts(|| unsafe { crate::vectors::restore(fresh.as_ptr()) });
    }
    (entry, stack)
}

/// Where a copy of a Linux program (`fork_linux`) goes on: its registers as
/// the original's were, but RAX (0: it's the copy), its FS base and vector
/// registers.
struct Resume {
    registers: Registers,
    fs_base: u64,
    /// Its GS base: the creator's (as Linux's clone and fork keep it).
    gs_base: u64,
    /// Its thread-local segments, DS and ES: the creator's, as on Linux.
    tls: [u64; crate::gdt::TLS_ENTRIES],
    data_selectors: [u16; 2],
    vectors: Option<VectorState>,
    child_tid: Option<(u64, u32)>,
}

/// Drops into a copy of a Linux program where the original was, every
/// register as it was (`iretq` restores them all, RCX and R11 too).
fn resume_user_mode(resume: usize) {
    let Resume { registers: r, fs_base, gs_base, tls, data_selectors, vectors, child_tid } = *unsafe { Box::from_raw(resume as *mut Resume) };
    if let Some(vectors) = vectors {
        crate::cpu::without_interrupts(|| unsafe { crate::vectors::restore(vectors.as_ptr()) });
    }
    scheduler::set_fs_base(fs_base);
    scheduler::set_gs_base(gs_base);
    scheduler::set_all_tls(tls);
    scheduler::set_data_selectors(data_selectors);
    if let Some((address, pid)) = child_tid {
        let _ = crate::usercopy::write(address, &pid.to_le_bytes());
    }
    // What `iretq` and the pops below take, in order.
    let mut frame: [u64; 20] = [
        r.r15, r.r14, r.r13, r.r12, r.rbp, r.rbx, r.r11, r.r10, r.r9, r.r8, r.rax, r.rcx, r.rdx, r.rsi, r.rdi,
        r.rcx, USER_CODE as u64, (r.r11 & USER_FLAGS_KEPT) | USER_FLAGS, r.rsp, USER_DATA as u64,
    ];
    // One sent a signal before it ever ran handles it first.
    crate::linux::signal_at_start(&mut frame);
    drop_to_user(&frame)
}

/// Goes to user mode with every register as `frame` says (R15, R14, R13,
/// R12, RBP, RBX, R11, R10, R9, R8, RAX, RCX, RDX, RSI, RDI, then RIP, CS,
/// RFLAGS, RSP and SS, as `iretq` takes them). Never returns; the kernel
/// stack starts again at the next way in.
pub fn drop_to_user(frame: &[u64; 20]) -> ! {
    unsafe {
        asm!(
            // Interrupts off from here: one arriving after `swapgs` would
            // find the program's GS base.
            "cli",
            "mov rsp, {frame}",
            "pop r15",
            "pop r14",
            "pop r13",
            "pop r12",
            "pop rbp",
            "pop rbx",
            "pop r11",
            "pop r10",
            "pop r9",
            "pop r8",
            "pop rax",
            "pop rcx",
            "pop rdx",
            "pop rsi",
            "pop rdi",
            "swapgs",
            "iretq",
            frame = in(reg) frame.as_ptr(),
            options(noreturn),
        )
    }
}

/// The flags a program may set itself (carry, parity, adjust, zero, sign,
/// direction, overflow): the rest are the kernel's.
pub const USER_FLAGS_KEPT: u64 = 0x0CD5;

/// Switches to user mode at the program's entry point, by faking the stack
/// frame an interrupt from user mode would have left and "returning" to it.
fn enter_user_mode(launch: usize) {
    let Launch { entry, stack, arg } = *unsafe { Box::from_raw(launch as *mut Launch) };
    unsafe {
        asm!(
            "push {ss}",
            "push {rsp}",
            "push {flags}",
            "push {cs}",
            "push {rip}",
            // Leave no kernel values behind in the registers.
            "xor eax, eax",
            "xor ebx, ebx",
            "xor ecx, ecx",
            "xor edx, edx",
            "xor esi, esi",
            "xor ebp, ebp",
            "xor r8d, r8d",
            "xor r9d, r9d",
            "xor r10d, r10d",
            "xor r11d, r11d",
            "xor r12d, r12d",
            "xor r13d, r13d",
            "xor r14d, r14d",
            "xor r15d, r15d",
            // Programs run with a zero GS base; this core's `Cpu` waits in
            // the other slot until the next `swapgs` on the way back in.
            // (Interrupts off first: one arriving after `swapgs` would find
            // the program's.)
            "cli",
            "swapgs",
            "iretq",
            ss = in(reg) USER_DATA as u64,
            rsp = in(reg) stack,
            flags = in(reg) USER_FLAGS,
            cs = in(reg) USER_CODE as u64,
            rip = in(reg) entry,
            // (RDI isn't cleared: it carries the thread's argument.)
            in("rdi") arg,
            options(noreturn),
        )
    }
}

/// The 32-bit word at `address` in a program's memory (the address space
/// whose page tables are at `tables`), if it's there and the program may
/// read it. It's read through the kernel's direct map of all memory, so it
/// can't fault even if another of the program's threads unmaps it at the
/// same moment (it may then read what was there). Needs no locks.
pub fn read_word(tables: u64, address: u64) -> Option<u32> {
    let (phys, _) = find_word(tables, address)?;
    // (Aligned, so it doesn't cross into another page.)
    let word = memory::phys_to_virt(phys) as *const AtomicU32;
    Some(unsafe { (*word).load(SeqCst) })
}

/// The same word's place in physical memory, if it's in memory programs
/// share on purpose: the same for all of them, wherever each has it mapped,
/// and as long as any does.
pub fn shared_word(tables: u64, address: u64) -> Option<u64> {
    find_word(tables, address).filter(|(_, flags)| flags & SHARED != 0).map(|(phys, _)| phys)
}

/// Where the word at `address` is in physical memory, and its page's flags,
/// if it's a word, there, and the program's to read.
fn find_word(tables: u64, address: u64) -> Option<(u64, u64)> {
    if !address.is_multiple_of(4) || address >= USER_END {
        return None;
    }
    paging::lookup(&KernelFrames, tables, address).filter(|(_, flags)| flags & USER != 0)
}
