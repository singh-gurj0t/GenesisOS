//! AVX2 versions of the decoder's hottest loops, in assembly.
//!
//! Genesis programs are built for `x86_64-unknown-none`, a soft-float
//! target where the compiler has no vector registers: `core::arch`
//! intrinsics there become plain scalar code. So these are naked functions
//! in assembly, using the System V calling convention, under which every
//! vector register may be changed. Each is chosen at run time, when the
//! processor and the OS allow AVX2, and gives exactly what the plain Rust
//! version gives (the conformance vectors are checked with both).

use core::arch::naked_asm;
use core::sync::atomic::{AtomicU8, Ordering};

/// 0 not checked yet, 1 no, 2 yes.
static AVX2: AtomicU8 = AtomicU8::new(0);

/// Whether AVX2 may be used: the processor has it, and the OS saves the
/// YMM registers (OSXSAVE, and XCR0 has SSE and AVX state on).
pub fn avx2() -> bool {
    match AVX2.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let yes = detect();
            AVX2.store(if yes { 2 } else { 1 }, Ordering::Relaxed);
            yes
        }
    }
}

fn detect() -> bool {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    if __cpuid(0).eax < 7 {
        return false;
    }
    let leaf1 = __cpuid(1);
    let osxsave = leaf1.ecx & (1 << 27) != 0;
    let avx = leaf1.ecx & (1 << 28) != 0;
    if !osxsave || !avx {
        return false;
    }
    let (lo, _hi): (u32, u32);
    // SAFETY: XGETBV with ECX = 0 is allowed once OSXSAVE is set.
    unsafe { core::arch::asm!("xgetbv", in("ecx") 0u32, out("eax") lo, out("edx") _hi, options(nomem, nostack)) };
    lo & 0b110 == 0b110 && __cpuid_count(7, 0).ebx & (1 << 5) != 0
}

/// `vpshufb` masks picking the byte pairs (s[j + k], s[j + k + 1]), j = 0..8,
/// for tap pairs k = 0, 2, 4, 6, the same in both 128-bit lanes.
#[repr(align(32))]
#[allow(dead_code)] // read by the assembly, by address
struct Masks([u8; 128]);

static PAIRS: Masks = Masks({
    let mut m = [0u8; 128];
    let mut k = 0;
    while k < 4 {
        let mut lane = 0;
        while lane < 2 {
            let mut j = 0;
            while j < 8 {
                m[k * 32 + lane * 16 + 2 * j] = (2 * k + j) as u8;
                m[k * 32 + lane * 16 + 2 * j + 1] = (2 * k + j + 1) as u8;
                j += 1;
            }
            lane += 1;
        }
        k += 1;
    }
    m
});

/// The horizontal 8-tap filter: for each of `h` rows and `w` pixels
/// (rounded up to 16; the extra are scratch), `dst[x] = clip((sum over k of
/// src[x + k] * filter[k] + 64) >> 7)`. `src` points 3 pixels left of the
/// first output's position. Reads up to 23 bytes past each row's last
/// output.
///
/// # Safety
/// AVX2 must be available (`avx2()`), and the memory read and written must
/// be valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn filter_h(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize, filter: *const i16) {
    naked_asm!(
        "mov r10, [rsp + 8]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "lea rax, [rip + {pairs}]",
        "vmovdqa ymm12, [rax]",
        "vmovdqa ymm13, [rax + 32]",
        "vmovdqa ymm14, [rax + 64]",
        "vmovdqa ymm15, [rax + 96]",
        "mov eax, 64",
        "vmovd xmm7, eax",
        "vpbroadcastd ymm7, xmm7",
        "vpxor ymm6, ymm6, ymm6",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        // Lane 0: the 16 bytes from x - 3; lane 1: from x + 5.
        "vmovdqu xmm0, [rdi + r11]",
        "vinserti128 ymm0, ymm0, [rdi + r11 + 8], 1",
        // Taps 0 and 1.
        "vpshufb ymm1, ymm0, ymm12",
        "vpunpcklbw ymm2, ymm1, ymm6",
        "vpunpckhbw ymm3, ymm1, ymm6",
        "vpmaddwd ymm2, ymm2, ymm8",
        "vpmaddwd ymm3, ymm3, ymm8",
        // Taps 2 and 3.
        "vpshufb ymm1, ymm0, ymm13",
        "vpunpcklbw ymm4, ymm1, ymm6",
        "vpunpckhbw ymm5, ymm1, ymm6",
        "vpmaddwd ymm4, ymm4, ymm9",
        "vpmaddwd ymm5, ymm5, ymm9",
        "vpaddd ymm2, ymm2, ymm4",
        "vpaddd ymm3, ymm3, ymm5",
        // Taps 4 and 5.
        "vpshufb ymm1, ymm0, ymm14",
        "vpunpcklbw ymm4, ymm1, ymm6",
        "vpunpckhbw ymm5, ymm1, ymm6",
        "vpmaddwd ymm4, ymm4, ymm10",
        "vpmaddwd ymm5, ymm5, ymm10",
        "vpaddd ymm2, ymm2, ymm4",
        "vpaddd ymm3, ymm3, ymm5",
        // Taps 6 and 7.
        "vpshufb ymm1, ymm0, ymm15",
        "vpunpcklbw ymm4, ymm1, ymm6",
        "vpunpckhbw ymm5, ymm1, ymm6",
        "vpmaddwd ymm4, ymm4, ymm11",
        "vpmaddwd ymm5, ymm5, ymm11",
        "vpaddd ymm2, ymm2, ymm4",
        "vpaddd ymm3, ymm3, ymm5",
        // Round, shift, and clip to bytes: lane 0 has pixels 0-3 (ymm2)
        // and 4-7 (ymm3), lane 1 pixels 8-11 and 12-15.
        "vpaddd ymm2, ymm2, ymm7",
        "vpaddd ymm3, ymm3, ymm7",
        "vpsrad ymm2, ymm2, 7",
        "vpsrad ymm3, ymm3, 7",
        "vpackssdw ymm2, ymm2, ymm3",
        "vpackuswb ymm2, ymm2, ymm2",
        "vpermq ymm2, ymm2, 0x08",
        "vmovdqu [rdx + r11], xmm2",
        "add r11, 16",
        "cmp r11, r8",
        "jb 3b",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
        pairs = sym PAIRS,
    );
}

/// The vertical 8-tap filter: `dst[y][x] = clip((sum over k of
/// src[y + k][x] * filter[k] + 64) >> 7)` for `h` rows and `w` pixels
/// (rounded up to 16). `src` points 3 rows above the first output's row.
///
/// # Safety
/// As `filter_h`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn filter_v(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize, filter: *const i16) {
    naked_asm!(
        "push rbx",
        "push r12",
        "mov r10, [rsp + 24]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "mov eax, 64",
        "vmovd xmm7, eax",
        "vpbroadcastd ymm7, xmm7",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "lea rbx, [rdi + r11]",
        "lea r12, [rsi + rsi * 2]",
        // Rows 0 and 1.
        "vmovdqu xmm0, [rbx]",
        "vmovdqu xmm1, [rbx + rsi]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpunpckhbw xmm3, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmovzxbw ymm3, xmm3",
        "vpmaddwd ymm4, ymm2, ymm8",
        "vpmaddwd ymm5, ymm3, ymm8",
        // Rows 2 and 3.
        "vmovdqu xmm0, [rbx + rsi * 2]",
        "vmovdqu xmm1, [rbx + r12]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpunpckhbw xmm3, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmovzxbw ymm3, xmm3",
        "vpmaddwd ymm2, ymm2, ymm9",
        "vpmaddwd ymm3, ymm3, ymm9",
        "vpaddd ymm4, ymm4, ymm2",
        "vpaddd ymm5, ymm5, ymm3",
        // Rows 4 and 5.
        "lea rbx, [rbx + rsi * 4]",
        "vmovdqu xmm0, [rbx]",
        "vmovdqu xmm1, [rbx + rsi]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpunpckhbw xmm3, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmovzxbw ymm3, xmm3",
        "vpmaddwd ymm2, ymm2, ymm10",
        "vpmaddwd ymm3, ymm3, ymm10",
        "vpaddd ymm4, ymm4, ymm2",
        "vpaddd ymm5, ymm5, ymm3",
        // Rows 6 and 7.
        "vmovdqu xmm0, [rbx + rsi * 2]",
        "vmovdqu xmm1, [rbx + r12]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpunpckhbw xmm3, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmovzxbw ymm3, xmm3",
        "vpmaddwd ymm2, ymm2, ymm11",
        "vpmaddwd ymm3, ymm3, ymm11",
        "vpaddd ymm4, ymm4, ymm2",
        "vpaddd ymm5, ymm5, ymm3",
        // Round, shift, clip: ymm4 has pixels 0-7, ymm5 pixels 8-15.
        "vpaddd ymm4, ymm4, ymm7",
        "vpaddd ymm5, ymm5, ymm7",
        "vpsrad ymm4, ymm4, 7",
        "vpsrad ymm5, ymm5, 7",
        "vpackssdw ymm4, ymm4, ymm5",
        "vpermq ymm4, ymm4, 0xD8",
        "vpackuswb ymm4, ymm4, ymm4",
        "vpermq ymm4, ymm4, 0x08",
        "vmovdqu [rdx + r11], xmm4",
        "add r11, 16",
        "cmp r11, r8",
        "jb 3b",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "pop r12",
        "pop rbx",
        "ret",
    );
}

/// `dst[x] = (dst[x] + src[x] + 1) >> 1` over `h` rows of `w` bytes
/// (rounded up to 16): averaging the second prediction of a compound block.
///
/// # Safety
/// As `filter_h`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn average(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize) {
    naked_asm!(
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "vmovdqu xmm0, [rdi + r11]",
        "vpavgb xmm0, xmm0, [rdx + r11]",
        "vmovdqu [rdx + r11], xmm0",
        "add r11, 16",
        "cmp r11, r8",
        "jb 3b",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// The loop filter on 16 lines at once (one per lane): `buf` holds 16
/// rows of 16 bytes, p7 (row 0) to p0 (row 7) and q0 (row 8) to q7 (row
/// 15), each row one position across the edge and each byte one line along
/// it; `th` holds each lane's mblim, lim and hev thresholds (16 bytes
/// each). `kind` 0 is the 4-tap filter, 1 up to the 8-tap, 2 up to the
/// 16-tap. The arithmetic is libvpx's, done exactly: saturating byte
/// operations where they equal its integer code's clamps, 16-bit sums for
/// the averaging filters.
///
/// # Safety
/// AVX2 must be available; `buf` and `th` must be valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn lf_core(buf: *mut u8, th: *const u8, kind: u64) {
    naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 1056",
        "and rsp, -32",
        // Stack: 0 the 16 lines widened to words (one half at a time);
        // 256 and 352 the 8-tap results (words, each half); 448 and 672
        // the 16-tap results; 896 flat; 912 flat2; 928 the 4-tap results.
        "vpxor xmm15, xmm15, xmm15",
        "vmovdqu xmm0, [rdi + 64]",
        "vmovdqu xmm1, [rdi + 80]",
        "vmovdqu xmm2, [rdi + 96]",
        "vmovdqu xmm3, [rdi + 112]",
        "vmovdqu xmm4, [rdi + 128]",
        "vmovdqu xmm5, [rdi + 144]",
        "vmovdqu xmm6, [rdi + 160]",
        "vmovdqu xmm7, [rdi + 176]",
        // The filter mask: every neighbouring difference within lim...
        "vpsubusb xmm8, xmm0, xmm1",
        "vpsubusb xmm9, xmm1, xmm0",
        "vpor xmm8, xmm8, xmm9",
        "vpsubusb xmm9, xmm1, xmm2",
        "vpsubusb xmm10, xmm2, xmm1",
        "vpor xmm9, xmm9, xmm10",
        "vpmaxub xmm8, xmm8, xmm9",
        "vpsubusb xmm11, xmm2, xmm3",
        "vpsubusb xmm10, xmm3, xmm2",
        "vpor xmm11, xmm11, xmm10",
        "vpsubusb xmm12, xmm5, xmm4",
        "vpsubusb xmm10, xmm4, xmm5",
        "vpor xmm12, xmm12, xmm10",
        "vpmaxub xmm13, xmm11, xmm12",
        "vpmaxub xmm8, xmm8, xmm13",
        "vpsubusb xmm9, xmm6, xmm5",
        "vpsubusb xmm10, xmm5, xmm6",
        "vpor xmm9, xmm9, xmm10",
        "vpmaxub xmm8, xmm8, xmm9",
        "vpsubusb xmm9, xmm7, xmm6",
        "vpsubusb xmm10, xmm6, xmm7",
        "vpor xmm9, xmm9, xmm10",
        "vpmaxub xmm8, xmm8, xmm9",
        // ...and |p0 - q0| * 2 + |p1 - q1| / 2 within mblim.
        "vpsubusb xmm9, xmm3, xmm4",
        "vpsubusb xmm10, xmm4, xmm3",
        "vpor xmm9, xmm9, xmm10",
        "vpaddusb xmm9, xmm9, xmm9",
        "vpsubusb xmm10, xmm2, xmm5",
        "vpsubusb xmm14, xmm5, xmm2",
        "vpor xmm10, xmm10, xmm14",
        "vpsrlw xmm10, xmm10, 1",
        "mov eax, 0x7f7f7f7f",
        "vmovd xmm14, eax",
        "vpbroadcastd xmm14, xmm14",
        "vpand xmm10, xmm10, xmm14",
        "vpaddusb xmm9, xmm9, xmm10",
        "vpsubusb xmm9, xmm9, [rsi]",
        "vpsubusb xmm8, xmm8, [rsi + 16]",
        "vpor xmm8, xmm8, xmm9",
        "vpcmpeqb xmm8, xmm8, xmm15",
        "test rdx, rdx",
        "jz 10f",
        // flat: p1..p3 and q1..q3 within 1 of p0 and q0 (and the mask).
        "vpmaxub xmm9, xmm11, xmm12",
        "vpsubusb xmm10, xmm1, xmm3",
        "vpsubusb xmm14, xmm3, xmm1",
        "vpor xmm10, xmm10, xmm14",
        "vpmaxub xmm9, xmm9, xmm10",
        "vpsubusb xmm10, xmm6, xmm4",
        "vpsubusb xmm14, xmm4, xmm6",
        "vpor xmm10, xmm10, xmm14",
        "vpmaxub xmm9, xmm9, xmm10",
        "vpsubusb xmm10, xmm0, xmm3",
        "vpsubusb xmm14, xmm3, xmm0",
        "vpor xmm10, xmm10, xmm14",
        "vpmaxub xmm9, xmm9, xmm10",
        "vpsubusb xmm10, xmm7, xmm4",
        "vpsubusb xmm14, xmm4, xmm7",
        "vpor xmm10, xmm10, xmm14",
        "vpmaxub xmm9, xmm9, xmm10",
        "mov eax, 0x01010101",
        "vmovd xmm14, eax",
        "vpbroadcastd xmm14, xmm14",
        "vpsubusb xmm9, xmm9, xmm14",
        "vpcmpeqb xmm9, xmm9, xmm15",
        "vpand xmm9, xmm9, xmm8",
        "vmovdqu [rsp + 896], xmm9",
        "cmp rdx, 2",
        "jne 10f",
        // flat2: p4..p7 and q4..q7 within 1 of p0 and q0 (and flat).
        "vpxor xmm10, xmm10, xmm10",
        "vmovdqu xmm11, [rdi]",
        "vpsubusb xmm12, xmm11, xmm3",
        "vpsubusb xmm11, xmm3, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 16]",
        "vpsubusb xmm12, xmm11, xmm3",
        "vpsubusb xmm11, xmm3, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 32]",
        "vpsubusb xmm12, xmm11, xmm3",
        "vpsubusb xmm11, xmm3, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 48]",
        "vpsubusb xmm12, xmm11, xmm3",
        "vpsubusb xmm11, xmm3, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 192]",
        "vpsubusb xmm12, xmm11, xmm4",
        "vpsubusb xmm11, xmm4, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 208]",
        "vpsubusb xmm12, xmm11, xmm4",
        "vpsubusb xmm11, xmm4, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 224]",
        "vpsubusb xmm12, xmm11, xmm4",
        "vpsubusb xmm11, xmm4, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vmovdqu xmm11, [rdi + 240]",
        "vpsubusb xmm12, xmm11, xmm4",
        "vpsubusb xmm11, xmm4, xmm11",
        "vpor xmm11, xmm11, xmm12",
        "vpmaxub xmm10, xmm10, xmm11",
        "vpsubusb xmm10, xmm10, xmm14",
        "vpcmpeqb xmm10, xmm10, xmm15",
        "vpand xmm10, xmm10, xmm9",
        "vmovdqu [rsp + 912], xmm10",
        "10:",
        // hev: |p1 - p0| or |q1 - q0| over the threshold.
        "vpsubusb xmm13, xmm13, [rsi + 32]",
        "vpcmpeqb xmm13, xmm13, xmm15",
        "vpcmpeqb xmm14, xmm14, xmm14",
        "vpxor xmm13, xmm13, xmm14",
        // The 4-tap filter, on signed bytes.
        "mov eax, 0x80808080",
        "vmovd xmm14, eax",
        "vpbroadcastd xmm14, xmm14",
        "vpxor xmm2, xmm2, xmm14",
        "vpxor xmm3, xmm3, xmm14",
        "vpxor xmm4, xmm4, xmm14",
        "vpxor xmm5, xmm5, xmm14",
        "vpsubsb xmm9, xmm2, xmm5",
        "vpand xmm9, xmm9, xmm13",
        "vpsubsb xmm10, xmm4, xmm3",
        "vpaddsb xmm9, xmm9, xmm10",
        "vpaddsb xmm9, xmm9, xmm10",
        "vpaddsb xmm9, xmm9, xmm10",
        "vpand xmm9, xmm9, xmm8",
        "mov eax, 0x04040404",
        "vmovd xmm10, eax",
        "vpbroadcastd xmm10, xmm10",
        "vpaddsb xmm10, xmm9, xmm10",
        "mov eax, 0x03030303",
        "vmovd xmm11, eax",
        "vpbroadcastd xmm11, xmm11",
        "vpaddsb xmm11, xmm9, xmm11",
        // filter1 = (filter + 4) >> 3, filter2 = (filter + 3) >> 3, as
        // signed bytes (shifted as the high byte of words).
        "vpunpcklbw xmm12, xmm15, xmm10",
        "vpunpckhbw xmm10, xmm15, xmm10",
        "vpsraw xmm12, xmm12, 11",
        "vpsraw xmm10, xmm10, 11",
        "vpacksswb xmm10, xmm12, xmm10",
        "vpunpcklbw xmm12, xmm15, xmm11",
        "vpunpckhbw xmm11, xmm15, xmm11",
        "vpsraw xmm12, xmm12, 11",
        "vpsraw xmm11, xmm11, 11",
        "vpacksswb xmm11, xmm12, xmm11",
        "vpsubsb xmm4, xmm4, xmm10",
        "vpaddsb xmm3, xmm3, xmm11",
        // The outer taps: ((filter1 + 1) >> 1) where there's no hev.
        "mov eax, 0x01010101",
        "vmovd xmm12, eax",
        "vpbroadcastd xmm12, xmm12",
        "vpaddsb xmm10, xmm10, xmm12",
        "vpunpcklbw xmm12, xmm15, xmm10",
        "vpunpckhbw xmm10, xmm15, xmm10",
        "vpsraw xmm12, xmm12, 9",
        "vpsraw xmm10, xmm10, 9",
        "vpacksswb xmm10, xmm12, xmm10",
        "vpandn xmm10, xmm13, xmm10",
        "vpsubsb xmm5, xmm5, xmm10",
        "vpaddsb xmm2, xmm2, xmm10",
        "vpxor xmm2, xmm2, xmm14",
        "vpxor xmm3, xmm3, xmm14",
        "vpxor xmm4, xmm4, xmm14",
        "vpxor xmm5, xmm5, xmm14",
        "test rdx, rdx",
        "jnz 11f",
        "vmovdqu [rdi + 96], xmm2",
        "vmovdqu [rdi + 112], xmm3",
        "vmovdqu [rdi + 128], xmm4",
        "vmovdqu [rdi + 144], xmm5",
        "jmp 90f",
        "11:",
        "vmovdqu [rsp + 928], xmm2",
        "vmovdqu [rsp + 944], xmm3",
        "vmovdqu [rsp + 960], xmm4",
        "vmovdqu [rsp + 976], xmm5",
        // The averaging filters, in words, a half (8 lanes) at a time.
        "mov eax, 0x00040004",
        "vmovd xmm14, eax",
        "vpbroadcastd xmm14, xmm14",
        "mov eax, 0x00080008",
        "vmovd xmm13, eax",
        "vpbroadcastd xmm13, xmm13",
        "xor r10d, r10d",
        "20:",
        "lea r11, [rdi + r10]",
        "vpmovzxbw xmm0, [r11]",
        "vmovdqu [rsp], xmm0",
        "vpmovzxbw xmm0, [r11 + 16]",
        "vmovdqu [rsp + 16], xmm0",
        "vpmovzxbw xmm0, [r11 + 32]",
        "vmovdqu [rsp + 32], xmm0",
        "vpmovzxbw xmm0, [r11 + 48]",
        "vmovdqu [rsp + 48], xmm0",
        "vpmovzxbw xmm0, [r11 + 64]",
        "vmovdqu [rsp + 64], xmm0",
        "vpmovzxbw xmm0, [r11 + 80]",
        "vmovdqu [rsp + 80], xmm0",
        "vpmovzxbw xmm0, [r11 + 96]",
        "vmovdqu [rsp + 96], xmm0",
        "vpmovzxbw xmm0, [r11 + 112]",
        "vmovdqu [rsp + 112], xmm0",
        "vpmovzxbw xmm0, [r11 + 128]",
        "vmovdqu [rsp + 128], xmm0",
        "vpmovzxbw xmm0, [r11 + 144]",
        "vmovdqu [rsp + 144], xmm0",
        "vpmovzxbw xmm0, [r11 + 160]",
        "vmovdqu [rsp + 160], xmm0",
        "vpmovzxbw xmm0, [r11 + 176]",
        "vmovdqu [rsp + 176], xmm0",
        "vpmovzxbw xmm0, [r11 + 192]",
        "vmovdqu [rsp + 192], xmm0",
        "vpmovzxbw xmm0, [r11 + 208]",
        "vmovdqu [rsp + 208], xmm0",
        "vpmovzxbw xmm0, [r11 + 224]",
        "vmovdqu [rsp + 224], xmm0",
        "vpmovzxbw xmm0, [r11 + 240]",
        "vmovdqu [rsp + 240], xmm0",
        // The 8-tap filter (lines 5 to 10): T starts as 3*l4 + l5..l8;
        // out(o) = (T + l[o] + 4) >> 3; T moves along the line.
        "lea rax, [r10 + r10 * 2]",
        "lea r9, [rsp + rax * 4 + 256]",
        "vmovdqu xmm1, [rsp + 64]",
        "vpaddw xmm2, xmm1, xmm1",
        "vpaddw xmm2, xmm2, xmm1",
        "vpaddw xmm2, xmm2, [rsp + 80]",
        "vpaddw xmm2, xmm2, [rsp + 96]",
        "vpaddw xmm2, xmm2, [rsp + 112]",
        "vpaddw xmm2, xmm2, [rsp + 128]",
        "vpaddw xmm3, xmm2, [rsp + 80]",
        "vpaddw xmm3, xmm3, xmm14",
        "vpsrlw xmm3, xmm3, 3",
        "vmovdqu [r9], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 144]",
        "vpsubw xmm2, xmm2, [rsp + 64]",
        "vpaddw xmm3, xmm2, [rsp + 96]",
        "vpaddw xmm3, xmm3, xmm14",
        "vpsrlw xmm3, xmm3, 3",
        "vmovdqu [r9 + 16], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 160]",
        "vpsubw xmm2, xmm2, [rsp + 64]",
        "vpaddw xmm3, xmm2, [rsp + 112]",
        "vpaddw xmm3, xmm3, xmm14",
        "vpsrlw xmm3, xmm3, 3",
        "vmovdqu [r9 + 32], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 176]",
        "vpsubw xmm2, xmm2, [rsp + 64]",
        "vpaddw xmm3, xmm2, [rsp + 128]",
        "vpaddw xmm3, xmm3, xmm14",
        "vpsrlw xmm3, xmm3, 3",
        "vmovdqu [r9 + 48], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 176]",
        "vpsubw xmm2, xmm2, [rsp + 80]",
        "vpaddw xmm3, xmm2, [rsp + 144]",
        "vpaddw xmm3, xmm3, xmm14",
        "vpsrlw xmm3, xmm3, 3",
        "vmovdqu [r9 + 64], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 176]",
        "vpsubw xmm2, xmm2, [rsp + 96]",
        "vpaddw xmm3, xmm2, [rsp + 160]",
        "vpaddw xmm3, xmm3, xmm14",
        "vpsrlw xmm3, xmm3, 3",
        "vmovdqu [r9 + 80], xmm3",
        "cmp rdx, 2",
        "jne 30f",
        // The 16-tap filter (lines 1 to 14): S starts as 7*l0 + l1..l8;
        // out(o) = (S + l[o] + 8) >> 4; S moves along the line.
        "imul rax, r10, 28",
        "lea r9, [rsp + rax + 448]",
        "vmovdqu xmm1, [rsp]",
        "vpsllw xmm2, xmm1, 3",
        "vpsubw xmm2, xmm2, xmm1",
        "vpaddw xmm2, xmm2, [rsp + 16]",
        "vpaddw xmm2, xmm2, [rsp + 32]",
        "vpaddw xmm2, xmm2, [rsp + 48]",
        "vpaddw xmm2, xmm2, [rsp + 64]",
        "vpaddw xmm2, xmm2, [rsp + 80]",
        "vpaddw xmm2, xmm2, [rsp + 96]",
        "vpaddw xmm2, xmm2, [rsp + 112]",
        "vpaddw xmm2, xmm2, [rsp + 128]",
        // o = 1..7: add l[o + 8], drop l0.
        "vpaddw xmm3, xmm2, [rsp + 16]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 144]", "vpsubw xmm2, xmm2, [rsp]",
        "vpaddw xmm3, xmm2, [rsp + 32]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 16], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 160]", "vpsubw xmm2, xmm2, [rsp]",
        "vpaddw xmm3, xmm2, [rsp + 48]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 32], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 176]", "vpsubw xmm2, xmm2, [rsp]",
        "vpaddw xmm3, xmm2, [rsp + 64]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 48], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 192]", "vpsubw xmm2, xmm2, [rsp]",
        "vpaddw xmm3, xmm2, [rsp + 80]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 64], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 208]", "vpsubw xmm2, xmm2, [rsp]",
        "vpaddw xmm3, xmm2, [rsp + 96]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 80], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 224]", "vpsubw xmm2, xmm2, [rsp]",
        "vpaddw xmm3, xmm2, [rsp + 112]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 96], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp]",
        // o = 8..14: add l15, drop l[o - 7].
        "vpaddw xmm3, xmm2, [rsp + 128]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 112], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp + 16]",
        "vpaddw xmm3, xmm2, [rsp + 144]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 128], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp + 32]",
        "vpaddw xmm3, xmm2, [rsp + 160]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 144], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp + 48]",
        "vpaddw xmm3, xmm2, [rsp + 176]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 160], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp + 64]",
        "vpaddw xmm3, xmm2, [rsp + 192]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 176], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp + 80]",
        "vpaddw xmm3, xmm2, [rsp + 208]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 192], xmm3",
        "vpaddw xmm2, xmm2, [rsp + 240]", "vpsubw xmm2, xmm2, [rsp + 96]",
        "vpaddw xmm3, xmm2, [rsp + 224]", "vpaddw xmm3, xmm3, xmm13", "vpsrlw xmm3, xmm3, 4", "vmovdqu [r9 + 208], xmm3",
        "30:",
        "add r10, 8",
        "cmp r10, 16",
        "jb 20b",
        // Blend lines 5 to 10: the 8-tap result where flat, else the
        // 4-tap result (lines 6 to 9) or the line as it was (5 and 10).
        "vmovdqu xmm9, [rsp + 896]",
        "vmovdqu xmm0, [rsp + 256]", "vpackuswb xmm0, xmm0, [rsp + 352]",
        "vmovdqu xmm1, [rdi + 80]", "vpblendvb xmm1, xmm1, xmm0, xmm9", "vmovdqu [rdi + 80], xmm1",
        "vmovdqu xmm0, [rsp + 272]", "vpackuswb xmm0, xmm0, [rsp + 368]",
        "vmovdqu xmm1, [rsp + 928]", "vpblendvb xmm1, xmm1, xmm0, xmm9", "vmovdqu [rdi + 96], xmm1",
        "vmovdqu xmm0, [rsp + 288]", "vpackuswb xmm0, xmm0, [rsp + 384]",
        "vmovdqu xmm1, [rsp + 944]", "vpblendvb xmm1, xmm1, xmm0, xmm9", "vmovdqu [rdi + 112], xmm1",
        "vmovdqu xmm0, [rsp + 304]", "vpackuswb xmm0, xmm0, [rsp + 400]",
        "vmovdqu xmm1, [rsp + 960]", "vpblendvb xmm1, xmm1, xmm0, xmm9", "vmovdqu [rdi + 128], xmm1",
        "vmovdqu xmm0, [rsp + 320]", "vpackuswb xmm0, xmm0, [rsp + 416]",
        "vmovdqu xmm1, [rsp + 976]", "vpblendvb xmm1, xmm1, xmm0, xmm9", "vmovdqu [rdi + 144], xmm1",
        "vmovdqu xmm0, [rsp + 336]", "vpackuswb xmm0, xmm0, [rsp + 432]",
        "vmovdqu xmm1, [rdi + 160]", "vpblendvb xmm1, xmm1, xmm0, xmm9", "vmovdqu [rdi + 160], xmm1",
        "cmp rdx, 2",
        "jne 90f",
        // Blend lines 1 to 14: the 16-tap result where flat2.
        "vmovdqu xmm9, [rsp + 912]",
        "xor ecx, ecx",
        "40:",
        "vmovdqu xmm0, [rsp + rcx + 448]",
        "vpackuswb xmm0, xmm0, [rsp + rcx + 672]",
        "vmovdqu xmm1, [rdi + rcx + 16]",
        "vpblendvb xmm1, xmm1, xmm0, xmm9",
        "vmovdqu [rdi + rcx + 16], xmm1",
        "add ecx, 16",
        "cmp ecx, 224",
        "jb 40b",
        "90:",
        "vzeroupper",
        "mov rsp, rbp",
        "pop rbp",
        "ret",
    );
}

/// Transposes bytes: reads `src_rows` rows (8 or 16) of 16 bytes from
/// `src`, and writes `dst_rows` rows (8 or 16) of `dst`, row j of which is
/// column j of the source (16 bytes, the first `src_rows` of them set).
/// In 8x8 blocks, each with three rounds of unpacking.
///
/// # Safety
/// AVX2 must be available, and the memory read and written valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn transpose(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, src_rows: usize, dst_rows: usize) {
    naked_asm!(
        "push rbx",
        "push r12",
        "push r13",
        // rbx: source row block (0 or 8); r12: column block.
        "xor ebx, ebx",
        "2:",
        "xor r12d, r12d",
        "3:",
        // r10 = src + rbx * stride + r12; r11 = dst + r12 * dstride + rbx.
        "mov r10, rbx",
        "imul r10, rsi",
        "add r10, rdi",
        "add r10, r12",
        "mov r11, r12",
        "imul r11, rcx",
        "add r11, rdx",
        "add r11, rbx",
        "vmovq xmm0, [r10]",
        "vmovq xmm1, [r10 + rsi]",
        "lea rax, [r10 + rsi * 2]",
        "vmovq xmm2, [rax]",
        "vmovq xmm3, [rax + rsi]",
        "lea rax, [rax + rsi * 2]",
        "vmovq xmm4, [rax]",
        "vmovq xmm5, [rax + rsi]",
        "lea rax, [rax + rsi * 2]",
        "vmovq xmm6, [rax]",
        "vmovq xmm7, [rax + rsi]",
        "vpunpcklbw xmm0, xmm0, xmm1",
        "vpunpcklbw xmm2, xmm2, xmm3",
        "vpunpcklbw xmm4, xmm4, xmm5",
        "vpunpcklbw xmm6, xmm6, xmm7",
        "vpunpckhwd xmm1, xmm0, xmm2",
        "vpunpcklwd xmm0, xmm0, xmm2",
        "vpunpckhwd xmm3, xmm4, xmm6",
        "vpunpcklwd xmm2, xmm4, xmm6",
        "vpunpckhdq xmm5, xmm0, xmm2",
        "vpunpckldq xmm4, xmm0, xmm2",
        "vpunpckhdq xmm7, xmm1, xmm3",
        "vpunpckldq xmm6, xmm1, xmm3",
        "vmovq [r11], xmm4",
        "vmovhps [r11 + rcx], xmm4",
        "lea rax, [r11 + rcx * 2]",
        "vmovq [rax], xmm5",
        "vmovhps [rax + rcx], xmm5",
        "lea rax, [rax + rcx * 2]",
        "vmovq [rax], xmm6",
        "vmovhps [rax + rcx], xmm6",
        "lea rax, [rax + rcx * 2]",
        "vmovq [rax], xmm7",
        "vmovhps [rax + rcx], xmm7",
        "add r12, 8",
        "cmp r12, r9",
        "jb 3b",
        "add rbx, 8",
        "cmp rbx, r8",
        "jb 2b",
        "vzeroupper",
        "pop r13",
        "pop r12",
        "pop rbx",
        "ret",
    );
}

/// YUV to 0x00RRGGBB for `n` pixels (a multiple of 8), from one byte each
/// of Y, U and V per pixel, with `k` = [y_offset, y_scale, 32768, 128, r_v,
/// g_u, g_v, b_u] (see `yuv::Matrix`; the same arithmetic, 8 at a time).
///
/// # Safety
/// AVX2 must be available, and `n` pixels readable and writable.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn yuv_to_rgb(y: *const u8, u: *const u8, v: *const u8, out: *mut u32, n: usize, k: *const i32) {
    naked_asm!(
        "vpbroadcastd ymm8, [r9]",
        "vpbroadcastd ymm9, [r9 + 4]",
        "vpbroadcastd ymm10, [r9 + 8]",
        "vpbroadcastd ymm11, [r9 + 12]",
        "vpbroadcastd ymm12, [r9 + 16]",
        "vpbroadcastd ymm13, [r9 + 20]",
        "vpbroadcastd ymm14, [r9 + 24]",
        "vpbroadcastd ymm15, [r9 + 28]",
        "mov eax, 255",
        "vmovd xmm7, eax",
        "vpbroadcastd ymm7, xmm7",
        "vpxor ymm6, ymm6, ymm6",
        "xor eax, eax",
        "test r8, r8",
        "jz 3f",
        "2:",
        "vpmovzxbd ymm0, [rdi + rax]",
        "vpmovzxbd ymm1, [rsi + rax]",
        "vpmovzxbd ymm2, [rdx + rax]",
        "vpsubd ymm0, ymm0, ymm8",
        "vpmulld ymm0, ymm0, ymm9",
        "vpaddd ymm0, ymm0, ymm10",
        "vpsubd ymm1, ymm1, ymm11",
        "vpsubd ymm2, ymm2, ymm11",
        "vpmulld ymm3, ymm2, ymm12",
        "vpaddd ymm3, ymm3, ymm0",
        "vpsrad ymm3, ymm3, 16",
        "vpmulld ymm4, ymm1, ymm13",
        "vpmulld ymm5, ymm2, ymm14",
        "vpsubd ymm4, ymm0, ymm4",
        "vpsubd ymm4, ymm4, ymm5",
        "vpsrad ymm4, ymm4, 16",
        "vpmulld ymm5, ymm1, ymm15",
        "vpaddd ymm5, ymm5, ymm0",
        "vpsrad ymm5, ymm5, 16",
        "vpmaxsd ymm3, ymm3, ymm6",
        "vpminsd ymm3, ymm3, ymm7",
        "vpmaxsd ymm4, ymm4, ymm6",
        "vpminsd ymm4, ymm4, ymm7",
        "vpmaxsd ymm5, ymm5, ymm6",
        "vpminsd ymm5, ymm5, ymm7",
        "vpslld ymm3, ymm3, 16",
        "vpslld ymm4, ymm4, 8",
        "vpor ymm3, ymm3, ymm4",
        "vpor ymm3, ymm3, ymm5",
        "vmovdqu [rcx + rax * 4], ymm3",
        "add rax, 8",
        "cmp rax, r8",
        "jb 2b",
        "3:",
        "vzeroupper",
        "ret",
    );
}

/// Copies `h` rows of `w` bytes (a multiple of 16).
///
/// # Safety
/// AVX2 must be available, and the rows valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn copy(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize) {
    naked_asm!(
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor eax, eax",
        "3:",
        "vmovdqu xmm0, [rdi + rax]",
        "vmovdqu [rdx + rax], xmm0",
        "add rax, 16",
        "cmp rax, r8",
        "jb 3b",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// Transposes an 8 by 8 block of 32-bit values: row i of `dst` becomes
/// column i of `src`. Strides are in bytes; the two may be the same block.
///
/// # Safety
/// AVX2 must be available, and both blocks valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn transpose_i32(src: *const i32, src_stride: isize, dst: *mut i32, dst_stride: isize) {
    naked_asm!(
        "lea r8, [rsi + rsi*2]",
        "vmovdqu ymm0, [rdi]",
        "vmovdqu ymm1, [rdi + rsi]",
        "vmovdqu ymm2, [rdi + rsi*2]",
        "vmovdqu ymm3, [rdi + r8]",
        "lea rdi, [rdi + rsi*4]",
        "vmovdqu ymm4, [rdi]",
        "vmovdqu ymm5, [rdi + rsi]",
        "vmovdqu ymm6, [rdi + rsi*2]",
        "vmovdqu ymm7, [rdi + r8]",
        // Pairs of rows, then fours, within each 128-bit half...
        "vpunpckldq ymm8, ymm0, ymm1",
        "vpunpckhdq ymm9, ymm0, ymm1",
        "vpunpckldq ymm10, ymm2, ymm3",
        "vpunpckhdq ymm11, ymm2, ymm3",
        "vpunpckldq ymm12, ymm4, ymm5",
        "vpunpckhdq ymm13, ymm4, ymm5",
        "vpunpckldq ymm14, ymm6, ymm7",
        "vpunpckhdq ymm15, ymm6, ymm7",
        "vpunpcklqdq ymm0, ymm8, ymm10",
        "vpunpckhqdq ymm1, ymm8, ymm10",
        "vpunpcklqdq ymm2, ymm9, ymm11",
        "vpunpckhqdq ymm3, ymm9, ymm11",
        "vpunpcklqdq ymm4, ymm12, ymm14",
        "vpunpckhqdq ymm5, ymm12, ymm14",
        "vpunpcklqdq ymm6, ymm13, ymm15",
        "vpunpckhqdq ymm7, ymm13, ymm15",
        // ...then the halves: rows 0-3 of a column with rows 4-7.
        "vperm2i128 ymm8, ymm0, ymm4, 0x20",
        "vperm2i128 ymm12, ymm0, ymm4, 0x31",
        "vperm2i128 ymm9, ymm1, ymm5, 0x20",
        "vperm2i128 ymm13, ymm1, ymm5, 0x31",
        "vperm2i128 ymm10, ymm2, ymm6, 0x20",
        "vperm2i128 ymm14, ymm2, ymm6, 0x31",
        "vperm2i128 ymm11, ymm3, ymm7, 0x20",
        "vperm2i128 ymm15, ymm3, ymm7, 0x31",
        "lea r8, [rcx + rcx*2]",
        "vmovdqu [rdx], ymm8",
        "vmovdqu [rdx + rcx], ymm9",
        "vmovdqu [rdx + rcx*2], ymm10",
        "vmovdqu [rdx + r8], ymm11",
        "lea rdx, [rdx + rcx*4]",
        "vmovdqu [rdx], ymm12",
        "vmovdqu [rdx + rcx], ymm13",
        "vmovdqu [rdx + rcx*2], ymm14",
        "vmovdqu [rdx + r8], ymm15",
        "vzeroupper",
        "ret",
    );
}

/// Whether any of `vectors` (at least 1) 32-byte vectors from `src` has a
/// bit set: 1 if so, 0 if all are zero.
///
/// # Safety
/// AVX2 must be available, and the vectors valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn nonzero(src: *const i32, vectors: usize) -> u64 {
    naked_asm!(
        "vpxor ymm0, ymm0, ymm0",
        "2:",
        "vpor ymm0, ymm0, [rdi]",
        "add rdi, 32",
        "dec rsi",
        "jnz 2b",
        "xor eax, eax",
        "vptest ymm0, ymm0",
        "setnz al",
        "vzeroupper",
        "ret",
    );
}

/// Adds an n by n block of 32-bit residuals (rows of n, n a multiple of 8)
/// to the picture: each is rounded and shifted right by `shift`, added to
/// its pixel, and clipped to 0..=255.
///
/// # Safety
/// AVX2 must be available, `shift` 1..=31, and both blocks valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn add_block(src: *const i32, dst: *mut u8, dst_stride: isize, n: usize, shift: u64) {
    naked_asm!(
        "vmovd xmm15, r8d",
        // The rounding, 1 << (shift - 1), in every lane.
        "mov r10, rcx",
        "lea ecx, [r8d - 1]",
        "mov r9d, 1",
        "shl r9d, cl",
        "mov rcx, r10",
        "vmovd xmm14, r9d",
        "vpbroadcastd ymm14, xmm14",
        "mov r11, rcx",
        "2:",
        "xor eax, eax",
        "3:",
        "vmovdqu ymm0, [rdi + rax*4]",
        "vpaddd ymm0, ymm0, ymm14",
        "vpsrad ymm0, ymm0, xmm15",
        "vpmovzxbd ymm1, qword ptr [rsi + rax]",
        "vpaddd ymm0, ymm0, ymm1",
        // Clip: to 16 bits with signed saturation, then to bytes unsigned.
        "vextracti128 xmm1, ymm0, 1",
        "vpackssdw xmm0, xmm0, xmm1",
        "vpackuswb xmm0, xmm0, xmm0",
        "vmovq qword ptr [rsi + rax], xmm0",
        "add rax, 8",
        "cmp rax, rcx",
        "jb 3b",
        "lea rdi, [rdi + rcx*4]",
        "add rsi, rdx",
        "dec r11",
        "jnz 2b",
        "vzeroupper",
        "ret",
    );
}

/// Adds `add` (0..=255) to, then subtracts `sub` (0..=255) from, each pixel
/// of an n by n block (n 4, 8, 16 or 32) with saturation: with one of the
/// two zero, that is adding a value and clipping to 0..=255.
///
/// # Safety
/// AVX2 must be available, and the block valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn add_dc(dst: *mut u8, stride: isize, n: usize, add: u64, sub: u64) {
    naked_asm!(
        "vmovd xmm1, ecx",
        "vpbroadcastb xmm1, xmm1",
        "vmovd xmm2, r8d",
        "vpbroadcastb xmm2, xmm2",
        "mov r9, rdx",
        "cmp rdx, 8",
        "jb 4f",
        "je 5f",
        "2:",
        "xor eax, eax",
        "3:",
        "vmovdqu xmm0, [rdi + rax]",
        "vpaddusb xmm0, xmm0, xmm1",
        "vpsubusb xmm0, xmm0, xmm2",
        "vmovdqu [rdi + rax], xmm0",
        "add rax, 16",
        "cmp rax, rdx",
        "jb 3b",
        "add rdi, rsi",
        "dec r9",
        "jnz 2b",
        "jmp 6f",
        "4:",
        "vmovd xmm0, dword ptr [rdi]",
        "vpaddusb xmm0, xmm0, xmm1",
        "vpsubusb xmm0, xmm0, xmm2",
        "vmovd dword ptr [rdi], xmm0",
        "add rdi, rsi",
        "dec r9",
        "jnz 4b",
        "jmp 6f",
        "5:",
        "vmovq xmm0, qword ptr [rdi]",
        "vpaddusb xmm0, xmm0, xmm1",
        "vpsubusb xmm0, xmm0, xmm2",
        "vmovq qword ptr [rdi], xmm0",
        "add rdi, rsi",
        "dec r9",
        "jnz 5b",
        "6:",
        "vzeroupper",
        "ret",
    );
}

// Intra prediction. Each stores rows of n bytes (n 4, 8, 16 or 32), `n`
// rows `stride` apart from `dst`. Labels: 4 for n = 4, 5 for 8, 6 for 16,
// 7 for 32.

/// Fills the block with `value` (DC prediction).
///
/// # Safety
/// AVX2 must be available, and the block valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn fill_dc(dst: *mut u8, stride: isize, n: usize, value: u64) {
    naked_asm!(
        "vmovd xmm0, ecx",
        "vpbroadcastb ymm0, xmm0",
        "mov r8, rdx",
        "cmp rdx, 8",
        "jb 4f",
        "je 5f",
        "cmp rdx, 16",
        "je 6f",
        "7:",
        "vmovdqu [rdi], ymm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 7b",
        "jmp 9f",
        "6:",
        "vmovdqu [rdi], xmm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 6b",
        "jmp 9f",
        "5:",
        "vmovq [rdi], xmm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 5b",
        "jmp 9f",
        "4:",
        "vmovd [rdi], xmm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 4b",
        "9:",
        "vzeroupper",
        "ret",
    );
}

/// Copies the n bytes at `row` into every row (vertical prediction).
///
/// # Safety
/// AVX2 must be available, `row` valid for 32 bytes, and the block valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn fill_v(dst: *mut u8, stride: isize, n: usize, row: *const u8) {
    naked_asm!(
        "vmovdqu ymm0, [rcx]",
        "mov r8, rdx",
        "cmp rdx, 8",
        "jb 4f",
        "je 5f",
        "cmp rdx, 16",
        "je 6f",
        "7:",
        "vmovdqu [rdi], ymm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 7b",
        "jmp 9f",
        "6:",
        "vmovdqu [rdi], xmm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 6b",
        "jmp 9f",
        "5:",
        "vmovq [rdi], xmm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 5b",
        "jmp 9f",
        "4:",
        "vmovd [rdi], xmm0",
        "add rdi, rsi",
        "dec r8",
        "jnz 4b",
        "9:",
        "vzeroupper",
        "ret",
    );
}

/// Fills row r with `left[r]` (horizontal prediction).
///
/// # Safety
/// AVX2 must be available, `left` valid for n bytes, and the block valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn fill_h(dst: *mut u8, stride: isize, n: usize, left: *const u8) {
    naked_asm!(
        "xor r8, r8",
        "2:",
        "movzx eax, byte ptr [rcx + r8]",
        "vmovd xmm0, eax",
        "vpbroadcastb ymm0, xmm0",
        "cmp rdx, 8",
        "jb 4f",
        "je 5f",
        "cmp rdx, 16",
        "je 6f",
        "vmovdqu [rdi], ymm0",
        "jmp 8f",
        "6:",
        "vmovdqu [rdi], xmm0",
        "jmp 8f",
        "5:",
        "vmovq [rdi], xmm0",
        "jmp 8f",
        "4:",
        "vmovd [rdi], xmm0",
        "8:",
        "add rdi, rsi",
        "inc r8",
        "cmp r8, rdx",
        "jb 2b",
        "vzeroupper",
        "ret",
    );
}

/// TrueMotion prediction: pixel (r, c) is left[r] + above[c] - `top_left`,
/// clipped to 0..=255 (worked in 16 bits, where it can't overflow).
///
/// # Safety
/// AVX2 must be available, `above` valid for 32 bytes and `left` for n,
/// and the block valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn tm(dst: *mut u8, stride: isize, n: usize, above: *const u8, left: *const u8, top_left: u64) {
    naked_asm!(
        "vpmovzxbw ymm1, xmmword ptr [rcx]",
        "vpmovzxbw ymm2, xmmword ptr [rcx + 16]",
        "vmovd xmm3, r9d",
        "vpbroadcastw ymm3, xmm3",
        "vpsubw ymm1, ymm1, ymm3",
        "vpsubw ymm2, ymm2, ymm3",
        "xor r9, r9",
        "2:",
        "movzx eax, byte ptr [r8 + r9]",
        "vmovd xmm0, eax",
        "vpbroadcastw ymm0, xmm0",
        "vpaddw ymm4, ymm0, ymm1",
        "vpaddw ymm5, ymm0, ymm2",
        // Bytes with unsigned saturation; the pack works within 128-bit
        // halves, so put the quarters back in order.
        "vpackuswb ymm4, ymm4, ymm5",
        "vpermq ymm4, ymm4, 0xD8",
        "cmp rdx, 8",
        "jb 4f",
        "je 5f",
        "cmp rdx, 16",
        "je 6f",
        "vmovdqu [rdi], ymm4",
        "jmp 8f",
        "6:",
        "vmovdqu [rdi], xmm4",
        "jmp 8f",
        "5:",
        "vmovq [rdi], xmm4",
        "jmp 8f",
        "4:",
        "vmovd [rdi], xmm4",
        "8:",
        "add rdi, rsi",
        "inc r9",
        "cmp r9, rdx",
        "jb 2b",
        "vzeroupper",
        "ret",
    );
}

/// `filter_h` for blocks 4 or 8 pixels wide (`w`): two rows at a time, one
/// in each 128-bit half, and exactly `w` pixels stored per row.
///
/// # Safety
/// As `filter_h`, with 16 bytes readable from each row's start.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn filter_h8(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize, filter: *const i16) {
    naked_asm!(
        "mov r10, [rsp + 8]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "lea rax, [rip + {pairs}]",
        "vmovdqa ymm12, [rax]",
        "vmovdqa ymm13, [rax + 32]",
        "vmovdqa ymm14, [rax + 64]",
        "vmovdqa ymm15, [rax + 96]",
        "mov eax, 64",
        "vmovd xmm7, eax",
        "vpbroadcastd ymm7, xmm7",
        "vpxor ymm6, ymm6, ymm6",
        "test r9, r9",
        "jz 9f",
        "2:",
        // This row in the low half, the next (or this again, for the last
        // of an odd number) in the high.
        "vmovdqu xmm0, [rdi]",
        "cmp r9, 1",
        "je 3f",
        "vinserti128 ymm0, ymm0, [rdi + rsi], 1",
        "jmp 4f",
        "3:",
        "vinserti128 ymm0, ymm0, xmm0, 1",
        "4:",
        // Taps 0 and 1.
        "vpshufb ymm1, ymm0, ymm12",
        "vpunpcklbw ymm2, ymm1, ymm6",
        "vpunpckhbw ymm3, ymm1, ymm6",
        "vpmaddwd ymm2, ymm2, ymm8",
        "vpmaddwd ymm3, ymm3, ymm8",
        // Taps 2 and 3.
        "vpshufb ymm1, ymm0, ymm13",
        "vpunpcklbw ymm4, ymm1, ymm6",
        "vpunpckhbw ymm5, ymm1, ymm6",
        "vpmaddwd ymm4, ymm4, ymm9",
        "vpmaddwd ymm5, ymm5, ymm9",
        "vpaddd ymm2, ymm2, ymm4",
        "vpaddd ymm3, ymm3, ymm5",
        // Taps 4 and 5.
        "vpshufb ymm1, ymm0, ymm14",
        "vpunpcklbw ymm4, ymm1, ymm6",
        "vpunpckhbw ymm5, ymm1, ymm6",
        "vpmaddwd ymm4, ymm4, ymm10",
        "vpmaddwd ymm5, ymm5, ymm10",
        "vpaddd ymm2, ymm2, ymm4",
        "vpaddd ymm3, ymm3, ymm5",
        // Taps 6 and 7.
        "vpshufb ymm1, ymm0, ymm15",
        "vpunpcklbw ymm4, ymm1, ymm6",
        "vpunpckhbw ymm5, ymm1, ymm6",
        "vpmaddwd ymm4, ymm4, ymm11",
        "vpmaddwd ymm5, ymm5, ymm11",
        "vpaddd ymm2, ymm2, ymm4",
        "vpaddd ymm3, ymm3, ymm5",
        "vpaddd ymm2, ymm2, ymm7",
        "vpaddd ymm3, ymm3, ymm7",
        "vpsrad ymm2, ymm2, 7",
        "vpsrad ymm3, ymm3, 7",
        // Each half's 8 pixels to bytes; then the first row's 8 in the low
        // quarter, the second's next to them.
        "vpackssdw ymm2, ymm2, ymm3",
        "vpackuswb ymm2, ymm2, ymm2",
        "vpermq ymm2, ymm2, 0x08",
        "cmp r8, 8",
        "jb 5f",
        "vmovq [rdx], xmm2",
        "cmp r9, 1",
        "je 9f",
        "vpextrq [rdx + rcx], xmm2, 1",
        "jmp 6f",
        "5:",
        "vmovd [rdx], xmm2",
        "cmp r9, 1",
        "je 9f",
        "vpextrd [rdx + rcx], xmm2, 2",
        "6:",
        "lea rdi, [rdi + rsi * 2]",
        "lea rdx, [rdx + rcx * 2]",
        "sub r9, 2",
        "jnz 2b",
        "9:",
        "vzeroupper",
        "ret",
        pairs = sym PAIRS,
    );
}

/// `filter_v` for blocks 4 or 8 pixels wide (`w`): a row at a time, 8
/// pixels, of which `w` are stored.
///
/// # Safety
/// As `filter_v`, with 8 bytes readable from each source row's start.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn filter_v8(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize, filter: *const i16) {
    naked_asm!(
        "push rbx",
        "mov r10, [rsp + 16]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "mov eax, 64",
        "vmovd xmm7, eax",
        "vpbroadcastd ymm7, xmm7",
        "lea r11, [rsi + rsi * 2]",
        "test r9, r9",
        "jz 9f",
        "2:",
        "mov rbx, rdi",
        "lea rax, [rdi + rsi * 4]",
        "vmovdqa ymm4, ymm7",
        // Rows 0 and 1.
        "vmovq xmm0, [rbx]",
        "vmovq xmm1, [rbx + rsi]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmaddwd ymm2, ymm2, ymm8",
        "vpaddd ymm4, ymm4, ymm2",
        // Rows 2 and 3.
        "vmovq xmm0, [rbx + rsi * 2]",
        "vmovq xmm1, [rbx + r11]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmaddwd ymm2, ymm2, ymm9",
        "vpaddd ymm4, ymm4, ymm2",
        // Rows 4 and 5.
        "vmovq xmm0, [rax]",
        "vmovq xmm1, [rax + rsi]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmaddwd ymm2, ymm2, ymm10",
        "vpaddd ymm4, ymm4, ymm2",
        // Rows 6 and 7.
        "vmovq xmm0, [rax + rsi * 2]",
        "vmovq xmm1, [rax + r11]",
        "vpunpcklbw xmm2, xmm0, xmm1",
        "vpmovzxbw ymm2, xmm2",
        "vpmaddwd ymm2, ymm2, ymm11",
        "vpaddd ymm4, ymm4, ymm2",
        "vpsrad ymm4, ymm4, 7",
        "vextracti128 xmm5, ymm4, 1",
        "vpackssdw xmm4, xmm4, xmm5",
        "vpackuswb xmm4, xmm4, xmm4",
        "cmp r8, 8",
        "jb 3f",
        "vmovq [rdx], xmm4",
        "jmp 4f",
        "3:",
        "vmovd [rdx], xmm4",
        "4:",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "9:",
        "vzeroupper",
        "pop rbx",
        "ret",
    );
}

/// Averages `h` rows of `w` (4 or 8) bytes of `src` into `dst`, rounding
/// up: `dst = (dst + src + 1) >> 1`.
///
/// # Safety
/// AVX2 must be available, and the rows valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn average8(src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize, w: usize, h: usize) {
    naked_asm!(
        "test r9, r9",
        "jz 9f",
        "cmp r8, 8",
        "jb 3f",
        "2:",
        "vmovq xmm0, [rdi]",
        "vmovq xmm1, [rdx]",
        "vpavgb xmm0, xmm0, xmm1",
        "vmovq [rdx], xmm0",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "jmp 9f",
        "3:",
        "vmovd xmm0, [rdi]",
        "vmovd xmm1, [rdx]",
        "vpavgb xmm0, xmm0, xmm1",
        "vmovd [rdx], xmm0",
        "add rdi, rsi",
        "add rdx, rcx",
        "dec r9",
        "jnz 3b",
        "9:",
        "ret",
    );
}
