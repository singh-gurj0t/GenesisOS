//! What the processor can do, so a program can pick its fastest code at
//! run time: vector code only when these say the processor (and Genesis,
//! which saves those registers for each thread) has it.
//!
//! Programs are built for `x86_64-unknown-none`, a soft-float target on
//! which the compiler has no vector registers: `core::arch` intrinsics
//! compile there, even in `#[target_feature(enable = "avx2")]` functions,
//! but into plain scalar code, and `asm!` can't name vector registers. So
//! vector code goes in assembly functions (`#[unsafe(naked)]` with
//! `naked_asm!`, or `global_asm!`) called through the System V convention
//! (`extern "sysv64"`), which may change every vector register: they're
//! all caller-saved, and the compiler keeps nothing in them anyway.

use core::arch::asm;

fn cpuid(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let (eax, ebx, ecx, edx): (u32, u32, u32, u32);
    // (RBX is saved around it: the compiler may be using it.)
    unsafe { asm!("push rbx", "cpuid", "mov {b:e}, ebx", "pop rbx", b = out(reg) ebx, inout("eax") leaf => eax, inout("ecx") subleaf => ecx, out("edx") edx) };
    (eax, ebx, ecx, edx)
}

/// CPUID leaf 1's ECX, and leaf 7's EBX (0 if there's no leaf 7).
fn features() -> (u32, u32) {
    let extended = if cpuid(0, 0).0 >= 7 { cpuid(7, 0).1 } else { 0 };
    (cpuid(1, 0).2, extended)
}

pub fn has_ssse3() -> bool {
    features().0 & 1 << 9 != 0
}

pub fn has_sse41() -> bool {
    features().0 & 1 << 19 != 0
}

pub fn has_sse42() -> bool {
    features().0 & 1 << 20 != 0
}

/// AVX: the processor has it, and Genesis turned it on (it saves the YMM
/// registers for each thread).
pub fn has_avx() -> bool {
    const OSXSAVE: u32 = 1 << 27;
    const AVX: u32 = 1 << 28;
    let ecx = features().0;
    if ecx & OSXSAVE == 0 || ecx & AVX == 0 {
        return false;
    }
    let (low, _high): (u32, u32);
    unsafe { asm!("xgetbv", in("ecx") 0u32, out("eax") low, out("edx") _high, options(nomem, nostack, preserves_flags)) };
    // XCR0: the XMM and YMM registers are both saved.
    low & 0b110 == 0b110
}

pub fn has_avx2() -> bool {
    has_avx() && features().1 & 1 << 5 != 0
}

/// Fused multiply-add (with AVX).
pub fn has_fma() -> bool {
    has_avx() && features().0 & 1 << 12 != 0
}
