//! x86-64 page tables: four levels of 512-entry tables that translate
//! virtual addresses into physical ones, 4 KiB or 2 MiB at a time.
//!
//! Shared by the bootloader, which builds the kernel's first tables, and the
//! kernel. Each supplies frames and access to physical memory through
//! `FrameSource`. Callers must hold whatever lock protects the tables they
//! change.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::AtomicU64;

use crate::layout::PAGE_SIZE;

pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
pub const USER: u64 = 1 << 2;
pub const WRITE_THROUGH: u64 = 1 << 3;
pub const CACHE_DISABLE: u64 = 1 << 4;
/// Set by the CPU once the page has been written to.
pub const DIRTY: u64 = 1 << 6;
const HUGE: u64 = 1 << 7;
/// Ours, not the CPU's (which ignores bit 9): the page's frame belongs to
/// something else, such as a window's pixels, and isn't freed with the
/// page tables.
pub const BORROWED: u64 = 1 << 9;
/// Ours too (bit 10): the page's frame may be another program's as well
/// (a Linux program and the copy of it `fork` made share their memory
/// until one of them writes to a page), so it's kept read-only, and a
/// write gets a copy of its own first.
pub const COPY_ON_WRITE: u64 = 1 << 10;
/// Ours too (bit 11): the page is memory a Linux program shares on purpose
/// (MAP_SHARED, see linux/memfd.rs), so a copy `fork` makes shares it too,
/// writable, and it's never copied on writing.
pub const SHARED: u64 = 1 << 11;
/// Ours too (bits 52 and 53), for finding equal pages (see the kernel's
/// process/merge.rs): the page's checksum is known, true as long as it's
/// not DIRTY; and it was made read-only to be compared, and nothing has
/// written to it since. Whatever changes an entry leaves them out.
pub const HASHED: u64 = 1 << 52;
pub const WATCHED: u64 = 1 << 53;
pub const NO_EXECUTE: u64 = 1 << 63;
/// The bits of an entry that hold the physical address it points to.
pub const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

pub const HUGE_PAGE_SIZE: u64 = 2 * 1024 * 1024;

pub trait FrameSource {
    /// Allocates a zero-filled 4 KiB frame and returns its physical address.
    fn allocate_zeroed(&mut self) -> Option<u64>;
    /// Where the CPU can currently reach physical address `phys`.
    fn phys_to_virt(&self, phys: u64) -> u64;
}

type Table = [u64; 512];

pub fn table_at(frames: &impl FrameSource, phys: u64) -> &'static mut Table {
    unsafe { &mut *(frames.phys_to_virt(phys) as *mut Table) }
}

/// The index into the table at `level` (3 = top, 0 = bottom) for `virt`.
fn index(virt: u64, level: u32) -> usize {
    ((virt >> (12 + 9 * level)) & 0x1FF) as usize
}

/// Follows `entry` to the next table down, creating an empty one if needed.
fn next_table(frames: &mut impl FrameSource, entry: &mut u64, user: bool) -> Option<&'static mut Table> {
    if *entry & PRESENT == 0 {
        *entry = frames.allocate_zeroed()? | PRESENT | WRITABLE;
    }
    assert!(*entry & HUGE == 0, "address is inside a huge page");
    // User code can only reach a page if every level above it allows that.
    if user {
        *entry |= USER;
    }
    Some(table_at(frames, *entry & ADDRESS))
}

/// Maps one 4 KiB page (or a 2 MiB page if `huge`) at `virt` to `phys`.
/// Returns `None` if a page table couldn't be allocated.
pub fn map(frames: &mut impl FrameSource, root: u64, virt: u64, phys: u64, flags: u64, huge: bool) -> Option<()> {
    let user = flags & USER != 0;
    let top = table_at(frames, root);
    let pdpt = next_table(frames, &mut top[index(virt, 3)], user)?;
    let pd = next_table(frames, &mut pdpt[index(virt, 2)], user)?;
    let entry = if huge {
        &mut pd[index(virt, 1)]
    } else {
        &mut next_table(frames, &mut pd[index(virt, 1)], user)?[index(virt, 0)]
    };
    assert!(*entry & PRESENT == 0, "{virt:#x} is already mapped");
    *entry = phys | flags | PRESENT | if huge { HUGE } else { 0 };
    Some(())
}

/// Maps the physical `range` starting at `virt`, using 2 MiB pages wherever
/// alignment allows.
pub fn map_range(frames: &mut impl FrameSource, root: u64, mut virt: u64, range: Range<u64>, flags: u64) -> Option<()> {
    let mut phys = range.start;
    while phys < range.end {
        let huge = virt % HUGE_PAGE_SIZE == 0 && phys % HUGE_PAGE_SIZE == 0 && range.end - phys >= HUGE_PAGE_SIZE;
        map(frames, root, virt, phys, flags, huge)?;
        let step = if huge { HUGE_PAGE_SIZE } else { PAGE_SIZE };
        virt += step;
        phys += step;
    }
    Some(())
}

/// Finds the entry that maps `virt` and the size of the page it maps,
/// without creating any tables.
fn walk(frames: &impl FrameSource, root: u64, virt: u64) -> Option<(&'static mut u64, u64)> {
    let mut table = table_at(frames, root);
    for level in (1..=3).rev() {
        let entry = table[index(virt, level)];
        if entry & PRESENT == 0 {
            return None;
        }
        if entry & HUGE != 0 {
            return Some((&mut table[index(virt, level)], PAGE_SIZE << (9 * level)));
        }
        table = table_at(frames, entry & ADDRESS);
    }
    Some((&mut table[index(virt, 0)], PAGE_SIZE))
}

/// The physical address `virt` maps to and the flags of its page, if mapped.
pub fn lookup(frames: &impl FrameSource, root: u64, virt: u64) -> Option<(u64, u64)> {
    let (entry, size) = walk(frames, root, virt)?;
    if *entry & PRESENT == 0 {
        return None;
    }
    Some(((*entry & ADDRESS & !(size - 1)) + virt % size, *entry & !ADDRESS))
}

/// The first address from `virt` on whose page may be mapped: past every
/// page table that isn't there (so a walk over a big, mostly empty range
/// skips what's empty a table at a time).
pub fn skip_unmapped(frames: &impl FrameSource, root: u64, virt: u64) -> u64 {
    let mut table = table_at(frames, root);
    for level in (1..=3).rev() {
        let entry = table[index(virt, level)];
        if entry & PRESENT == 0 {
            let span = PAGE_SIZE << (9 * level);
            return (virt / span + 1) * span;
        }
        if entry & HUGE != 0 {
            return virt;
        }
        table = table_at(frames, entry & ADDRESS);
    }
    virt
}

/// Calls `f` with every 4 KiB page mapped in the lower half (a program's
/// memory), its address and its entry (which `f` may change), going
/// through the tables themselves rather than looking each page up.
pub fn for_each_page(frames: &impl FrameSource, root: u64, mut f: impl FnMut(u64, &mut u64)) {
    let top = table_at(frames, root);
    for (i3, &e3) in top[..256].iter().enumerate() {
        if e3 & PRESENT == 0 {
            continue;
        }
        for (i2, &e2) in table_at(frames, e3 & ADDRESS).iter().enumerate() {
            if e2 & PRESENT == 0 || e2 & HUGE != 0 {
                continue;
            }
            for (i1, &e1) in table_at(frames, e2 & ADDRESS).iter().enumerate() {
                if e1 & PRESENT == 0 || e1 & HUGE != 0 {
                    continue;
                }
                let pages = table_at(frames, e1 & ADDRESS);
                for (i0, entry) in pages.iter_mut().enumerate() {
                    if *entry & PRESENT != 0 {
                        let virt = ((i3 as u64) << 39) | ((i2 as u64) << 30) | ((i1 as u64) << 21) | ((i0 as u64) << 12);
                        f(virt, entry);
                    }
                }
            }
        }
    }
}

/// An entry as something the CPU may change at any moment (to say the page
/// was used, or written to), for whoever minds.
pub type SharedEntry = AtomicU64;

/// The first page table of the lower half (a program's memory) whose pages
/// are at or after `from`: where its pages begin (2 MiB of them), and its
/// entries.
pub fn next_page_table(frames: &impl FrameSource, root: u64, from: u64) -> Option<(u64, &'static [SharedEntry; 512])> {
    const END: u64 = 1 << 47;
    let mut at = from.next_multiple_of(HUGE_PAGE_SIZE);
    'next: while at < END {
        let mut table = table_at(frames, root);
        for level in (1..=3).rev() {
            let entry = table[index(at, level)];
            if entry & PRESENT == 0 || entry & HUGE != 0 {
                let span = PAGE_SIZE << (9 * level);
                at = (at / span + 1) * span;
                continue 'next;
            }
            table = table_at(frames, entry & ADDRESS);
        }
        return Some((at, unsafe { &*(table as *mut Table as *const [SharedEntry; 512]) }));
    }
    None
}

/// The entry that maps the 4 KiB page `virt` is in, if there's a page table
/// for it (whether or not there's a page).
pub fn entry(frames: &impl FrameSource, root: u64, virt: u64) -> Option<&'static SharedEntry> {
    let (entry, size) = walk(frames, root, virt)?;
    (size == PAGE_SIZE).then(|| unsafe { &*(entry as *mut u64 as *const SharedEntry) })
}

/// Removes the 4 KiB page at `virt` and returns the frame it pointed to.
pub fn unmap(frames: &impl FrameSource, root: u64, virt: u64) -> Option<u64> {
    let (entry, size) = walk(frames, root, virt)?;
    assert!(size == PAGE_SIZE, "can't unmap part of a huge page");
    if *entry & PRESENT == 0 {
        return None;
    }
    let frame = *entry & ADDRESS;
    *entry = 0;
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
    Some(frame)
}

/// Turns on the CPU's no-execute bit if it has one, and says whether it did.
pub fn enable_no_execute() -> bool {
    const EFER: u32 = 0xC000_0080;
    const EFER_NO_EXECUTE: u64 = 1 << 11;
    const CPUID_NO_EXECUTE: u32 = 1 << 20;

    let features: u32;
    // CPUID overwrites RBX, which LLVM reserves, so it is saved by hand.
    unsafe {
        asm!(
            "mov {saved:r}, rbx",
            "cpuid",
            "mov rbx, {saved:r}",
            saved = out(reg) _,
            inout("eax") 0x8000_0001u32 => _,
            inout("ecx") 0 => _,
            out("edx") features,
            options(nomem, nostack, preserves_flags),
        )
    };
    if features & CPUID_NO_EXECUTE == 0 {
        return false;
    }
    unsafe {
        let (low, high): (u32, u32);
        asm!("rdmsr", in("ecx") EFER, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
        let efer = ((high as u64) << 32 | low as u64) | EFER_NO_EXECUTE;
        asm!("wrmsr", in("ecx") EFER, in("eax") efer as u32, in("edx") (efer >> 32) as u32, options(nostack, preserves_flags));
    }
    true
}
