//! `memcpy`, `memmove` and `memset` that are fast for small sizes, for every
//! Genesis program (this crate links them in) and for the kernel (which
//! includes this file as its own module).
//!
//! The ones the `x86_64-unknown-none` target gets otherwise
//! (compiler_builtins') run three `rep movs`/`rep stos` per call (bytes up to
//! 8-byte alignment, 8-byte words, then the tail), each with a start-up cost
//! of tens of cycles, so even a 4-byte copy costs 60 to 100 cycles. That is
//! most of the cost of the many short copies and fills a video decoder makes
//! per block. These use plain 8-byte moves up to 256 bytes and one
//! `rep movsb`/`rep stosb` (fast for big sizes on processors with ERMSB)
//! beyond. compiler_builtins' versions are weak symbols, so these take their
//! place.
//!
//! Written in assembly so the compiler can't turn the loops back into calls
//! to themselves. Only general-purpose registers, so they are fine in the
//! kernel too. The `rep` instructions need the direction flag clear, as the
//! ABI promises (the kernel clears it on every interrupt and system call);
//! `memmove` never sets it, copying backwards with plain moves instead.

use core::arch::naked_asm;
use core::ffi::c_void;

/// # Safety
/// As C's `memcpy`: `n` bytes valid at both, not overlapping.
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn memcpy(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    naked_asm!(
        "mov rax, rdi",
        "cmp rdx, 16",
        "ja 5f",
        "cmp rdx, 8",
        "jb 3f",
        // 8 to 16: the first 8 and the last 8, overlapping.
        "mov rcx, [rsi]",
        "mov r8, [rsi + rdx - 8]",
        "mov [rdi], rcx",
        "mov [rdi + rdx - 8], r8",
        "ret",
        "3:",
        "cmp rdx, 4",
        "jb 4f",
        "mov ecx, [rsi]",
        "mov r8d, [rsi + rdx - 4]",
        "mov [rdi], ecx",
        "mov [rdi + rdx - 4], r8d",
        "ret",
        "4:",
        "test rdx, rdx",
        "jz 9f",
        "movzx ecx, byte ptr [rsi]",
        "mov [rdi], cl",
        "cmp rdx, 2",
        "jb 9f",
        "movzx ecx, word ptr [rsi + rdx - 2]",
        "mov [rdi + rdx - 2], cx",
        "9:",
        "ret",
        "5:",
        "cmp rdx, 256",
        "ja 7f",
        // 17 to 256: 8 bytes at a time, then the last 8.
        "mov r8, [rsi + rdx - 8]",
        "lea r11, [rdx - 8]",
        "xor ecx, ecx",
        "6:",
        "mov r9, [rsi + rcx]",
        "mov [rdi + rcx], r9",
        "add rcx, 8",
        "cmp rcx, r11",
        "jb 6b",
        "mov [rdi + rdx - 8], r8",
        "ret",
        "7:",
        "mov rcx, rdx",
        "rep movsb",
        "ret",
    );
}

/// # Safety
/// As C's `memmove`: `n` bytes valid at both, which may overlap.
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn memmove(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    naked_asm!(
        "mov rax, rdi",
        "cmp rdx, 16",
        "ja 5f",
        // Up to 16 as `memcpy` does, but every load before any store, which
        // makes overlapping fine.
        "cmp rdx, 8",
        "jb 3f",
        "mov rcx, [rsi]",
        "mov r8, [rsi + rdx - 8]",
        "mov [rdi], rcx",
        "mov [rdi + rdx - 8], r8",
        "ret",
        "3:",
        "cmp rdx, 4",
        "jb 4f",
        "mov ecx, [rsi]",
        "mov r8d, [rsi + rdx - 4]",
        "mov [rdi], ecx",
        "mov [rdi + rdx - 4], r8d",
        "ret",
        "4:",
        "test rdx, rdx",
        "jz 9f",
        "movzx ecx, byte ptr [rsi]",
        "cmp rdx, 2",
        "jb 8f",
        "movzx r8d, word ptr [rsi + rdx - 2]",
        "mov [rdi + rdx - 2], r8w",
        "8:",
        "mov [rdi], cl",
        "9:",
        "ret",
        "5:",
        // src <= dst < src + n: the start of dst covers the end of src, so
        // copy backwards.
        "mov rcx, rdi",
        "sub rcx, rsi",
        "cmp rcx, rdx",
        "jb 7f",
        // No overlap at all: `memcpy`'s way, `rep movsb` for big sizes.
        "mov rcx, rsi",
        "sub rcx, rdi",
        "cmp rcx, rdx",
        "jae {memcpy}",
        // dst < src < dst + n: forwards, 8 bytes at a time, as `memcpy` does
        // for 17 to 256 (`rep movsb` is slow when the two are this close).
        // Each store lands only on bytes of src already read; the last 8 are
        // read before any store.
        "mov r8, [rsi + rdx - 8]",
        "lea r11, [rdx - 8]",
        "xor ecx, ecx",
        "6:",
        "mov r9, [rsi + rcx]",
        "mov [rdi + rcx], r9",
        "add rcx, 8",
        "cmp rcx, r11",
        "jb 6b",
        "mov [rdi + rdx - 8], r8",
        "ret",
        // Backwards: 8 bytes at a time from the end while any are left past
        // the first 8, then the first 8 (read before any store).
        "7:",
        "mov r8, [rsi]",
        "lea rcx, [rdx - 8]",
        "2:",
        "mov r9, [rsi + rcx]",
        "mov [rdi + rcx], r9",
        "sub rcx, 8",
        "ja 2b",
        "mov [rdi], r8",
        "ret",
        memcpy = sym memcpy,
    );
}

/// # Safety
/// As C's `memset`: `n` bytes valid at `dst`.
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn memset(dst: *mut c_void, c: i32, n: usize) -> *mut c_void {
    naked_asm!(
        // The byte in all 8 bytes of r8.
        "movzx r8d, sil",
        "mov r9, 0x0101010101010101",
        "imul r8, r9",
        "mov rax, rdi",
        "cmp rdx, 16",
        "ja 5f",
        "cmp rdx, 8",
        "jb 3f",
        "mov [rdi], r8",
        "mov [rdi + rdx - 8], r8",
        "ret",
        "3:",
        "cmp rdx, 4",
        "jb 4f",
        "mov [rdi], r8d",
        "mov [rdi + rdx - 4], r8d",
        "ret",
        "4:",
        "test rdx, rdx",
        "jz 9f",
        "mov [rdi], r8b",
        "cmp rdx, 2",
        "jb 9f",
        "mov [rdi + rdx - 2], r8w",
        "9:",
        "ret",
        "5:",
        "cmp rdx, 256",
        "ja 7f",
        "lea r11, [rdx - 8]",
        "xor ecx, ecx",
        "6:",
        "mov [rdi + rcx], r8",
        "add rcx, 8",
        "cmp rcx, r11",
        "jb 6b",
        "mov [rdi + rdx - 8], r8",
        "ret",
        "7:",
        "mov r10, rdi",
        "mov eax, esi",
        "mov rcx, rdx",
        "rep stosb",
        "mov rax, r10",
        "ret",
    );
}

/// # Safety
/// As C's `memcmp`: `n` bytes valid at both. (The target programs are
/// built for leaves these to a C library, so they're here.)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    let (a, b) = (a.cast::<u8>(), b.cast::<u8>());
    let mut i = 0;
    // Eight bytes at a time while they're equal, then byte by byte.
    while i + 8 <= n {
        let (x, y) = unsafe { (a.add(i).cast::<u64>().read_unaligned(), b.add(i).cast::<u64>().read_unaligned()) };
        if x != y {
            break;
        }
        i += 8;
    }
    while i < n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

/// # Safety
/// As `memcmp`, but only says whether they differ.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    unsafe { memcmp(a, b, n) }
}
