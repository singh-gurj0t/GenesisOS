//! `memcpy` and `memset` for small sizes. The ones Genesis programs get
//! otherwise (compiler_builtins') run three `rep movs`/`rep stos` per call,
//! each with a start-up cost of tens of cycles, which is most of the cost
//! of the many short copies and fills a video decoder makes per block. These
//! use plain 8-byte moves up to 256 bytes and `rep movsb`/`rep stosb` (fast
//! for big sizes on processors with ERMSB) beyond. compiler_builtins'
//! versions are weak symbols, so these take their place in this program.
//! Written in assembly so the compiler can't turn the loops back into calls
//! to themselves.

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
