//! The kernel heap, which lets kernel code use `Box`, `Vec`, `String` and
//! the rest of Rust's `alloc` library.
//!
//! Free memory is a list of blocks sorted by address. Allocating takes the
//! first block that fits and splits off whatever is left; freeing puts the
//! block back and merges it with its neighbours. When nothing fits, the heap
//! maps more pages and grows.
//!
//! Every few seconds (`trim`), long free stretches give their pages back:
//! all but the one holding the stretch's header, so the free list still
//! works. Such a stretch is marked as having holes, and allocating from it
//! maps pages there again first. So the heap shrinks back after a busy
//! moment, though the addresses it grew to stay its own.
//!
//! Big allocations (`LARGE` and up: pictures the size of the screen, a
//! photo being decoded, a window's snapshot) don't come from the heap but
//! get whole pages of their own, reached through the direct map, which go
//! straight back to the system when freed: so a big temporary doesn't leave
//! the heap bigger for good, and memory in use is memory used.
//!
//! Blocks up to `BIGGEST_KEPT` mostly don't get that far. Each core keeps
//! some that were freed on it, a list for each size, and gives them out
//! again: with every core allocating, the one lock around the list of free
//! memory was what they all waited for. A core that has none of a size
//! takes several from the heap at once, and one that has too many gives
//! half of them back. Nobody waits for a core's blocks: if they're being
//! used (its thread was moved to another core meanwhile, or `trim` is
//! emptying them), the heap itself serves. `trim` gives back all that the
//! cores keep, so what a busy moment left with them merges again too.
//!
//! Interrupt handlers must not allocate: the code they interrupted may hold
//! the heap lock.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::memory::{self, HEAP_START, PAGE_SIZE};
use crate::scheduler;
use crate::smp::{self, MAX_CPUS};
use crate::sync::{Mutex, MutexGuard};

/// Every block's address and size is a multiple of this, so even the
/// smallest free block has room for its header.
const BLOCK_ALIGN: usize = 16;
const INITIAL_SIZE: usize = 1024 * 1024;
const MIN_GROWTH: usize = 256 * 1024;
/// Allocations at least this big get pages of their own.
const LARGE: usize = 128 * 1024;
/// Free stretches at least this long give their pages back.
const TRIM_FROM: usize = 256 * 1024;
/// The low bit of a free block's size (sizes are multiples of 16): some of
/// its pages were given back.
const HOLES: usize = 1;
const PAGE: usize = PAGE_SIZE as usize;
/// Blocks up to this big are of any size (a multiple of `BLOCK_ALIGN`);
/// bigger ones, up to the biggest a core keeps for itself, only of powers
/// of two and the sizes halfway between, so one that's freed does for most
/// that ask for about as much.
const SMALL: usize = 1024;
const BIGGEST_KEPT: usize = 16 * 1024;
const SMALL_SIZES: usize = SMALL / BLOCK_ALIGN;
const SIZES: usize = SMALL_SIZES + 2 * (BIGGEST_KEPT / SMALL).trailing_zeros() as usize;
/// The most a core keeps, in bytes: of all sizes together, and of one (but
/// at least 4 blocks, or 2 bigger than this, and at most 64).
const KEPT: usize = 128 * 1024;
const KEPT_OF_A_SIZE: usize = 4 * 1024;

/// Bytes in pages of their own, given out and not yet freed.
static LARGE_BYTES: AtomicUsize = AtomicUsize::new(0);

struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct Heap {
    first: *mut FreeBlock,
    mapped: usize,
    used: usize,
    /// Bytes of `mapped` given back by `trim` (and not mapped again).
    released: usize,
}

// SAFETY: the heap's memory is only touched through the `HEAP` lock.
unsafe impl Send for Heap {}

/// The blocks a core keeps (see the module's notes): for each size, a
/// list of them, the last one freed first, and how many. To the heap,
/// they're in use.
struct Kept {
    lists: [(*mut FreeBlock, usize); SIZES],
}

// SAFETY: as for the heap; they're only touched through their core's lock.
unsafe impl Send for Kept {}

impl Kept {
    const NONE: Kept = Kept { lists: [(null_mut(), 0); SIZES] };

    fn put(&mut self, block: *mut u8, size: usize) {
        let (first, count) = &mut self.lists[number(size)];
        let block = block as *mut FreeBlock;
        unsafe { block.write(FreeBlock { size, next: *first }) };
        *first = block;
        *count += 1;
    }

    fn take(&mut self, size: usize) -> Option<*mut u8> {
        let (first, count) = &mut self.lists[number(size)];
        let block = *first;
        *first = unsafe { block.as_ref()? }.next;
        *count -= 1;
        Some(block as *mut u8)
    }

    fn count(&self, size: usize) -> usize {
        self.lists[number(size)].1
    }
}

/// One core's, and their size together, for whoever only counts. (Each in
/// cache lines of its own.)
#[repr(align(128))]
struct Core {
    kept: Mutex<Kept>,
    bytes: AtomicUsize,
}

static CORES: [Core; MAX_CPUS] = [const { Core { kept: Mutex::new(Kept::NONE), bytes: AtomicUsize::new(0) } }; MAX_CPUS];

/// Which of the sizes a core keeps `size` is.
fn number(size: usize) -> usize {
    if size <= SMALL {
        return size / BLOCK_ALIGN - 1;
    }
    let power = size.next_power_of_two();
    SMALL_SIZES + 2 * (power / SMALL / 2).trailing_zeros() as usize + (size == power) as usize
}

/// The size with that number.
fn size_of(number: usize) -> usize {
    let Some(bigger) = number.checked_sub(SMALL_SIZES) else { return (number + 1) * BLOCK_ALIGN };
    let power = SMALL * 2 << (bigger / 2);
    if bigger % 2 == 0 { power / 4 * 3 } else { power }
}

/// How many blocks of `size` a core keeps at most.
fn most(size: usize) -> usize {
    (KEPT_OF_A_SIZE / size).clamp(if size <= KEPT_OF_A_SIZE { 4 } else { 2 }, 64)
}

/// The size of the block for `layout`, if it's one a core keeps.
fn kept_size(layout: Layout) -> Option<usize> {
    let size = block_size(layout);
    (size <= BIGGEST_KEPT && layout.align() <= BLOCK_ALIGN).then_some(size)
}

/// While it lives, the thread isn't switched away from (see
/// `scheduler::stay`).
struct Staying;

impl Staying {
    fn here() -> Staying {
        scheduler::stay();
        Staying
    }
}

impl Drop for Staying {
    fn drop(&mut self) {
        scheduler::leave();
    }
}

struct KernelHeap(Mutex<Heap>);

/// The heap, locked: whoever has it isn't switched away, as everyone else
/// needs it all the time.
struct Locked<'a> {
    // (Let go of in this order.)
    heap: MutexGuard<'a, Heap>,
    _staying: Staying,
}

impl KernelHeap {
    fn lock(&self) -> Locked<'_> {
        let staying = Staying::here();
        Locked { heap: self.0.lock(), _staying: staying }
    }

    /// A block of `size` from those this core keeps; if it has none, it
    /// takes some from the heap, where that needn't grow for it.
    fn take_kept(&self, size: usize) -> Option<*mut u8> {
        let _staying = Staying::here();
        let core = &CORES[smp::current().index];
        let mut kept = core.kept.try_lock()?;
        if let Some(block) = kept.take(size) {
            core.bytes.fetch_sub(size, Relaxed);
            return Some(block);
        }
        let mut heap = self.0.lock();
        let taken = unsafe { heap.take_several(size, most(size) / 2, |block| kept.put(block, size)) };
        heap.used += taken * size;
        let block = kept.take(size)?;
        core.bytes.fetch_add((taken - 1) * size, Relaxed);
        Some(block)
    }

    /// Keeps a freed block of `size` with this core, half of what it has of
    /// that size going back to the heap if it's too much. False if it can't
    /// just now.
    fn keep(&self, block: *mut u8, size: usize) -> bool {
        let _staying = Staying::here();
        let core = &CORES[smp::current().index];
        let Some(mut kept) = core.kept.try_lock() else { return false };
        kept.put(block, size);
        let bytes = core.bytes.fetch_add(size, Relaxed) + size;
        if kept.count(size) > most(size) || bytes > KEPT {
            let count = kept.count(size).div_ceil(2);
            self.give_back(core, &mut kept, size, count);
        }
        true
    }

    /// Gives `count` of the blocks of `size` that `core` keeps back.
    fn give_back(&self, core: &Core, kept: &mut Kept, size: usize, count: usize) {
        let mut blocks = [0usize; 64];
        let mut n = 0;
        while n < count.min(blocks.len())
            && let Some(block) = kept.take(size)
        {
            blocks[n] = block as usize;
            n += 1;
        }
        // (In order, so the list is gone through once for them all.)
        blocks[..n].sort_unstable();
        let mut heap = self.0.lock();
        let mut near = null_mut();
        for &block in &blocks[..n] {
            near = unsafe { heap.insert_from(near, block, size) };
        }
        heap.used -= n * size;
        core.bytes.fetch_sub(n * size, Relaxed);
    }

    /// Gives back all that the cores keep.
    fn empty_cores(&self) {
        for core in CORES.iter().filter(|core| core.bytes.load(Relaxed) != 0) {
            for size in (0..SIZES).map(size_of) {
                // (Let go of after each size: the core goes on meanwhile.)
                let _staying = Staying::here();
                if let Some(mut kept) = core.kept.try_lock()
                    && kept.count(size) != 0
                {
                    self.give_back(core, &mut kept, size, most(size));
                }
            }
        }
    }
}

impl core::ops::Deref for Locked<'_> {
    type Target = Heap;

    fn deref(&self) -> &Heap {
        &self.heap
    }
}

impl core::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Heap {
        &mut self.heap
    }
}

#[global_allocator]
static HEAP: KernelHeap = KernelHeap(Mutex::new(Heap { first: null_mut(), mapped: 0, used: 0, released: 0 }));

pub struct Stats {
    /// Bytes of virtual memory backing the heap.
    pub mapped: usize,
    /// Bytes handed out and not yet freed.
    pub used: usize,
}

/// Maps the heap's first pages. Call after switching to our page tables.
pub fn init() {
    assert!(unsafe { HEAP.lock().grow(INITIAL_SIZE) }, "no memory for the kernel heap");
}

pub fn stats() -> Stats {
    let heap = HEAP.lock();
    let large = LARGE_BYTES.load(Relaxed);
    // (What the cores keep changes meanwhile: it's near enough.)
    let kept: usize = CORES.iter().map(|core| core.bytes.load(Relaxed)).sum();
    Stats { mapped: heap.mapped - heap.released + large, used: heap.used.saturating_sub(kept) + large }
}

/// Starts giving long free stretches' pages back every few seconds (and
/// the stacks kept for threads to come).
pub fn start_trimming() {
    if let Some(thread) = scheduler::spawn("heap trimming", |_| loop {
        scheduler::sleep(5_000);
        trim();
        memory::free_spare_stacks();
    }, 0) {
        scheduler::detach(thread);
    }
}

/// Gives back what the cores keep, and the pages of a few long free
/// stretches (see the module's notes). Each is taken off the free list while its pages go, so nothing
/// is given out of it until every core has forgotten them.
pub fn trim() {
    HEAP.empty_cores();
    let mut taken = [(0usize, 0usize); 8];
    let mut count = 0;
    {
        let mut heap = HEAP.lock();
        let mut link: *mut *mut FreeBlock = &raw mut heap.first;
        unsafe {
            while !(*link).is_null() && count < taken.len() {
                let block = *link;
                let size = (*block).size;
                if size & HOLES == 0 && size >= TRIM_FROM {
                    *link = (*block).next;
                    taken[count] = (block as usize, size);
                    count += 1;
                } else {
                    link = &raw mut (*block).next;
                }
            }
        }
    }
    let mut released = 0;
    for &(start, size) in &taken[..count] {
        let first = (start + BLOCK_ALIGN).next_multiple_of(PAGE);
        let end = (start + size) / PAGE * PAGE;
        let mut frames = [0u64; 256];
        let mut page = first;
        while page < end {
            let batch_start = page;
            let mut n = 0;
            while page < end && n < frames.len() {
                if let Some(frame) = memory::unmap_page(page as u64) {
                    frames[n] = frame;
                    n += 1;
                }
                page += PAGE;
            }
            memory::flush_everywhere(batch_start as u64, ((page - batch_start) / PAGE) as u64);
            frames[..n].iter().for_each(|&frame| memory::free_frame(frame));
            released += n * PAGE;
        }
    }
    let mut heap = HEAP.lock();
    heap.released += released;
    for &(start, size) in &taken[..count] {
        unsafe { heap.insert(start, size | HOLES) };
    }
}

/// Maps the pages of `start..end` that `trim` gave back; false if memory
/// ran out. Returns how many bytes it mapped through `mapped`.
fn refill(start: usize, end: usize, mapped: &mut usize) -> bool {
    let mut page = start / PAGE * PAGE;
    while page < end {
        if memory::translate(page as u64).is_none() {
            if memory::map_new_pages(page as u64, 1).is_none() {
                return false;
            }
            *mapped += PAGE;
        }
        page += PAGE;
    }
    true
}

/// Pages for an allocation of `size` bytes of its own.
fn large_pages(size: usize) -> u64 {
    size.div_ceil(PAGE_SIZE as usize) as u64
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= LARGE && layout.align() <= PAGE_SIZE as usize {
            let pages = large_pages(layout.size());
            // (Pages only the page cache holds go back, if that's what it
            // takes: with the heap's lock not held, as giving them back
            // frees some of the heap.)
            let start = memory::allocate_contiguous_unzeroed(pages).or_else(|| {
                memory::shrink_caches(pages);
                memory::allocate_contiguous_unzeroed(pages)
            });
            if let Some(start) = start {
                LARGE_BYTES.fetch_add((pages * PAGE_SIZE) as usize, Relaxed);
                return memory::phys_to_virt(start) as *mut u8;
            }
            // No run of free pages that long: from the heap, then.
        }
        if let Some(block) = kept_size(layout).and_then(|size| self.take_kept(size)) {
            return block;
        }
        let mut heap = self.lock();
        let size = block_size(layout);
        let align = layout.align().max(BLOCK_ALIGN);
        let mut shrunk = false;
        loop {
            if let Some(block) = unsafe { heap.take(size, align) } {
                heap.used += size;
                return block;
            }
            if !unsafe { heap.grow(size + align) } {
                if shrunk {
                    return null_mut();
                }
                drop(heap);
                memory::shrink_caches(((size + align) / PAGE) as u64 + 1);
                shrunk = true;
                heap = self.lock();
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // Pages of its own are in the direct map, below the heap.
        if (ptr as u64) < HEAP_START {
            let pages = large_pages(layout.size());
            memory::free_contiguous(ptr as u64 - memory::DIRECT_MAP, pages);
            LARGE_BYTES.fetch_sub((pages * PAGE_SIZE) as usize, Relaxed);
            return;
        }
        if kept_size(layout).is_some_and(|size| self.keep(ptr, size)) {
            return;
        }
        let mut heap = self.lock();
        let size = block_size(layout);
        heap.used -= size;
        unsafe { heap.insert(ptr as usize, size) };
    }
}

/// How big the block for `layout` is (see `SMALL`).
fn block_size(layout: Layout) -> usize {
    let size = layout.size().max(BLOCK_ALIGN).next_multiple_of(BLOCK_ALIGN);
    if size <= SMALL || size > BIGGEST_KEPT {
        return size;
    }
    let power = size.next_power_of_two();
    if size <= power / 4 * 3 { power / 4 * 3 } else { power }
}

impl Heap {
    /// Carves `size` bytes at `align` out of the first free block that can
    /// hold them.
    unsafe fn take(&mut self, size: usize, align: usize) -> Option<*mut u8> {
        let mut link: *mut *mut FreeBlock = &raw mut self.first;
        unsafe {
            while !(*link).is_null() {
                let block = *link;
                let start = block as usize;
                let holes = (*block).size & HOLES;
                let end = start + ((*block).size & !HOLES);
                let alloc_start = start.next_multiple_of(align);
                let alloc_end = alloc_start + size;
                if alloc_end > end {
                    link = &raw mut (*block).next;
                    continue;
                }
                // Pages given back: what's given out, and the header of
                // what's left after it, must be there again.
                if holes != 0 {
                    let header_end = if alloc_end < end { alloc_end + BLOCK_ALIGN } else { alloc_end };
                    let mut mapped = 0;
                    let refilled = refill(alloc_start, header_end, &mut mapped);
                    self.released -= mapped.min(self.released);
                    if !refilled {
                        return None;
                    }
                }

                // What's left before and after the allocation stays free, in
                // address order.
                let mut rest = (*block).next;
                if alloc_end < end {
                    let after = alloc_end as *mut FreeBlock;
                    after.write(FreeBlock { size: (end - alloc_end) | holes, next: rest });
                    rest = after;
                }
                if alloc_start > start {
                    (*block).size = (alloc_start - start) | holes;
                    (*block).next = rest;
                    rest = block;
                }
                *link = rest;
                return Some(alloc_start as *mut u8);
            }
        }
        None
    }

    /// Carves up to `count` blocks of `size` out of the first free ones that
    /// can hold any, going through the list once, and gives each to `each`.
    /// Returns how many there were.
    unsafe fn take_several(&mut self, size: usize, count: usize, mut each: impl FnMut(*mut u8)) -> usize {
        let mut link: *mut *mut FreeBlock = &raw mut self.first;
        let mut taken = 0;
        unsafe {
            while taken < count && !(*link).is_null() {
                let block = *link;
                let start = block as usize;
                let holes = (*block).size & HOLES;
                let free = (*block).size & !HOLES;
                let fit = (free / size).min(count - taken);
                if fit == 0 {
                    link = &raw mut (*block).next;
                    continue;
                }
                let (end, left) = (start + fit * size, free - fit * size);
                if holes != 0 {
                    // (As in `take`.)
                    let mut mapped = 0;
                    let refilled = refill(start, if left != 0 { end + BLOCK_ALIGN } else { end }, &mut mapped);
                    self.released -= mapped.min(self.released);
                    if !refilled {
                        break;
                    }
                }
                let next = (*block).next;
                *link = if left != 0 {
                    let rest = end as *mut FreeBlock;
                    rest.write(FreeBlock { size: left | holes, next });
                    rest
                } else {
                    next
                };
                (0..fit).for_each(|i| each((start + i * size) as *mut u8));
                taken += fit;
            }
        }
        taken
    }

    /// Returns `start..start + size` to the free list, merged with any free
    /// neighbours.
    unsafe fn insert(&mut self, start: usize, size: usize) {
        unsafe { self.insert_from(null_mut(), start, size) };
    }

    /// The same, looking for its place from the free block `near` on, which
    /// must be before it (null: from the first). Returns the free block it's
    /// in now, to go on from.
    unsafe fn insert_from(&mut self, near: *mut FreeBlock, start: usize, size: usize) -> *mut FreeBlock {
        unsafe {
            let mut prev = near;
            let mut next = if near.is_null() { self.first } else { (*near).next };
            while !next.is_null() && (next as usize) < start {
                prev = next;
                next = (*next).next;
            }

            // (`size` may carry the HOLES mark; merged blocks keep it if
            // either had it.)
            let merge = |a: usize, b: usize| ((a & !HOLES) + (b & !HOLES)) | ((a | b) & HOLES);
            let block = start as *mut FreeBlock;
            block.write(FreeBlock { size, next });
            if !next.is_null() && start + (size & !HOLES) == next as usize {
                (*block).size = merge((*block).size, (*next).size);
                (*block).next = (*next).next;
            }
            if prev.is_null() {
                self.first = block;
            } else if prev as usize + ((*prev).size & !HOLES) == start {
                (*prev).size = merge((*prev).size, (*block).size);
                (*prev).next = (*block).next;
                return prev;
            } else {
                (*prev).next = block;
            }
            block
        }
    }

    /// Maps at least `min_bytes` more memory onto the end of the heap.
    unsafe fn grow(&mut self, min_bytes: usize) -> bool {
        let bytes = min_bytes.max(MIN_GROWTH).next_multiple_of(PAGE_SIZE as usize);
        let start = HEAP_START as usize + self.mapped;
        if memory::map_new_pages(start as u64, (bytes / PAGE_SIZE as usize) as u64).is_none() {
            return false;
        }
        self.mapped += bytes;
        unsafe { self.insert(start, bytes) };
        true
    }
}
