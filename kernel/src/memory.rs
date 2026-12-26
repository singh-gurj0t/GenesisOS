//! Memory management: which physical RAM is free (a bitmap with one bit per
//! 4 KiB frame) and the kernel's page tables. `common::layout` describes
//! where everything lives.

use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::SeqCst};

use common::boot_info::{BootInfo, MemoryKind};
use common::layout::{KERNEL_STACKS, THREAD_STACKS};
pub use common::layout::{DIRECT_MAP, HEAP_START, PAGE_SIZE, SCRATCH_PAGE};
use common::paging::{self, FrameSource, PRESENT, WRITABLE};

use crate::sync::Mutex;
use crate::{apic, cpu, interrupts, scheduler, smp};

/// RAM below 1 MiB stays reserved: starting more CPU cores will need it.
const LOW_MEMORY_END: u64 = 0x10_0000;

static NO_EXECUTE_ENABLED: AtomicBool = AtomicBool::new(false);
/// Two free pages below 1 MiB, for starting other cores (0 if none found).
static LOW_PAGES: Mutex<[u64; 2]> = Mutex::new([0; 2]);
static FRAMES: Mutex<FrameAllocator> = Mutex::new(FrameAllocator::EMPTY);
/// How many frames there are, and how many are free but for those the cores
/// keep, for whoever only asks (every page a program touches does): written
/// with `FRAMES` locked.
static TOTAL: AtomicU64 = AtomicU64::new(0);
static FREE: AtomicU64 = AtomicU64::new(0);
/// Physical address of the kernel's top-level page table.
static KERNEL_TABLES: Mutex<u64> = Mutex::new(0);

/// Physical memory is always reachable through the direct map.
pub fn phys_to_virt(phys: u64) -> u64 {
    DIRECT_MAP + phys
}

/// Two free pages below 1 MiB, if the machine has them.
pub fn low_pages() -> Option<[u64; 2]> {
    let pages = *LOW_PAGES.lock();
    (pages[1] != 0).then_some(pages)
}

/// Physical address of the kernel's top-level page table.
pub fn kernel_tables() -> u64 {
    *KERNEL_TABLES.lock()
}

/// Flag for data pages: never executable, if the CPU can enforce that.
pub fn no_execute() -> u64 {
    if NO_EXECUTE_ENABLED.load(Relaxed) { paging::NO_EXECUTE } else { 0 }
}

/// Lets the page-table code in `common::paging` allocate frames.
pub struct KernelFrames;

impl FrameSource for KernelFrames {
    fn allocate_zeroed(&mut self) -> Option<u64> {
        allocate_zeroed_frame()
    }

    fn phys_to_virt(&self, phys: u64) -> u64 {
        phys_to_virt(phys)
    }
}

/// One bit per 4 KiB frame of RAM: 1 means in use (or not RAM), 0 means free.
struct FrameAllocator {
    /// Physical address of the bitmap.
    bitmap: u64,
    frames: u64,
    free: u64,
    total: u64,
    /// No frame before this word of the bitmap is free.
    next_word: usize,
}

impl FrameAllocator {
    const EMPTY: FrameAllocator = FrameAllocator { bitmap: 0, frames: 0, free: 0, total: 0, next_word: 0 };

    fn words(&mut self) -> &mut [u64] {
        let len = self.frames.div_ceil(64) as usize;
        unsafe { core::slice::from_raw_parts_mut(phys_to_virt(self.bitmap) as *mut u64, len) }
    }

    fn set_free(&mut self, frame: u64, free: bool) {
        let (word, bit) = ((frame / 64) as usize, 1 << (frame % 64));
        let words = self.words();
        if (words[word] & bit == 0) == free {
            return;
        }
        words[word] ^= bit;
        if free {
            self.free += 1;
            self.next_word = self.next_word.min(word);
        } else {
            self.free -= 1;
        }
    }

    /// Frees the whole frames inside `range`, except below 1 MiB.
    fn mark_free(&mut self, range: Range<u64>) {
        let first = range.start.max(LOW_MEMORY_END).div_ceil(PAGE_SIZE);
        let end = (range.end / PAGE_SIZE).min(self.frames);
        for frame in first..end {
            self.set_free(frame, true);
        }
    }

    /// Marks every frame that `range` touches as in use.
    fn mark_used(&mut self, range: Range<u64>) {
        let first = range.start / PAGE_SIZE;
        let end = range.end.div_ceil(PAGE_SIZE).min(self.frames);
        for frame in first..end {
            self.set_free(frame, false);
        }
    }

    /// `count` free frames in a row, above 1 MiB.
    fn allocate_run(&mut self, count: u64) -> Option<u64> {
        let mut start = LOW_MEMORY_END / PAGE_SIZE;
        let mut frame = start;
        while frame < self.frames {
            let (word, bit) = ((frame / 64) as usize, frame % 64);
            let bits = self.words()[word];
            if bits == u64::MAX && bit == 0 {
                // A whole word in use: skip it.
                frame += 64;
                start = frame;
                continue;
            }
            frame += 1;
            if bits & (1 << bit) != 0 {
                start = frame;
            } else if frame - start == count {
                for taken in start..frame {
                    self.set_free(taken, false);
                }
                return Some(start * PAGE_SIZE);
            }
        }
        None
    }

    /// The lowest free frame. (So one that was in use a moment ago, which
    /// the processor's caches still have, rather than going through all of
    /// memory; in a virtual machine, each one never used before is one the
    /// host has to find first.)
    fn allocate(&mut self) -> Option<u64> {
        let len = self.frames.div_ceil(64) as usize;
        for word in self.next_word..len {
            let bits = self.words()[word];
            if bits != u64::MAX {
                let frame = word as u64 * 64 + (!bits).trailing_zeros() as u64;
                self.set_free(frame, false);
                self.next_word = word;
                return Some(frame * PAGE_SIZE);
            }
        }
        None
    }
}

/// Does `change` with the frames locked.
fn with_frames<R>(change: impl FnOnce(&mut FrameAllocator) -> R) -> R {
    let mut frames = FRAMES.lock();
    let done = change(&mut frames);
    FREE.store(frames.free, Relaxed);
    done
}

/// The free frames a core keeps, those it freed last on top: so a program
/// that starts, or a page that's touched, takes no lock that another core
/// wants, and gets memory this core's caches have. To the bitmap, they're
/// in use. (As with the heap's small blocks, nobody waits for a core's.)
struct KeptFrames {
    frames: [u64; KEPT_FRAMES],
    count: usize,
}

/// How many a core keeps at most: 256 KiB. It takes half as many at once,
/// and gives back half.
const KEPT_FRAMES: usize = 64;

/// One core's, and how many for whoever only counts. (Each in cache lines
/// of its own.)
#[repr(align(128))]
struct CoreFrames {
    kept: Mutex<KeptFrames>,
    count: AtomicU64,
}

static CORE_FRAMES: [CoreFrames; smp::MAX_CPUS] =
    [const { CoreFrames { kept: Mutex::new(KeptFrames { frames: [0; KEPT_FRAMES], count: 0 }), count: AtomicU64::new(0) } }; smp::MAX_CPUS];

impl CoreFrames {
    /// Does `change` with the frames this core keeps; `None` if they can't
    /// be had just now.
    fn here<R>(change: impl FnOnce(&CoreFrames, &mut KeptFrames) -> R) -> Option<R> {
        if !smp::ready() {
            return None;
        }
        scheduler::stay();
        let core = &CORE_FRAMES[smp::current().index];
        let done = core.kept.try_lock().map(|mut kept| change(core, &mut kept));
        scheduler::leave();
        done
    }

    fn take(&self, kept: &mut KeptFrames) -> Option<u64> {
        if kept.count == 0 {
            with_frames(|frames| {
                while kept.count < KEPT_FRAMES / 2
                    && let Some(frame) = frames.allocate()
                {
                    kept.frames[kept.count] = frame;
                    kept.count += 1;
                }
                // (Before they're no longer counted there: at no moment
                // does there seem to be less than there is.)
                self.count.store(kept.count as u64, Relaxed);
            });
            // (The lowest first.)
            kept.frames[..kept.count].reverse();
        }
        kept.count = kept.count.checked_sub(1)?;
        self.count.store(kept.count as u64, Relaxed);
        Some(kept.frames[kept.count])
    }

    fn keep(&self, kept: &mut KeptFrames, frame: u64) {
        if kept.count == KEPT_FRAMES {
            // (Those freed longest ago.)
            self.give_back(kept, KEPT_FRAMES / 2);
        }
        kept.frames[kept.count] = frame;
        kept.count += 1;
        self.count.store(kept.count as u64, Relaxed);
    }

    /// Gives back the `count` that were freed longest ago.
    fn give_back(&self, kept: &mut KeptFrames, count: usize) {
        with_frames(|frames| kept.frames[..count].iter().for_each(|frame| frames.set_free(frame / PAGE_SIZE, true)));
        kept.frames.copy_within(count..kept.count, 0);
        kept.count -= count;
        self.count.store(kept.count as u64, Relaxed);
    }

    /// Gives back all that the cores keep, but those of one that's just
    /// using them.
    fn give_back_all() {
        for core in &CORE_FRAMES {
            if let Some(mut kept) = core.kept.try_lock() {
                let count = kept.count;
                core.give_back(&mut kept, count);
            }
        }
    }
}

/// How many frames are free, those the cores keep too.
fn free_frames() -> u64 {
    FREE.load(Relaxed) + CORE_FRAMES.iter().map(|core| core.count.load(Relaxed)).sum::<u64>()
}

/// Starts the physical memory manager and takes over the bootloader's page
/// tables.
pub fn init(boot_info: &BootInfo) {
    // The bootloader already turned this on; this just finds out whether it could.
    NO_EXECUTE_ENABLED.store(paging::enable_no_execute(), Relaxed);

    let free_regions = || boot_info.memory_regions().iter().filter(|r| r.kind == MemoryKind::Free);
    let frames = free_regions().map(|r| r.end).max().unwrap_or(0) / PAGE_SIZE;

    // The bitmap, and after it each frame's share count (see `share_frame`),
    // go in the first free region above 1 MiB that can hold them.
    let bitmap_bytes = frames.div_ceil(64) * 8;
    let counts_bytes = frames * 2;
    let bitmap = free_regions()
        .map(|r| (r.start.max(LOW_MEMORY_END), r.end))
        .find(|&(start, end)| start + bitmap_bytes + counts_bytes <= end)
        .map(|(start, _)| start)
        .expect("no room for the memory bitmap");

    {
        let mut allocator = FRAMES.lock();
        *allocator = FrameAllocator { bitmap, frames, free: 0, total: 0, next_word: 0 };
        unsafe { core::ptr::write_bytes(phys_to_virt(bitmap) as *mut u8, 0xFF, bitmap_bytes as usize) };
        for region in free_regions() {
            allocator.mark_free(region.start..region.end);
        }
        allocator.mark_used(bitmap..bitmap + bitmap_bytes + counts_bytes);
        allocator.total = allocator.free;
        TOTAL.store(allocator.total, Relaxed);
        FREE.store(allocator.free, Relaxed);
    }
    unsafe { core::ptr::write_bytes(phys_to_virt(bitmap + bitmap_bytes) as *mut u8, 0, counts_bytes as usize) };
    SHARE_COUNTS.store(phys_to_virt(bitmap + bitmap_bytes), SeqCst);
    SHARE_FRAMES.store(frames, SeqCst);

    // The allocator never hands out memory below 1 MiB, so these stay ours.
    let mut low_pages = LOW_PAGES.lock();
    let mut found = 0;
    for region in free_regions() {
        let mut page = region.start.max(PAGE_SIZE).next_multiple_of(PAGE_SIZE);
        while found < low_pages.len() && page + PAGE_SIZE <= region.end.min(LOW_MEMORY_END) {
            low_pages[found] = page;
            found += 1;
            page += PAGE_SIZE;
        }
    }
    drop(low_pages);

    // The bootloader's tables map only the bootloader itself in the lower
    // half. It's finished, and that half belongs to programs, so clear it.
    // Then give every upper-half slot a table, so the kernel half never
    // changes at the top level and every program can share it.
    let tables = cpu::read_cr3();
    let top = paging::table_at(&KernelFrames, tables);
    top[..256].fill(0);
    for entry in &mut top[256..] {
        if *entry & PRESENT == 0 {
            *entry = allocate_zeroed_frame().expect("no memory for page tables") | PRESENT | WRITABLE;
        }
    }
    unsafe { cpu::write_cr3(tables) }; // forget the old lower-half translations
    *KERNEL_TABLES.lock() = tables;
}

const THREAD_STACK_SIZE: u64 = 64 * 1024;
/// Each thread stack's slot: a guard page, the stack, and spare room.
const STACK_SLOT: u64 = 128 * 1024;
/// (A few more than there may be threads: one that has ended keeps its
/// stack until it's freed.)
const STACK_SLOTS: usize = crate::scheduler::MAX_THREADS + 64;

/// Which thread stack slots are taken, one bit each.
static USED_STACK_SLOTS: Mutex<[u64; STACK_SLOTS / 64]> = Mutex::new([0; STACK_SLOTS / 64]);

/// How many stacks of threads that ended are kept for the next ones.
const MAX_SPARE_STACKS: usize = 8;

/// Those stacks: their slots (still taken), and how many there are. To
/// unmap one, every core is interrupted, even one asleep, and waited for:
/// a program that starts others one after another did that for each. They
/// go every few seconds (`free_spare_stacks`).
static SPARE_STACKS: Mutex<([usize; MAX_SPARE_STACKS], usize)> = Mutex::new(([0; MAX_SPARE_STACKS], 0));

/// Unmaps the stacks kept for threads to come.
pub fn free_spare_stacks() {
    let (slots, count) = core::mem::replace(&mut *SPARE_STACKS.lock(), ([0; MAX_SPARE_STACKS], 0));
    slots[..count].iter().for_each(|&slot| KernelStack { slot }.unmap());
}

/// A thread's kernel stack, with an unmapped guard page below it. Freed
/// (or kept for another thread) when dropped, which must not happen while
/// it is in use.
pub struct KernelStack {
    slot: usize,
}

impl KernelStack {
    pub fn new() -> Option<KernelStack> {
        {
            let (slots, count) = &mut *SPARE_STACKS.lock();
            if let Some(last) = count.checked_sub(1) {
                *count = last;
                return Some(KernelStack { slot: slots[last] });
            }
        }
        let slot = {
            let mut used = USED_STACK_SLOTS.lock();
            let slot = (0..STACK_SLOTS).find(|&s| used[s / 64] & (1 << (s % 64)) == 0)?;
            used[slot / 64] |= 1 << (slot % 64);
            slot
        };
        let stack = KernelStack { slot };
        if map_new_pages(stack.bottom(), THREAD_STACK_SIZE / PAGE_SIZE).is_none() {
            // (Nothing is left mapped.)
            core::mem::forget(stack);
            Self::free_slot(slot);
            return None;
        }
        Some(stack)
    }

    fn free_slot(slot: usize) {
        USED_STACK_SLOTS.lock()[slot / 64] &= !(1 << (slot % 64));
    }

    fn bottom(&self) -> u64 {
        THREAD_STACKS + self.slot as u64 * STACK_SLOT + PAGE_SIZE
    }

    pub fn top(&self) -> u64 {
        self.bottom() + THREAD_STACK_SIZE
    }

    fn unmap(self) {
        let mut frames = alloc::vec::Vec::new();
        for page in (self.bottom()..self.top()).step_by(PAGE_SIZE as usize) {
            frames.extend(unmap_page(page));
        }
        // Only once no core can reach them may the frames be reused.
        flush_everywhere(self.bottom(), THREAD_STACK_SIZE / PAGE_SIZE);
        for frame in frames {
            free_frame(frame);
        }
        Self::free_slot(self.slot);
        core::mem::forget(self);
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        let kept = {
            let (slots, count) = &mut *SPARE_STACKS.lock();
            slots.get_mut(*count).map(|slot| *slot = self.slot).map(|()| *count += 1).is_some()
        };
        if !kept {
            KernelStack { slot: self.slot }.unmap();
        }
    }
}

/// Whether `addr` is in the unmapped guard page below a kernel stack.
pub fn in_stack_guard(addr: u64) -> bool {
    let boot_guard = (KERNEL_STACKS..KERNEL_STACKS + PAGE_SIZE).contains(&addr);
    let thread_guard = (THREAD_STACKS..THREAD_STACKS + STACK_SLOTS as u64 * STACK_SLOT).contains(&addr)
        && (addr - THREAD_STACKS) % STACK_SLOT < PAGE_SIZE;
    boot_guard || thread_guard
}

pub fn allocate_frame() -> Option<u64> {
    CoreFrames::here(|core, kept| core.take(kept)).flatten().or_else(|| with_frames(FrameAllocator::allocate)).or_else(|| {
        // (The last there are.)
        CoreFrames::give_back_all();
        with_frames(FrameAllocator::allocate)
    })
}

pub fn allocate_zeroed_frame() -> Option<u64> {
    let frame = allocate_frame()?;
    unsafe { core::ptr::write_bytes(phys_to_virt(frame) as *mut u8, 0, PAGE_SIZE as usize) };
    Some(frame)
}

/// `pages` zeroed frames in a row, for a device that reads and writes
/// memory itself (DMA) a block at a time. Returns the first's address.
pub fn allocate_contiguous(pages: u64) -> Option<u64> {
    let start = allocate_contiguous_unzeroed(pages)?;
    unsafe { core::ptr::write_bytes(phys_to_virt(start) as *mut u8, 0, (pages.max(1) * PAGE_SIZE) as usize) };
    Some(start)
}

/// Like [`allocate_contiguous`], without clearing the memory first (for
/// whoever will write all of it anyway).
pub fn allocate_contiguous_unzeroed(pages: u64) -> Option<u64> {
    let run = || with_frames(|frames| frames.allocate_run(pages.max(1)));
    run().or_else(|| {
        CoreFrames::give_back_all();
        run()
    })
}

/// Gives back what [`allocate_contiguous`] gave.
pub fn free_contiguous(start: u64, pages: u64) {
    with_frames(|frames| (0..pages.max(1)).for_each(|page| frames.set_free(start / PAGE_SIZE + page, true)));
}

pub fn free_frame(frame: u64) {
    if CoreFrames::here(|core, kept| core.keep(kept, frame)).is_none() {
        with_frames(|frames| frames.set_free(frame / PAGE_SIZE, true));
    }
}

/// Frames more than one holder has (a Linux program and its copy, made by
/// `fork`, share their pages until one of them writes; the page cache's
/// pages are shared by every program that maps them): how many others
/// besides the first have each, one count for each frame of RAM, beside
/// the bitmap (2 bytes a frame). A tree of them from the kernel heap, behind
/// one lock, made every page freed anywhere take that lock once the cache
/// kept frames shared, and sharing allocate: with Wine making a new prefix,
/// the kernel heap's every allocation and free took three times as long.
static SHARE_COUNTS: AtomicU64 = AtomicU64::new(0);
static SHARE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// In a frame's count: the pages kept once for several programs (see
/// process/merge.rs) have it too. (Then all the others are counted.)
const KEPT: u16 = 1 << 15;
/// The most a count says; the rest are in `MORE_SHARES` (a page of zeros
/// that many have, or a file's page mapped that many times). It goes below
/// that again only with that locked.
const MOST: u16 = KEPT - 1;
/// Kept frames nobody else has any more.
static LOOSE: AtomicI64 = AtomicI64::new(0);
static MORE_SHARES: Mutex<alloc::collections::BTreeMap<u64, u32>> = Mutex::new(alloc::collections::BTreeMap::new());

fn share_count(frame: u64) -> &'static AtomicU16 {
    let at = frame / PAGE_SIZE;
    assert!(at < SHARE_FRAMES.load(Relaxed), "a frame past the end of RAM");
    unsafe { &*(SHARE_COUNTS.load(Relaxed) as *const AtomicU16).add(at as usize) }
}

/// Another holder has `frame` too now.
pub fn share_frame(frame: u64) {
    let count = share_count(frame);
    let mut now = count.load(Acquire);
    loop {
        if now & MOST == MOST {
            let mut more = MORE_SHARES.lock();
            now = count.load(Acquire);
            if now & MOST == MOST {
                *more.entry(frame).or_insert(0) += 1;
                return;
            }
        }
        match count.compare_exchange_weak(now, now + 1, AcqRel, Acquire) {
            Ok(KEPT) => {
                LOOSE.fetch_sub(1, Relaxed);
                return;
            }
            Ok(_) => return,
            Err(was) => now = was,
        }
    }
}

/// Whether some other holder has `frame` too.
pub fn is_shared(frame: u64) -> bool {
    share_count(frame).load(Acquire) != 0
}

/// A holder lets go of `frame`: it's freed if no other has it.
pub fn release_frame(frame: u64) {
    let count = share_count(frame);
    let mut now = count.load(Acquire);
    loop {
        if now == 0 {
            free_frame(frame);
            return;
        }
        // (Held till the count has changed.)
        let mut more = (now & MOST == MOST).then(|| MORE_SHARES.lock());
        if let Some(more) = &mut more
            && let Some(rest) = more.get_mut(&frame)
        {
            *rest -= 1;
            if *rest == 0 {
                more.remove(&frame);
            }
            return;
        }
        match count.compare_exchange_weak(now, now - 1, AcqRel, Acquire) {
            Ok(was) => {
                if was == KEPT + 1 {
                    LOOSE.fetch_add(1, Relaxed);
                }
                return;
            }
            Err(was) => now = was,
        }
    }
}

/// Has `frame` kept, if it has just the one holder: it's then shared, and
/// stays until it's let go of (`let_go`), whoever else releases it.
pub fn keep_frame(frame: u64) -> bool {
    share_count(frame).compare_exchange(0, KEPT + 1, AcqRel, Acquire).is_ok()
}

/// How many have the kept `frame`, besides who keeps it.
pub fn kept_holders(frame: u64) -> u64 {
    let count = share_count(frame).load(Acquire) & MOST;
    let more = if count == MOST { MORE_SHARES.lock().get(&frame).copied().unwrap_or(0) } else { 0 };
    count as u64 + more as u64
}

/// How many kept frames nobody else has.
pub fn loose_frames() -> u64 {
    LOOSE.load(Relaxed).max(0) as u64
}

/// Frees the kept `frame` if nobody else has it. Whether it did.
pub fn let_go_if_loose(frame: u64) -> bool {
    let loose = share_count(frame).compare_exchange(KEPT, 0, AcqRel, Acquire).is_ok();
    if loose {
        LOOSE.fetch_sub(1, Relaxed);
        free_frame(frame);
    }
    loose
}

/// No longer keeps `frame`: it's freed if nobody else has it, and theirs
/// alone if they do.
pub fn let_go(frame: u64) {
    let count = share_count(frame);
    while !let_go_if_loose(frame) {
        // (Held till the count has changed; one of the rest is counted here
        // then.)
        let mut more = MORE_SHARES.lock();
        let now = count.load(Acquire);
        if now & MOST == 0 {
            continue;
        }
        let rest = if now & MOST == MOST { more.get_mut(&frame) } else { None };
        let left = if rest.is_some() { MOST } else { (now & MOST) - 1 };
        if count.compare_exchange(now, left, AcqRel, Acquire).is_ok() {
            if let Some(rest) = rest {
                *rest -= 1;
                if *rest == 0 {
                    more.remove(&frame);
                }
            }
            return;
        }
    }
}

pub struct Stats {
    /// Bytes of RAM the allocator manages.
    pub total: u64,
    pub free: u64,
}

/// Where RAM ends: the top of the highest memory the firmware said was
/// free to use. Device registers must go above it.
pub fn top_of_ram() -> u64 {
    FRAMES.lock().frames * PAGE_SIZE
}

pub fn stats() -> Stats {
    Stats { total: total_frames() * PAGE_SIZE, free: free_frames() * PAGE_SIZE }
}

/// How many frames the allocator manages.
pub fn total_frames() -> u64 {
    TOTAL.load(Relaxed)
}

/// Maps `count` newly allocated pages at `virt` in the kernel's address
/// space, writable and not executable. All or nothing: if memory runs out
/// part way, the pages already mapped are given back, so a later attempt
/// starts from a clean slate.
pub fn map_new_pages(virt: u64, count: u64) -> Option<()> {
    let tables = KERNEL_TABLES.lock();
    for i in 0..count {
        let page = virt + i * PAGE_SIZE;
        let mapped = allocate_frame().and_then(|frame| {
            let done = paging::map(&mut KernelFrames, *tables, page, frame, WRITABLE | no_execute(), false);
            if done.is_none() {
                free_frame(frame);
            }
            done
        });
        if mapped.is_none() {
            // (Never used yet, so no core can have them cached.)
            for undo in 0..i {
                if let Some((frame, _)) = paging::lookup(&KernelFrames, *tables, virt + undo * PAGE_SIZE) {
                    paging::unmap(&KernelFrames, *tables, virt + undo * PAGE_SIZE);
                    free_frame(frame);
                }
            }
            return None;
        }
    }
    Some(())
}

pub fn map_page(virt: u64, frame: u64, flags: u64) -> Option<()> {
    paging::map(&mut KernelFrames, *KERNEL_TABLES.lock(), virt, frame, flags | no_execute(), false)
}

/// Makes a device's registers at physical `phys..phys + size` reachable
/// through the direct map, uncached, and returns their virtual address.
/// Most devices sit below 4 GiB, which the direct map already covers.
pub fn map_device_memory(phys: u64, size: u64) -> Option<u64> {
    let first = phys / PAGE_SIZE * PAGE_SIZE;
    for page in (first..(phys + size).next_multiple_of(PAGE_SIZE)).step_by(PAGE_SIZE as usize) {
        if translate(phys_to_virt(page)).is_none() {
            map_page(phys_to_virt(page), page, WRITABLE | paging::CACHE_DISABLE | paging::WRITE_THROUGH)?;
        }
    }
    Some(phys_to_virt(phys))
}

/// Marks a page write-combining, with the page attribute table Genesis sets
/// (`cpu::set_page_attributes`).
pub const WRITE_COMBINING: u64 = paging::WRITE_THROUGH;

/// Maps the device memory at physical `phys..phys + size` at `virt`,
/// write-combining, and returns the address `phys` is at. Writes to it are
/// gathered into bursts instead of each going out on its own, which on real
/// PCs makes drawing on the screen many times faster. Reading it is slow,
/// so it's for memory that's only written, like the screen.
pub fn map_write_combining(virt: u64, phys: u64, size: u64) -> Option<u64> {
    let first = phys / PAGE_SIZE * PAGE_SIZE;
    let pages = ((phys + size).next_multiple_of(PAGE_SIZE) - first) / PAGE_SIZE;
    for i in 0..pages {
        map_page(virt + i * PAGE_SIZE, first + i * PAGE_SIZE, WRITABLE | WRITE_COMBINING)?;
    }
    Some(virt + (phys - first))
}

/// What another core asked every core to forget: from where, how many
/// pages, and how many cores haven't yet.
static FLUSH_START: AtomicU64 = AtomicU64::new(0);
static FLUSH_PAGES: AtomicU64 = AtomicU64::new(0);
static FLUSH_WAITING: AtomicUsize = AtomicUsize::new(0);
static FLUSH_LOCK: Mutex<()> = Mutex::new(());

/// Makes every core forget the translations for `pages` pages from `start`,
/// which were just unmapped. Each core keeps recent translations in its TLB,
/// and would otherwise go on reaching the old frames, even after they're
/// given to something else. Must be called with interrupts on and no locks
/// held, so the other cores can be waited for.
pub fn flush_everywhere(start: u64, pages: u64) {
    flush_here(start, pages);
    let others = smp::cpus().filter(|cpu| cpu.online.load(Relaxed)).count().saturating_sub(1);
    if others == 0 {
        return;
    }
    let _only_one_at_a_time = loop {
        match FLUSH_LOCK.try_lock() {
            Some(guard) => break guard,
            None => core::hint::spin_loop(),
        }
    };
    FLUSH_START.store(start, Relaxed);
    FLUSH_PAGES.store(pages, Relaxed);
    FLUSH_WAITING.store(others, SeqCst);
    apic::interrupt_others(interrupts::FLUSH_VECTOR);
    while FLUSH_WAITING.load(SeqCst) != 0 {
        core::hint::spin_loop();
    }
}

/// Makes the cores that may remember the program's pages (the program whose
/// page tables are at `tables`) forget `pages` pages from `start`, which
/// were just unmapped: only the cores that have its tables loaded. A core
/// that loads them later reads the tables as they are now, and one that
/// loaded others since forgot the program's pages then. Must be called with
/// interrupts on and no locks held.
pub fn flush_program(tables: u64, start: u64, pages: u64) {
    let _only_one_at_a_time = loop {
        match FLUSH_LOCK.try_lock() {
            Some(guard) => break guard,
            None => core::hint::spin_loop(),
        }
    };
    // Staying on this core while looking at the others.
    cpu::disable_interrupts();
    let here = smp::current().index;
    let mut asked = 0;
    FLUSH_START.store(start, Relaxed);
    FLUSH_PAGES.store(pages, Relaxed);
    FLUSH_WAITING.store(0, SeqCst);
    for cpu in smp::cpus().filter(|cpu| cpu.online.load(Relaxed) && cpu.address_space.load(SeqCst) == tables) {
        if cpu.index == here {
            flush_here(start, pages);
        } else {
            FLUSH_WAITING.fetch_add(1, SeqCst);
            asked += 1;
            apic::interrupt_core(cpu.apic_id.load(Relaxed), interrupts::FLUSH_VECTOR);
        }
    }
    cpu::enable_interrupts();
    if asked > 0 {
        while FLUSH_WAITING.load(SeqCst) != 0 {
            core::hint::spin_loop();
        }
    }
}

/// How much RAM programs can't take: the kernel's own, for its heap and
/// its work, so a program using all it can doesn't bring it down.
fn reserve_of(total: u64) -> u64 {
    (total / 32).clamp((16 << 20) / PAGE_SIZE, (256 << 20) / PAGE_SIZE)
}

/// Whether programs may have `pages` more pages of RAM: what's left after
/// them must be more than the kernel's reserve. Pages no program needs go
/// back first, if that's what it takes.
pub fn room_for_program(pages: u64) -> bool {
    room_beside(pages, 1)
}

/// The same for a Linux program, which leaves as much again: they take what
/// they touch until there's none left (see linux/oom.rs), and Genesis's own
/// programs and its desktop are to go on meanwhile.
pub fn room_for_linux(pages: u64) -> bool {
    room_beside(pages, 2)
}

/// Whether there's room for `pages` pages beside `reserves` times the
/// kernel's reserve.
fn room_beside(pages: u64, reserves: u64) -> bool {
    let wanted = pages.saturating_add(reserve_of(total_frames()) * reserves);
    // (Without what the cores keep, if that's enough: it's quicker.)
    if FREE.load(Relaxed) >= wanted {
        return true;
    }
    let free = free_frames();
    if free >= wanted {
        return true;
    }
    shrink_caches(wanted - free);
    free_frames() >= wanted
}

/// Frees pages that are only kept in case they're of use: those that were
/// kept once for several programs, none of which has them any more, and
/// those only the page cache holds. At least `pages`, if there are that
/// many. (It allocates nothing, and waits for no lock.)
pub fn shrink_caches(pages: u64) {
    let freed = crate::process::merge::shrink(pages);
    if freed < pages {
        crate::fs::cache::shrink(pages - freed);
    }
}

/// Called on each other core by `flush_everywhere`'s interrupt.
pub fn flush_requested() {
    flush_here(FLUSH_START.load(Relaxed), FLUSH_PAGES.load(Relaxed));
    FLUSH_WAITING.fetch_sub(1, SeqCst);
}

fn flush_here(start: u64, pages: u64) {
    if pages > 32 {
        // Cheaper to forget everything (the kernel's pages aren't global).
        unsafe { cpu::write_cr3(cpu::read_cr3()) };
        return;
    }
    for page in 0..pages {
        unsafe { core::arch::asm!("invlpg [{}]", in(reg) start + page * PAGE_SIZE, options(nostack, preserves_flags)) };
    }
}

/// Unmaps the page at `virt` and returns the frame it pointed to.
pub fn unmap_page(virt: u64) -> Option<u64> {
    paging::unmap(&KernelFrames, *KERNEL_TABLES.lock(), virt)
}

/// The physical address `virt` maps to, if any.
pub fn translate(virt: u64) -> Option<u64> {
    paging::lookup(&KernelFrames, *KERNEL_TABLES.lock(), virt).map(|(phys, _)| phys)
}
