//! Where things live in the kernel's virtual address space.
//!
//!   0x0000_0000_0000_0000 ..  programs (the lower half, one per process)
//!   0xFFFF_8000_0000_0000     all physical memory (the "direct map")
//!   0xFFFF_C000_0000_0000     the kernel heap, growing upward
//!   0xFFFF_D000_0000_0000     a scratch page for the `memtest` command
//!   0xFFFF_D000_4000_0000     the screen's pixels, write-combining
//!   0xFFFF_E000_0000_0000     kernel stacks, each above an unmapped guard page
//!   0xFFFF_FFFF_8000_0000     the kernel itself (set in kernel/linker.ld)

pub const PAGE_SIZE: u64 = 4096;

/// Programs live below this address; the kernel above it.
pub const USER_END: u64 = 0x0000_8000_0000_0000;

pub const DIRECT_MAP: u64 = 0xFFFF_8000_0000_0000;
pub const HEAP_START: u64 = 0xFFFF_C000_0000_0000;
pub const SCRATCH_PAGE: u64 = 0xFFFF_D000_0000_0000;
/// Where the kernel maps the screen once it can (up to 1 GiB of it).
pub const SCREEN_START: u64 = SCRATCH_PAGE + (1 << 30);
pub const KERNEL_STACKS: u64 = 0xFFFF_E000_0000_0000;

/// The stack the bootloader gives the kernel: it starts one guard page above
/// `KERNEL_STACKS`.
pub const BOOT_STACK_SIZE: u64 = 256 * 1024;
pub const BOOT_STACK_TOP: u64 = KERNEL_STACKS + PAGE_SIZE + BOOT_STACK_SIZE;

/// Thread stacks start 1 GiB further up, one per fixed-size slot.
pub const THREAD_STACKS: u64 = KERNEL_STACKS + (1 << 30);
