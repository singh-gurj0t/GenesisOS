//! AVX2 versions of the decoder's hottest loops, in assembly.
//!
//! Genesis programs are built for `x86_64-unknown-none`, a soft-float
//! target where the compiler has no vector registers: `core::arch`
//! intrinsics there become plain scalar code. So these are naked functions
//! in assembly (as `genesis-video`'s VP9 ones are), using the System V
//! calling convention, under which every vector register may be changed.
//! Each is chosen at run time, when the processor and the OS allow AVX2
//! (and the decoder's `set_simd` has not turned it off), and gives exactly
//! what the plain Rust version gives (the test vectors are decoded both
//! ways).
//!
//! Samples are 16-bit for every bit depth, so one kernel serves 8-, 10- and
//! 12-bit video. Strides are in elements, not bytes. Every motion
//! compensation intermediate fits in 16 bits: the filters' positive taps
//! add up to at most 184, so 12-bit samples after the first rounding (by
//! 5) stay under 23,600.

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

/// The horizontal 8-tap sub-pixel filter: for `h` rows and `w` outputs
/// (`w` a multiple of 8), `dst[x] = (sum over k of src[x + k] * filter[k] +
/// (1 << (shift - 1))) >> shift`, to 16 bits. `src` points 3 samples left
/// of the first output's position; each row reads w + 7 samples.
///
/// # Safety
/// AVX2 must be available (`avx2()`), the memory read and written must be
/// valid, and 1 <= shift <= 31.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_h8(
    src: *const u16,
    src_stride: isize,
    dst: *mut i16,
    dst_stride: isize,
    w: usize,
    h: usize,
    filter: *const i16,
    shift: u64,
) {
    naked_asm!(
        // Tap pairs (0,1) (2,3) (4,5) (6,7), broadcast.
        "mov r10, [rsp + 8]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        // Rounding: ymm12 = 1 << (shift - 1); xmm13 = shift.
        "mov r11, [rsp + 16]",
        "vmovq xmm13, r11",
        "mov rax, rcx",
        "lea rcx, [r11 - 1]",
        "mov r11d, 1",
        "shl r11d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r11d",
        "vpbroadcastd ymm12, xmm12",
        // Strides and width in bytes.
        "add rsi, rsi",
        "add rcx, rcx",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        // Lane 0 makes outputs 0-3 from s[x..], lane 1 outputs 4-7 from
        // s[x + 4..]; offsets 0, 1, 2, 3 interleaved give the tap pairs.
        "vmovdqu xmm0, [rdi + r11]",
        "vinserti128 ymm0, ymm0, [rdi + r11 + 8], 1",
        "vmovdqu xmm1, [rdi + r11 + 2]",
        "vinserti128 ymm1, ymm1, [rdi + r11 + 10], 1",
        "vmovdqu xmm2, [rdi + r11 + 4]",
        "vinserti128 ymm2, ymm2, [rdi + r11 + 12], 1",
        "vmovdqu xmm3, [rdi + r11 + 6]",
        "vinserti128 ymm3, ymm3, [rdi + r11 + 14], 1",
        "vpunpcklwd ymm4, ymm0, ymm1",
        "vpunpckhwd ymm5, ymm0, ymm1",
        "vpunpcklwd ymm6, ymm2, ymm3",
        "vpunpckhwd ymm7, ymm2, ymm3",
        "vpmaddwd ymm4, ymm4, ymm8",
        "vpmaddwd ymm6, ymm6, ymm9",
        "vpmaddwd ymm5, ymm5, ymm10",
        "vpmaddwd ymm7, ymm7, ymm11",
        "vpaddd ymm4, ymm4, ymm6",
        "vpaddd ymm5, ymm5, ymm7",
        "vpaddd ymm4, ymm4, ymm5",
        "vpaddd ymm4, ymm4, ymm12",
        "vpsrad ymm4, ymm4, xmm13",
        "vextracti128 xmm5, ymm4, 1",
        "vpackssdw xmm4, xmm4, xmm5",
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
        "ret",
    );
}

/// The vertical 8-tap filter on 16-bit intermediates: for `h` rows and `w`
/// columns (`w` a multiple of 8), `dst[y][x] = (sum over k of src[y + k][x]
/// * filter[k] + (1 << (shift - 1))) >> shift`, into 32-bit `dst`. `src`
/// points 3 rows above the first output's row; reads h + 7 rows.
///
/// # Safety
/// As for `mc_h8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_v8(
    src: *const i16,
    src_stride: isize,
    dst: *mut i32,
    dst_stride: isize,
    w: usize,
    h: usize,
    filter: *const i16,
    shift: u64,
) {
    naked_asm!(
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        // Stack arguments are now 32 bytes further away.
        "mov r10, [rsp + 40]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "mov r11, [rsp + 48]",
        "vmovq xmm13, r11",
        "mov rax, rcx",
        "lea rcx, [r11 - 1]",
        "mov r11d, 1",
        "shl r11d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r11d",
        "vpbroadcastd ymm12, xmm12",
        "add rsi, rsi",
        "shl rcx, 2",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "xor rbx, rbx",
        "lea r12, [rsi + rsi * 2]",
        // Columns of 8, then rows: rax, r10 and r11 point at rows 0, 3 and
        // 6 of the 8 the output reads.
        "2:",
        "lea rax, [rdi + rbx]",
        "lea r10, [rax + r12]",
        "lea r11, [r10 + r12]",
        "lea r13, [rdx + rbx * 2]",
        "mov r14, r9",
        "3:",
        "vmovdqu xmm0, [rax]",
        "vmovdqu xmm1, [rax + rsi]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm4, ymm2, ymm8",
        "vmovdqu xmm0, [rax + rsi * 2]",
        "vmovdqu xmm1, [r10]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm5, ymm2, ymm9",
        "vmovdqu xmm0, [r10 + rsi]",
        "vmovdqu xmm1, [r10 + rsi * 2]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm6, ymm2, ymm10",
        "vmovdqu xmm0, [r11]",
        "vmovdqu xmm1, [r11 + rsi]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm7, ymm2, ymm11",
        "vpaddd ymm4, ymm4, ymm5",
        "vpaddd ymm6, ymm6, ymm7",
        "vpaddd ymm4, ymm4, ymm6",
        "vpaddd ymm4, ymm4, ymm12",
        "vpsrad ymm4, ymm4, xmm13",
        "vmovdqu [r13], ymm4",
        "add rax, rsi",
        "add r10, rsi",
        "add r11, rsi",
        "add r13, rcx",
        "dec r14",
        "jnz 3b",
        "add rbx, 16",
        "cmp rbx, r8",
        "jb 2b",
        "4:",
        "vzeroupper",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "ret",
    );
}

/// The horizontal filter at a whole-sample position (the filter is 128 at
/// its centre tap): `dst[x] = (src[x] * 128 + (1 << (shift - 1))) >> shift`
/// to 16 bits, for `h` rows of `w` (a multiple of 8). `src` points at the
/// first output's own sample.
///
/// # Safety
/// As for `mc_h8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_h1(src: *const u16, src_stride: isize, dst: *mut i16, dst_stride: isize, w: usize, h: usize, shift: u64) {
    naked_asm!(
        "mov r10, [rsp + 8]",
        "vmovq xmm13, r10",
        "mov rax, rcx",
        "lea rcx, [r10 - 1]",
        "mov r10d, 1",
        "shl r10d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r10d",
        "vpbroadcastd ymm12, xmm12",
        "add rsi, rsi",
        "add rcx, rcx",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "vpmovzxwd ymm0, [rdi + r11]",
        "vpslld ymm0, ymm0, 7",
        "vpaddd ymm0, ymm0, ymm12",
        "vpsrad ymm0, ymm0, xmm13",
        "vextracti128 xmm1, ymm0, 1",
        "vpackssdw xmm0, xmm0, xmm1",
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

/// The vertical filter at a whole-sample position: `dst[x] = (src[x] * 128
/// + (1 << (shift - 1))) >> shift`, 16-bit in, 32-bit out, `h` rows of `w`
/// (a multiple of 8). `src` points at the first output's own row.
///
/// # Safety
/// As for `mc_h8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_v1(src: *const i16, src_stride: isize, dst: *mut i32, dst_stride: isize, w: usize, h: usize, shift: u64) {
    naked_asm!(
        "mov r10, [rsp + 8]",
        "vmovq xmm13, r10",
        "mov rax, rcx",
        "lea rcx, [r10 - 1]",
        "mov r10d, 1",
        "shl r10d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r10d",
        "vpbroadcastd ymm12, xmm12",
        "add rsi, rsi",
        "shl rcx, 2",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "vpmovsxwd ymm0, [rdi + r11]",
        "vpslld ymm0, ymm0, 7",
        "vpaddd ymm0, ymm0, ymm12",
        "vpsrad ymm0, ymm0, xmm13",
        "vmovdqu [rdx + r11 * 2], ymm0",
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

/// Prediction to picture: `dst[x] = clamp(src[x], 0, max)` for `h` rows of
/// `w` (a multiple of 8); `src` is 32-bit, rows of `w`.
///
/// # Safety
/// AVX2 must be available and the memory valid; max <= 65535.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn put(src: *const i32, dst: *mut u16, dst_stride: isize, w: usize, h: usize, max: u64) {
    naked_asm!(
        "vmovd xmm15, r9d",
        "vpbroadcastw xmm15, xmm15",
        "add rdx, rdx",
        "add rcx, rcx",
        "test r8, r8",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "vmovdqu ymm0, [rdi + r11 * 2]",
        "vextracti128 xmm1, ymm0, 1",
        "vpackusdw xmm0, xmm0, xmm1",
        "vpminuw xmm0, xmm0, xmm15",
        "vmovdqu [rsi + r11], xmm0",
        "add r11, 16",
        "cmp r11, rcx",
        "jb 3b",
        "lea rdi, [rdi + rcx * 2]",
        "add rsi, rdx",
        "dec r8",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// Compound averaging: `dst[x] = clamp((a[x] + b[x] + (1 << (shift - 1)))
/// >> shift, 0, max)` for `h` rows of `w` (a multiple of 8); `a` and `b`
/// are 32-bit, rows of `w`.
///
/// # Safety
/// AVX2 must be available and the memory valid; 1 <= shift <= 31,
/// max <= 65535.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn avg(a: *const i32, b: *const i32, dst: *mut u16, dst_stride: isize, w: usize, h: usize, shift: u64, max: u64) {
    naked_asm!(
        "mov r10, [rsp + 8]",
        "vmovq xmm13, r10",
        "mov rax, rcx",
        "lea rcx, [r10 - 1]",
        "mov r10d, 1",
        "shl r10d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r10d",
        "vpbroadcastd ymm12, xmm12",
        "mov rax, [rsp + 16]",
        "vmovd xmm15, eax",
        "vpbroadcastw xmm15, xmm15",
        "add rcx, rcx",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "vmovdqu ymm0, [rdi + r11 * 2]",
        "vpaddd ymm0, ymm0, [rsi + r11 * 2]",
        "vpaddd ymm0, ymm0, ymm12",
        "vpsrad ymm0, ymm0, xmm13",
        "vextracti128 xmm1, ymm0, 1",
        "vpackusdw xmm0, xmm0, xmm1",
        "vpminuw xmm0, xmm0, xmm15",
        "vmovdqu [rdx + r11], xmm0",
        "add r11, 16",
        "cmp r11, r8",
        "jb 3b",
        "lea rdi, [rdi + r8 * 2]",
        "lea rsi, [rsi + r8 * 2]",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// The settings `cdef_8` and `cdef_4` filter a block with.
#[repr(C)]
pub struct CdefParams {
    /// Byte offsets of the taps from the sample filtered: primary k = 0
    /// (+, -), primary k = 1 (+, -), secondary k = 0 (four), secondary
    /// k = 1 (four).
    pub offs: [isize; 12],
    pub pri_str: i32,
    pub sec_str: i32,
    /// The damping shifts (pri_adj, sec_adj), at most 15.
    pub pri_shift: i32,
    pub sec_shift: i32,
    /// Cdef_Pri_Taps (the secondary taps are always 2 and 1).
    pub pri_taps: [i32; 2],
}

/// One CDEF tap on the 16 samples in ymm0 (ymm4 holds the tap's samples):
/// max in ymm2, unsigned min in ymm3, the constrained difference added to
/// ymm8. Unavailable samples are 0x8000: never the signed max nor the
/// unsigned min, and too far away to be anything but constrained to 0.
macro_rules! cdef_tap {
    ($str:literal, $shift:literal) => {
        concat!(
            "vpmaxsw ymm2, ymm2, ymm4\n",
            "vpminuw ymm3, ymm3, ymm4\n",
            "vpsubw ymm4, ymm4, ymm0\n",
            "vpabsw ymm5, ymm4\n",
            "vpsrlw ymm6, ymm5, ",
            $shift,
            "\n",
            "vpsubusw ymm6, ",
            $str,
            ", ymm6\n",
            "vpminuw ymm6, ymm6, ymm5\n",
            "vpsignw ymm6, ymm6, ymm4\n",
            "vpaddw ymm8, ymm8, ymm6\n",
        )
    };
}

/// Loads a tap for two rows of 8 (r10 = the second row).
macro_rules! cdef_load8 {
    ($off:literal) => {
        concat!(
            "mov rax, [r9 + ",
            $off,
            "]\n",
            "vmovdqu xmm4, [rdi + rax]\n",
            "vinserti128 ymm4, ymm4, [r10 + rax], 1\n",
        )
    };
}

/// Loads a tap for four rows of 4 (rsi = stride, r10 = 3 strides).
macro_rules! cdef_load4 {
    ($off:literal) => {
        concat!(
            "mov rax, [r9 + ",
            $off,
            "]\n",
            "lea r11, [rdi + rax]\n",
            "vmovq xmm4, [r11]\n",
            "vpinsrq xmm4, xmm4, [r11 + rsi], 1\n",
            "vmovq xmm5, [r11 + rsi * 2]\n",
            "vpinsrq xmm5, xmm5, [r11 + r10], 1\n",
            "vinserti128 ymm4, ymm4, xmm5, 1\n",
        )
    };
}

/// The twelve taps and the sum, for the samples in ymm0; the result in
/// ymm1. Primary taps weigh pri_taps (ymm11, ymm10), secondary 2 and 1.
macro_rules! cdef_taps {
    ($load:ident) => {
        concat!(
            "vmovdqa ymm2, ymm0\n",
            "vmovdqa ymm3, ymm0\n",
            "vpxor xmm8, xmm8, xmm8\n",
            $load!("0"),
            cdef_tap!("ymm15", "xmm13"),
            $load!("8"),
            cdef_tap!("ymm15", "xmm13"),
            "vpmullw ymm1, ymm8, ymm11\n",
            "vpxor xmm8, xmm8, xmm8\n",
            $load!("16"),
            cdef_tap!("ymm15", "xmm13"),
            $load!("24"),
            cdef_tap!("ymm15", "xmm13"),
            "vpmullw ymm8, ymm8, ymm10\n",
            "vpaddw ymm1, ymm1, ymm8\n",
            "vpxor xmm8, xmm8, xmm8\n",
            $load!("32"),
            cdef_tap!("ymm14", "xmm12"),
            $load!("40"),
            cdef_tap!("ymm14", "xmm12"),
            $load!("48"),
            cdef_tap!("ymm14", "xmm12"),
            $load!("56"),
            cdef_tap!("ymm14", "xmm12"),
            "vpsllw ymm8, ymm8, 1\n",
            "vpaddw ymm1, ymm1, ymm8\n",
            "vpxor xmm8, xmm8, xmm8\n",
            $load!("64"),
            cdef_tap!("ymm14", "xmm12"),
            $load!("72"),
            cdef_tap!("ymm14", "xmm12"),
            $load!("80"),
            cdef_tap!("ymm14", "xmm12"),
            $load!("88"),
            cdef_tap!("ymm14", "xmm12"),
            "vpaddw ymm1, ymm1, ymm8\n",
            // x + ((8 + sum - (sum < 0)) >> 4), clamped to [min, max].
            "vpsraw ymm4, ymm1, 15\n",
            "vpaddw ymm1, ymm1, ymm4\n",
            "vpaddw ymm1, ymm1, ymm7\n",
            "vpsraw ymm1, ymm1, 4\n",
            "vpaddw ymm1, ymm1, ymm0\n",
            "vpmaxsw ymm1, ymm1, ymm3\n",
            "vpminsw ymm1, ymm1, ymm2\n",
        )
    };
}

/// Setting up the constants from the CdefParams at r9.
macro_rules! cdef_setup {
    () => {
        concat!(
            "vpbroadcastw ymm15, [r9 + 96]\n",
            "vpbroadcastw ymm14, [r9 + 100]\n",
            "vmovd xmm13, [r9 + 104]\n",
            "vmovd xmm12, [r9 + 108]\n",
            "vpbroadcastw ymm11, [r9 + 112]\n",
            "vpbroadcastw ymm10, [r9 + 116]\n",
            "mov eax, 8\n",
            "vmovd xmm7, eax\n",
            "vpbroadcastw ymm7, xmm7\n",
        )
    };
}

/// The CDEF filter (section 7.15.2) for a block 8 samples wide and `h`
/// rows (even) high: `src` points at its first sample, in a picture or
/// padded copy with 2 samples around the block (unavailable ones 0x8000).
///
/// # Safety
/// AVX2 must be available; the memory read (the block and 2 around it) and
/// written must be valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn cdef_8(src: *const u16, src_stride: isize, dst: *mut u16, dst_stride: isize, h: usize, p: *const CdefParams) {
    naked_asm!(
        cdef_setup!(),
        "add rsi, rsi",
        "add rcx, rcx",
        "shr r8, 1",
        "jz 4f",
        "2:",
        "lea r10, [rdi + rsi]",
        "vmovdqu xmm0, [rdi]",
        "vinserti128 ymm0, ymm0, [r10], 1",
        cdef_taps!(cdef_load8),
        "vmovdqu [rdx], xmm1",
        "vextracti128 [rdx + rcx], ymm1, 1",
        "lea rdi, [rdi + rsi * 2]",
        "lea rdx, [rdx + rcx * 2]",
        "dec r8",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// As `cdef_8`, for a block 4 samples wide and `h` rows (4 or 8) high.
///
/// # Safety
/// As for `cdef_8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn cdef_4(src: *const u16, src_stride: isize, dst: *mut u16, dst_stride: isize, h: usize, p: *const CdefParams) {
    naked_asm!(
        cdef_setup!(),
        "add rsi, rsi",
        "add rcx, rcx",
        "lea r10, [rsi + rsi * 2]",
        "shr r8, 2",
        "jz 4f",
        "2:",
        "vmovq xmm0, [rdi]",
        "vpinsrq xmm0, xmm0, [rdi + rsi], 1",
        "vmovq xmm5, [rdi + rsi * 2]",
        "vpinsrq xmm5, xmm5, [rdi + r10], 1",
        "vinserti128 ymm0, ymm0, xmm5, 1",
        cdef_taps!(cdef_load4),
        "vmovq [rdx], xmm1",
        "vpextrq [rdx + rcx], xmm1, 1",
        "vextracti128 xmm1, ymm1, 1",
        "vmovq [rdx + rcx * 2], xmm1",
        "lea rax, [rcx + rcx * 2]",
        "vpextrq [rdx + rax], xmm1, 1",
        "lea rdi, [rdi + rsi * 4]",
        "lea rdx, [rdx + rcx * 4]",
        "dec r8",
        "jnz 2b",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// `mc_h8` for blocks 4 wide: `h` rows of 4 outputs into `dst` (rows of 4,
/// contiguous), two rows at a time. Each row reads 11 samples.
///
/// # Safety
/// As for `mc_h8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_h8_w4(src: *const u16, src_stride: isize, dst: *mut i16, h: usize, filter: *const i16, shift: u64) {
    naked_asm!(
        "vpbroadcastd ymm8, [r8]",
        "vpbroadcastd ymm9, [r8 + 4]",
        "vpbroadcastd ymm10, [r8 + 8]",
        "vpbroadcastd ymm11, [r8 + 12]",
        "mov r10, rcx",
        "lea rcx, [r9 - 1]",
        "mov eax, 1",
        "shl eax, cl",
        "vmovd xmm12, eax",
        "vpbroadcastd ymm12, xmm12",
        "vmovq xmm13, r9",
        "add rsi, rsi",
        "2:",
        "cmp r10, 2",
        "jb 3f",
        "lea rax, [rdi + rsi]",
        "vmovdqu xmm0, [rdi]",
        "vinserti128 ymm0, ymm0, [rax], 1",
        "vmovdqu xmm1, [rdi + 2]",
        "vinserti128 ymm1, ymm1, [rax + 2], 1",
        "vmovdqu xmm2, [rdi + 4]",
        "vinserti128 ymm2, ymm2, [rax + 4], 1",
        "vmovdqu xmm3, [rdi + 6]",
        "vinserti128 ymm3, ymm3, [rax + 6], 1",
        "vpunpcklwd ymm4, ymm0, ymm1",
        "vpunpckhwd ymm5, ymm0, ymm1",
        "vpunpcklwd ymm6, ymm2, ymm3",
        "vpunpckhwd ymm7, ymm2, ymm3",
        "vpmaddwd ymm4, ymm4, ymm8",
        "vpmaddwd ymm6, ymm6, ymm9",
        "vpmaddwd ymm5, ymm5, ymm10",
        "vpmaddwd ymm7, ymm7, ymm11",
        "vpaddd ymm4, ymm4, ymm6",
        "vpaddd ymm5, ymm5, ymm7",
        "vpaddd ymm4, ymm4, ymm5",
        "vpaddd ymm4, ymm4, ymm12",
        "vpsrad ymm4, ymm4, xmm13",
        "vextracti128 xmm5, ymm4, 1",
        "vpackssdw xmm4, xmm4, xmm5",
        "vmovdqu [rdx], xmm4",
        "add rdx, 16",
        "lea rdi, [rdi + rsi * 2]",
        "sub r10, 2",
        "jmp 2b",
        "3:",
        "test r10, r10",
        "jz 4f",
        "vmovdqu xmm0, [rdi]",
        "vmovdqu xmm1, [rdi + 2]",
        "vmovdqu xmm2, [rdi + 4]",
        "vmovdqu xmm3, [rdi + 6]",
        "vpunpcklwd xmm4, xmm0, xmm1",
        "vpunpckhwd xmm5, xmm0, xmm1",
        "vpunpcklwd xmm6, xmm2, xmm3",
        "vpunpckhwd xmm7, xmm2, xmm3",
        "vpmaddwd xmm4, xmm4, xmm8",
        "vpmaddwd xmm6, xmm6, xmm9",
        "vpmaddwd xmm5, xmm5, xmm10",
        "vpmaddwd xmm7, xmm7, xmm11",
        "vpaddd xmm4, xmm4, xmm6",
        "vpaddd xmm5, xmm5, xmm7",
        "vpaddd xmm4, xmm4, xmm5",
        "vpaddd xmm4, xmm4, xmm12",
        "vpsrad xmm4, xmm4, xmm13",
        "vpackssdw xmm4, xmm4, xmm4",
        "vmovq [rdx], xmm4",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// `mc_h1` for blocks 4 wide: `h` rows of 4 into `dst` (rows of 4).
///
/// # Safety
/// As for `mc_h8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_h1_w4(src: *const u16, src_stride: isize, dst: *mut i16, h: usize, shift: u64) {
    naked_asm!(
        "mov r10, rcx",
        "lea rcx, [r8 - 1]",
        "mov eax, 1",
        "shl eax, cl",
        "vmovd xmm12, eax",
        "vpbroadcastd xmm12, xmm12",
        "vmovq xmm13, r8",
        "add rsi, rsi",
        "test r10, r10",
        "jz 4f",
        "2:",
        "vpmovzxwd xmm0, [rdi]",
        "vpslld xmm0, xmm0, 7",
        "vpaddd xmm0, xmm0, xmm12",
        "vpsrad xmm0, xmm0, xmm13",
        "vpackssdw xmm0, xmm0, xmm0",
        "vmovq [rdx], xmm0",
        "add rdx, 8",
        "add rdi, rsi",
        "dec r10",
        "jnz 2b",
        "4:",
        "ret",
    );
}

/// `mc_v8` for blocks 4 wide: `src` and `dst` are rows of 4 (contiguous);
/// two output rows at a time.
///
/// # Safety
/// As for `mc_h8`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn mc_v8_w4(src: *const i16, dst: *mut i32, h: usize, filter: *const i16, shift: u64) {
    naked_asm!(
        "vpbroadcastd ymm8, [rcx]",
        "vpbroadcastd ymm9, [rcx + 4]",
        "vpbroadcastd ymm10, [rcx + 8]",
        "vpbroadcastd ymm11, [rcx + 12]",
        "lea rcx, [r8 - 1]",
        "mov eax, 1",
        "shl eax, cl",
        "vmovd xmm12, eax",
        "vpbroadcastd ymm12, xmm12",
        "vmovq xmm13, r8",
        "2:",
        "cmp rdx, 2",
        "jb 3f",
        // Lane 0 makes row y from rows y..y+7, lane 1 row y+1 from y+1..y+8.
        "vmovq xmm0, [rdi]",
        "vmovq xmm1, [rdi + 8]",
        "vmovq xmm2, [rdi + 16]",
        "vpunpcklwd xmm3, xmm0, xmm1",
        "vpunpcklwd xmm4, xmm1, xmm2",
        "vinserti128 ymm3, ymm3, xmm4, 1",
        "vpmaddwd ymm5, ymm3, ymm8",
        "vmovq xmm0, [rdi + 24]",
        "vmovq xmm1, [rdi + 32]",
        "vpunpcklwd xmm3, xmm2, xmm0",
        "vpunpcklwd xmm4, xmm0, xmm1",
        "vinserti128 ymm3, ymm3, xmm4, 1",
        "vpmaddwd ymm3, ymm3, ymm9",
        "vpaddd ymm5, ymm5, ymm3",
        "vmovq xmm2, [rdi + 40]",
        "vmovq xmm0, [rdi + 48]",
        "vpunpcklwd xmm3, xmm1, xmm2",
        "vpunpcklwd xmm4, xmm2, xmm0",
        "vinserti128 ymm3, ymm3, xmm4, 1",
        "vpmaddwd ymm3, ymm3, ymm10",
        "vpaddd ymm5, ymm5, ymm3",
        "vmovq xmm1, [rdi + 56]",
        "vmovq xmm2, [rdi + 64]",
        "vpunpcklwd xmm3, xmm0, xmm1",
        "vpunpcklwd xmm4, xmm1, xmm2",
        "vinserti128 ymm3, ymm3, xmm4, 1",
        "vpmaddwd ymm3, ymm3, ymm11",
        "vpaddd ymm5, ymm5, ymm3",
        "vpaddd ymm5, ymm5, ymm12",
        "vpsrad ymm5, ymm5, xmm13",
        "vmovdqu [rsi], ymm5",
        "add rsi, 32",
        "add rdi, 16",
        "sub rdx, 2",
        "jmp 2b",
        "3:",
        "test rdx, rdx",
        "jz 4f",
        "vmovq xmm0, [rdi]",
        "vmovq xmm1, [rdi + 8]",
        "vpunpcklwd xmm3, xmm0, xmm1",
        "vpmaddwd xmm5, xmm3, xmm8",
        "vmovq xmm0, [rdi + 16]",
        "vmovq xmm1, [rdi + 24]",
        "vpunpcklwd xmm3, xmm0, xmm1",
        "vpmaddwd xmm3, xmm3, xmm9",
        "vpaddd xmm5, xmm5, xmm3",
        "vmovq xmm0, [rdi + 32]",
        "vmovq xmm1, [rdi + 40]",
        "vpunpcklwd xmm3, xmm0, xmm1",
        "vpmaddwd xmm3, xmm3, xmm10",
        "vpaddd xmm5, xmm5, xmm3",
        "vmovq xmm0, [rdi + 48]",
        "vmovq xmm1, [rdi + 56]",
        "vpunpcklwd xmm3, xmm0, xmm1",
        "vpmaddwd xmm3, xmm3, xmm11",
        "vpaddd xmm5, xmm5, xmm3",
        "vpaddd xmm5, xmm5, xmm12",
        "vpsrad xmm5, xmm5, xmm13",
        "vmovdqu [rsi], xmm5",
        "4:",
        "vzeroupper",
        "ret",
    );
}

/// `put` for blocks 4 wide: `h` rows of 4 (contiguous) to the picture.
///
/// # Safety
/// As for `put`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn put_w4(src: *const i32, dst: *mut u16, dst_stride: isize, h: usize, max: u64) {
    naked_asm!(
        "vmovd xmm15, r8d",
        "vpbroadcastw xmm15, xmm15",
        "add rdx, rdx",
        "test rcx, rcx",
        "jz 4f",
        "2:",
        "vmovdqu xmm0, [rdi]",
        "vpackusdw xmm0, xmm0, xmm0",
        "vpminuw xmm0, xmm0, xmm15",
        "vmovq [rsi], xmm0",
        "add rdi, 16",
        "add rsi, rdx",
        "dec rcx",
        "jnz 2b",
        "4:",
        "ret",
    );
}

/// `avg` for blocks 4 wide: `a` and `b` are rows of 4 (contiguous).
///
/// # Safety
/// As for `avg`.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn avg_w4(a: *const i32, b: *const i32, dst: *mut u16, dst_stride: isize, h: usize, shift: u64, max: u64) {
    naked_asm!(
        "mov r10, rcx",
        "lea rcx, [r9 - 1]",
        "mov eax, 1",
        "shl eax, cl",
        "vmovd xmm12, eax",
        "vpbroadcastd xmm12, xmm12",
        "vmovq xmm13, r9",
        "mov rax, [rsp + 8]",
        "vmovd xmm15, eax",
        "vpbroadcastw xmm15, xmm15",
        "add r10, r10",
        "test r8, r8",
        "jz 4f",
        "2:",
        "vmovdqu xmm0, [rdi]",
        "vpaddd xmm0, xmm0, [rsi]",
        "vpaddd xmm0, xmm0, xmm12",
        "vpsrad xmm0, xmm0, xmm13",
        "vpackusdw xmm0, xmm0, xmm0",
        "vpminuw xmm0, xmm0, xmm15",
        "vmovq [rdx], xmm0",
        "add rdi, 16",
        "add rsi, 16",
        "add rdx, r10",
        "dec r8",
        "jnz 2b",
        "4:",
        "ret",
    );
}

/// Distance-weighted compound: `dst[x] = clamp((a[x] * fwd + b[x] * bck +
/// (1 << (shift - 1))) >> shift, 0, max)` for `h` rows of `w` (a multiple
/// of 4); `a` and `b` are 32-bit, rows of `w`; `weights` is fwd | bck << 32.
///
/// # Safety
/// AVX2 must be available and the memory valid; 1 <= shift <= 31,
/// max <= 65535, and the sums fit 32 bits.
#[unsafe(naked)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "sysv64" fn dist(
    a: *const i32,
    b: *const i32,
    dst: *mut u16,
    dst_stride: isize,
    w: usize,
    h: usize,
    weights: u64,
    shift: u64,
    max: u64,
) {
    naked_asm!(
        "vpbroadcastd ymm10, [rsp + 8]",
        "vpbroadcastd ymm11, [rsp + 12]",
        "mov r10, [rsp + 16]",
        "vmovq xmm13, r10",
        "mov rax, rcx",
        "lea rcx, [r10 - 1]",
        "mov r10d, 1",
        "shl r10d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r10d",
        "vpbroadcastd ymm12, xmm12",
        "vpbroadcastw ymm15, [rsp + 24]",
        "add rcx, rcx",
        "test r9, r9",
        "jz 9f",
        "2:",
        "xor r11, r11",
        "3:",
        "lea rax, [r11 + 8]",
        "cmp rax, r8",
        "ja 5f",
        "vmovdqu ymm0, [rdi + r11 * 4]",
        "vpmulld ymm0, ymm0, ymm10",
        "vmovdqu ymm1, [rsi + r11 * 4]",
        "vpmulld ymm1, ymm1, ymm11",
        "vpaddd ymm0, ymm0, ymm1",
        "vpaddd ymm0, ymm0, ymm12",
        "vpsrad ymm0, ymm0, xmm13",
        "vextracti128 xmm1, ymm0, 1",
        "vpackusdw xmm0, xmm0, xmm1",
        "vpminuw xmm0, xmm0, xmm15",
        "vmovdqu [rdx + r11 * 2], xmm0",
        "add r11, 8",
        "jmp 3b",
        "5:",
        "cmp r11, r8",
        "jae 6f",
        "vmovdqu xmm0, [rdi + r11 * 4]",
        "vpmulld xmm0, xmm0, xmm10",
        "vmovdqu xmm1, [rsi + r11 * 4]",
        "vpmulld xmm1, xmm1, xmm11",
        "vpaddd xmm0, xmm0, xmm1",
        "vpaddd xmm0, xmm0, xmm12",
        "vpsrad xmm0, xmm0, xmm13",
        "vpackusdw xmm0, xmm0, xmm0",
        "vpminuw xmm0, xmm0, xmm15",
        "vmovq [rdx + r11 * 2], xmm0",
        "6:",
        "lea rdi, [rdi + r8 * 4]",
        "lea rsi, [rsi + r8 * 4]",
        "add rdx, rcx",
        "dec r9",
        "jnz 2b",
        "9:",
        "vzeroupper",
        "ret",
    );
}

/// The Wiener filter's horizontal pass (section 7.17.4): for `h` rows and
/// `w` outputs (`w` a multiple of 8), `dst[x] = clamp((sum over k < 7 of
/// src[x + k] * filter[k] + (1 << (shift - 1))) >> shift, lo, hi)`, to 16
/// bits. `filter` has 8 taps, the last 0; each row reads w + 7 samples.
///
/// # Safety
/// AVX2 must be available, the memory valid, 1 <= shift <= 31, and lo and
/// hi in the 16-bit range.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn wiener_h(
    src: *const u16,
    src_stride: isize,
    dst: *mut i16,
    dst_stride: isize,
    w: usize,
    h: usize,
    filter: *const i16,
    shift: u64,
    lo: i64,
    hi: i64,
) {
    naked_asm!(
        "mov r10, [rsp + 8]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "vpbroadcastd ymm14, [rsp + 24]",
        "vpbroadcastd ymm15, [rsp + 32]",
        "mov r11, [rsp + 16]",
        "vmovq xmm13, r11",
        "mov rax, rcx",
        "lea rcx, [r11 - 1]",
        "mov r11d, 1",
        "shl r11d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r11d",
        "vpbroadcastd ymm12, xmm12",
        "add rsi, rsi",
        "add rcx, rcx",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "2:",
        "xor r11, r11",
        "3:",
        "vmovdqu xmm0, [rdi + r11]",
        "vinserti128 ymm0, ymm0, [rdi + r11 + 8], 1",
        "vmovdqu xmm1, [rdi + r11 + 2]",
        "vinserti128 ymm1, ymm1, [rdi + r11 + 10], 1",
        "vmovdqu xmm2, [rdi + r11 + 4]",
        "vinserti128 ymm2, ymm2, [rdi + r11 + 12], 1",
        "vmovdqu xmm3, [rdi + r11 + 6]",
        "vinserti128 ymm3, ymm3, [rdi + r11 + 14], 1",
        "vpunpcklwd ymm4, ymm0, ymm1",
        "vpunpckhwd ymm5, ymm0, ymm1",
        "vpunpcklwd ymm6, ymm2, ymm3",
        "vpunpckhwd ymm7, ymm2, ymm3",
        "vpmaddwd ymm4, ymm4, ymm8",
        "vpmaddwd ymm6, ymm6, ymm9",
        "vpmaddwd ymm5, ymm5, ymm10",
        "vpmaddwd ymm7, ymm7, ymm11",
        "vpaddd ymm4, ymm4, ymm6",
        "vpaddd ymm5, ymm5, ymm7",
        "vpaddd ymm4, ymm4, ymm5",
        "vpaddd ymm4, ymm4, ymm12",
        "vpsrad ymm4, ymm4, xmm13",
        "vpmaxsd ymm4, ymm4, ymm14",
        "vpminsd ymm4, ymm4, ymm15",
        "vextracti128 xmm5, ymm4, 1",
        "vpackssdw xmm4, xmm4, xmm5",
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
        "ret",
    );
}

/// The Wiener filter's vertical pass: for `h` rows and `w` columns (`w` a
/// multiple of 8), `dst[y][x] = clamp((sum over k < 7 of src[y + k][x] *
/// filter[k] + (1 << (shift - 1))) >> shift, 0, max)`. Reads h + 6 rows.
///
/// # Safety
/// AVX2 must be available, the memory valid, 1 <= shift <= 31 and
/// max <= 65535.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn wiener_v(
    src: *const i16,
    src_stride: isize,
    dst: *mut u16,
    dst_stride: isize,
    w: usize,
    h: usize,
    filter: *const i16,
    shift: u64,
    max: u64,
) {
    naked_asm!(
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "mov r10, [rsp + 40]",
        "vpbroadcastd ymm8, [r10]",
        "vpbroadcastd ymm9, [r10 + 4]",
        "vpbroadcastd ymm10, [r10 + 8]",
        "vpbroadcastd ymm11, [r10 + 12]",
        "vpbroadcastw xmm15, [rsp + 56]",
        "mov r11, [rsp + 48]",
        "vmovq xmm13, r11",
        "mov rax, rcx",
        "lea rcx, [r11 - 1]",
        "mov r11d, 1",
        "shl r11d, cl",
        "mov rcx, rax",
        "vmovd xmm12, r11d",
        "vpbroadcastd ymm12, xmm12",
        "add rsi, rsi",
        "add rcx, rcx",
        "add r8, r8",
        "test r9, r9",
        "jz 4f",
        "xor rbx, rbx",
        "lea r12, [rsi + rsi * 2]",
        "2:",
        "lea rax, [rdi + rbx]",
        "lea r10, [rax + r12]",
        "lea r11, [r10 + r12]",
        "lea r13, [rdx + rbx]",
        "mov r14, r9",
        "3:",
        "vmovdqu xmm0, [rax]",
        "vmovdqu xmm1, [rax + rsi]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm4, ymm2, ymm8",
        "vmovdqu xmm0, [rax + rsi * 2]",
        "vmovdqu xmm1, [r10]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm5, ymm2, ymm9",
        "vmovdqu xmm0, [r10 + rsi]",
        "vmovdqu xmm1, [r10 + rsi * 2]",
        "vpunpcklwd xmm2, xmm0, xmm1",
        "vpunpckhwd xmm3, xmm0, xmm1",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm6, ymm2, ymm10",
        // Row 6 alone (tap 7 is 0): paired with itself.
        "vmovdqu xmm0, [r11]",
        "vpunpcklwd xmm2, xmm0, xmm0",
        "vpunpckhwd xmm3, xmm0, xmm0",
        "vinserti128 ymm2, ymm2, xmm3, 1",
        "vpmaddwd ymm7, ymm2, ymm11",
        "vpaddd ymm4, ymm4, ymm5",
        "vpaddd ymm6, ymm6, ymm7",
        "vpaddd ymm4, ymm4, ymm6",
        "vpaddd ymm4, ymm4, ymm12",
        "vpsrad ymm4, ymm4, xmm13",
        "vextracti128 xmm5, ymm4, 1",
        "vpackusdw xmm4, xmm4, xmm5",
        "vpminuw xmm4, xmm4, xmm15",
        "vmovdqu [r13], xmm4",
        "add rax, rsi",
        "add r10, rsi",
        "add r11, rsi",
        "add r13, rcx",
        "dec r14",
        "jnz 3b",
        "add rbx, 16",
        "cmp rbx, r8",
        "jb 2b",
        "4:",
        "vzeroupper",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "ret",
    );
}

/// Loop filter settings for one group of 16 sample positions (lanes):
/// four edges of 4 samples each.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LfParams {
    /// Filter length per lane: 0 (none), 4, 6, 8 or 16.
    pub len: [u16; 16],
    /// limit, blimit and thresh, already shifted for the bit depth.
    pub limit: [u16; 16],
    pub blimit: [u16; 16],
    pub thresh: [u16; 16],
    /// 1 << (BitDepth - 8): the flatness threshold.
    pub flat: i32,
    /// 0x80 << (BitDepth - 8), and the signed sample range.
    pub off: i32,
    pub lo: i32,
    pub hi: i32,
    /// Some lane has length 16; some lane has length 6 or more.
    pub any16: i32,
    pub any_wide: i32,
}

/// The loop filter (section 7.14.6) across one edge for 16 positions:
/// `src` holds, for each position, the samples p7..p0 q0..q7 as 16 rows of
/// 16 lanes (row 8 is q0); `dst` gets the same rows filtered. Rows 4..12
/// (p3..q3) must hold samples, and rows 1..15 when `any16`.
///
/// # Safety
/// AVX2 must be available; `src` and `dst` are 16 x 16 samples.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn lf_core(src: *const u16, dst: *mut u16, p: *const LfParams) {
    naked_asm!(
        "vmovdqu ymm0, [rdi + 0]",
        "vmovdqu [rsi + 0], ymm0",
        "vmovdqu ymm0, [rdi + 32]",
        "vmovdqu [rsi + 32], ymm0",
        "vmovdqu ymm0, [rdi + 64]",
        "vmovdqu [rsi + 64], ymm0",
        "vmovdqu ymm0, [rdi + 96]",
        "vmovdqu [rsi + 96], ymm0",
        "vmovdqu ymm0, [rdi + 128]",
        "vmovdqu [rsi + 128], ymm0",
        "vmovdqu ymm0, [rdi + 160]",
        "vmovdqu [rsi + 160], ymm0",
        "vmovdqu ymm0, [rdi + 192]",
        "vmovdqu [rsi + 192], ymm0",
        "vmovdqu ymm0, [rdi + 224]",
        "vmovdqu [rsi + 224], ymm0",
        "vmovdqu ymm0, [rdi + 256]",
        "vmovdqu [rsi + 256], ymm0",
        "vmovdqu ymm0, [rdi + 288]",
        "vmovdqu [rsi + 288], ymm0",
        "vmovdqu ymm0, [rdi + 320]",
        "vmovdqu [rsi + 320], ymm0",
        "vmovdqu ymm0, [rdi + 352]",
        "vmovdqu [rsi + 352], ymm0",
        "vmovdqu ymm0, [rdi + 384]",
        "vmovdqu [rsi + 384], ymm0",
        "vmovdqu ymm0, [rdi + 416]",
        "vmovdqu [rsi + 416], ymm0",
        "vmovdqu ymm0, [rdi + 448]",
        "vmovdqu [rsi + 448], ymm0",
        "vmovdqu ymm0, [rdi + 480]",
        "vmovdqu [rsi + 480], ymm0",
        "sub rsp, 160",
        "vmovdqu ymm15, [rdx]",
        "vpxor xmm14, xmm14, xmm14",
        "vpcmpgtw ymm14, ymm15, ymm14",
        "mov eax, 5",
        "vmovd xmm13, eax",
        "vpbroadcastw ymm13, xmm13",
        "vpcmpgtw ymm13, ymm15, ymm13",
        "mov eax, 7",
        "vmovd xmm12, eax",
        "vpbroadcastw ymm12, xmm12",
        "vpcmpgtw ymm12, ymm15, ymm12",
        "mov eax, 15",
        "vmovd xmm11, eax",
        "vpbroadcastw ymm11, xmm11",
        "vpcmpgtw ymm11, ymm15, ymm11",
        "vmovdqu ymm10, [rdx + 32]",
        "vmovdqu ymm0, [rdi + 192]",
        "vpsubw ymm0, ymm0, [rdi + 224]",
        "vpabsw ymm0, ymm0",
        "vmovdqu ymm1, [rdi + 288]",
        "vpsubw ymm1, ymm1, [rdi + 256]",
        "vpabsw ymm1, ymm1",
        "vpcmpgtw ymm2, ymm0, ymm10",
        "vpcmpgtw ymm3, ymm1, ymm10",
        "vpor ymm9, ymm2, ymm3",
        "vmovdqu ymm2, [rdi + 224]",
        "vpsubw ymm2, ymm2, [rdi + 256]",
        "vpabsw ymm2, ymm2",
        "vpaddw ymm2, ymm2, ymm2",
        "vmovdqu ymm3, [rdi + 192]",
        "vpsubw ymm3, ymm3, [rdi + 288]",
        "vpabsw ymm3, ymm3",
        "vpsrlw ymm3, ymm3, 1",
        "vpaddw ymm2, ymm2, ymm3",
        "vpcmpgtw ymm2, ymm2, [rdx + 64]",
        "vpor ymm9, ymm9, ymm2",
        "vmovdqu ymm2, [rdi + 160]",
        "vpsubw ymm2, ymm2, [rdi + 192]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vmovdqu ymm3, [rdi + 320]",
        "vpsubw ymm3, ymm3, [rdi + 288]",
        "vpabsw ymm3, ymm3",
        "vpcmpgtw ymm3, ymm3, ymm10",
        "vpor ymm2, ymm2, ymm3",
        "vpand ymm2, ymm2, ymm13",
        "vpor ymm9, ymm9, ymm2",
        "vmovdqu ymm2, [rdi + 128]",
        "vpsubw ymm2, ymm2, [rdi + 160]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vmovdqu ymm3, [rdi + 352]",
        "vpsubw ymm3, ymm3, [rdi + 320]",
        "vpabsw ymm3, ymm3",
        "vpcmpgtw ymm3, ymm3, ymm10",
        "vpor ymm2, ymm2, ymm3",
        "vpand ymm2, ymm2, ymm12",
        "vpor ymm9, ymm9, ymm2",
        "vpandn ymm9, ymm9, ymm14",
        "vmovdqu ymm10, [rdx + 96]",
        "vpcmpgtw ymm2, ymm0, ymm10",
        "vpcmpgtw ymm3, ymm1, ymm10",
        "vpor ymm8, ymm2, ymm3",
        "vpbroadcastw ymm10, [rdx + 128]",
        "vpcmpgtw ymm2, ymm0, ymm10",
        "vpcmpgtw ymm3, ymm1, ymm10",
        "vpor ymm7, ymm2, ymm3",
        "vmovdqu ymm2, [rdi + 160]",
        "vpsubw ymm2, ymm2, [rdi + 224]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm7, ymm7, ymm2",
        "vmovdqu ymm2, [rdi + 320]",
        "vpsubw ymm2, ymm2, [rdi + 256]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm7, ymm7, ymm2",
        "vmovdqu ymm2, [rdi + 128]",
        "vpsubw ymm2, ymm2, [rdi + 224]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vmovdqu ymm3, [rdi + 352]",
        "vpsubw ymm3, ymm3, [rdi + 256]",
        "vpabsw ymm3, ymm3",
        "vpcmpgtw ymm3, ymm3, ymm10",
        "vpor ymm2, ymm2, ymm3",
        "vpand ymm2, ymm2, ymm12",
        "vpor ymm7, ymm7, ymm2",
        "vpandn ymm7, ymm7, ymm13",
        "vpxor xmm6, xmm6, xmm6",
        "cmp dword ptr [rdx + 144], 0",
        "je 2f",
        "vmovdqu ymm2, [rdi + 96]",
        "vpsubw ymm2, ymm2, [rdi + 224]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vmovdqa ymm5, ymm2",
        "vmovdqu ymm2, [rdi + 384]",
        "vpsubw ymm2, ymm2, [rdi + 256]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm5, ymm5, ymm2",
        "vmovdqu ymm2, [rdi + 64]",
        "vpsubw ymm2, ymm2, [rdi + 224]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm5, ymm5, ymm2",
        "vmovdqu ymm2, [rdi + 416]",
        "vpsubw ymm2, ymm2, [rdi + 256]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm5, ymm5, ymm2",
        "vmovdqu ymm2, [rdi + 32]",
        "vpsubw ymm2, ymm2, [rdi + 224]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm5, ymm5, ymm2",
        "vmovdqu ymm2, [rdi + 448]",
        "vpsubw ymm2, ymm2, [rdi + 256]",
        "vpabsw ymm2, ymm2",
        "vpcmpgtw ymm2, ymm2, ymm10",
        "vpor ymm5, ymm5, ymm2",
        "vpandn ymm6, ymm5, ymm11",
        "2:",
        "vpandn ymm2, ymm7, ymm9",
        "vmovdqu [rsp + 0], ymm2",
        "vpandn ymm3, ymm8, ymm2",
        "vmovdqu [rsp + 32], ymm3",
        "vpand ymm4, ymm7, ymm9",
        "vpandn ymm3, ymm12, ymm4",
        "vmovdqu [rsp + 64], ymm3",
        "vpandn ymm3, ymm6, ymm4",
        "vpand ymm3, ymm3, ymm12",
        "vmovdqu [rsp + 96], ymm3",
        "vpand ymm3, ymm6, ymm4",
        "vmovdqu [rsp + 128], ymm3",
        "vpbroadcastw ymm15, [rdx + 132]",
        "vpbroadcastw ymm14, [rdx + 136]",
        "vpbroadcastw ymm13, [rdx + 140]",
        "vmovdqu ymm0, [rdi + 192]",
        "vpsubw ymm0, ymm0, ymm15",
        "vmovdqu ymm1, [rdi + 224]",
        "vpsubw ymm1, ymm1, ymm15",
        "vmovdqu ymm2, [rdi + 256]",
        "vpsubw ymm2, ymm2, ymm15",
        "vmovdqu ymm3, [rdi + 288]",
        "vpsubw ymm3, ymm3, ymm15",
        "vpsubw ymm4, ymm0, ymm3",
        "vpmaxsw ymm4, ymm4, ymm14",
        "vpminsw ymm4, ymm4, ymm13",
        "vpand ymm4, ymm4, ymm8",
        "vpsubw ymm5, ymm2, ymm1",
        "vpaddw ymm4, ymm4, ymm5",
        "vpaddw ymm4, ymm4, ymm5",
        "vpaddw ymm4, ymm4, ymm5",
        "vpmaxsw ymm4, ymm4, ymm14",
        "vpminsw ymm4, ymm4, ymm13",
        "mov eax, 4",
        "vmovd xmm6, eax",
        "vpbroadcastw ymm6, xmm6",
        "vpaddw ymm5, ymm4, ymm6",
        "vpmaxsw ymm5, ymm5, ymm14",
        "vpminsw ymm5, ymm5, ymm13",
        "vpsraw ymm5, ymm5, 3",
        "mov eax, 3",
        "vmovd xmm6, eax",
        "vpbroadcastw ymm6, xmm6",
        "vpaddw ymm6, ymm4, ymm6",
        "vpmaxsw ymm6, ymm6, ymm14",
        "vpminsw ymm6, ymm6, ymm13",
        "vpsraw ymm6, ymm6, 3",
        "vpsubw ymm7, ymm2, ymm5",
        "vpmaxsw ymm7, ymm7, ymm14",
        "vpminsw ymm7, ymm7, ymm13",
        "vpaddw ymm7, ymm7, ymm15",
        "vmovdqu ymm10, [rsp + 0]",
        "vmovdqu ymm9, [rsi + 256]",
        "vpblendvb ymm9, ymm9, ymm7, ymm10",
        "vmovdqu [rsi + 256], ymm9",
        "vpaddw ymm7, ymm1, ymm6",
        "vpmaxsw ymm7, ymm7, ymm14",
        "vpminsw ymm7, ymm7, ymm13",
        "vpaddw ymm7, ymm7, ymm15",
        "vmovdqu ymm10, [rsp + 0]",
        "vmovdqu ymm9, [rsi + 224]",
        "vpblendvb ymm9, ymm9, ymm7, ymm10",
        "vmovdqu [rsi + 224], ymm9",
        "mov eax, 1",
        "vmovd xmm6, eax",
        "vpbroadcastw ymm6, xmm6",
        "vpaddw ymm5, ymm5, ymm6",
        "vpsraw ymm5, ymm5, 1",
        "vpsubw ymm7, ymm3, ymm5",
        "vpmaxsw ymm7, ymm7, ymm14",
        "vpminsw ymm7, ymm7, ymm13",
        "vpaddw ymm7, ymm7, ymm15",
        "vmovdqu ymm10, [rsp + 32]",
        "vmovdqu ymm9, [rsi + 288]",
        "vpblendvb ymm9, ymm9, ymm7, ymm10",
        "vmovdqu [rsi + 288], ymm9",
        "vpaddw ymm7, ymm0, ymm5",
        "vpmaxsw ymm7, ymm7, ymm14",
        "vpminsw ymm7, ymm7, ymm13",
        "vpaddw ymm7, ymm7, ymm15",
        "vmovdqu ymm10, [rsp + 32]",
        "vmovdqu ymm9, [rsi + 192]",
        "vpblendvb ymm9, ymm9, ymm7, ymm10",
        "vmovdqu [rsi + 192], ymm9",
        "cmp dword ptr [rdx + 148], 0",
        "je 3f",
        "mov eax, 4",
        "vmovd xmm12, eax",
        "vpbroadcastw ymm12, xmm12",
        "mov eax, 8",
        "vmovd xmm11, eax",
        "vpbroadcastw ymm11, xmm11",
        "vmovdqu ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 64]",
        "vmovdqu ymm9, [rsi + 192]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 192], ymm9",
        "vmovdqu ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 64]",
        "vmovdqu ymm9, [rsi + 224]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 224], ymm9",
        "vmovdqu ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 64]",
        "vmovdqu ymm9, [rsi + 256]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 256], ymm9",
        "vmovdqu ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 64]",
        "vmovdqu ymm9, [rsi + 288]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 288], ymm9",
        "vmovdqu ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 96]",
        "vmovdqu ymm9, [rsi + 160]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 160], ymm9",
        "vmovdqu ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 96]",
        "vmovdqu ymm9, [rsi + 192]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 192], ymm9",
        "vmovdqu ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 96]",
        "vmovdqu ymm9, [rsi + 224]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 224], ymm9",
        "vmovdqu ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 96]",
        "vmovdqu ymm9, [rsi + 256]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 256], ymm9",
        "vmovdqu ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 96]",
        "vmovdqu ymm9, [rsi + 288]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 288], ymm9",
        "vmovdqu ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, ymm12",
        "vpsrlw ymm0, ymm0, 3",
        "vmovdqu ymm10, [rsp + 96]",
        "vmovdqu ymm9, [rsi + 320]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 320], ymm9",
        "cmp dword ptr [rdx + 144], 0",
        "je 3f",
        "vmovdqu ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 64]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 64], ymm9",
        "vmovdqu ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 96]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 96], ymm9",
        "vmovdqu ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 128]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 128], ymm9",
        "vmovdqu ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 160]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 160], ymm9",
        "vmovdqu ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 192]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 192], ymm9",
        "vmovdqu ymm0, [rdi + 32]",
        "vpaddw ymm0, ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 224]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 224], ymm9",
        "vmovdqu ymm0, [rdi + 64]",
        "vpaddw ymm0, ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 256]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 256], ymm9",
        "vmovdqu ymm0, [rdi + 96]",
        "vpaddw ymm0, ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 288]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 288], ymm9",
        "vmovdqu ymm0, [rdi + 128]",
        "vpaddw ymm0, ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 320]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 320], ymm9",
        "vmovdqu ymm0, [rdi + 160]",
        "vpaddw ymm0, ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 352]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 352], ymm9",
        "vmovdqu ymm0, [rdi + 192]",
        "vpaddw ymm0, ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 384]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 384], ymm9",
        "vmovdqu ymm0, [rdi + 224]",
        "vpaddw ymm0, ymm0, [rdi + 256]",
        "vpaddw ymm0, ymm0, [rdi + 288]",
        "vpaddw ymm0, ymm0, [rdi + 320]",
        "vpaddw ymm0, ymm0, [rdi + 352]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 384]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 416]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, [rdi + 448]",
        "vpaddw ymm0, ymm0, ymm11",
        "vpsrlw ymm0, ymm0, 4",
        "vmovdqu ymm10, [rsp + 128]",
        "vmovdqu ymm9, [rsi + 416]",
        "vpblendvb ymm9, ymm9, ymm0, ymm10",
        "vmovdqu [rsi + 416], ymm9",
        "3:",
        "add rsp, 160",
        "vzeroupper",
        "ret",
    );
}

/// Transposes 16 x 16 samples: `dst[c][r] = src[r][c]` (strides in
/// samples).
///
/// # Safety
/// AVX2 must be available; the rows read and written must be valid.
#[unsafe(naked)]
pub unsafe extern "sysv64" fn transpose16(src: *const u16, src_stride: isize, dst: *mut u16, dst_stride: isize) {
    naked_asm!(
        "add rsi, rsi",
        "add rcx, rcx",
        "lea r8, [rsi + rsi * 2]",
        "lea r10, [rcx + rcx * 2]",
        "lea rax, [rdi + 0]",
        "lea r9, [rax + rsi * 8]",
        "vmovdqu xmm0, [rax]",
        "vinserti128 ymm0, ymm0, [r9], 1",
        "vmovdqu xmm1, [rax + rsi]",
        "vinserti128 ymm1, ymm1, [r9 + rsi], 1",
        "vmovdqu xmm2, [rax + rsi * 2]",
        "vinserti128 ymm2, ymm2, [r9 + rsi * 2], 1",
        "vmovdqu xmm3, [rax + r8]",
        "vinserti128 ymm3, ymm3, [r9 + r8], 1",
        "lea rax, [rax + rsi * 4]",
        "lea r9, [r9 + rsi * 4]",
        "vmovdqu xmm4, [rax]",
        "vinserti128 ymm4, ymm4, [r9], 1",
        "vmovdqu xmm5, [rax + rsi]",
        "vinserti128 ymm5, ymm5, [r9 + rsi], 1",
        "vmovdqu xmm6, [rax + rsi * 2]",
        "vinserti128 ymm6, ymm6, [r9 + rsi * 2], 1",
        "vmovdqu xmm7, [rax + r8]",
        "vinserti128 ymm7, ymm7, [r9 + r8], 1",
        "vpunpcklwd ymm8, ymm0, ymm1",
        "vpunpckhwd ymm9, ymm0, ymm1",
        "vpunpcklwd ymm10, ymm2, ymm3",
        "vpunpckhwd ymm11, ymm2, ymm3",
        "vpunpcklwd ymm12, ymm4, ymm5",
        "vpunpckhwd ymm13, ymm4, ymm5",
        "vpunpcklwd ymm14, ymm6, ymm7",
        "vpunpckhwd ymm15, ymm6, ymm7",
        "vpunpckldq ymm0, ymm8, ymm10",
        "vpunpckhdq ymm1, ymm8, ymm10",
        "vpunpckldq ymm2, ymm9, ymm11",
        "vpunpckhdq ymm3, ymm9, ymm11",
        "vpunpckldq ymm4, ymm12, ymm14",
        "vpunpckhdq ymm5, ymm12, ymm14",
        "vpunpckldq ymm6, ymm13, ymm15",
        "vpunpckhdq ymm7, ymm13, ymm15",
        "vpunpcklqdq ymm8, ymm0, ymm4",
        "vpunpckhqdq ymm9, ymm0, ymm4",
        "vpunpcklqdq ymm10, ymm1, ymm5",
        "vpunpckhqdq ymm11, ymm1, ymm5",
        "vpunpcklqdq ymm12, ymm2, ymm6",
        "vpunpckhqdq ymm13, ymm2, ymm6",
        "vpunpcklqdq ymm14, ymm3, ymm7",
        "vpunpckhqdq ymm15, ymm3, ymm7",
        "mov rax, rdx",
        "vmovdqu [rax], ymm8",
        "vmovdqu [rax + rcx], ymm9",
        "vmovdqu [rax + rcx * 2], ymm10",
        "vmovdqu [rax + r10], ymm11",
        "lea rax, [rax + rcx * 4]",
        "vmovdqu [rax], ymm12",
        "vmovdqu [rax + rcx], ymm13",
        "vmovdqu [rax + rcx * 2], ymm14",
        "vmovdqu [rax + r10], ymm15",
        "lea rax, [rdi + 16]",
        "lea r9, [rax + rsi * 8]",
        "vmovdqu xmm0, [rax]",
        "vinserti128 ymm0, ymm0, [r9], 1",
        "vmovdqu xmm1, [rax + rsi]",
        "vinserti128 ymm1, ymm1, [r9 + rsi], 1",
        "vmovdqu xmm2, [rax + rsi * 2]",
        "vinserti128 ymm2, ymm2, [r9 + rsi * 2], 1",
        "vmovdqu xmm3, [rax + r8]",
        "vinserti128 ymm3, ymm3, [r9 + r8], 1",
        "lea rax, [rax + rsi * 4]",
        "lea r9, [r9 + rsi * 4]",
        "vmovdqu xmm4, [rax]",
        "vinserti128 ymm4, ymm4, [r9], 1",
        "vmovdqu xmm5, [rax + rsi]",
        "vinserti128 ymm5, ymm5, [r9 + rsi], 1",
        "vmovdqu xmm6, [rax + rsi * 2]",
        "vinserti128 ymm6, ymm6, [r9 + rsi * 2], 1",
        "vmovdqu xmm7, [rax + r8]",
        "vinserti128 ymm7, ymm7, [r9 + r8], 1",
        "vpunpcklwd ymm8, ymm0, ymm1",
        "vpunpckhwd ymm9, ymm0, ymm1",
        "vpunpcklwd ymm10, ymm2, ymm3",
        "vpunpckhwd ymm11, ymm2, ymm3",
        "vpunpcklwd ymm12, ymm4, ymm5",
        "vpunpckhwd ymm13, ymm4, ymm5",
        "vpunpcklwd ymm14, ymm6, ymm7",
        "vpunpckhwd ymm15, ymm6, ymm7",
        "vpunpckldq ymm0, ymm8, ymm10",
        "vpunpckhdq ymm1, ymm8, ymm10",
        "vpunpckldq ymm2, ymm9, ymm11",
        "vpunpckhdq ymm3, ymm9, ymm11",
        "vpunpckldq ymm4, ymm12, ymm14",
        "vpunpckhdq ymm5, ymm12, ymm14",
        "vpunpckldq ymm6, ymm13, ymm15",
        "vpunpckhdq ymm7, ymm13, ymm15",
        "vpunpcklqdq ymm8, ymm0, ymm4",
        "vpunpckhqdq ymm9, ymm0, ymm4",
        "vpunpcklqdq ymm10, ymm1, ymm5",
        "vpunpckhqdq ymm11, ymm1, ymm5",
        "vpunpcklqdq ymm12, ymm2, ymm6",
        "vpunpckhqdq ymm13, ymm2, ymm6",
        "vpunpcklqdq ymm14, ymm3, ymm7",
        "vpunpckhqdq ymm15, ymm3, ymm7",
        "lea rax, [rdx + rcx * 8]",
        "vmovdqu [rax], ymm8",
        "vmovdqu [rax + rcx], ymm9",
        "vmovdqu [rax + rcx * 2], ymm10",
        "vmovdqu [rax + r10], ymm11",
        "lea rax, [rax + rcx * 4]",
        "vmovdqu [rax], ymm12",
        "vmovdqu [rax + rcx], ymm13",
        "vmovdqu [rax + rcx * 2], ymm14",
        "vmovdqu [rax + r10], ymm15",
        "vzeroupper",
        "ret",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// xorshift: repeatable test data.
    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn mc_matches_plain() {
        if !avx2() {
            return;
        }
        let mut seed = 0x1234_5678_9abc_def0u64;
        let filt: [i16; 8] = [-4, 12, -24, 80, 80, -24, 12, -4];
        for &(w, h, bd) in &[(8, 4, 8), (16, 16, 10), (32, 8, 12), (64, 3, 8), (128, 2, 10)] {
            let stride = w + 20;
            let src: Vec<u16> = (0..stride * (h + 7)).map(|_| (rng(&mut seed) % (1 << bd)) as u16).collect();
            // 12-bit video rounds by 5 first (by 3 it would not fit 16 bits).
            let shifts: &[u64] = if bd == 12 { &[5] } else { &[3, 5] };
            for &shift in shifts {
                let mut want = vec![0i16; w * (h + 7)];
                for y in 0..h + 7 {
                    for x in 0..w {
                        let s: i32 = (0..8).map(|k| src[y * stride + x + k] as i32 * filt[k] as i32).sum();
                        want[y * w + x] = ((s + (1 << (shift - 1))) >> shift) as i16;
                    }
                }
                let mut got = vec![0i16; w * (h + 7)];
                unsafe { mc_h8(src.as_ptr(), stride as isize, got.as_mut_ptr(), w as isize, w, h + 7, filt.as_ptr(), shift) };
                assert_eq!(got, want, "horizontal {w}x{h} {bd}-bit");
                let mut one = vec![0i16; w * h];
                unsafe { mc_h1(src.as_ptr().add(3), stride as isize, one.as_mut_ptr(), w as isize, w, h, shift) };
                for y in 0..h {
                    for x in 0..w {
                        let v = ((src[y * stride + x + 3] as i32 * 128 + (1 << (shift - 1))) >> shift) as i16;
                        assert_eq!(one[y * w + x], v, "whole-sample horizontal");
                    }
                }
                for vshift in [7u64, 11] {
                    let mut vwant = vec![0i32; w * h];
                    for y in 0..h {
                        for x in 0..w {
                            let s: i32 = (0..8).map(|k| want[(y + k) * w + x] as i32 * filt[k] as i32).sum();
                            vwant[y * w + x] = (s + (1 << (vshift - 1))) >> vshift;
                        }
                    }
                    let mut vgot = vec![0i32; w * h];
                    unsafe { mc_v8(want.as_ptr(), w as isize, vgot.as_mut_ptr(), w as isize, w, h, filt.as_ptr(), vshift) };
                    assert_eq!(vgot, vwant, "vertical {w}x{h} {bd}-bit");
                    unsafe { mc_v1(want.as_ptr(), w as isize, vgot.as_mut_ptr(), w as isize, w, h, vshift) };
                    for (k, &g) in vgot.iter().enumerate() {
                        assert_eq!(g, (want[k] as i32 * 128 + (1 << (vshift - 1))) >> vshift, "whole-sample vertical");
                    }
                }
            }
        }
    }

    #[test]
    fn w4_and_dist_match_plain() {
        if !avx2() {
            return;
        }
        let mut seed = 0xfeed_beefu64;
        let filt: [i16; 8] = [0, 2, -6, 126, 8, -2, 0, 0];
        for h in [1usize, 2, 3, 4, 8, 16] {
            let stride = 20;
            let rows = h + 7;
            let src: Vec<u16> = (0..stride * rows).map(|_| (rng(&mut seed) % 1024) as u16).collect();
            let mut want = vec![0i16; 4 * rows];
            for y in 0..rows {
                for x in 0..4 {
                    let s: i32 = (0..8).map(|k| src[y * stride + x + k] as i32 * filt[k] as i32).sum();
                    want[y * 4 + x] = ((s + 4) >> 3) as i16;
                }
            }
            let mut got = vec![0i16; 4 * rows];
            unsafe { mc_h8_w4(src.as_ptr(), stride as isize, got.as_mut_ptr(), rows, filt.as_ptr(), 3) };
            assert_eq!(got, want, "4-wide horizontal, {rows} rows");
            unsafe { mc_h1_w4(src.as_ptr().add(3), stride as isize, got.as_mut_ptr(), rows, 3) };
            for y in 0..rows {
                for x in 0..4 {
                    assert_eq!(got[y * 4 + x] as i32, (src[y * stride + x + 3] as i32 * 128 + 4) >> 3);
                }
            }
            let mut vwant = vec![0i32; 4 * h];
            for y in 0..h {
                for x in 0..4 {
                    let s: i32 = (0..8).map(|k| want[(y + k) * 4 + x] as i32 * filt[k] as i32).sum();
                    vwant[y * 4 + x] = (s + 1024) >> 11;
                }
            }
            let mut vgot = vec![0i32; 4 * h];
            unsafe { mc_v8_w4(want.as_ptr(), vgot.as_mut_ptr(), h, filt.as_ptr(), 11) };
            assert_eq!(vgot, vwant, "4-wide vertical, {h} rows");
            // put_w4, avg_w4 and dist on those values.
            let a: Vec<i32> = (0..4 * h).map(|_| (rng(&mut seed) % 40_000) as i32 - 5_000).collect();
            let b: Vec<i32> = (0..4 * h).map(|_| (rng(&mut seed) % 40_000) as i32 - 5_000).collect();
            let dstride = 9;
            let mut pic = vec![0u16; dstride * h];
            unsafe { put_w4(a.as_ptr(), pic.as_mut_ptr(), dstride as isize, h, 1023) };
            for y in 0..h {
                for x in 0..4 {
                    assert_eq!(pic[y * dstride + x] as i32, a[y * 4 + x].clamp(0, 1023));
                }
            }
            unsafe { avg_w4(a.as_ptr(), b.as_ptr(), pic.as_mut_ptr(), dstride as isize, h, 5, 1023) };
            for y in 0..h {
                for x in 0..4 {
                    let v = ((a[y * 4 + x] + b[y * 4 + x] + 16) >> 5).clamp(0, 1023);
                    assert_eq!(pic[y * dstride + x] as i32, v);
                }
            }
            for w in [4usize, 8, 12, 16] {
                if w * h > a.len() {
                    continue;
                }
                let rows = a.len() / w;
                let mut pic = vec![0u16; 20 * rows];
                let (fwd, bck) = (9i32, 7i32);
                unsafe { dist(a.as_ptr(), b.as_ptr(), pic.as_mut_ptr(), 20, w, rows, fwd as u64 | (bck as u64) << 32, 8, 1023) };
                for y in 0..rows {
                    for x in 0..w {
                        let v = ((a[y * w + x] * fwd + b[y * w + x] * bck + 128) >> 8).clamp(0, 1023);
                        assert_eq!(pic[y * 20 + x] as i32, v, "dist {w}x{rows}");
                    }
                }
            }
        }
    }

    #[test]
    fn put_and_avg_match_plain() {
        if !avx2() {
            return;
        }
        let mut seed = 77u64;
        let (w, h) = (24, 5);
        let stride = 40;
        let a: Vec<i32> = (0..w * h).map(|_| (rng(&mut seed) % 200_000) as i32 - 60_000).collect();
        let b: Vec<i32> = (0..w * h).map(|_| (rng(&mut seed) % 200_000) as i32 - 60_000).collect();
        for max in [255u64, 1023, 4095] {
            let mut got = vec![0u16; stride * h];
            unsafe { put(a.as_ptr(), got.as_mut_ptr(), stride as isize, w, h, max) };
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(got[y * stride + x] as i32, a[y * w + x].clamp(0, max as i32));
                }
            }
            for shift in [1u64, 5] {
                unsafe { avg(a.as_ptr(), b.as_ptr(), got.as_mut_ptr(), stride as isize, w, h, shift, max) };
                for y in 0..h {
                    for x in 0..w {
                        let v = ((a[y * w + x] + b[y * w + x] + (1 << (shift - 1))) >> shift).clamp(0, max as i32);
                        assert_eq!(got[y * stride + x] as i32, v, "avg shift {shift}");
                    }
                }
            }
        }
    }
}
