//! The loop filter (deblocking, section 7.14).

use crate::frame::{FrameState, Plane};
use crate::header::{FrameHeader, SequenceHeader};
use crate::simd;
use crate::tables::*;

/// MI rows in a band (bands of a pass run in parallel).
const BAND: usize = 16;

#[derive(Clone, Copy)]
struct Strength {
    lvl: i32,
    limit: i32,
    blimit: i32,
    thresh: i32,
}

pub fn loop_filter(seq: &SequenceHeader, fh: &FrameHeader, f: &mut FrameState, pool: Option<&dyn crate::Pool>) {
    // Within a pass the edges don't touch each other's samples (that's why
    // the specification allows any order), so bands of rows run in
    // parallel, and the planes are independent: one run of jobs per pass
    // for all planes (each run ends waiting for every thread, which costs
    // the most when they are slow to wake). The AVX2 code filters
    // horizontal edges in groups that load and store whole rows, up to 8
    // above the edge (unchanged samples are written back as they were
    // read): those rows can belong to the band above, so bands next to
    // each other then run one after the other (even bands, then odd ones).
    let avx2 = f.avx2;
    let mut planes = [0usize; 3];
    let mut count = 0;
    for plane in 0..seq.num_planes {
        if plane == 0 || fh.loop_filter_level[1 + plane] != 0 {
            planes[count] = plane;
            count += 1;
        }
    }
    let planes = &planes[..count];
    let bands = fh.mi_rows.div_ceil(BAND);
    for pass in 0..2 {
        let phases = if avx2 && pass == 1 { 2 } else { 1 };
        for phase in 0..phases {
            let per_plane = (bands - phase).div_ceil(phases);
            let shared = crate::par::Shared::new(f);
            let job = |i: usize| {
                // SAFETY: see above: the band's edges modify samples no
                // other job running now reads or writes.
                let f = unsafe { shared.get() };
                let plane = planes[i / per_plane];
                let band = (i % per_plane) * phases + phase;
                if avx2 {
                    band_avx2(seq, fh, f, plane, pass, band);
                } else {
                    band_plain(seq, fh, f, plane, pass, band);
                }
            };
            crate::par::run(pool, planes.len() * per_plane, &job);
        }
    }
}

fn band_plain(seq: &SequenceHeader, fh: &FrameHeader, f: &mut FrameState, plane: usize, pass: usize, band: usize) {
    let row_step = if plane == 0 { 1 } else { 1 << seq.subsampling_y };
    let col_step = if plane == 0 { 1 } else { 1 << seq.subsampling_x };
    let mut row = band * BAND;
    while row < ((band + 1) * BAND).min(fh.mi_rows) {
        let mut col = 0;
        while col < fh.mi_cols {
            edge(seq, fh, f, plane, pass, row, col);
            col += col_step;
        }
        row += row_step;
    }
}

/// Fills lanes 4e..4e + 4 of a group with an edge's settings.
fn set_lanes(p: &mut simd::LfParams, e: usize, plane: usize, filter_size: usize, s: &Strength, sh: u32) {
    let len = if filter_size == 4 {
        4
    } else if plane != 0 {
        6
    } else if filter_size == 8 {
        8
    } else {
        16
    };
    for l in 4 * e..4 * e + 4 {
        p.len[l] = len;
        p.limit[l] = (s.limit << sh) as u16;
        p.blimit[l] = (s.blimit << sh) as u16;
        p.thresh[l] = (s.thresh << sh) as u16;
    }
    p.any16 |= (len == 16) as i32;
    p.any_wide |= (len >= 6) as i32;
}

/// A band with the AVX2 code: edges in groups of four (16 samples).
fn band_avx2(seq: &SequenceHeader, fh: &FrameHeader, f: &mut FrameState, plane: usize, pass: usize, band: usize) {
    let (sub_x, sub_y) = if plane == 0 { (0, 0) } else { (seq.subsampling_x, seq.subsampling_y) };
    let row_step = 1 << sub_y;
    let col_step = 1 << sub_x;
    let row_end = ((band + 1) * BAND).min(fh.mi_rows);
    let bd = seq.bit_depth;
    let sh = bd - 8;
    let base = simd::LfParams {
        flat: 1 << sh,
        off: 0x80 << sh,
        lo: -(1 << (bd - 1)),
        hi: (1 << (bd - 1)) - 1,
        ..Default::default()
    };
    let mut src = [[0u16; 16]; 16];
    let mut dst = [[0u16; 16]; 16];
    let mut row = band * BAND;
    if pass == 1 {
        // Horizontal edges: four next to each other along a row.
        while row < row_end {
            let mut col = 0;
            while col < fh.mi_cols {
                let mut params = base;
                let mut any = false;
                for e in 0..4 {
                    let c = col + e * col_step;
                    if c < fh.mi_cols
                        && let Some((size, s)) = edge_info(seq, fh, f, plane, pass, row, c)
                    {
                        set_lanes(&mut params, e, plane, size, &s, sh);
                        any = true;
                    }
                }
                if any {
                    let x = (col * MI_SIZE) >> sub_x;
                    let y = (row * MI_SIZE) >> sub_y;
                    let p = &mut f.cur.planes[plane];
                    let stride = p.stride;
                    // Rows p3..q3, or p6..q6 for the 16-sample filter (whose
                    // transform blocks are 16 high on both sides: y >= 16).
                    let (r0, r1) = if params.any16 != 0 { (1, 15) } else { (4, 12) };
                    assert!(x + 16 <= stride && y + r0 >= 8 && (y + r1 - 8) * stride <= p.data.len());
                    for k in r0..r1 {
                        let at = (y + k - 8) * stride + x;
                        src[k].copy_from_slice(&p.data[at..at + 16]);
                    }
                    // SAFETY: AVX2 is available (f.avx2); 16 x 16 buffers.
                    unsafe { simd::lf_core(src.as_ptr().cast(), dst.as_mut_ptr().cast(), &params) };
                    for k in r0..r1 {
                        let at = (y + k - 8) * stride + x;
                        p.data[at..at + 16].copy_from_slice(&dst[k]);
                    }
                }
                col += 4 * col_step;
            }
            row += row_step;
        }
    } else {
        // Vertical edges: four above each other (16 rows), transposed.
        while row < row_end {
            let mut col = 0;
            while col < fh.mi_cols {
                let mut params = base;
                let mut edges = [None; 4];
                for (e, slot) in edges.iter_mut().enumerate() {
                    let r = row + e * row_step;
                    if r < row_end
                        && let Some((size, s)) = edge_info(seq, fh, f, plane, pass, r, col)
                    {
                        set_lanes(&mut params, e, plane, size, &s, sh);
                        *slot = Some((size, s));
                    }
                }
                if edges.iter().any(Option::is_some) {
                    let x = (col * MI_SIZE) >> sub_x;
                    let y = (row * MI_SIZE) >> sub_y;
                    let p = &mut f.cur.planes[plane];
                    let stride = p.stride;
                    if x >= 8 && x + 8 <= stride && (y + 15) * stride + x + 8 <= p.data.len() {
                        let at = y * stride + x - 8;
                        // SAFETY: AVX2 is available; rows y..y + 16 and
                        // columns x - 8..x + 8 are inside the plane (checked
                        // above), and src/dst are 16 x 16.
                        unsafe {
                            simd::transpose16(p.data[at..].as_ptr(), stride as isize, src.as_mut_ptr().cast(), 16);
                            simd::lf_core(src.as_ptr().cast(), dst.as_mut_ptr().cast(), &params);
                            simd::transpose16(dst.as_ptr().cast(), 16, p.data[at..].as_mut_ptr(), stride as isize);
                        }
                    } else {
                        // Too near the plane's sides for 8 samples each way.
                        for (e, edge) in edges.iter().enumerate() {
                            if let Some((size, s)) = edge {
                                for i in 0..MI_SIZE {
                                    sample_filter(bd, p, x, y + 4 * e + i, plane, s, 1, 0, *size);
                                }
                            }
                        }
                    }
                }
                col += col_step;
            }
            row += 4 * row_step;
        }
    }
}

fn plane_residual_size(seq: &SequenceHeader, subsize: usize, plane: usize) -> usize {
    let subx = if plane > 0 { seq.subsampling_x } else { 0 };
    let suby = if plane > 0 { seq.subsampling_y } else { 0 };
    Subsampled_Size[subsize][subx][suby] as usize
}

fn edge(seq: &SequenceHeader, fh: &FrameHeader, f: &mut FrameState, plane: usize, pass: usize, row: usize, col: usize) {
    if let Some((filter_size, s)) = edge_info(seq, fh, f, plane, pass, row, col) {
        let (sub_x, sub_y) = if plane == 0 { (0, 0) } else { (seq.subsampling_x, seq.subsampling_y) };
        let (dx, dy) = if pass == 0 { (1, 0) } else { (0, 1) };
        let xp = (col * MI_SIZE) >> sub_x;
        let yp = (row * MI_SIZE) >> sub_y;
        let p = &mut f.cur.planes[plane];
        for i in 0..MI_SIZE {
            sample_filter(seq.bit_depth, p, xp + dy * i, yp + dx * i, plane, &s, dx, dy, filter_size);
        }
    }
}

/// The edge loop filter process's decision for the edge at MI (row, col):
/// the filter size and strength, or None when the edge is not filtered.
fn edge_info(seq: &SequenceHeader, fh: &FrameHeader, f: &FrameState, plane: usize, pass: usize, row: usize, col: usize) -> Option<(usize, Strength)> {
    let (sub_x, sub_y) = if plane == 0 { (0, 0) } else { (seq.subsampling_x, seq.subsampling_y) };
    let (dx, dy) = if pass == 0 { (1, 0) } else { (0, 1) };
    let x = col * MI_SIZE;
    let y = row * MI_SIZE;
    let row = row | sub_y;
    let col = col | sub_x;
    let on_screen = !(x >= fh.frame_width || y >= fh.frame_height || (pass == 0 && x == 0) || (pass == 1 && y == 0));
    if !on_screen {
        return None;
    }
    let xp = x >> sub_x;
    let yp = y >> sub_y;
    let tx_sz = f.lf_tx_size[plane][(row >> sub_y) * f.mi_stride + (col >> sub_x)] as usize;
    let is_tx_edge = if pass == 0 { xp % Tx_Width[tx_sz] as usize == 0 } else { yp % Tx_Height[tx_sz] as usize == 0 };
    if !is_tx_edge {
        return None;
    }
    let prev_row = row - (dy << sub_y);
    let prev_col = col - (dx << sub_x);
    let mi = f.mi(row, col);
    let mi_size = mi.mi_size as usize;
    let plane_size = plane_residual_size(seq, mi_size, plane);
    let skip = mi.skip;
    let is_intra = mi.ref_frame[0] <= INTRA_FRAME as i8;
    let is_block_edge = if pass == 0 {
        xp % (4 * Num_4x4_Blocks_Wide[plane_size] as usize) == 0
    } else {
        yp % (4 * Num_4x4_Blocks_High[plane_size] as usize) == 0
    };
    if !(is_block_edge || !skip || is_intra) {
        return None;
    }
    let prev_tx_sz = f.lf_tx_size[plane][(prev_row >> sub_y) * f.mi_stride + (prev_col >> sub_x)] as usize;
    let base_size = if pass == 0 {
        Tx_Width[prev_tx_sz].min(Tx_Width[tx_sz])
    } else {
        Tx_Height[prev_tx_sz].min(Tx_Height[tx_sz])
    } as usize;
    let filter_size = if plane == 0 { base_size.min(16) } else { base_size.min(8) };
    let mut s = strength(fh, f, row, col, plane, pass);
    if s.lvl == 0 {
        s = strength(fh, f, prev_row, prev_col, plane, pass);
    }
    (s.lvl > 0).then_some((filter_size, s))
}

fn strength(fh: &FrameHeader, f: &FrameState, row: usize, col: usize, plane: usize, pass: usize) -> Strength {
    let mi = f.mi(row, col);
    let segment = mi.segment_id as usize;
    let r = mi.ref_frame[0];
    let mode = mi.y_mode as usize;
    let mode_type = (mode >= NEARESTMV && mode != GLOBALMV && mode != GLOBAL_GLOBALMV) as usize;
    let delta_lf = if !fh.delta_lf_multi {
        mi.delta_lf[0] as i32
    } else {
        mi.delta_lf[if plane == 0 { pass } else { plane + 1 }] as i32
    };
    // Adaptive filter strength selection.
    let i = if plane == 0 { pass } else { plane + 1 };
    let base = (delta_lf + fh.loop_filter_level[i] as i32).clamp(0, MAX_LOOP_FILTER as i32);
    let mut lvl_seg = base;
    let feature = SEG_LVL_ALT_LF_Y_V + i;
    if fh.segmentation_enabled && fh.feature_enabled[segment][feature] {
        lvl_seg = (fh.feature_data[segment][feature] + lvl_seg).clamp(0, MAX_LOOP_FILTER as i32);
    }
    if fh.loop_filter_delta_enabled {
        let n_shift = lvl_seg >> 5;
        if r == INTRA_FRAME as i8 {
            lvl_seg += fh.loop_filter_ref_deltas[INTRA_FRAME] << n_shift;
        } else if r > 0 {
            lvl_seg += (fh.loop_filter_ref_deltas[r as usize] << n_shift) + (fh.loop_filter_mode_deltas[mode_type] << n_shift);
        }
        lvl_seg = lvl_seg.clamp(0, MAX_LOOP_FILTER as i32);
    }
    let lvl = lvl_seg;
    let sharp = fh.loop_filter_sharpness as i32;
    let shift = if sharp > 4 {
        2
    } else if sharp > 0 {
        1
    } else {
        0
    };
    let limit = if sharp > 0 { (lvl >> shift).clamp(1, 9 - sharp) } else { (lvl >> shift).max(1) };
    Strength { lvl, limit, blimit: 2 * (lvl + 2) + limit, thresh: lvl >> 4 }
}

#[allow(clippy::too_many_arguments)]
fn sample_filter(bd: u32, p: &mut Plane, x: usize, y: usize, plane: usize, s: &Strength, dx: usize, dy: usize, filter_size: usize) {
    let stride = p.stride as isize;
    let step = dx as isize + dy as isize * stride;
    let base = (y * p.stride + x) as isize;
    let at = |p: &Plane, k: isize| p.data[(base + k * step) as usize] as i32;
    let q0 = at(p, 0);
    let q1 = at(p, 1);
    let q2 = at(p, 2);
    let q3 = at(p, 3);
    let p0 = at(p, -1);
    let p1 = at(p, -2);
    let p2 = at(p, -3);
    let p3 = at(p, -4);
    let sh = bd - 8;
    let thresh_bd = s.thresh << sh;
    let hev_mask = (p1 - p0).abs() > thresh_bd || (q1 - q0).abs() > thresh_bd;
    let filter_len = if filter_size == 4 {
        4
    } else if plane != 0 {
        6
    } else if filter_size == 8 {
        8
    } else {
        16
    };
    let limit_bd = s.limit << sh;
    let blimit_bd = s.blimit << sh;
    let mut mask = (p1 - p0).abs() > limit_bd
        || (q1 - q0).abs() > limit_bd
        || (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > blimit_bd;
    if filter_len >= 6 {
        mask |= (p2 - p1).abs() > limit_bd || (q2 - q1).abs() > limit_bd;
    }
    if filter_len >= 8 {
        mask |= (p3 - p2).abs() > limit_bd || (q3 - q2).abs() > limit_bd;
    }
    if mask {
        return;
    }
    let threshold_bd = 1 << sh;
    let mut flat = false;
    if filter_size >= 8 {
        let mut m = (p1 - p0).abs() > threshold_bd
            || (q1 - q0).abs() > threshold_bd
            || (p2 - p0).abs() > threshold_bd
            || (q2 - q0).abs() > threshold_bd;
        if filter_len >= 8 {
            m |= (p3 - p0).abs() > threshold_bd || (q3 - q0).abs() > threshold_bd;
        }
        flat = !m;
    }
    let mut flat2 = false;
    if filter_size >= 16 {
        let q4 = at(p, 4);
        let q5 = at(p, 5);
        let q6 = at(p, 6);
        let p4 = at(p, -5);
        let p5 = at(p, -6);
        let p6 = at(p, -7);
        let m = (p6 - p0).abs() > threshold_bd
            || (q6 - q0).abs() > threshold_bd
            || (p5 - p0).abs() > threshold_bd
            || (q5 - q0).abs() > threshold_bd
            || (p4 - p0).abs() > threshold_bd
            || (q4 - q0).abs() > threshold_bd;
        flat2 = !m;
    }
    if filter_size == 4 || !flat {
        // Narrow filter.
        let lo = -(1i32 << (bd - 1));
        let hi = (1i32 << (bd - 1)) - 1;
        let c = |v: i32| v.clamp(lo, hi);
        let off = 0x80 << sh;
        let ps1 = p1 - off;
        let ps0 = p0 - off;
        let qs0 = q0 - off;
        let qs1 = q1 - off;
        let mut filter = if hev_mask { c(ps1 - qs1) } else { 0 };
        filter = c(filter + 3 * (qs0 - ps0));
        let filter1 = c(filter + 4) >> 3;
        let filter2 = c(filter + 3) >> 3;
        let oq0 = c(qs0 - filter1) + off;
        let op0 = c(ps0 + filter2) + off;
        p.data[base as usize] = oq0 as u16;
        p.data[(base - step) as usize] = op0 as u16;
        if !hev_mask {
            let filter = (filter1 + 1) >> 1;
            let oq1 = c(qs1 - filter) + off;
            let op1 = c(ps1 + filter) + off;
            p.data[(base + step) as usize] = oq1 as u16;
            p.data[(base - 2 * step) as usize] = op1 as u16;
        }
    } else {
        let log2_size = if filter_size == 8 || !flat2 { 3 } else { 4 };
        let n: isize = if log2_size == 4 {
            6
        } else if plane == 0 {
            3
        } else {
            2
        };
        let n2: isize = if log2_size == 3 && plane == 0 { 0 } else { 1 };
        let mut out = [0i32; 12];
        for i in -n..n {
            let mut t = 0;
            for j in -n..=n {
                let pp = (i + j).clamp(-(n + 1), n);
                let tap = if j.abs() <= n2 { 2 } else { 1 };
                t += at(p, pp) * tap;
            }
            out[(i + n) as usize] = (t + (1 << (log2_size - 1))) >> log2_size;
        }
        for i in -n..n {
            p.data[(base + i * step) as usize] = out[(i + n) as usize] as u16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// The AVX2 filter against the plain one, on smooth edges with steps
    /// (so every filter gets used), every length and bit depth.
    #[test]
    fn avx2_matches_plain() {
        if !simd::avx2() {
            return;
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for bd in [8u32, 10, 12] {
            let sh = bd - 8;
            for _ in 0..20000 {
                let plane_idx = (rng(&mut seed) % 2) as usize;
                let mut plane = Plane::new(16, 16);
                let max = (1i64 << bd) - 1;
                for lane in 0..16 {
                    let base = (rng(&mut seed) % (1 << bd)) as i64;
                    let noise = [1i64, 2, 3, 5, 9, 17][(rng(&mut seed) % 6) as usize] << sh;
                    let step = (rng(&mut seed) % 40) as i64 - 20;
                    for k in 0..16 {
                        let n = (rng(&mut seed) % noise as u64) as i64 - noise / 2;
                        let v = base + n + if k >= 8 { step << sh } else { 0 };
                        plane.data[k * 16 + lane] = v.clamp(0, max) as u16;
                    }
                }
                let mut params = simd::LfParams {
                    flat: 1 << sh,
                    off: 0x80 << sh,
                    lo: -(1 << (bd - 1)),
                    hi: (1 << (bd - 1)) - 1,
                    ..Default::default()
                };
                let mut edges = [None; 4];
                for (e, slot) in edges.iter_mut().enumerate() {
                    let sizes: &[usize] = if plane_idx == 0 { &[0, 4, 8, 16] } else { &[0, 4, 8] };
                    let size = sizes[(rng(&mut seed) % sizes.len() as u64) as usize];
                    if size == 0 {
                        continue;
                    }
                    let lvl = 1 + (rng(&mut seed) % 63) as i32;
                    let sharp = (rng(&mut seed) % 8) as i32;
                    let shift = if sharp > 4 { 2 } else if sharp > 0 { 1 } else { 0 };
                    let limit = if sharp > 0 { (lvl >> shift).clamp(1, 9 - sharp) } else { (lvl >> shift).max(1) };
                    let s = Strength { lvl, limit, blimit: 2 * (lvl + 2) + limit, thresh: lvl >> 4 };
                    set_lanes(&mut params, e, plane_idx, size, &s, sh);
                    *slot = Some((size, s));
                }
                let mut src = [[0u16; 16]; 16];
                for k in 0..16 {
                    src[k].copy_from_slice(&plane.data[k * 16..k * 16 + 16]);
                }
                let mut dst = [[0u16; 16]; 16];
                unsafe { simd::lf_core(src.as_ptr().cast(), dst.as_mut_ptr().cast(), &params) };
                for (e, edge) in edges.iter().enumerate() {
                    if let Some((size, s)) = edge {
                        for i in 0..4 {
                            sample_filter(bd, &mut plane, 4 * e + i, 8, plane_idx, s, 0, 1, *size);
                        }
                    }
                }
                for lane in 0..16 {
                    let col = |b: &dyn Fn(usize) -> u16| (0..16).map(b).collect::<Vec<u16>>();
                    let got = col(&|k| dst[k][lane]);
                    let want = col(&|k| plane.data[k * 16 + lane]);
                    assert_eq!(got, want, "lane {lane}, {bd}-bit, plane {plane_idx}, len {}, limit {} blimit {} thresh {}, src {:?}", params.len[lane], params.limit[lane], params.blimit[lane], params.thresh[lane], col(&|k| src[k][lane]));
                }
            }
        }
    }
}
