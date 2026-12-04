//! The desktop's pixel maths, a row at a time: mixing two rows, tinting a
//! row toward a colour, stretching smoothly between pixels, and shrinking
//! squares of pixels to their average (for blurs).
//!
//! Pixels are `u32`s with three 8-bit colour channels in their low 24 bits,
//! in whichever order: every channel is treated alike, and results always
//! have the top 8 bits 0.
//!
//! Each operation comes twice: in [`scalar`], plain Rust, a pixel at a
//! time; and in [`sse`], SSE2 assembly, four pixels at a time. The two give
//! exactly the same pixels, which the tests check. (Assembly, because the
//! kernel is built for a target without SSE, so it never needs to save the
//! vector registers when it switches threads, and the compiler won't use
//! SSE there even for one function.)

#![cfg_attr(not(test), no_std)]

/// Mixes pixel `b` into `a` by `t`, from 0 (all `a`) to 256 (all `b`):
/// each channel `(a * (256 - t) + b * t) >> 8`.
#[inline]
pub fn mix(a: u32, b: u32, t: u32) -> u32 {
    let t = t.min(256);
    let s = 256 - t;
    // Red and blue in one multiplication, green in another.
    let red_blue = (((a & 0xFF00FF) * s + (b & 0xFF00FF) * t) >> 8) & 0xFF00FF;
    let green = (((a & 0x00FF00) * s + (b & 0x00FF00) * t) >> 8) & 0x00FF00;
    red_blue | green
}

/// Blends `a` toward `color` by `amount`, from 0 (all `a`) to 255 (all
/// `color`): each channel `(a * (255 - amount) + color * amount) / 255`.
#[inline]
pub fn blend(a: u32, color: u32, amount: u8) -> u32 {
    let (amount, keep) = (amount as u32, 255 - amount as u32);
    let channel = |shift: u32| ((a >> shift & 0xFF) * keep + (color >> shift & 0xFF) * amount) / 255 << shift;
    channel(0) | channel(8) | channel(16)
}

/// How many whole `factor` by `factor` squares, side by side, `shrink` can
/// read from `area` (rows `stride` apart), up to `wanted`.
fn cells(wanted: usize, area: usize, stride: usize, factor: usize) -> usize {
    if factor == 0 {
        return 0;
    }
    let Some(rest) = (factor - 1).checked_mul(stride).and_then(|above| area.checked_sub(above)) else {
        return 0;
    };
    wanted.min(rest / factor)
}

/// The average of the `factor` by `factor` square at column `x` of `area`.
fn average(area: &[u32], stride: usize, x: usize, factor: usize) -> u32 {
    let (mut a, mut b, mut c) = (0u32, 0u32, 0u32);
    for row in 0..factor {
        for &pixel in &area[row * stride + x..][..factor] {
            (a, b, c) = (a + (pixel & 0xFF), b + (pixel >> 8 & 0xFF), c + (pixel >> 16 & 0xFF));
        }
    }
    let count = (factor * factor) as u32;
    a / count | (b / count) << 8 | (c / count) << 16
}

/// The biggest radius `sse::blur_columns` handles itself (bigger ones go
/// the plain way): for windows of up to 15 pixels, dividing by the size
/// with a multiplication is exact.
const MAX_SSE_RADIUS: usize = 7;

/// Whether a `width` by `height` picture fits in both `dst` and `src`.
fn picture_fits(dst: usize, src: usize, width: usize, height: usize) -> bool {
    width.checked_mul(height).is_some_and(|n| n > 0 && dst >= n && src >= n)
}

/// Box blurs the `columns` of a `width` by `height` picture, down: each
/// pixel of `dst` becomes the average of those in `src` within `radius`
/// above and below it (the ends repeat beyond the edges).
fn blur_column_range(dst: &mut [u32], src: &[u32], width: usize, height: usize, radius: usize, columns: core::ops::Range<usize>) {
    let (r, last, size) = (radius as isize, height as isize - 1, 2 * radius as u32 + 1);
    let at = |x: usize, y: isize| src[y.clamp(0, last) as usize * width + x];
    for x in columns {
        let (mut a, mut b, mut c) = (0u32, 0u32, 0u32);
        for y in -r..=r {
            let pixel = at(x, y);
            (a, b, c) = (a + (pixel & 0xFF), b + (pixel >> 8 & 0xFF), c + (pixel >> 16 & 0xFF));
        }
        for y in 0..height as isize {
            dst[y as usize * width + x] = a / size | (b / size) << 8 | (c / size) << 16;
            let (add, drop) = (at(x, y + r + 1), at(x, y - r));
            a = a + (add & 0xFF) - (drop & 0xFF);
            b = b + (add >> 8 & 0xFF) - (drop >> 8 & 0xFF);
            c = c + (add >> 16 & 0xFF) - (drop >> 16 & 0xFF);
        }
    }
}

/// Plain Rust, a pixel at a time. Rows of different lengths are handled up
/// to the shortest.
pub mod scalar {
    use super::{blend, mix};

    /// `out = mix(a, b, t)`, pixel by pixel.
    pub fn mix_rows(out: &mut [u32], a: &[u32], b: &[u32], t: u32) {
        for ((out, &a), &b) in out.iter_mut().zip(a).zip(b) {
            *out = mix(a, b, t);
        }
    }

    /// `dst = mix(dst, src, t)`, pixel by pixel.
    pub fn mix_into(dst: &mut [u32], src: &[u32], t: u32) {
        for (dst, &src) in dst.iter_mut().zip(src) {
            *dst = mix(*dst, src, t);
        }
    }

    /// `out = mix(a, b, weight)`, each pixel with its own weight (up to 256).
    pub fn lerp_rows(out: &mut [u32], a: &[u32], b: &[u32], weights: &[u16]) {
        for (((out, &a), &b), &weight) in out.iter_mut().zip(a).zip(b).zip(weights) {
            *out = mix(a, b, weight as u32);
        }
    }

    /// `dst = mix(dst, color, t)`; `color` 0 darkens.
    pub fn mix_color(dst: &mut [u32], color: u32, t: u32) {
        for dst in dst {
            *dst = mix(*dst, color, t);
        }
    }

    /// `dst = blend(dst, color, amount)`.
    pub fn blend_color(dst: &mut [u32], color: u32, amount: u8) {
        for dst in dst {
            *dst = blend(*dst, color, amount);
        }
    }

    /// Each pixel of `out` becomes the average of a `factor` by `factor`
    /// square of `area`, whose rows are `stride` pixels apart: the first
    /// square at its start, the rest side by side to its right. Only as
    /// many as `area` holds whole are done.
    pub fn shrink(out: &mut [u32], area: &[u32], stride: usize, factor: usize) {
        let cells = super::cells(out.len(), area.len(), stride, factor);
        for (i, out) in out[..cells].iter_mut().enumerate() {
            *out = super::average(area, stride, i * factor, factor);
        }
    }

    /// Box blurs a `width` by `height` picture down its columns, from
    /// `src` into `dst`: each pixel becomes the average of those within
    /// `radius` above and below it (the ends repeat beyond the edges).
    /// Nothing is done unless both hold the whole picture.
    pub fn blur_columns(dst: &mut [u32], src: &[u32], width: usize, height: usize, radius: usize) {
        if super::picture_fits(dst.len(), src.len(), width, height) {
            super::blur_column_range(dst, src, width, height, radius, 0..width);
        }
    }
}

/// The same as [`scalar`], in SSE2 assembly, four pixels at a time.
///
/// # Safety
///
/// For every function here: SSE must be turned on (CR4.OSFXSR), and
/// nothing else may use the vector registers on this core until the call
/// returns. In a kernel that doesn't save them when it switches threads,
/// that means calling with interrupts off. Each routine zeroes every
/// vector register before it returns, so no pixels are left behind in
/// them.
#[cfg(target_arch = "x86_64")]
pub mod sse {
    use super::scalar;

    unsafe extern "sysv64" {
        fn genesis_gfx_mix_rows(out: *mut u32, a: *const u32, b: *const u32, blocks: usize, t: u32);
        fn genesis_gfx_lerp_rows(out: *mut u32, a: *const u32, b: *const u32, weights: *const u16, blocks: usize);
        fn genesis_gfx_mix_color(dst: *mut u32, blocks: usize, color: u32, t: u32);
        fn genesis_gfx_blend_color(dst: *mut u32, blocks: usize, color: u32, amount: u32);
        fn genesis_gfx_shrink4(out: *mut u32, area: *const u32, stride: usize, cells: usize);
        fn genesis_gfx_shrink8(out: *mut u32, area: *const u32, stride: usize, cells: usize);
        fn genesis_gfx_blur_column4(dst: *mut u32, src: *const u32, stride: usize, height: usize, radius: usize, reciprocal: u32);
    }

    /// See [`scalar::mix_rows`].
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn mix_rows(out: &mut [u32], a: &[u32], b: &[u32], t: u32) {
        let n = out.len().min(a.len()).min(b.len());
        // SAFETY: each pointer has `n` pixels, and the routine reads and
        // writes the first `n / 4 * 4`.
        unsafe { genesis_gfx_mix_rows(out.as_mut_ptr(), a.as_ptr(), b.as_ptr(), n / 4, t.min(256)) };
        let done = n / 4 * 4;
        scalar::mix_rows(&mut out[done..n], &a[done..n], &b[done..n], t);
    }

    /// See [`scalar::mix_into`].
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn mix_into(dst: &mut [u32], src: &[u32], t: u32) {
        let n = dst.len().min(src.len());
        let dst_pointer = dst.as_mut_ptr();
        // SAFETY: as in `mix_rows`; the routine reads each group of four
        // before writing it, so `out` may be `a`.
        unsafe { genesis_gfx_mix_rows(dst_pointer, dst_pointer, src.as_ptr(), n / 4, t.min(256)) };
        let done = n / 4 * 4;
        scalar::mix_into(&mut dst[done..n], &src[done..n], t);
    }

    /// See [`scalar::lerp_rows`].
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn lerp_rows(out: &mut [u32], a: &[u32], b: &[u32], weights: &[u16]) {
        let n = out.len().min(a.len()).min(b.len()).min(weights.len());
        // SAFETY: as in `mix_rows`, with `weights` too.
        unsafe { genesis_gfx_lerp_rows(out.as_mut_ptr(), a.as_ptr(), b.as_ptr(), weights.as_ptr(), n / 4) };
        let done = n / 4 * 4;
        scalar::lerp_rows(&mut out[done..n], &a[done..n], &b[done..n], &weights[done..n]);
    }

    /// See [`scalar::mix_color`].
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn mix_color(dst: &mut [u32], color: u32, t: u32) {
        let n = dst.len();
        // SAFETY: as in `mix_rows`.
        unsafe { genesis_gfx_mix_color(dst.as_mut_ptr(), n / 4, color, t.min(256)) };
        scalar::mix_color(&mut dst[n / 4 * 4..], color, t);
    }

    /// See [`scalar::blend_color`].
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn blend_color(dst: &mut [u32], color: u32, amount: u8) {
        let n = dst.len();
        // SAFETY: as in `mix_rows`.
        unsafe { genesis_gfx_blend_color(dst.as_mut_ptr(), n / 4, color, amount as u32) };
        scalar::blend_color(&mut dst[n / 4 * 4..], color, amount);
    }

    /// See [`scalar::shrink`]. Squares of 4 and 8 are done four channels
    /// at a time; other sizes in plain Rust.
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn shrink(out: &mut [u32], area: &[u32], stride: usize, factor: usize) {
        let cells = super::cells(out.len(), area.len(), stride, factor);
        // SAFETY: `cells` squares fit in `area`: the last one ends at
        // `(factor - 1) * stride + cells * factor`, at most its length.
        match factor {
            4 => unsafe { genesis_gfx_shrink4(out.as_mut_ptr(), area.as_ptr(), stride, cells) },
            8 => unsafe { genesis_gfx_shrink8(out.as_mut_ptr(), area.as_ptr(), stride, cells) },
            _ => scalar::shrink(out, area, stride, factor),
        }
    }

    /// See [`scalar::blur_columns`]. Four columns go at a time, for a
    /// radius of 1 to 7; others go the plain way.
    ///
    /// # Safety
    /// See the [module](self).
    pub unsafe fn blur_columns(dst: &mut [u32], src: &[u32], width: usize, height: usize, radius: usize) {
        if !super::picture_fits(dst.len(), src.len(), width, height) {
            return;
        }
        if !(1..=super::MAX_SSE_RADIUS).contains(&radius) {
            return scalar::blur_columns(dst, src, width, height, radius);
        }
        let reciprocal = (65536 / (2 * radius + 1) + 1) as u32;
        let groups = width / 4;
        for group in 0..groups {
            // SAFETY: both hold `height` rows of `width` pixels, and the
            // routine reads and writes columns `4 * group` to `4 * group + 3`
            // of each.
            unsafe { genesis_gfx_blur_column4(dst.as_mut_ptr().add(4 * group), src.as_ptr().add(4 * group), width, height, radius, reciprocal) };
        }
        super::blur_column_range(dst, src, width, height, radius, 4 * groups..width);
    }

    // Each routine follows the System V calling convention (arguments in
    // rdi, rsi, rdx, rcx, r8), handles whole groups of four pixels, and
    // leaves through `genesis_gfx_wipe`, which zeroes the vector registers.
    //
    // A pixel's four bytes widen to four 16-bit lanes (`punpck*bw` with
    // zero), so one register holds two pixels. Mixing by t: a * (256 - t) +
    // b * t is at most 255 * 256, which fits in 16 bits, so `pmullw` and
    // `paddw` are exact; `psrlw 8` then gives each channel, and `pand` with
    // 0x00FFFFFF clears the top byte. (Labels avoid 0 and 1: "1b" would read
    // as a binary number.)
    core::arch::global_asm!(
        // mix_rows(out, a, b, blocks, t): out = mix(a, b, t).
        ".globl genesis_gfx_mix_rows",
        "genesis_gfx_mix_rows:",
        "pxor xmm7, xmm7",
        "movd xmm6, r8d",
        "pshuflw xmm6, xmm6, 0",
        "punpcklqdq xmm6, xmm6", // t in all eight lanes
        "pcmpeqw xmm5, xmm5",
        "psrlw xmm5, 15",
        "psllw xmm5, 8",
        "psubw xmm5, xmm6", // 256 - t
        "pcmpeqd xmm4, xmm4",
        "psrld xmm4, 8", // 0x00FFFFFF in each pixel
        "test rcx, rcx",
        "jz genesis_gfx_wipe",
        "2:",
        "movdqu xmm0, [rsi]",
        "movdqu xmm1, [rdx]",
        "movdqa xmm2, xmm0",
        "movdqa xmm3, xmm1",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm2, xmm7",
        "punpcklbw xmm1, xmm7",
        "punpckhbw xmm3, xmm7",
        "pmullw xmm0, xmm5",
        "pmullw xmm2, xmm5",
        "pmullw xmm1, xmm6",
        "pmullw xmm3, xmm6",
        "paddw xmm0, xmm1",
        "paddw xmm2, xmm3",
        "psrlw xmm0, 8",
        "psrlw xmm2, 8",
        "packuswb xmm0, xmm2",
        "pand xmm0, xmm4",
        "movdqu [rdi], xmm0",
        "add rsi, 16",
        "add rdx, 16",
        "add rdi, 16",
        "dec rcx",
        "jnz 2b",
        "jmp genesis_gfx_wipe",
        //
        // lerp_rows(out, a, b, weights, blocks): out = mix(a, b, weight),
        // each pixel its own 16-bit weight.
        ".globl genesis_gfx_lerp_rows",
        "genesis_gfx_lerp_rows:",
        "pxor xmm7, xmm7",
        "pcmpeqw xmm5, xmm5",
        "psrlw xmm5, 15",
        "psllw xmm5, 8", // 256 in all eight lanes
        "pcmpeqd xmm4, xmm4",
        "psrld xmm4, 8",
        "test r8, r8",
        "jz genesis_gfx_wipe",
        "2:",
        "movq xmm6, qword ptr [rcx]", // four weights
        "movdqa xmm11, xmm6",
        "psubusw xmm11, xmm5",
        "psubw xmm6, xmm11", // each at most 256, as `mix` does
        "punpcklwd xmm6, xmm6",
        "movdqa xmm3, xmm6",
        "punpckldq xmm6, xmm6", // pixel 0's weight four times, then pixel 1's
        "punpckhdq xmm3, xmm3", // pixels 2 and 3
        "movdqu xmm0, [rsi]",
        "movdqu xmm1, [rdx]",
        "movdqa xmm2, xmm0",
        "movdqa xmm8, xmm1",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm2, xmm7",
        "punpcklbw xmm1, xmm7",
        "punpckhbw xmm8, xmm7",
        "movdqa xmm9, xmm5",
        "movdqa xmm10, xmm5",
        "psubw xmm9, xmm6",
        "psubw xmm10, xmm3",
        "pmullw xmm0, xmm9",
        "pmullw xmm2, xmm10",
        "pmullw xmm1, xmm6",
        "pmullw xmm8, xmm3",
        "paddw xmm0, xmm1",
        "paddw xmm2, xmm8",
        "psrlw xmm0, 8",
        "psrlw xmm2, 8",
        "packuswb xmm0, xmm2",
        "pand xmm0, xmm4",
        "movdqu [rdi], xmm0",
        "add rsi, 16",
        "add rdx, 16",
        "add rdi, 16",
        "add rcx, 8",
        "dec r8",
        "jnz 2b",
        "jmp genesis_gfx_wipe",
        //
        // mix_color(dst, blocks, color, t): dst = mix(dst, color, t).
        ".globl genesis_gfx_mix_color",
        "genesis_gfx_mix_color:",
        "pxor xmm7, xmm7",
        "movd xmm6, ecx",
        "pshuflw xmm6, xmm6, 0",
        "punpcklqdq xmm6, xmm6",
        "pcmpeqw xmm5, xmm5",
        "psrlw xmm5, 15",
        "psllw xmm5, 8",
        "psubw xmm5, xmm6", // 256 - t
        "movd xmm3, edx",
        "pshufd xmm3, xmm3, 0",
        "punpcklbw xmm3, xmm7",
        "pmullw xmm3, xmm6", // color * t, worked out once
        "pcmpeqd xmm4, xmm4",
        "psrld xmm4, 8",
        "test rsi, rsi",
        "jz genesis_gfx_wipe",
        "2:",
        "movdqu xmm0, [rdi]",
        "movdqa xmm2, xmm0",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm2, xmm7",
        "pmullw xmm0, xmm5",
        "pmullw xmm2, xmm5",
        "paddw xmm0, xmm3",
        "paddw xmm2, xmm3",
        "psrlw xmm0, 8",
        "psrlw xmm2, 8",
        "packuswb xmm0, xmm2",
        "pand xmm0, xmm4",
        "movdqu [rdi], xmm0",
        "add rdi, 16",
        "dec rsi",
        "jnz 2b",
        "jmp genesis_gfx_wipe",
        //
        // blend_color(dst, blocks, color, amount): dst = blend(dst, color,
        // amount). x = d * (255 - amount) + color * amount is at most
        // 255 * 255, and x / 255 = (x + 1 + (x >> 8)) >> 8 for every such x
        // (the tests check them all), all within 16 bits.
        ".globl genesis_gfx_blend_color",
        "genesis_gfx_blend_color:",
        "pxor xmm7, xmm7",
        "movd xmm6, ecx",
        "pshuflw xmm6, xmm6, 0",
        "punpcklqdq xmm6, xmm6", // amount
        "pcmpeqw xmm1, xmm1",
        "psrlw xmm1, 15", // 1
        "pcmpeqw xmm5, xmm5",
        "psrlw xmm5, 8",
        "psubw xmm5, xmm6", // 255 - amount
        "movd xmm3, edx",
        "pshufd xmm3, xmm3, 0",
        "punpcklbw xmm3, xmm7",
        "pmullw xmm3, xmm6", // color * amount
        "pcmpeqd xmm4, xmm4",
        "psrld xmm4, 8",
        "test rsi, rsi",
        "jz genesis_gfx_wipe",
        "2:",
        "movdqu xmm0, [rdi]",
        "movdqa xmm2, xmm0",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm2, xmm7",
        "pmullw xmm0, xmm5",
        "pmullw xmm2, xmm5",
        "paddw xmm0, xmm3", // x
        "paddw xmm2, xmm3",
        "movdqa xmm8, xmm0",
        "movdqa xmm9, xmm2",
        "psrlw xmm8, 8",
        "psrlw xmm9, 8",
        "paddw xmm0, xmm8",
        "paddw xmm2, xmm9",
        "paddw xmm0, xmm1",
        "paddw xmm2, xmm1",
        "psrlw xmm0, 8",
        "psrlw xmm2, 8",
        "packuswb xmm0, xmm2",
        "pand xmm0, xmm4",
        "movdqu [rdi], xmm0",
        "add rdi, 16",
        "dec rsi",
        "jnz 2b",
        "jmp genesis_gfx_wipe",
        //
        // shrink4(out, area, stride, cells): each out pixel the average of
        // a 4 by 4 square. Each row's four pixels widen into two registers,
        // added together (pixels 0 + 2 and 1 + 3); the two halves of the
        // total then add to the square's sums (at most 16 * 255), and
        // `psrlw 4` divides by 16.
        ".globl genesis_gfx_shrink4",
        "genesis_gfx_shrink4:",
        "pxor xmm7, xmm7",
        "shl rdx, 2", // stride in bytes
        "lea r8, [rdx + rdx * 2]",
        "test rcx, rcx",
        "jz genesis_gfx_wipe",
        "2:",
        "movdqu xmm0, [rsi]",
        "movdqu xmm1, [rsi + rdx]",
        "movdqu xmm2, [rsi + rdx * 2]",
        "movdqu xmm3, [rsi + r8]",
        "movdqa xmm4, xmm0",
        "punpcklbw xmm4, xmm7",
        "punpckhbw xmm0, xmm7",
        "paddw xmm4, xmm0",
        "movdqa xmm5, xmm1",
        "punpcklbw xmm5, xmm7",
        "punpckhbw xmm1, xmm7",
        "paddw xmm4, xmm5",
        "paddw xmm4, xmm1",
        "movdqa xmm5, xmm2",
        "punpcklbw xmm5, xmm7",
        "punpckhbw xmm2, xmm7",
        "paddw xmm4, xmm5",
        "paddw xmm4, xmm2",
        "movdqa xmm5, xmm3",
        "punpcklbw xmm5, xmm7",
        "punpckhbw xmm3, xmm7",
        "paddw xmm4, xmm5",
        "paddw xmm4, xmm3",
        "movdqa xmm5, xmm4",
        "psrldq xmm5, 8",
        "paddw xmm4, xmm5",
        "psrlw xmm4, 4",
        "packuswb xmm4, xmm4",
        "movd eax, xmm4",
        "and eax, 0xFFFFFF",
        "mov dword ptr [rdi], eax",
        "add rsi, 16",
        "add rdi, 4",
        "dec rcx",
        "jnz 2b",
        "jmp genesis_gfx_wipe",
        //
        // shrink8(out, area, stride, cells): the same for 8 by 8 squares
        // (sums at most 64 * 255), a row of eight at a time.
        ".globl genesis_gfx_shrink8",
        "genesis_gfx_shrink8:",
        "pxor xmm7, xmm7",
        "shl rdx, 2",
        "test rcx, rcx",
        "jz genesis_gfx_wipe",
        "2:",
        "pxor xmm4, xmm4",
        "mov r9, rsi",
        "mov r10d, 8",
        "3:",
        "movdqu xmm0, [r9]",
        "movdqu xmm1, [r9 + 16]",
        "movdqa xmm2, xmm0",
        "punpcklbw xmm2, xmm7",
        "punpckhbw xmm0, xmm7",
        "paddw xmm4, xmm2",
        "paddw xmm4, xmm0",
        "movdqa xmm3, xmm1",
        "punpcklbw xmm3, xmm7",
        "punpckhbw xmm1, xmm7",
        "paddw xmm4, xmm3",
        "paddw xmm4, xmm1",
        "add r9, rdx",
        "dec r10d",
        "jnz 3b",
        "movdqa xmm5, xmm4",
        "psrldq xmm5, 8",
        "paddw xmm4, xmm5",
        "psrlw xmm4, 6",
        "packuswb xmm4, xmm4",
        "movd eax, xmm4",
        "and eax, 0xFFFFFF",
        "mov dword ptr [rdi], eax",
        "add rsi, 32",
        "add rdi, 4",
        "dec rcx",
        "jnz 2b",
        "jmp genesis_gfx_wipe",
        //
        // blur_column4(dst, src, stride, height, radius, reciprocal): box
        // blurs four columns side by side, down. The window's sums (at most
        // 15 * 255) stay in 16 bits; dividing by its size is multiplying by
        // `reciprocal` (65536 / size, rounded up) and keeping the top 16
        // bits (`pmulhuw`), exact for every such sum (the tests check).
        // Rows beyond the top and bottom repeat the first and last.
        ".globl genesis_gfx_blur_column4",
        "genesis_gfx_blur_column4:",
        "pxor xmm7, xmm7",
        "movd xmm6, r9d",
        "pshuflw xmm6, xmm6, 0",
        "punpcklqdq xmm6, xmm6", // the reciprocal in all eight lanes
        "pcmpeqd xmm3, xmm3",
        "psrld xmm3, 8",
        "shl rdx, 2", // stride in bytes
        "test rcx, rcx",
        "jz genesis_gfx_wipe",
        "pxor xmm4, xmm4", // the window's sums: columns 0 and 1...
        "pxor xmm5, xmm5", // ...and 2 and 3
        "mov r10, r8",
        "neg r10",
        "2:", // rows -radius to radius, each kept between 0 and height - 1
        "mov rax, r10",
        "xor r11d, r11d",
        "test rax, rax",
        "cmovs rax, r11",
        "lea r11, [rcx - 1]",
        "cmp rax, r11",
        "cmovg rax, r11",
        "imul rax, rdx",
        "movdqu xmm0, [rsi + rax]",
        "movdqa xmm1, xmm0",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm1, xmm7",
        "paddw xmm4, xmm0",
        "paddw xmm5, xmm1",
        "inc r10",
        "cmp r10, r8",
        "jle 2b",
        "xor r10d, r10d",
        "3:", // each row y: write the average, then move the window down
        "movdqa xmm0, xmm4",
        "movdqa xmm1, xmm5",
        "pmulhuw xmm0, xmm6",
        "pmulhuw xmm1, xmm6",
        "packuswb xmm0, xmm1",
        "pand xmm0, xmm3",
        "mov rax, r10",
        "imul rax, rdx",
        "movdqu [rdi + rax], xmm0",
        "lea rax, [r10 + r8 + 1]", // add row y + radius + 1...
        "lea r11, [rcx - 1]",
        "cmp rax, r11",
        "cmovg rax, r11",
        "imul rax, rdx",
        "movdqu xmm0, [rsi + rax]",
        "movdqa xmm1, xmm0",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm1, xmm7",
        "paddw xmm4, xmm0",
        "paddw xmm5, xmm1",
        "xor r11d, r11d", // ...and take away row y - radius
        "mov rax, r10",
        "sub rax, r8",
        "cmovs rax, r11",
        "imul rax, rdx",
        "movdqu xmm0, [rsi + rax]",
        "movdqa xmm1, xmm0",
        "punpcklbw xmm0, xmm7",
        "punpckhbw xmm1, xmm7",
        "psubw xmm4, xmm0",
        "psubw xmm5, xmm1",
        "inc r10",
        "cmp r10, rcx",
        "jb 3b",
        "jmp genesis_gfx_wipe",
        //
        // Every routine leaves through here: no pixels stay in the vector
        // registers for whatever runs next.
        "genesis_gfx_wipe:",
        "pxor xmm0, xmm0",
        "pxor xmm1, xmm1",
        "pxor xmm2, xmm2",
        "pxor xmm3, xmm3",
        "pxor xmm4, xmm4",
        "pxor xmm5, xmm5",
        "pxor xmm6, xmm6",
        "pxor xmm7, xmm7",
        "pxor xmm8, xmm8",
        "pxor xmm9, xmm9",
        "pxor xmm10, xmm10",
        "pxor xmm11, xmm11",
        "pxor xmm12, xmm12",
        "pxor xmm13, xmm13",
        "pxor xmm14, xmm14",
        "pxor xmm15, xmm15",
        "ret",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small, repeatable source of random numbers.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        /// Pixels with junk in their top bytes, which must not matter.
        fn pixels(&mut self, n: usize) -> Vec<u32> {
            (0..n).map(|_| self.next() as u32).collect()
        }
    }

    /// Amounts worth trying: the ends, the middle, beyond, and random.
    fn amounts(random: &mut Random) -> Vec<u32> {
        let mut amounts = vec![0, 1, 2, 127, 128, 129, 254, 255, 256, 257, 300, 1000, u32::MAX];
        amounts.extend((0..8).map(|_| random.below(257) as u32));
        amounts
    }

    /// Runs `check` for rows of every length from 0 to 41. (Each check works
    /// in a longer buffer, to see nothing past the row is touched.)
    fn rows(seed: u64, mut check: impl FnMut(&mut Random, usize)) {
        let mut random = Random(seed);
        for n in 0..42 {
            check(&mut random, n);
        }
    }

    #[test]
    fn mix_is_each_channel_mixed() {
        let mut random = Random(1);
        for _ in 0..10_000 {
            let (a, b, t) = (random.next() as u32, random.next() as u32, random.below(257) as u32);
            let channel = |shift: u32| ((a >> shift & 0xFF) * (256 - t) + (b >> shift & 0xFF) * t) >> 8 << shift;
            assert_eq!(mix(a, b, t), channel(0) | channel(8) | channel(16));
        }
    }

    #[test]
    fn dividing_by_255_with_shifts_is_exact() {
        for x in 0..=255u32 * 255 {
            assert_eq!((x + 1 + (x >> 8)) >> 8, x / 255, "x = {x}");
        }
    }

    #[test]
    fn mix_rows_matches() {
        rows(2, |random, n| {
            let (a, b) = (random.pixels(n), random.pixels(n));
            for t in amounts(random) {
                let mut expected = random.pixels(n + 3);
                let mut got = expected.clone();
                scalar::mix_rows(&mut expected[..n], &a, &b, t);
                unsafe { sse::mix_rows(&mut got[..n], &a, &b, t) };
                assert_eq!(got, expected, "n = {n}, t = {t}");
            }
        });
    }

    #[test]
    fn mix_into_matches() {
        rows(3, |random, n| {
            let source = random.pixels(n);
            for t in amounts(random) {
                let mut expected = random.pixels(n + 3);
                let mut got = expected.clone();
                scalar::mix_into(&mut expected[..n], &source, t);
                unsafe { sse::mix_into(&mut got[..n], &source, t) };
                assert_eq!(got, expected, "n = {n}, t = {t}");
            }
        });
    }

    #[test]
    fn lerp_rows_matches() {
        rows(4, |random, n| {
            let (a, b) = (random.pixels(n), random.pixels(n));
            for round in 0..20 {
                // Mostly proper weights, sometimes anything at all.
                let weights: Vec<u16> =
                    (0..n).map(|_| if round % 4 == 3 { random.next() as u16 } else { random.below(257) as u16 }).collect();
                let mut expected = random.pixels(n + 3);
                let mut got = expected.clone();
                scalar::lerp_rows(&mut expected[..n], &a, &b, &weights);
                unsafe { sse::lerp_rows(&mut got[..n], &a, &b, &weights) };
                assert_eq!(got, expected, "n = {n}, weights = {weights:?}");
            }
        });
    }

    #[test]
    fn mix_color_matches() {
        rows(5, |random, n| {
            for t in amounts(random) {
                let color = random.next() as u32;
                let mut expected = random.pixels(n + 3);
                let mut got = expected.clone();
                scalar::mix_color(&mut expected[..n], color, t);
                unsafe { sse::mix_color(&mut got[..n], color, t) };
                assert_eq!(got, expected, "n = {n}, t = {t}");
            }
        });
    }

    #[test]
    fn blend_color_matches() {
        rows(6, |random, n| {
            let extra: Vec<u8> = (0..8).map(|_| random.below(256) as u8).collect();
            for amount in [0, 1, 2, 127, 128, 254, 255].into_iter().chain(extra) {
                let color = random.next() as u32;
                let mut expected = random.pixels(n + 3);
                let mut got = expected.clone();
                scalar::blend_color(&mut expected[..n], color, amount);
                unsafe { sse::blend_color(&mut got[..n], color, amount) };
                assert_eq!(got, expected, "n = {n}, amount = {amount}");
            }
        });
    }

    #[test]
    fn shrink_matches() {
        let mut random = Random(7);
        for factor in [2, 3, 4, 8] {
            for cells in 0..12 {
                let stride = cells * factor + random.below(9) as usize;
                let spare = random.below(3) as usize;
                let area = random.pixels((factor - 1) * stride + cells * factor + spare);
                let mut expected = random.pixels(cells + 2);
                let mut got = expected.clone();
                scalar::shrink(&mut expected[..cells], &area, stride, factor);
                unsafe { sse::shrink(&mut got[..cells], &area, stride, factor) };
                assert_eq!(got, expected, "factor = {factor}, cells = {cells}");
                // Each is the average of its square.
                for (i, &pixel) in got[..cells].iter().enumerate() {
                    assert_eq!(pixel, average(&area, stride, i * factor, factor));
                }
            }
        }
    }

    #[test]
    fn shrink_stops_where_the_area_does() {
        let area = vec![0x00FF_FFFF; 4 * 10 - 1]; // 4 rows of 10, one short
        let mut out = vec![7; 3];
        unsafe { sse::shrink(&mut out, &area, 10, 4) };
        // Two whole squares fit; the third would need the missing pixel.
        assert_eq!(out, [0x00FF_FFFF, 0x00FF_FFFF, 7]);
        unsafe { sse::shrink(&mut out, &area[..5], 10, 4) };
        assert_eq!(out, [0x00FF_FFFF, 0x00FF_FFFF, 7]);
    }

    #[test]
    fn dividing_by_a_window_with_a_multiplication_is_exact() {
        for radius in 1..=MAX_SSE_RADIUS as u32 {
            let size = 2 * radius + 1;
            let reciprocal = 65536 / size + 1;
            for sum in 0..=255 * size {
                assert_eq!(sum * reciprocal >> 16, sum / size, "radius {radius}, sum {sum}");
            }
        }
    }

    #[test]
    fn blur_columns_matches() {
        let mut random = Random(8);
        for radius in 0..=9 {
            for width in 1..14 {
                let height = 1 + random.below(24) as usize;
                let source = random.pixels(width * height);
                let mut expected = random.pixels(width * height + 2);
                let mut got = expected.clone();
                scalar::blur_columns(&mut expected, &source, width, height, radius);
                unsafe { sse::blur_columns(&mut got, &source, width, height, radius) };
                assert_eq!(got, expected, "radius {radius}, {width} by {height}");
                // Each is the average of its window, the ends repeating.
                for x in 0..width {
                    for y in 0..height {
                        let mut sums = [0u32; 3];
                        for dy in -(radius as isize)..=radius as isize {
                            let pixel = source[(y as isize + dy).clamp(0, height as isize - 1) as usize * width + x];
                            for (channel, sum) in sums.iter_mut().enumerate() {
                                *sum += pixel >> (8 * channel) & 0xFF;
                            }
                        }
                        let size = 2 * radius as u32 + 1;
                        let average = sums[0] / size | (sums[1] / size) << 8 | (sums[2] / size) << 16;
                        assert_eq!(got[y * width + x], average);
                    }
                }
            }
        }
        // Pictures that don't fit are left alone.
        let mut out = vec![5; 6];
        unsafe { sse::blur_columns(&mut out, &[1; 4], 3, 2, 1) };
        assert_eq!(out, [5; 6]);
    }

    #[test]
    fn wholly_white_and_black_stay_so() {
        let white = vec![0x00FF_FFFF; 16];
        let mut out = vec![0; 16];
        for t in [0, 128, 256] {
            unsafe { sse::mix_rows(&mut out, &white, &white, t) };
            assert!(out.iter().all(|&p| p == 0x00FF_FFFF));
        }
        unsafe { sse::mix_color(&mut out, 0, 256) };
        assert!(out.iter().all(|&p| p == 0));
    }
}
