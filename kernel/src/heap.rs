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
//! Interrupt handlers must not allocate: the code they interrupted may hold
//! the heap lock.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;

use crate::memory::{self, HEAP_START, PAGE_SIZE};
use crate::scheduler;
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

/// Bytes in pages of their own, given out and not yet freed.
static LARGE_BYTES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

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

struct KernelHeap(Mutex<Heap>);

/// The heap, locked: whoever has it isn't switched away, as everyone else
/// needs it all the time.
struct Locked<'a> {
    /// (Only `None` while it's dropped: it's let go of first.)
    heap: Option<MutexGuard<'a, Heap>>,
}

impl KernelHeap {
    fn lock(&self) -> Locked<'_> {
        scheduler::stay();
        Locked { heap: Some(self.0.lock()) }
    }
}

impl core::ops::Deref for Locked<'_> {
    type Target = Heap;

    fn deref(&self) -> &Heap {
        self.heap.as_ref().expect("the heap was let go of")
    }
}

impl core::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Heap {
        self.heap.as_mut().expect("the heap was let go of")
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        drop(self.heap.take());
        scheduler::leave();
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
    let large = LARGE_BYTES.load(core::sync::atomic::Ordering::Relaxed);
    Stats { mapped: heap.mapped - heap.released + large, used: heap.used + large }
}

/// Starts giving long free stretches' pages back every few seconds.
pub fn start_trimming() {
    if let Some(thread) = scheduler::spawn("heap trimming", |_| loop {
        scheduler::sleep(5_000);
        trim();
    }, 0) {
        scheduler::detach(thread);
    }
}

/// Gives back the pages of a few long free stretches (see the module's
/// notes). Each is taken off the free list while its pages go, so nothing
/// is given out of it until every core has forgotten them.
pub fn trim() {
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
                crate::fs::cache::shrink(pages);
                memory::allocate_contiguous_unzeroed(pages)
            });
            if let Some(start) = start {
                LARGE_BYTES.fetch_add((pages * PAGE_SIZE) as usize, core::sync::atomic::Ordering::Relaxed);
                return memory::phys_to_virt(start) as *mut u8;
            }
            // No run of free pages that long: from the heap, then.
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
                crate::fs::cache::shrink(((size + align) / PAGE) as u64 + 1);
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
            LARGE_BYTES.fetch_sub((pages * PAGE_SIZE) as usize, core::sync::atomic::Ordering::Relaxed);
            return;
        }
        let mut heap = self.lock();
        let size = block_size(layout);
        heap.used -= size;
        unsafe { heap.insert(ptr as usize, size) };
    }
}

fn block_size(layout: Layout) -> usize {
    layout.size().max(BLOCK_ALIGN).next_multiple_of(BLOCK_ALIGN)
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

    /// Returns `start..start + size` to the free list, merged with any free
    /// neighbours.
    unsafe fn insert(&mut self, start: usize, size: usize) {
        unsafe {
            let mut prev: *mut FreeBlock = null_mut();
            let mut next = self.first;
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
            } else {
                (*prev).next = block;
            }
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
