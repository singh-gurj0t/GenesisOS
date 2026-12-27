//! 2-D inverse transforms, added to the prediction: rows first, then
//! columns, rounded and clipped as libvpx does (vp9_idct.c, inv_txfm.c).

use super::simd;
use super::txfm1d::*;
use super::txfm_avx2 as x8;

type Tx1d = fn(&[i32], &mut [i32]);

/// Each transform type's (column, row) 1-D transforms, per size.
const T4: [(Tx1d, Tx1d); 4] = [(idct4, idct4), (iadst4, idct4), (idct4, iadst4), (iadst4, iadst4)];
const T8: [(Tx1d, Tx1d); 4] = [(idct8, idct8), (iadst8, idct8), (idct8, iadst8), (iadst8, iadst8)];
const T16: [(Tx1d, Tx1d); 4] = [(idct16, idct16), (iadst16, idct16), (idct16, iadst16), (iadst16, iadst16)];

/// The same in AVX2, eight transforms at a time.
type Tx8 = unsafe extern "sysv64" fn(*const i32, *mut i32);
const X8: [(Tx8, Tx8); 4] = [
    (x8::idct8_x8, x8::idct8_x8),
    (x8::iadst8_x8, x8::idct8_x8),
    (x8::idct8_x8, x8::iadst8_x8),
    (x8::iadst8_x8, x8::iadst8_x8),
];
const X16: [(Tx8, Tx8); 4] = [
    (x8::idct16_x8, x8::idct16_x8),
    (x8::iadst16_x8, x8::idct16_x8),
    (x8::idct16_x8, x8::iadst16_x8),
    (x8::iadst16_x8, x8::iadst16_x8),
];

#[inline(always)]
fn clip_add(d: u8, v: i32) -> u8 {
    (d as i32 + v).clamp(0, 255) as u8
}

/// Inverse-transforms `coefs` (row-major, `4 << tx_size` square) into
/// `dst[at..]`, then clears the coefficients. `eob`: how many were coded;
/// `simd`: whether to use AVX2.
#[allow(clippy::too_many_arguments)]
pub fn inverse(
    coefs: &mut [i32],
    tmp: &mut [i32; 2048],
    dst: &mut [u8],
    at: usize,
    stride: usize,
    tx_size: usize,
    tx_type: usize,
    lossless: bool,
    eob: usize,
    simd: bool,
) {
    if lossless {
        iwht4x4(coefs, dst, at, stride);
        coefs[..16].fill(0);
        return;
    }
    let n = 4 << tx_size;
    let shift = [4, 5, 6, 6][tx_size];
    if eob == 1 && tx_type == 0 {
        // Only the DC coefficient: every pixel gets the same value (libvpx's
        // vpx_idct*_1_add, which gives what the full transform would).
        let dc = coefs[0] as i16 as i64;
        let out = ((dc * 11585 + (1 << 13)) >> 14) as i32 as i64;
        let out = ((out * 11585 + (1 << 13)) >> 14) as i32;
        let add = (out + (1 << (shift - 1))) >> shift;
        if simd {
            assert!(at + (n - 1) * stride + n <= dst.len());
            let (plus, minus) = (add.clamp(0, 255) as u64, (-add).clamp(0, 255) as u64);
            // SAFETY: AVX2 is there; the block is inside `dst` (checked).
            unsafe { simd::add_dc(dst.as_mut_ptr().add(at), stride as isize, n, plus, minus) };
            coefs[0] = 0;
            return;
        }
        for r in 0..n {
            for p in &mut dst[at + r * stride..at + r * stride + n] {
                *p = clip_add(*p, add);
            }
        }
        coefs[0] = 0;
        return;
    }
    if simd && tx_size > 0 {
        return inverse_avx2(coefs, tmp, dst, at, stride, tx_size, tx_type);
    }
    let (cols, rows): (Tx1d, Tx1d) = match tx_size {
        0 => T4[tx_type],
        1 => T8[tx_type],
        2 => T16[tx_type],
        _ => (idct32, idct32),
    };
    let out = &mut tmp[..n * n];
    // Rows (all-zero rows transform to zeros).
    for r in 0..n {
        let row = &coefs[r * n..r * n + n];
        if (r > 0 && eob == 1) || row.iter().all(|&c| c == 0) {
            out[r * n..r * n + n].fill(0);
            continue;
        }
        rows(row, &mut out[r * n..r * n + n]);
    }
    let mut tin = [0i32; 32];
    let mut tout = [0i32; 32];
    let round = 1 << (shift - 1);
    for c in 0..n {
        for r in 0..n {
            tin[r] = out[r * n + c];
        }
        cols(&tin[..n], &mut tout[..n]);
        for r in 0..n {
            let p = &mut dst[at + r * stride + c];
            *p = clip_add(*p, (tout[r] + round) >> shift);
        }
    }
    coefs[..n * n].fill(0);
}

/// `inverse` for 8x8 and up with AVX2. Rows are transformed 8 at a time:
/// the coefficients are transposed so that 8 rows lie as 8 columns, which
/// the 1-D functions take (each vector a row of the block apart); the
/// result is transposed back, the columns transformed the same way in
/// place, and the block added to the picture. Groups of 8 rows with no
/// coefficients transform to zeros and are skipped.
fn inverse_avx2(coefs: &mut [i32], tmp: &mut [i32; 2048], dst: &mut [u8], at: usize, stride: usize, tx_size: usize, tx_type: usize) {
    let n = 4 << tx_size;
    let shift = [4, 5, 6, 6][tx_size];
    let (cols, rows) = match tx_size {
        1 => X8[tx_type],
        2 => X16[tx_type],
        _ => (x8::idct32_x8 as Tx8, x8::idct32_x8 as Tx8),
    };
    assert!(coefs.len() >= n * n && at + (n - 1) * stride + n <= dst.len());
    let groups = n / 8;
    let row = 4 * n as isize;
    let (t, u) = tmp.split_at_mut(1024);
    let (c, t, u) = (coefs.as_mut_ptr(), t.as_mut_ptr(), u.as_mut_ptr());
    // SAFETY: AVX2 is there (the caller checked); every block touched lies
    // within the n by n block of `coefs`, `t` or `u` (n * n <= 1024), and
    // the picture's block within `dst` (checked).
    unsafe {
        let mut coded = 0u32;
        for g in 0..groups {
            // Rows 8g..8g + 8: n vectors of 8.
            if simd::nonzero(c.add(8 * g * n), n) == 0 {
                continue;
            }
            coded |= 1 << g;
            for k in 0..groups {
                simd::transpose_i32(c.add(8 * g * n + 8 * k), row, t.add(8 * k * n + 8 * g), row);
            }
            rows(t.add(8 * g), u.add(8 * g));
        }
        // Back into rows, in `t`.
        for g in 0..groups {
            if coded & 1 << g == 0 {
                core::ptr::write_bytes(t.add(8 * g * n), 0, 8 * n);
                continue;
            }
            for k in 0..groups {
                simd::transpose_i32(u.add(8 * k * n + 8 * g), row, t.add(8 * g * n + 8 * k), row);
            }
        }
        for g in 0..groups {
            cols(t.add(8 * g), t.add(8 * g));
        }
        simd::add_block(t, dst.as_mut_ptr().add(at), stride as isize, n, shift);
        for g in 0..groups {
            if coded & 1 << g != 0 {
                core::ptr::write_bytes(c.add(8 * g * n), 0, 8 * n);
            }
        }
    }
}

/// The 4x4 Walsh-Hadamard transform of lossless frames.
fn iwht4x4(input: &[i32], dst: &mut [u8], at: usize, stride: usize) {
    let mut out = [0i32; 16];
    for i in 0..4 {
        let ip = &input[i * 4..];
        let mut a1 = ip[0] >> 2;
        let mut c1 = ip[1] >> 2;
        let mut d1 = ip[2] >> 2;
        let mut b1 = ip[3] >> 2;
        a1 += c1;
        d1 -= b1;
        let e1 = (a1 - d1) >> 1;
        b1 = e1 - b1;
        c1 = e1 - c1;
        a1 -= b1;
        d1 += c1;
        out[i * 4..i * 4 + 4].copy_from_slice(&[a1, b1, c1, d1]);
    }
    for i in 0..4 {
        let mut a1 = out[i];
        let mut c1 = out[4 + i];
        let mut d1 = out[8 + i];
        let mut b1 = out[12 + i];
        a1 += c1;
        d1 -= b1;
        let e1 = (a1 - d1) >> 1;
        b1 = e1 - b1;
        c1 = e1 - c1;
        a1 -= b1;
        d1 += c1;
        for (r, v) in [a1, b1, c1, d1].into_iter().enumerate() {
            let p = &mut dst[at + r * stride + i];
            *p = clip_add(*p, v);
        }
    }
}
