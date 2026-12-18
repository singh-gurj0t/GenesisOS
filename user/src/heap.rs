//! The program's heap, so programs can use `Box`, `Vec` and `String`.
//!
//! Small blocks are a power of two in size, from 16 bytes up. A freed one
//! goes on a list for its size and is handed out again for the next
//! request of that size; new ones come from the end of the heap, which
//! grows by asking the kernel for more memory (and keeps it).
//!
//! Big blocks (`LARGE` and up: pictures, files read whole, a video's
//! frames) are blocks of memory of their own from the kernel, just the
//! pages they need, which go back to the kernel when they're freed: so a
//! program's memory goes down again after a big picture is closed. A few
//! freed ones (`SPARE_BYTES` in all) are kept for the next blocks of the
//! same size, so a program that frees and asks for the same size over and
//! over doesn't go to the kernel each time; and a big block that grows
//! grows where it is, if nothing is after it.
//!
//! A lock keeps the program's threads from using the heap at the same
//! moment; it isn't held while the kernel is asked for memory.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::null_mut;

use crate::sync::RawMutex;
use crate::{FAILED, call, syscall};

const SMALLEST_SHIFT: u32 = 4; // 16 bytes
const LARGEST_SHIFT: u32 = 30; // 1 GiB
const SIZES: usize = (LARGEST_SHIFT - SMALLEST_SHIFT + 1) as usize;
/// The heap grows at least this much at a time.
const GROWTH: usize = 64 * 1024;
const PAGE: usize = 4096;
/// Blocks at least this big are memory of their own.
const LARGE: usize = 256 * 1024;
/// Where the kernel puts blocks of their own (kernel/src/process.rs).
const BLOCK_AREA: usize = 0x2000_0000_0000;
const BLOCK_AREA_END: usize = 0x4000_0000_0000;
/// Freed big blocks kept for reuse: at most this many, this much in all.
const SPARES: usize = 8;
const SPARE_BYTES: usize = 16 << 20;

struct Heap {
    /// For each size, the first free block; each free block holds the
    /// address of the next. 0 ends a list.
    free: [usize; SIZES],
    /// Where unused heap memory starts and ends.
    top: usize,
    end: usize,
    /// Freed big blocks kept for reuse: where, and how many bytes (whole
    /// pages). 0 marks an empty place.
    spares: [(usize, usize); SPARES],
}

pub struct Allocator {
    lock: RawMutex,
    heap: UnsafeCell<Heap>,
}

// SAFETY: the heap is only touched with `lock` held.
unsafe impl Sync for Allocator {}

impl Allocator {
    pub const fn new() -> Allocator {
        Allocator { lock: RawMutex::new(), heap: UnsafeCell::new(Heap { free: [0; SIZES], top: 0, end: 0, spares: [(0, 0); SPARES] }) }
    }

    /// Runs `f` on the heap, with the lock held.
    fn with<R>(&self, f: impl FnOnce(&mut Heap) -> R) -> R {
        self.lock.lock();
        // SAFETY: the lock is held, so no other thread is in here.
        let result = f(unsafe { &mut *self.heap.get() });
        self.lock.unlock();
        result
    }
}

/// Which size of small block `layout` needs.
fn size_index(layout: Layout) -> Option<usize> {
    let size = layout.size().max(layout.align()).max(1 << SMALLEST_SHIFT);
    let shift = size.checked_next_power_of_two()?.trailing_zeros();
    (shift <= LARGEST_SHIFT).then_some((shift - SMALLEST_SHIFT) as usize)
}

/// Whether a new block for `layout` is a block of its own.
fn is_large(layout: Layout) -> bool {
    layout.size() >= LARGE && layout.align() <= PAGE
}

/// Whether `block` is a block of its own (whatever its size now: a big
/// block made smaller stays one).
fn is_own(block: *mut u8) -> bool {
    (BLOCK_AREA..BLOCK_AREA_END).contains(&(block as usize))
}

/// The bytes a block of its own of `size` takes: whole pages.
fn pages_for(size: usize) -> usize {
    size.max(1).next_multiple_of(PAGE)
}

fn map(bytes: usize) -> *mut u8 {
    match unsafe { syscall(call::MEMORY_MAP, bytes as u64, 0, 0, 0) } {
        FAILED => null_mut(),
        at => at as *mut u8,
    }
}

fn unmap(block: *mut u8, bytes: usize) {
    unsafe { syscall(call::MEMORY_UNMAP, block as u64, bytes as u64, 0, 0) };
}

/// Changes a block of its own's size where it is; whether it could.
fn resize(block: *mut u8, bytes: usize, new_bytes: usize) -> bool {
    unsafe { syscall(call::MEMORY_RESIZE, block as u64, bytes as u64, new_bytes as u64, 0) != FAILED }
}

impl Heap {
    fn allocate(&mut self, index: usize) -> *mut u8 {
        let size = 1usize << (index as u32 + SMALLEST_SHIFT);
        if self.free[index] != 0 {
            let block = self.free[index];
            self.free[index] = unsafe { *(block as *const usize) };
            return block as *mut u8;
        }
        // Blocks are aligned to their size, up to a page.
        let align = size.min(PAGE);
        let mut start = self.top.next_multiple_of(align);
        if self.top == 0 || start + size > self.end {
            let wanted = (size + align).max(GROWTH).next_multiple_of(PAGE);
            let got = unsafe { syscall(call::MEMORY_GROW, wanted as u64, 0, 0, 0) };
            if got == FAILED {
                return null_mut();
            }
            let got = got as usize;
            // The heap is all one piece, except before the first growth.
            if got != self.end {
                self.top = got;
            }
            self.end = got + wanted;
            start = self.top.next_multiple_of(align);
        }
        self.top = start + size;
        start as *mut u8
    }

    fn free(&mut self, block: *mut u8, index: usize) {
        unsafe { *(block as *mut usize) = self.free[index] };
        self.free[index] = block as usize;
    }

    /// A spare block of exactly `bytes`, if one's kept.
    fn take_spare(&mut self, bytes: usize) -> Option<*mut u8> {
        let spare = self.spares.iter_mut().find(|(at, size)| *at != 0 && *size == bytes)?;
        let block = spare.0 as *mut u8;
        *spare = (0, 0);
        Some(block)
    }

    /// Keeps a freed block for reuse, if there's room; whether it did.
    fn keep_spare(&mut self, block: *mut u8, bytes: usize) -> bool {
        let kept: usize = self.spares.iter().map(|&(_, size)| size).sum();
        if kept + bytes > SPARE_BYTES {
            return false;
        }
        match self.spares.iter_mut().find(|(at, _)| *at == 0) {
            Some(place) => {
                *place = (block as usize, bytes);
                true
            }
            None => false,
        }
    }
}

impl Allocator {
    fn allocate_large(&self, layout: Layout, zeroed: bool) -> *mut u8 {
        let bytes = pages_for(layout.size());
        if let Some(block) = self.with(|heap| heap.take_spare(bytes)) {
            if zeroed {
                unsafe { core::ptr::write_bytes(block, 0, bytes) };
            }
            return block;
        }
        // New from the kernel: already zero-filled.
        map(bytes)
    }

    fn free_own(&self, block: *mut u8, size: usize) {
        let bytes = pages_for(size);
        if !self.with(|heap| heap.keep_spare(block, bytes)) {
            unmap(block, bytes);
        }
    }
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if is_large(layout) {
            return self.allocate_large(layout, false);
        }
        size_index(layout).map_or(null_mut(), |index| self.with(|heap| heap.allocate(index)))
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if is_large(layout) {
            return self.allocate_large(layout, true);
        }
        let block = unsafe { self.alloc(layout) };
        if !block.is_null() {
            unsafe { core::ptr::write_bytes(block, 0, layout.size()) };
        }
        block
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if is_own(block) {
            self.free_own(block, layout.size());
        } else if let Some(index) = size_index(layout) {
            self.with(|heap| heap.free(block, index));
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        if is_own(block) {
            // Same pages, or the block grows or shrinks where it is.
            let (bytes, new_bytes) = (pages_for(layout.size()), pages_for(new_size));
            if bytes == new_bytes || resize(block, bytes, new_bytes) {
                return block;
            }
        } else if !is_large(new_layout) && size_index(layout) == size_index(new_layout) {
            // Still the same size of small block: nothing to do.
            return block;
        }
        let new_block = unsafe { self.alloc(new_layout) };
        if !new_block.is_null() {
            unsafe {
                core::ptr::copy_nonoverlapping(block, new_block, layout.size().min(new_size));
                self.dealloc(block, layout);
            }
        }
        new_block
    }
}
