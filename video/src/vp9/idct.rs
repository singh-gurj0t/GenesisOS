//! 2-D inverse transforms, added to the prediction: rows first, then
//! columns, rounded and clipped as libvpx does (vp9_idct.c, inv_txfm.c).

use super::txfm1d::*;

type Tx1d = fn(&[i32], &mut [i32]);

/// Each transform type's (column, row) 1-D transforms, per size.
const T4: [(Tx1d, Tx1d); 4] = [(idct4, idct4), (iadst4, idct4), (idct4, iadst4), (iadst4, iadst4)];
const T8: [(Tx1d, Tx1d); 4] = [(idct8, idct8), (iadst8, idct8), (idct8, iadst8), (iadst8, iadst8)];
const T16: [(Tx1d, Tx1d); 4] = [(idct16, idct16), (iadst16, idct16), (idct16, iadst16), (iadst16, iadst16)];

#[inline(always)]
fn clip_add(d: u8, v: i32) -> u8 {
    (d as i32 + v).clamp(0, 255) as u8
}

/// Inverse-transforms `coefs` (row-major, `4 << tx_size` square) into
/// `dst[at..]`, then clears the coefficients. `eob`: how many were coded.
#[allow(clippy::too_many_arguments)]
pub fn inverse(
    coefs: &mut [i32],
    tmp: &mut [i32; 1024],
    dst: &mut [u8],
    at: usize,
    stride: usize,
    tx_size: usize,
    tx_type: usize,
    lossless: bool,
    eob: usize,
) {
    if lossless {
        iwht4x4(coefs, dst, at, stride);
        coefs[..16].fill(0);
        return;
    }
    let n = 4 << tx_size;
    let shift = [4, 5, 6, 6][tx_size];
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
