//! Programs' vector registers: the x87, SSE and (where the processor has
//! it) AVX state, which each program thread keeps for itself. A core saves
//! a program thread's state when it switches away from it and loads it
//! back when it switches to it (`scheduler::perform`), with XSAVE and
//! XRSTOR, or FXSAVE and FXRSTOR on processors without XSAVE.
//!
//! The kernel is built without SSE, so its own code never touches these
//! registers. The few routines that do (the desktop's pixel code, the SHA
//! instructions) run inside `with_registers`, which saves the state of
//! the program thread the core is serving first (in a system call, say)
//! and puts it back after. The kernel's own threads keep no vector state:
//! switching to one leaves the registers as they were, and switching to a
//! program thread loads every part of its state, so nothing one program
//! leaves in them reaches another.

use alloc::alloc::{alloc_zeroed, dealloc};
use core::alloc::Layout;
use core::arch::asm;
use core::ptr::NonNull;
use core::sync::atomic::Ordering::Relaxed;

use spin::Once;

use crate::{cpu, smp};

/// The parts of the state XSAVE handles, as XCR0 enables them: x87, SSE
/// (the XMM registers and MXCSR) and AVX (the YMM registers' upper halves).
const X87: u64 = 1 << 0;
const SSE: u64 = 1 << 1;
const AVX: u64 = 1 << 2;

/// CPUID leaf 1, ECX: XSAVE, and AVX.
const CPUID_XSAVE: u32 = 1 << 26;
const CPUID_AVX: u32 = 1 << 28;
/// CR4: the OS uses FXSAVE (OSFXSR), handles SIMD exceptions (OSXMMEXCPT)
/// and uses XSAVE (OSXSAVE).
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
const CR4_OSXSAVE: u64 = 1 << 18;
/// FXSAVE's area: 512 bytes. XSAVE's starts the same, then a 64-byte header.
const FXSAVE_SIZE: usize = 512;
const XSAVE_MINIMUM: usize = FXSAVE_SIZE + 64;
/// XSAVE needs its area 64-byte aligned (FXSAVE, 16).
const ALIGN: usize = 64;

/// What this processor saves, worked out once, on the first core.
struct Support {
    xsave: bool,
    /// XCR0: the parts of the state turned on.
    parts: u64,
    /// Bytes a save area needs.
    size: usize,
}

static SUPPORT: Once<Support> = Once::new();

fn support() -> &'static Support {
    SUPPORT.get().expect("vector registers used before `enable_this_cpu`")
}

/// Turns on SSE, and with XSAVE AVX too, on this core. Every core calls
/// this before it runs any threads, and the first call (on the boot core)
/// decides what every core turns on.
pub fn enable_this_cpu() {
    let (mut cr0, mut cr4): (u64, u64);
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    // CR0: no emulating the maths unit (EM), and don't fault on its first
    // use (TS); monitor it (MP), as SSE wants. And write-protect (WP): the
    // kernel faults too writing a read-only page, so a page a program made
    // read-only or shares after `fork` is never written behind its back
    // (see `usercopy`). A core starts without it (the boot core may not).
    cr0 = (cr0 & !(1 << 2) & !(1 << 3)) | 1 << 1 | 1 << 16;
    cr4 |= CR4_OSFXSR | CR4_OSXMMEXCPT;
    let xsave = cpu::cpuid(1).2 & CPUID_XSAVE != 0;
    if xsave {
        cr4 |= CR4_OSXSAVE;
    }
    unsafe {
        asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
    }
    let support = SUPPORT.call_once(detect);
    if support.xsave {
        unsafe { set_xcr0(support.parts) };
    }
}

/// Which parts to turn on, and how big a save area is. Runs on the first
/// core, once CR4 allows XSAVE.
fn detect() -> Support {
    let (_, _, features, _) = cpu::cpuid(1);
    if features & CPUID_XSAVE == 0 || cpu::cpuid(0).0 < 0xD {
        return Support { xsave: false, parts: X87 | SSE, size: FXSAVE_SIZE };
    }
    // Leaf 0xD, sub-leaf 0: EAX says which parts XCR0 can turn on.
    let available = cpu::cpuid_count(0xD, 0).0 as u64;
    let mut parts = X87 | SSE;
    if features & CPUID_AVX != 0 && available & AVX != 0 {
        parts |= AVX;
    }
    unsafe { set_xcr0(parts) };
    Support { xsave: true, parts, size: area_size(parts) }
}

/// How big an XSAVE area for `parts` (once XCR0 has them) must be. Sub-leaf
/// 0's EBX should say, but some virtual machines (QEMU under Windows'
/// hypervisor) leave it at the x87-and-SSE size after AVX is turned on,
/// and XSAVE would then write past the area's end. So each part beyond
/// SSE also counts where it ends (sub-leaf n: EAX its size, EBX its
/// offset), with AVX's standard place (256 bytes at 576) if even that
/// isn't given.
fn area_size(parts: u64) -> usize {
    let mut size = (cpu::cpuid_count(0xD, 0).1 as usize).max(XSAVE_MINIMUM);
    for part in (2..63).filter(|&part| parts & 1 << part != 0) {
        let (bytes, offset, _, _) = cpu::cpuid_count(0xD, part as u32);
        size = size.max(offset as usize + bytes as usize);
    }
    if parts & AVX != 0 {
        size = size.max(XSAVE_MINIMUM + 256);
    }
    size
}

unsafe fn set_xcr0(parts: u64) {
    unsafe { asm!("xsetbv", in("ecx") 0u32, in("eax") parts as u32, in("edx") (parts >> 32) as u32, options(nomem, nostack, preserves_flags)) };
}

/// What `enable_this_cpu` turned on, for the boot log: "x87, SSE and AVX
/// (XSAVE, 832 bytes a thread)".
pub fn description() -> alloc::string::String {
    let support = support();
    let parts = if support.parts & AVX != 0 { "x87, SSE and AVX" } else { "x87 and SSE" };
    let how = if support.xsave { "XSAVE" } else { "FXSAVE" };
    alloc::format!("{parts} ({how}, {} bytes a thread)", support.size)
}

/// The parts of the state XSAVE keeps here (XCR0), and the bytes an area
/// of it takes; `None` on processors without XSAVE.
pub fn xsave_parts() -> Option<(u64, usize)> {
    let support = support();
    support.xsave.then_some((support.parts, support.size))
}

/// One program thread's vector registers, kept while it isn't running.
pub struct VectorState {
    area: NonNull<u8>,
}

// SAFETY: the area is only reached through the thread that owns it, by
// the one core running or switching that thread (see `scheduler`).
unsafe impl Send for VectorState {}

fn layout() -> Layout {
    Layout::from_size_align(support().size, ALIGN).expect("a vector save area's size")
}

impl VectorState {
    /// The state a program thread starts with: everything zero, the x87
    /// unit's control word 0x37F and MXCSR 0x1F80 (all exceptions masked,
    /// rounding to nearest), as after a reset. `None` without memory.
    pub fn new() -> Option<VectorState> {
        let area = NonNull::new(unsafe { alloc_zeroed(layout()) })?;
        // (In XSAVE's header, every part's bit is clear: each starts in its
        // initial state. MXCSR is read from its usual place regardless.)
        unsafe {
            area.as_ptr().cast::<u16>().write(0x037F);
            area.as_ptr().add(24).cast::<u32>().write(0x1F80);
        }
        Some(VectorState { area })
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.area.as_ptr()
    }

    /// The area's bytes, as FXSAVE or XSAVE lays them out.
    pub fn bytes(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.area.as_ptr(), support().size) }
    }
}

impl Drop for VectorState {
    fn drop(&mut self) {
        unsafe { dealloc(self.area.as_ptr(), layout()) };
    }
}

/// Saves this core's vector registers into `area`, a `VectorState`'s.
///
/// # Safety
/// `area` must be a live save area that nothing else is using.
pub unsafe fn save(area: *mut u8) {
    if support().xsave {
        // Every part XCR0 turned on (EDX:EAX is the mask of what to save).
        unsafe { asm!("xsave64 [{}]", in(reg) area, in("eax") u32::MAX, in("edx") u32::MAX, options(nostack, preserves_flags)) };
    } else {
        unsafe { asm!("fxsave64 [{}]", in(reg) area, options(nostack, preserves_flags)) };
    }
}

/// Loads this core's vector registers from `area`, a `VectorState`'s.
///
/// # Safety
/// As `save`.
pub unsafe fn restore(area: *const u8) {
    if support().xsave {
        unsafe { asm!("xrstor64 [{}]", in(reg) area, in("eax") u32::MAX, in("edx") u32::MAX, options(nostack, preserves_flags)) };
    } else {
        unsafe { asm!("fxrstor64 [{}]", in(reg) area, options(nostack, preserves_flags)) };
    }
}

/// Runs `f`, which uses vector registers, with interrupts off. If this
/// core is serving a program thread (in a system call, say), the thread's
/// own vector state, still in the registers, is saved first and put back
/// after, so `f` may use any of them. `f` must not switch threads.
pub fn with_registers<R>(f: impl FnOnce() -> R) -> R {
    cpu::without_interrupts(|| {
        // (Before the boot core has its `Cpu`, no program runs anywhere.)
        let area = if smp::ready() { smp::current().vector_state.load(Relaxed) } else { core::ptr::null_mut() };
        if !area.is_null() {
            unsafe { save(area) };
        }
        if support().parts & AVX != 0 {
            // The SSE code that follows runs at full speed only with the
            // YMM registers' upper halves clear.
            unsafe { asm!("vzeroupper", options(nomem, nostack, preserves_flags)) };
        }
        let result = f();
        if !area.is_null() {
            unsafe { restore(area) };
        }
        result
    })
}
