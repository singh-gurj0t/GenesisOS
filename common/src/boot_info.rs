//! What the bootloader tells the kernel. Both are built from this one
//! definition, so they always agree on the layout.

pub const MAX_MEMORY_REGIONS: usize = 512;
/// More than there are programs: one that doesn't fit isn't loaded (or
/// checked), so it can't be run.
pub const MAX_MODULES: usize = 64;
pub const MODULE_NAME_LEN: usize = 32;

/// The first word of a `BootInfo`. Bootloaders before it (part 40 and
/// earlier) began with the framebuffer and had room for 16 programs, so
/// a kernel can tell which layout it was handed, and read either (see
/// `legacy`): an old bootloader left on some boot drive can still start
/// a newer kernel.
pub const BOOT_INFO_MAGIC: u64 = u64::from_le_bytes(*b"GenBoot2");

#[repr(C)]
pub struct BootInfo {
    /// `BOOT_INFO_MAGIC`.
    pub magic: u64,
    pub framebuffer: Framebuffer,
    pub memory_regions: [MemoryRegion; MAX_MEMORY_REGIONS],
    pub memory_region_count: usize,
    /// Programs the bootloader found in `\genesis\programs`.
    pub modules: [Module; MAX_MODULES],
    pub module_count: usize,
    /// Physical address of the ACPI root table pointer (RSDP), or 0.
    pub rsdp: u64,
    /// Whether the firmware had Secure Boot on.
    pub secure_boot: bool,
    /// How checking Genesis's files against their signed list went.
    pub files: FileCheck,
    /// Programs left out because they didn't match the list.
    pub programs_skipped: usize,
}

/// How the bootloader's check of Genesis's files went.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileCheck {
    /// The bootloader was built without Genesis's key, so nothing was
    /// checked. (Zero, so a zero-filled BootInfo says this.)
    Unchecked = 0,
    /// The kernel and every program match the signed list.
    Matched = 1,
    /// Something didn't match, and Secure Boot was off, so it started
    /// anyway (with Secure Boot on, it wouldn't have).
    Mismatched = 2,
}

/// The layout bootloaders used before `BOOT_INFO_MAGIC` (up to part 40):
/// the same fields in the same order, without the magic word, and with
/// room for 16 programs.
pub mod legacy {
    use super::{FileCheck, Framebuffer, MAX_MEMORY_REGIONS, MemoryRegion, Module};

    pub const MAX_MODULES: usize = 16;

    #[repr(C)]
    pub struct BootInfo {
        pub framebuffer: Framebuffer,
        pub memory_regions: [MemoryRegion; MAX_MEMORY_REGIONS],
        pub memory_region_count: usize,
        pub modules: [Module; MAX_MODULES],
        pub module_count: usize,
        pub rsdp: u64,
        pub secure_boot: bool,
        pub files: FileCheck,
        pub programs_skipped: usize,
    }
}

impl BootInfo {
    pub fn memory_regions(&self) -> &[MemoryRegion] {
        &self.memory_regions[..self.memory_region_count]
    }

    pub fn modules(&self) -> &[Module] {
        &self.modules[..self.module_count]
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub phys_base: u64,
    pub width: usize,
    pub height: usize,
    /// Pixels per scanline; can be larger than `width`.
    pub stride: usize,
    pub pixel_order: PixelOrder,
}

#[repr(u32)]
#[derive(Clone, Copy)]
pub enum PixelOrder {
    Rgb,
    Bgr,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemoryRegion {
    pub start: u64,
    pub end: u64,
    pub kind: MemoryKind,
}

#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    /// RAM the kernel may use as it likes.
    Free,
    /// RAM holding what the bootloader set up: the kernel, its page tables
    /// and stack, this structure and the programs.
    InUse,
    /// Anything else: firmware, ACPI tables, devices.
    Reserved,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Module {
    pub phys_start: u64,
    pub len: u64,
    /// File name without its extension, in lowercase ASCII, zero-padded.
    pub name: [u8; MODULE_NAME_LEN],
}

impl Module {
    pub fn name(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(MODULE_NAME_LEN);
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}
