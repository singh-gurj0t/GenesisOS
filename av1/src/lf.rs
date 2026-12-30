//! The loop filter (deblocking, section 7.14).

use crate::frame::{FrameState, Plane};
use crate::header::{FrameHeader, SequenceHeader};
use crate::tables::*;

struct Strength {
    lvl: i32,
    limit: i32,
    blimit: i32,
    thresh: i32,
}

pub fn loop_filter(seq: &SequenceHeader, fh: &FrameHeader, f: &mut FrameState, pool: Option<&dyn crate::Pool>) {
    // Within a pass the edges don't touch each other's samples (that's why
    // the specification allows any order), so bands of rows run in
    // parallel.
    const BAND: usize = 16;
    for plane in 0..seq.num_planes {
        if plane == 0 || fh.loop_filter_level[1 + plane] != 0 {
            for pass in 0..2 {
                let row_step = if plane == 0 { 1 } else { 1 << seq.subsampling_y };
                let col_step = if plane == 0 { 1 } else { 1 << seq.subsampling_x };
                let bands = fh.mi_rows.div_ceil(BAND);
                let shared = crate::par::Shared::new(f);
                let job = |band: usize| {
                    // SAFETY: see above: the band's edges modify samples no
                    // other band's edges read or write.
                    let f = unsafe { shared.get() };
                    let mut row = band * BAND;
                    while row < ((band + 1) * BAND).min(fh.mi_rows) {
                        let mut col = 0;
                        while col < fh.mi_cols {
                            edge(seq, fh, f, plane, pass, row, col);
                            col += col_step;
                        }
                        row += row_step;
                    }
                };
                crate::par::run(pool, bands, &job);
            }
        }
    }
}

fn plane_residual_size(seq: &SequenceHeader, subsize: usize, plane: usize) -> usize {
    let subx = if plane > 0 { seq.subsampling_x } else { 0 };
    let suby = if plane > 0 { seq.subsampling_y } else { 0 };
    Subsampled_Size[subsize][subx][suby] as usize
}

fn edge(seq: &SequenceHeader, fh: &FrameHeader, f: &mut FrameState, plane: usize, pass: usize, row: usize, col: usize) {
    let (sub_x, sub_y) = if plane == 0 { (0, 0) } else { (seq.subsampling_x, seq.subsampling_y) };
    let (dx, dy) = if pass == 0 { (1, 0) } else { (0, 1) };
    let x = col * MI_SIZE;
    let y = row * MI_SIZE;
    let row = row | sub_y;
    let col = col | sub_x;
    let on_screen = !(x >= fh.frame_width || y >= fh.frame_height || (pass == 0 && x == 0) || (pass == 1 && y == 0));
    if !on_screen {
        return;
    }
    let xp = x >> sub_x;
    let yp = y >> sub_y;
    let prev_row = row - (dy << sub_y);
    let prev_col = col - (dx << sub_x);
    let mi = *f.mi(row, col);
    let mi_size = mi.mi_size as usize;
    let tx_sz = f.lf_tx_size[plane][(row >> sub_y) * f.mi_stride + (col >> sub_x)] as usize;
    let plane_size = plane_residual_size(seq, mi_size, plane);
    let skip = mi.skip;
    let is_intra = mi.ref_frame[0] <= INTRA_FRAME as i8;
    let prev_tx_sz = f.lf_tx_size[plane][(prev_row >> sub_y) * f.mi_stride + (prev_col >> sub_x)] as usize;
    let is_block_edge = if pass == 0 {
        xp % (4 * Num_4x4_Blocks_Wide[plane_size] as usize) == 0
    } else {
        yp % (4 * Num_4x4_Blocks_High[plane_size] as usize) == 0
    };
    let is_tx_edge = if pass == 0 { xp % Tx_Width[tx_sz] as usize == 0 } else { yp % Tx_Height[tx_sz] as usize == 0 };
    let apply_filter = is_tx_edge && (is_block_edge || !skip || is_intra);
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
    if apply_filter && s.lvl > 0 {
        let p = &mut f.cur.planes[plane];
        for i in 0..MI_SIZE {
            sample_filter(seq.bit_depth, p, xp + dy * i, yp + dx * i, plane, &s, dx, dy, filter_size);
        }
    }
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
