//! The kernel heap, which lets kernel code use `Box`, `Vec`, `String` and
//! the rest of Rust's `alloc` library.
//!
//! Free memory is a list of blocks sorted by address. Allocating takes the
//! first block that fits and splits off whatever is left; freeing puts the
//! block back and merges it with its neighbours. When nothing fits, the heap
//! maps more pages and grows.
//!
//! Interrupt handlers must not allocate: the code they interrupted may hold
//! the heap lock.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;

use spin::Mutex;

use crate::memory::{self, HEAP_START, PAGE_SIZE};

/// Every block's address and size is a multiple of this, so even the
/// smallest free block has room for its header.
const BLOCK_ALIGN: usize = 16;
const INITIAL_SIZE: usize = 1024 * 1024;
const MIN_GROWTH: usize = 256 * 1024;

struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct Heap {
    first: *mut FreeBlock,
    mapped: usize,
    used: usize,
}

// SAFETY: the heap's memory is only touched through the `HEAP` lock.
unsafe impl Send for Heap {}

struct KernelHeap(Mutex<Heap>);

#[global_allocator]
static HEAP: KernelHeap = KernelHeap(Mutex::new(Heap { first: null_mut(), mapped: 0, used: 0 }));

pub struct Stats {
    /// Bytes of virtual memory backing the heap.
    pub mapped: usize,
    /// Bytes handed out and not yet freed.
    pub used: usize,
}

/// Maps the heap's first pages. Call after switching to our page tables.
pub fn init() {
    assert!(unsafe { HEAP.0.lock().grow(INITIAL_SIZE) }, "no memory for the kernel heap");
}

pub fn stats() -> Stats {
    let heap = HEAP.0.lock();
    Stats { mapped: heap.mapped, used: heap.used }
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut heap = self.0.lock();
        let size = block_size(layout);
        let align = layout.align().max(BLOCK_ALIGN);
        loop {
            if let Some(block) = unsafe { heap.take(size, align) } {
                heap.used += size;
                return block;
            }
            if !unsafe { heap.grow(size + align) } {
                return null_mut();
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut heap = self.0.lock();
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
                let end = start + (*block).size;
                let alloc_start = start.next_multiple_of(align);
                let alloc_end = alloc_start + size;
                if alloc_end > end {
                    link = &raw mut (*block).next;
                    continue;
                }

                // What's left before and after the allocation stays free, in
                // address order.
                let mut rest = (*block).next;
                if alloc_end < end {
                    let after = alloc_end as *mut FreeBlock;
                    after.write(FreeBlock { size: end - alloc_end, next: rest });
                    rest = after;
                }
                if alloc_start > start {
                    (*block).size = alloc_start - start;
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

            let block = start as *mut FreeBlock;
            block.write(FreeBlock { size, next });
            if !next.is_null() && start + size == next as usize {
                (*block).size += (*next).size;
                (*block).next = (*next).next;
            }
            if prev.is_null() {
                self.first = block;
            } else if prev as usize + (*prev).size == start {
                (*prev).size += (*block).size;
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
