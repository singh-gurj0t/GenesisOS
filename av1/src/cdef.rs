//! CDEF, the constrained directional enhancement filter (section 7.15).
//!
//! Each 8x8 block (4x4 in subsampled chroma) is filtered from a copy of its
//! samples with a 2-sample border; border samples outside the frame are
//! marked unavailable (the specification's CdefAvailable = 0).

use crate::frame::{FrameBuf, FrameState, Plane};
use crate::header::{FrameHeader, SequenceHeader};
use crate::simd;
use crate::tables::*;

/// A sample outside the frame.
const NA: i32 = i32::MIN;
/// The padded block: up to 8x8 plus 2 on each side.
const PW: usize = 12;

/// CDEF into `out`, a copy of the deblocked picture (blocks left alone
/// keep its samples).
pub fn cdef(seq: &SequenceHeader, fh: &FrameHeader, f: &FrameState, mut out: FrameBuf, pool: Option<&dyn crate::Pool>) -> FrameBuf {
    let shared = crate::par::Shared::new(&mut out);
    let job = |sb_row: usize| {
        // SAFETY: each job writes the 8x8 blocks of its own 64 rows.
        let out = unsafe { shared.get() };
        let mut r = sb_row * 16;
        while r < ((sb_row + 1) * 16).min(fh.mi_rows) {
            let mut c = 0;
            while c < fh.mi_cols {
                let idx = f.cdef_idx[(r >> 4) * f.cdef_stride + (c >> 4)];
                if idx >= 0 {
                    cdef_block(seq, fh, f, out, r, c, idx as usize);
                }
                c += 2;
            }
            r += 2;
        }
    };
    crate::par::run(pool, fh.mi_rows.div_ceil(16), &job);
    out
}

fn cdef_block(seq: &SequenceHeader, fh: &FrameHeader, f: &FrameState, out: &mut FrameBuf, r: usize, c: usize, idx: usize) {
    let coeff_shift = seq.bit_depth - 8;
    let skip = f.mi(r, c).skip && f.mi(r + 1, c).skip && f.mi(r, c + 1).skip && f.mi(r + 1, c + 1).skip;
    if skip {
        return;
    }
    // The direction is only used by primary filtering; a plane with both
    // strengths 0 comes out as it went in (out starts as a copy).
    let mut pri_str = (fh.cdef_y_pri_strength[idx] << coeff_shift) as i32;
    let sec_str = (fh.cdef_y_sec_strength[idx] << coeff_shift) as i32;
    let uv_pri_str = (fh.cdef_uv_pri_strength[idx] << coeff_shift) as i32;
    let uv_sec_str = (fh.cdef_uv_sec_strength[idx] << coeff_shift) as i32;
    let chroma = seq.num_planes > 1;
    let (y_dir, var) =
        if pri_str != 0 || (chroma && uv_pri_str != 0) { cdef_direction(seq, &f.cur.planes[0], r, c) } else { (0, 0) };
    let dir = if pri_str == 0 { 0 } else { y_dir };
    let var_str = if (var >> 6) != 0 { ((var >> 6) as u32).ilog2().min(12) as i32 } else { 0 };
    pri_str = if var != 0 { (pri_str * (4 + var_str) + 8) >> 4 } else { 0 };
    let damping = (fh.cdef_damping + coeff_shift) as i32;
    if pri_str != 0 || sec_str != 0 {
        cdef_filter(seq, fh, f.avx2, &f.cur.planes[0], &mut out.planes[0], 0, r, c, pri_str, sec_str, damping, dir);
    }
    if !chroma || (uv_pri_str == 0 && uv_sec_str == 0) {
        return;
    }
    let dir = if uv_pri_str == 0 { 0 } else { Cdef_Uv_Dir[seq.subsampling_x][seq.subsampling_y][y_dir] as usize };
    let damping = (fh.cdef_damping + coeff_shift) as i32 - 1;
    for plane in 1..3 {
        cdef_filter(seq, fh, f.avx2, &f.cur.planes[plane], &mut out.planes[plane], plane, r, c, uv_pri_str, uv_sec_str, damping, dir);
    }
}

fn cdef_direction(seq: &SequenceHeader, p: &Plane, r: usize, c: usize) -> (usize, i32) {
    let mut cost = [0i32; 8];
    let mut partial = [[0i32; 15]; 8];
    let x0 = c << MI_SIZE_LOG2;
    let y0 = r << MI_SIZE_LOG2;
    let sh = seq.bit_depth - 8;
    for i in 0..8 {
        let row = &p.row(y0 + i)[x0..x0 + 8];
        for j in 0..8 {
            let x = (row[j] as i32 >> sh) - 128;
            partial[0][i + j] += x;
            partial[1][i + j / 2] += x;
            partial[2][i] += x;
            partial[3][3 + i - j / 2] += x;
            partial[4][7 + i - j] += x;
            partial[5][3 - i / 2 + j] += x;
            partial[6][j] += x;
            partial[7][i / 2 + j] += x;
        }
    }
    for i in 0..8 {
        cost[2] += partial[2][i] * partial[2][i];
        cost[6] += partial[6][i] * partial[6][i];
    }
    let div = |i: usize| Div_Table[i] as i32;
    cost[2] *= div(8);
    cost[6] *= div(8);
    for i in 0..7 {
        cost[0] += (partial[0][i] * partial[0][i] + partial[0][14 - i] * partial[0][14 - i]) * div(i + 1);
        cost[4] += (partial[4][i] * partial[4][i] + partial[4][14 - i] * partial[4][14 - i]) * div(i + 1);
    }
    cost[0] += partial[0][7] * partial[0][7] * div(8);
    cost[4] += partial[4][7] * partial[4][7] * div(8);
    let mut i = 1;
    while i < 8 {
        for j in 0..5 {
            cost[i] += partial[i][3 + j] * partial[i][3 + j];
        }
        cost[i] *= div(8);
        for j in 0..3 {
            cost[i] += (partial[i][j] * partial[i][j] + partial[i][10 - j] * partial[i][10 - j]) * div(2 * j + 2);
        }
        i += 2;
    }
    let mut best_cost = 0;
    let mut y_dir = 0;
    for (i, &c) in cost.iter().enumerate() {
        if c > best_cost {
            best_cost = c;
            y_dir = i;
        }
    }
    (y_dir, (best_cost - cost[(y_dir + 4) & 7]) >> 10)
}

#[inline]
fn constrain(diff: i32, threshold: i32, damping_adj: i32) -> i32 {
    let v = (threshold - (diff.abs() >> damping_adj)).clamp(0, diff.abs());
    if diff < 0 { -v } else { v }
}

#[allow(clippy::too_many_arguments)]
fn cdef_filter(
    seq: &SequenceHeader,
    fh: &FrameHeader,
    avx2: bool,
    src: &Plane,
    dst: &mut Plane,
    plane: usize,
    r: usize,
    c: usize,
    pri_str: i32,
    sec_str: i32,
    damping: i32,
    dir: usize,
) {
    let coeff_shift = seq.bit_depth - 8;
    let (sub_x, sub_y) = if plane > 0 { (seq.subsampling_x, seq.subsampling_y) } else { (0, 0) };
    let x0 = (c * MI_SIZE) >> sub_x;
    let y0 = (r * MI_SIZE) >> sub_y;
    let w = 8 >> sub_x;
    let h = 8 >> sub_y;
    // is_inside_filter_region, in this plane's samples.
    let max_x = ((fh.mi_cols * MI_SIZE) >> sub_x) as isize;
    let max_y = ((fh.mi_rows * MI_SIZE) >> sub_y) as isize;
    let pri_tap = ((pri_str >> coeff_shift) & 1) as usize;
    let pri_adj = if pri_str != 0 { (damping - (pri_str as u32).ilog2() as i32).max(0) } else { 0 };
    let sec_adj = if sec_str != 0 { (damping - (sec_str as u32).ilog2() as i32).max(0) } else { 0 };
    if avx2 {
        // Straight from the picture when the block and the 2 samples
        // around it are inside the frame, else from a copy with the
        // samples outside marked 0x8000.
        let mut pad = [0x8000u16; 16 * 12];
        let inside = x0 >= 2 && y0 >= 2 && (x0 + w + 2) as isize <= max_x && (y0 + h + 2) as isize <= max_y;
        let (base, stride) = if inside {
            (src.data[y0 * src.stride + x0..].as_ptr(), src.stride)
        } else {
            for i in 0..h + 4 {
                let y = y0 as isize + i as isize - 2;
                if y < 0 || y >= max_y {
                    continue;
                }
                let row = src.row(y as usize);
                for j in 0..w + 4 {
                    let x = x0 as isize + j as isize - 2;
                    if x >= 0 && x < max_x {
                        pad[i * 16 + j] = row[x as usize];
                    }
                }
            }
            (pad[2 * 16 + 2..].as_ptr(), 16)
        };
        let off = |d: usize, k: usize| -> isize {
            (Cdef_Directions[d][k][0] as isize * stride as isize + Cdef_Directions[d][k][1] as isize) * 2
        };
        let (d1, d2) = ((dir + 2) & 7, (dir + 6) & 7);
        let params = simd::CdefParams {
            offs: [
                off(dir, 0),
                -off(dir, 0),
                off(dir, 1),
                -off(dir, 1),
                off(d1, 0),
                -off(d1, 0),
                off(d2, 0),
                -off(d2, 0),
                off(d1, 1),
                -off(d1, 1),
                off(d2, 1),
                -off(d2, 1),
            ],
            pri_str,
            sec_str,
            pri_shift: pri_adj,
            sec_shift: sec_adj,
            pri_taps: [Cdef_Pri_Taps[pri_tap][0] as i32, Cdef_Pri_Taps[pri_tap][1] as i32],
        };
        let ds = dst.stride;
        assert!(x0 + w <= ds && (y0 + h - 1) * ds + x0 + w <= dst.data.len());
        let d = dst.data[y0 * ds + x0..].as_mut_ptr();
        // SAFETY: AVX2 is available (f.avx2); the source rows y0 - 2 ..
        // y0 + h + 2 and columns x0 - 2 .. x0 + w + 2 are inside the frame
        // (inside), or in pad; the destination block was checked above.
        unsafe {
            if w == 8 {
                simd::cdef_8(base, stride as isize, d, ds as isize, h, &params);
            } else {
                simd::cdef_4(base, stride as isize, d, ds as isize, h, &params);
            }
        }
        return;
    }
    let mut buf = [NA; PW * PW];
    for i in 0..h + 4 {
        let y = y0 as isize + i as isize - 2;
        if y < 0 || y >= max_y {
            continue;
        }
        let row = src.row(y as usize);
        for j in 0..w + 4 {
            let x = x0 as isize + j as isize - 2;
            if x >= 0 && x < max_x {
                buf[i * PW + j] = row[x as usize] as i32;
            }
        }
    }
    let pri_taps = [Cdef_Pri_Taps[pri_tap][0] as i32, Cdef_Pri_Taps[pri_tap][1] as i32];
    let sec_taps = [Cdef_Sec_Taps[pri_tap][0] as i32, Cdef_Sec_Taps[pri_tap][1] as i32];
    let offset = |d: usize, k: usize| -> isize {
        Cdef_Directions[d][k][0] as isize * PW as isize + Cdef_Directions[d][k][1] as isize
    };
    let d0 = [offset(dir, 0), offset(dir, 1)];
    let d1 = [offset((dir + 2) & 7, 0), offset((dir + 2) & 7, 1)];
    let d2 = [offset((dir + 6) & 7, 0), offset((dir + 6) & 7, 1)];
    for i in 0..h {
        let drow = dst.row_mut(y0 + i);
        for j in 0..w {
            let center = ((i + 2) * PW + j + 2) as isize;
            let x = buf[center as usize];
            let mut sum = 0i32;
            let mut max = x;
            let mut min = x;
            for k in 0..2 {
                for sign in [-1isize, 1] {
                    let p = buf[(center + sign * d0[k]) as usize];
                    if p != NA {
                        if pri_str != 0 {
                            sum += pri_taps[k] * constrain(p - x, pri_str, pri_adj);
                        }
                        max = max.max(p);
                        min = min.min(p);
                    }
                    for dk in [d1[k], d2[k]] {
                        let s = buf[(center + sign * dk) as usize];
                        if s != NA {
                            if sec_str != 0 {
                                sum += sec_taps[k] * constrain(s - x, sec_str, sec_adj);
                            }
                            max = max.max(s);
                            min = min.min(s);
                        }
                    }
                }
            }
            let v = x + ((8 + sum - (sum < 0) as i32) >> 4);
            drow[x0 + j] = v.clamp(min, max) as u16;
        }
    }
}
