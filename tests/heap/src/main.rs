//! Runs a program on the kernel's own heap (kernel/src/heap.rs): everything
//! this test allocates, Rust's own library included, comes from it.
//!
//! Twelve threads on four "cores" allocate, grow, pass to each other and
//! free blocks of all sizes, while another gives memory back all the time
//! (`trim`), much more often than Genesis does. Each block is filled as it's
//! given out, and looked at before it's freed: one that was given to two at
//! once shows. A page the heap gives back is really gone (a touch of it ends
//! the test), and mapping one that's there, or giving back one that isn't,
//! does too. At the end nothing is in use that wasn't at the start, and the
//! heap is smaller than it was at its biggest.

extern crate alloc;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::Instant;

#[path = "../../../kernel/src/heap.rs"]
#[allow(dead_code)]
mod heap;

/// The kernel's locks (there, who waits lets other threads run).
mod sync {
    pub use spin::{Mutex, MutexGuard};
}

/// A core's number for each thread: more threads than cores, as when a
/// thread is moved to another core while it uses one's blocks.
mod smp {
    use std::cell::Cell;

    pub const MAX_CPUS: usize = 16;
    pub const CORES: usize = 4;

    pub struct Cpu {
        pub index: usize,
    }

    thread_local! {
        static HERE: Cell<usize> = const { Cell::new(0) };
    }

    pub fn run_on(core: usize) {
        HERE.with(|here| here.set(core % CORES));
    }

    pub fn current() -> Cpu {
        Cpu { index: HERE.try_with(Cell::get).unwrap_or(0) }
    }
}

mod scheduler {
    pub fn stay() {}
    pub fn leave() {}
    pub fn sleep(_: u64) {}
    pub fn detach(_: ()) {}
    pub fn spawn(_: &str, _: fn(u64), _: u64) -> Option<()> {
        None
    }
}

/// Memory at the addresses the heap wants it, from Windows.
mod memory {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

    pub const PAGE_SIZE: u64 = 4096;
    pub const DIRECT_MAP: u64 = 0x1000_0000_0000;
    pub const HEAP_START: u64 = 0x2000_0000_0000;
    /// How much each has room for.
    const ROOM: u64 = 4 << 30;
    const PAGES: usize = (ROOM / PAGE_SIZE) as usize;

    const COMMIT: u32 = 0x1000;
    const RESERVE: u32 = 0x2000;
    const DECOMMIT: u32 = 0x4000;
    const READ_WRITE: u32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32;
    }

    static RESERVED: spin::Once = spin::Once::new();
    static MAPPED: [AtomicBool; PAGES] = [const { AtomicBool::new(false) }; PAGES];
    /// Where the next pages in a row go (never used again: enough here).
    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// (No message: making one would allocate.)
    fn check(right: bool) {
        if !right {
            std::process::abort();
        }
    }

    fn commit(address: u64, bytes: u64) {
        RESERVED.call_once(|| {
            for start in [DIRECT_MAP, HEAP_START] {
                check(unsafe { VirtualAlloc(start as *mut c_void, ROOM as usize, RESERVE, READ_WRITE) } as u64 == start);
            }
        });
        check(!unsafe { VirtualAlloc(address as *mut c_void, bytes as usize, COMMIT, READ_WRITE) }.is_null());
    }

    fn page(address: u64) -> &'static AtomicBool {
        &MAPPED[((address - HEAP_START) / PAGE_SIZE) as usize]
    }

    pub fn map_new_pages(address: u64, count: u64) -> Option<()> {
        commit(address, count * PAGE_SIZE);
        // (Not zeros, as a frame that was used before isn't.)
        unsafe { core::ptr::write_bytes(address as *mut u8, 0xEE, (count * PAGE_SIZE) as usize) };
        (0..count).for_each(|i| check(!page(address + i * PAGE_SIZE).swap(true, SeqCst)));
        Some(())
    }

    pub fn unmap_page(address: u64) -> Option<u64> {
        if !page(address).swap(false, SeqCst) {
            return None;
        }
        check(unsafe { VirtualFree(address as *mut c_void, PAGE_SIZE as usize, DECOMMIT) } != 0);
        Some(address)
    }

    pub fn translate(address: u64) -> Option<u64> {
        page(address).load(SeqCst).then_some(address)
    }

    pub fn allocate_contiguous_unzeroed(pages: u64) -> Option<u64> {
        let start = NEXT.fetch_add(pages * PAGE_SIZE, SeqCst);
        // (Full: from the heap, then.)
        if start + pages * PAGE_SIZE > ROOM {
            return None;
        }
        commit(DIRECT_MAP + start, pages * PAGE_SIZE);
        Some(start)
    }

    pub fn free_contiguous(start: u64, pages: u64) {
        check(unsafe { VirtualFree((DIRECT_MAP + start) as *mut c_void, (pages * PAGE_SIZE) as usize, DECOMMIT) } != 0);
    }

    pub fn phys_to_virt(address: u64) -> u64 {
        DIRECT_MAP + address
    }

    pub fn flush_everywhere(_: u64, _: u64) {}
    pub fn free_frame(_: u64) {}
    pub fn shrink_caches(_: u64) {}
    pub fn free_spare_stacks() {}
}

/// The same numbers every run, for each thread.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }
}

/// A block of the heap's, filled with what only it has.
struct Block {
    at: *mut u8,
    layout: std::alloc::Layout,
    mark: u64,
}

unsafe impl Send for Block {}

static MARKS: AtomicU64 = AtomicU64::new(1);

impl Block {
    fn new(random: &mut Random) -> Block {
        let size = match random.below(1000) {
            0 => random.below(400_000),
            1..30 => random.below(20_000),
            30..150 => random.below(1_200),
            _ => random.below(200),
        } + 1;
        let align = if random.below(20) == 0 { 32 << random.below(8) } else { 1 << random.below(5) };
        let layout = std::alloc::Layout::from_size_align(size, align).unwrap();
        let at = unsafe { std::alloc::alloc(layout) };
        assert!(!at.is_null() && at as usize % align == 0, "{size} bytes at {align}: given {at:?}");
        let mark = MARKS.fetch_add(1, SeqCst).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let block = Block { at, layout, mark };
        block.bytes().iter_mut().enumerate().for_each(|(i, byte)| *byte = block.byte(i));
        block
    }

    fn byte(&self, i: usize) -> u8 {
        (self.mark >> (i % 8 * 8)) as u8 ^ (i / 8) as u8
    }

    #[allow(clippy::mut_from_ref)]
    fn bytes(&self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.at, self.layout.size()) }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        let changed = self.bytes().iter().enumerate().position(|(i, &byte)| byte != self.byte(i));
        assert!(changed.is_none(), "a block of {} bytes at {:?} was changed by another, at {changed:?}", self.layout.size(), self.at);
        unsafe { std::alloc::dealloc(self.at, self.layout) };
    }
}

const THREADS: usize = 12;
const STEPS: usize = 60_000;
/// Blocks each thread has at once, at most, and that wait to be passed on.
const OWN: usize = 600;
const PASSED: usize = 256;

fn work(number: usize, passed: &[Mutex<Option<Block>>]) {
    smp::run_on(number);
    let mut random = Random(0x1234_5678_9ABC_DEF1 ^ (number as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut own: Vec<Block> = Vec::new();
    for step in 0..STEPS {
        // (Moved to another core, now and then.)
        if random.below(500) == 0 {
            smp::run_on(random.below(smp::CORES));
        }
        // Many for a while, then few: what's left free in between merges.
        let most = if step / 10_000 % 2 == 0 { OWN } else { 40 };
        match random.below(10) {
            0..5 if own.len() < most => own.push(Block::new(&mut random)),
            0..8 if !own.is_empty() => drop(own.swap_remove(random.below(own.len()))),
            8 => {
                // Text that grows, as most of the kernel's does.
                let text: String = (0..random.below(60)).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
                assert!(text.bytes().enumerate().all(|(i, b)| b == b'a' + (i % 26) as u8), "text that grew was changed");
            }
            _ => {
                let mine = Block::new(&mut random);
                let theirs = passed[random.below(PASSED)].lock().unwrap().replace(mine);
                drop(theirs);
            }
        }
    }
}

fn main() {
    println!("the kernel heap, {THREADS} threads on {} cores, {STEPS} steps each", smp::CORES);
    let passed: Vec<Mutex<Option<Block>>> = (0..PASSED).map(|_| Mutex::new(None)).collect();
    // (Once before it counts: what the library allocates once stays.)
    std::thread::scope(|scope| {
        scope.spawn(|| ());
    });
    heap::trim();
    let before = heap::stats();
    let start = Instant::now();
    let done = AtomicBool::new(false);
    let (trims, most) = std::thread::scope(|scope| {
        let trimming = scope.spawn(|| {
            smp::run_on(1);
            let (mut trims, mut most) = (0u64, 0);
            while !done.load(SeqCst) {
                heap::trim();
                trims += 1;
                most = most.max(heap::stats().mapped);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            (trims, most)
        });
        let threads: Vec<_> = (0..THREADS).map(|number| scope.spawn({ let passed = &passed; move || work(number, passed) })).collect();
        let fine = threads.into_iter().map(|thread| thread.join().is_ok()).fold(true, |a, b| a & b);
        done.store(true, SeqCst);
        let counted = trimming.join().unwrap();
        assert!(fine, "a thread found something wrong");
        counted
    });
    let took = start.elapsed();
    passed.iter().for_each(|slot| *slot.lock().unwrap() = None);
    heap::trim();
    heap::trim();
    let after = heap::stats();
    println!("{} blocks in {:.1} s, {trims} trims; {} KiB mapped at most, {} after; {} bytes in use before, {} after", MARKS.load(SeqCst) - 1, took.as_secs_f64(), most / 1024, after.mapped / 1024, before.used, after.used);
    assert!(after.used.abs_diff(before.used) <= 4096, "blocks were lost");
    assert!(after.mapped < most, "the heap kept all it grew to");
    println!("PASS");
}
