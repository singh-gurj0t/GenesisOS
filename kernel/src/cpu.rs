//! Small wrappers around x86-64 instructions the rest of the kernel needs.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;

/// The operand of `lgdt` and `lidt`: where a descriptor table lives and its size.
#[repr(C, packed)]
pub struct DescriptorTablePointer {
    pub limit: u16,
    pub base: u64,
}

pub unsafe fn outb(port: u16, value: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags)) };
}

pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe { asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags)) };
    value
}

pub unsafe fn outw(port: u16, value: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags)) };
}

pub unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    unsafe { asm!("in ax, dx", out("ax") value, in("dx") port, options(nomem, nostack, preserves_flags)) };
    value
}

pub unsafe fn outl(port: u16, value: u32) {
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags)) };
}

pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    unsafe { asm!("in eax, dx", out("eax") value, in("dx") port, options(nomem, nostack, preserves_flags)) };
    value
}

/// Gives old hardware a moment between I/O writes.
pub fn io_wait() {
    unsafe { outb(0x80, 0) };
}

pub unsafe fn load_gdt(pointer: &DescriptorTablePointer) {
    unsafe { asm!("lgdt [{}]", in(reg) pointer as *const DescriptorTablePointer, options(readonly, nostack, preserves_flags)) };
}

pub unsafe fn load_idt(pointer: &DescriptorTablePointer) {
    unsafe { asm!("lidt [{}]", in(reg) pointer as *const DescriptorTablePointer, options(readonly, nostack, preserves_flags)) };
}

pub fn enable_interrupts() {
    unsafe { asm!("sti", options(nostack)) };
}

pub fn disable_interrupts() {
    unsafe { asm!("cli", options(nostack)) };
}

/// Enables interrupts and sleeps until the next one arrives. `sti` only takes
/// effect after the next instruction, so no interrupt can slip in before `hlt`.
pub fn enable_interrupts_and_wait() {
    unsafe { asm!("sti; hlt", options(nostack)) };
}

/// The idle states a core can sleep in with MWAIT: its hint, and how long
/// a sleep must be, in microseconds, for it to be worth going so deep (a
/// deeper one saves more, and takes longer in and out). As Linux's idle
/// driver has them for laptops' Alder Lake: C1E, C6, C8 and C10.
const IDLE_STATES: [(u32, u64); 4] = [(0x60, DEEP_SLEEP), (0x40, 600), (0x20, 500), (0x01, 0)];
/// What makes the deepest worth it.
pub const DEEP_SLEEP: u64 = 700;

/// The MWAIT hint for a core with nothing to do for `expected` microseconds,
/// or None to use HLT: the deepest state worth it that CPUID leaf 5 lists.
/// (Only C1E where the APIC timer, which is to end the sleep, stops in
/// deeper ones.)
pub fn idle_hint(expected: u64) -> Option<u32> {
    static LISTED: spin::Once<[bool; IDLE_STATES.len()]> = spin::Once::new();
    let listed = LISTED.call_once(|| {
        if cpuid(0).0 < 6 || cpuid(1).2 & (1 << 3) == 0 {
            return [false; IDLE_STATES.len()];
        }
        let (_, _, ecx, edx) = cpuid(5);
        // MWAIT's extensions listed, and interrupts end it.
        if ecx & 3 != 3 {
            return [false; IDLE_STATES.len()];
        }
        let timer_goes_on = cpuid(6).0 & (1 << 2) != 0;
        IDLE_STATES.map(|(hint, _)| (edx >> (((hint >> 4) + 1) * 4)) & 0xF > (hint & 0xF) && (timer_goes_on || hint == 0x01))
    });
    IDLE_STATES.iter().zip(listed).find(|&(&(_, worth), &listed)| listed && expected >= worth).map(|(&(hint, _), _)| hint)
}

/// Sleeps with MWAIT (`hint`) until an interrupt or a write to `watched`,
/// interrupts on. (STI's one-instruction delay covers MWAIT, so an
/// interrupt arriving between them isn't missed.)
pub fn wait_with_mwait(watched: &core::sync::atomic::AtomicU64, hint: u32) {
    let address = watched as *const _ as u64;
    unsafe {
        asm!("monitor", in("rax") address, in("ecx") 0u32, in("edx") 0u32, options(nostack));
        asm!("sti; mwait", in("eax") hint, in("ecx") 1u32, options(nostack));
    }
}

pub fn halt_forever() -> ! {
    loop {
        unsafe { asm!("cli; hlt", options(nostack)) };
    }
}

/// The address that caused the most recent page fault.
pub fn read_cr2() -> u64 {
    let value;
    unsafe { asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// The physical address of the active top-level page table.
pub fn read_cr3() -> u64 {
    let value: u64;
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value & 0x000F_FFFF_FFFF_F000
}

/// Activates the page tables at physical address `tables`.
pub unsafe fn write_cr3(tables: u64) {
    unsafe { asm!("mov cr3, {}", in(reg) tables, options(nostack, preserves_flags)) };
}

pub unsafe fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    (high as u64) << 32 | low as u64
}

pub unsafe fn write_msr(msr: u32, value: u64) {
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags)) };
}

// `msr_read(msr, out)` reads a model-specific register into `*out` and
// returns 0; `msr_write(msr, value)` writes one and returns 0. A register
// this processor doesn't have (or won't take that value) faults: the fault
// handler sends the instruction to its way out (see `msr_way_out`), which
// returns 1 instead of stopping the kernel, as Linux's `rdmsr_safe` and
// `wrmsr_safe` do.
core::arch::global_asm!(
    ".global msr_read",
    ".global msr_read_access",
    ".global msr_read_out",
    "msr_read:",
    "mov ecx, edi",
    "msr_read_access:",
    "rdmsr",
    "shl rdx, 32",
    "or rax, rdx",
    "mov [rsi], rax",
    "xor eax, eax",
    "ret",
    "msr_read_out:",
    "mov eax, 1",
    "ret",
    "",
    ".global msr_write",
    ".global msr_write_access",
    ".global msr_write_out",
    "msr_write:",
    "mov ecx, edi",
    "mov rax, rsi",
    "mov rdx, rsi",
    "shr rdx, 32",
    "msr_write_access:",
    "wrmsr",
    "xor eax, eax",
    "ret",
    "msr_write_out:",
    "mov eax, 1",
    "ret",
);

unsafe extern "sysv64" {
    fn msr_read(msr: u32, out: *mut u64) -> u32;
    fn msr_read_access();
    fn msr_read_out();
    fn msr_write(msr: u32, value: u64) -> u32;
    fn msr_write_access();
    fn msr_write_out();
}

/// Reads a model-specific register, or `None` if this processor doesn't
/// have it (a fault, taken and passed over).
pub fn try_read_msr(msr: u32) -> Option<u64> {
    let mut value = 0;
    (unsafe { msr_read(msr, &mut value) } == 0).then_some(value)
}

/// Writes a model-specific register; `false` if the processor refused it.
/// Only for registers whose meaning has been checked in Linux's source: a
/// write changes how the processor runs.
pub fn try_write_msr(msr: u32, value: u64) -> bool {
    unsafe { msr_write(msr, value) == 0 }
}

/// Where a general protection fault at `rip` goes on: the way out of a
/// `try_read_msr` or `try_write_msr`, if it was one of theirs.
pub fn msr_way_out(rip: u64) -> Option<u64> {
    let table = [(msr_read_access as *const (), msr_read_out as *const ()), (msr_write_access as *const (), msr_write_out as *const ())];
    table.iter().find(|(at, _)| *at as u64 == rip).map(|(_, out)| *out as u64)
}

/// The selector in FS: a program's own, as it left it (the kernel never
/// loads one), 0 unless its 32-bit code loaded one.
pub fn read_fs() -> u16 {
    let selector: u16;
    unsafe { asm!("mov {0:x}, fs", out(reg) selector, options(nomem, nostack, preserves_flags)) };
    selector
}

/// Loads `selector` into FS (and its segment's base, unless it's 0). The
/// segment must be present and the program's (see `gdt::loadable`).
pub unsafe fn load_fs(selector: u16) {
    unsafe { asm!("mov fs, {0:x}", in(reg) selector, options(nostack, preserves_flags)) };
}

/// The selectors in DS and ES: a program's own, as it left them (64-bit
/// code doesn't use them; 32-bit code does, and Wine loads them for it).
pub fn read_data_selectors() -> [u16; 2] {
    let (ds, es): (u16, u16);
    unsafe { asm!("mov {0:x}, ds", "mov {1:x}, es", out(reg) ds, out(reg) es, options(nomem, nostack, preserves_flags)) };
    [ds, es]
}

/// Loads DS and ES. Each must be 0 or a present segment of the program's
/// (see `gdt::loadable`).
pub unsafe fn load_data_selectors([ds, es]: [u16; 2]) {
    unsafe { asm!("mov ds, {0:x}", "mov es, {1:x}", in(reg) ds, in(reg) es, options(nostack, preserves_flags)) };
}

/// The page attribute table: the memory types a page's PWT, PCD and PAT
/// bits choose between.
const IA32_PAT: u32 = 0x277;

/// Sets this core's page attribute table as the CPU starts it, except that
/// pages marked write-through alone (entry 1) are write-combining instead,
/// for the screen (see `memory::WRITE_COMBINING`; nothing else in Genesis is
/// marked write-through alone). Every core must have the same table.
pub fn set_page_attributes() {
    // From entry 0 up: write-back, write-combining, UC-, uncached, then the
    // same four as the CPU starts with (write-back, write-through, UC-,
    // uncached).
    unsafe { write_msr(IA32_PAT, 0x0007_0406_0007_0106) };
}

/// Turns on the protections this core's processor has, and returns their
/// names: SMEP (the kernel can never run code from a program's memory, so
/// a bug can't be made to jump there) and UMIP (programs can't read where
/// the kernel keeps its descriptor tables). Every core calls this.
pub fn enable_protections() -> &'static str {
    let (ebx, ecx): (u32, u32);
    unsafe {
        asm!("push rbx", "cpuid", "mov {b:e}, ebx", "pop rbx", b = out(reg) ebx, inout("eax") 7u32 => _, inout("ecx") 0u32 => ecx, out("edx") _, options(nostack));
    }
    let (smep, umip) = (ebx & (1 << 7) != 0, ecx & (1 << 2) != 0);
    let mut cr4: u64;
    unsafe { asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags)) };
    if smep {
        cr4 |= 1 << 20;
    }
    if umip {
        cr4 |= 1 << 11;
    }
    unsafe { asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags)) };
    match (smep, umip) {
        (true, true) => "SMEP and UMIP",
        (true, false) => "SMEP",
        (false, true) => "UMIP",
        (false, false) => "",
    }
}

const IA32_APERF: u32 = 0xE8;

/// How fast this core runs while busy, in MHz: its count of cycles actually
/// run (APERF) over a few milliseconds of work, against the cycle counter's
/// steady rate. `None` if the processor doesn't count them.
pub fn busy_speed_mhz(milliseconds: u64) -> Option<u64> {
    if cpuid(0).0 < 6 || cpuid(6).2 & 1 == 0 {
        return None;
    }
    let mhz = cycle_counter_mhz();
    let (from, start) = (unsafe { read_msr(IA32_APERF) }, cycles());
    while cycles() - start < mhz * 1000 * milliseconds {
        core::hint::spin_loop();
    }
    let (to, end) = (unsafe { read_msr(IA32_APERF) }, cycles());
    let elapsed = end - start;
    (elapsed > 0 && to > from).then(|| (to - from) * mhz / elapsed)
}

/// Which kind of core this is on a processor with two kinds: "a P-core"
/// (performance) or "an E-core" (efficient), else "".
pub fn core_kind() -> &'static str {
    if cpuid(0).0 < 0x1A || cpuid_count(7, 0).3 & (1 << 15) == 0 {
        return "";
    }
    match cpuid(0x1A).0 >> 24 {
        0x40 => "a P-core",
        0x20 => "an E-core",
        _ => "",
    }
}

/// "2.3 GHz" for 2300 MHz.
pub fn ghz_text(mhz: u64) -> String {
    let tenths = (mhz + 50) / 100;
    alloc::format!("{}.{} GHz", tenths / 10, tenths % 10)
}

/// The processor's cycle counter (its time-stamp counter).
pub fn cycles() -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (high as u64) << 32 | low as u64
}

/// The same, read after all this core did before and before all it does
/// next, not a little sooner or later (as `cycles` may be): for the time.
pub fn cycles_now() -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("lfence", "rdtsc", "lfence", out("eax") low, out("edx") high, options(nostack, preserves_flags)) };
    (high as u64) << 32 | low as u64
}

/// How fast `cycles` counts, in MHz: as `time` found, or where it isn't
/// steady enough to count the time by (it may change its speed), about how
/// fast it is, measured once.
pub fn cycle_counter_mhz() -> u64 {
    static MHZ: spin::Once<u64> = spin::Once::new();
    match crate::time::rate() {
        Some(rate) => ((rate + 500_000) / 1_000_000).max(1),
        None => *MHZ.call_once(|| (crate::time::rate_of(&cycles_now).unwrap_or(1_000_000_000) / 1_000_000).max(1)),
    }
}

/// What the processor says it can do (CPUID leaf 1's ECX and EDX). It's
/// asked once: in a virtual machine, each question goes to the host.
pub fn features() -> (u32, u32) {
    static FEATURES: spin::Once<(u32, u32)> = spin::Once::new();
    *FEATURES.call_once(|| {
        let (_, _, ecx, edx) = cpuid(1);
        (ecx, edx)
    })
}

/// Asks the processor about itself: eax, ebx, ecx and edx for `leaf`.
pub fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
    cpuid_count(leaf, 0)
}

/// The same, for a leaf with sub-leaves (in ECX).
pub fn cpuid_count(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let (eax, ebx, ecx, edx): (u32, u32, u32, u32);
    // (rbx is saved around it: the compiler may be using it.)
    unsafe { asm!("push rbx", "cpuid", "mov {b:e}, ebx", "pop rbx", b = out(reg) ebx, inout("eax") leaf => eax, inout("ecx") subleaf => ecx, out("edx") edx) };
    (eax, ebx, ecx, edx)
}

/// The processor's name, as it gives it ("12th Gen Intel(R) Core(TM)
/// i7-12650H"), if it does.
pub fn brand() -> Option<String> {
    if cpuid(0x8000_0000).0 < 0x8000_0004 {
        return None;
    }
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002..=0x8000_0004 {
        let (a, b, c, d) = cpuid(leaf);
        for register in [a, b, c, d] {
            bytes.extend_from_slice(&register.to_le_bytes());
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let name = text.trim_matches(|c: char| c == '\0' || c.is_whitespace()).split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

/// The processor's base speed in MHz, if it says (Intel's from 2015 on do).
pub fn base_mhz() -> Option<u32> {
    if cpuid(0).0 < 0x16 {
        return None;
    }
    let mhz = cpuid(0x16).0 & 0xFFFF;
    (mhz > 0).then_some(mhz)
}

/// Which of the protections `enable_protections` turns on are on: SMEP
/// and UMIP.
pub fn protections() -> (bool, bool) {
    let cr4: u64;
    unsafe { asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags)) };
    (cr4 & 1 << 20 != 0, cr4 & 1 << 11 != 0)
}

/// Writes every changed line in the caches back to memory, and empties them.
pub fn write_back_caches() {
    unsafe { asm!("wbinvd", options(nostack, preserves_flags)) };
}

/// Runs `f` with interrupts off, then turns them back on if they were on.
pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let flags: u64;
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    disable_interrupts();
    let result = f();
    if flags & INTERRUPTS_ENABLED != 0 {
        enable_interrupts();
    }
    result
}

/// Whether this core takes interrupts now.
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & INTERRUPTS_ENABLED != 0
}

const INTERRUPTS_ENABLED: u64 = 1 << 9;

/// Restarts the computer.
pub fn reboot() -> ! {
    disable_interrupts();
    unsafe {
        // Chipset reset control register (Intel and AMD PCs, and QEMU).
        outb(0xCF9, 0x02);
        outb(0xCF9, 0x06);
        // Older machines: ask the keyboard controller to pulse the reset line.
        outb(0x64, 0xFE);
        // Last resort: with an empty interrupt table the next exception
        // triple-faults, and the CPU resets itself.
        load_idt(&DescriptorTablePointer { limit: 0, base: 0 });
        asm!("int3", options(noreturn));
    }
}
