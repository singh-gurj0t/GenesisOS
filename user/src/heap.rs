//! The program's heap, so programs can use `Box`, `Vec` and `String`.
//!
//! Every block is a power of two in size, from 16 bytes up. A freed block
//! goes on a list for its size and is handed out again for the next
//! request of that size; new blocks come from the end of the heap, which
//! grows by asking the kernel for more memory. A lock keeps the program's
//! threads from using it at the same moment.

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

struct Heap {
    /// For each size, the first free block; each free block holds the
    /// address of the next. 0 ends a list.
    free: [usize; SIZES],
    /// Where unused heap memory starts and ends.
    top: usize,
    end: usize,
}

pub struct Allocator {
    lock: RawMutex,
    heap: UnsafeCell<Heap>,
}

// SAFETY: the heap is only touched with `lock` held.
unsafe impl Sync for Allocator {}

impl Allocator {
    pub const fn new() -> Allocator {
        Allocator { lock: RawMutex::new(), heap: UnsafeCell::new(Heap { free: [0; SIZES], top: 0, end: 0 }) }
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

/// Which size of block `layout` needs.
fn size_index(layout: Layout) -> Option<usize> {
    let size = layout.size().max(layout.align()).max(1 << SMALLEST_SHIFT);
    let shift = size.checked_next_power_of_two()?.trailing_zeros();
    (shift <= LARGEST_SHIFT).then_some((shift - SMALLEST_SHIFT) as usize)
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
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        size_index(layout).map_or(null_mut(), |index| self.with(|heap| heap.allocate(index)))
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if let Some(index) = size_index(layout) {
            self.with(|heap| heap.free(block, index));
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // Still the same size of block: nothing to do.
        if size_index(layout) == size_index(new_layout) {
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
