//! Decoding a frame's tiles: the partition tree, each block's modes and
//! motion vectors, its coefficients, and its reconstruction; then the loop
//! filter. Follows libvpx's decoder (vp9_decodeframe.c, vp9_decodemv.c,
//! vp9_detokenize.c, vp9_mvref_common.h, vp9_pred_common.c) closely, as the
//! output must match it bit for bit.

use super::bool::BoolDecoder;
use super::inter::{self, RefPlane, Scale, Scratch, Target};
use super::intra::{self, Edges};
use super::lf;
use super::probs::{Counts, FrameContext};
use super::profile::{time, Stage};
use super::tables::*;
use super::*;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

const KERNELS: [&inter::Kernel; 4] = [&SUB_PEL_FILTERS_8, &SUB_PEL_FILTERS_8LP, &SUB_PEL_FILTERS_8S, &BILINEAR_FILTERS];

/// Everything about the frame a block needs, and where it writes.
struct Fs<'a> {
    h: &'a Header,
    fc: &'a FrameContext,
    seg: &'a Segmentation,
    mi_rows: usize,
    mi_cols: usize,
    /// [segment][plane type][DC, AC].
    dequant: [[[i32; 2]; 2]; 8],
    /// [segment][reference frame][mode class].
    lf_lvl: [[[u8; 2]; 4]; 8],
    refs: [Option<(Arc<Frame>, Option<Scale>)>; 3],
    prev_mvs: Option<&'a [MvRef]>,
    last_seg_map: &'a [u8],
    seg_map: &'a mut [u8],
    mi: Vec<Mi>,
    mvs: Vec<MvRef>,
    lfm: Vec<lf::Mask>,
    lfm_stride: usize,
    above_partition: Vec<u8>,
    above_nz: [Vec<u8>; 3],
    frame: &'a mut Frame,
    counts: &'a mut Counts,
}

/// One tile's reader and left-hand contexts.
struct Tile<'a> {
    r: BoolDecoder<'a>,
    col_start: usize,
    col_end: usize,
    left_partition: [u8; 8],
    left_nz: [[u8; 16]; 3],
    coefs: Box<[i32; 1024]>,
    /// The inverse transform's intermediate rows.
    tx_tmp: Box<[i32; 1024]>,
    /// Each coded position's token class, for the coefficient contexts.
    token_cache: Box<[u8; 1024]>,
    scratch: Box<Scratch>,
}

/// The block being decoded: position, size and surroundings.
struct Blk {
    sb_type: u8,
    mi_row: usize,
    mi_col: usize,
    /// Size in 8x8 cells, and log2 of it in 4x4 units.
    bw: usize,
    bh: usize,
    bwl: usize,
    x_mis: usize,
    y_mis: usize,
    /// Distances to the frame's edges in 1/8 pixels (libvpx's mb_to_*).
    to_left: i32,
    to_right: i32,
    to_top: i32,
    to_bottom: i32,
    above: Option<Mi>,
    left: Option<Mi>,
}

pub(super) fn decode_tiles(
    dec: &mut Decoder,
    h: &Header,
    fc: &FrameContext,
    use_prev_mvs: bool,
    data: &[u8],
    frame: &mut Frame,
    counts: &mut Counts,
) -> Result<(Vec<MvRef>, usize)> {
    let mi_cols = h.width.div_ceil(8);
    let mi_rows = h.height.div_ceil(8);
    let cells = mi_cols * mi_rows;
    let seg = dec.seg.clone();

    let mut dequant = [[[0; 2]; 2]; 8];
    for (s, dq) in dequant.iter_mut().enumerate() {
        let q = if seg.active(s, SEG_LVL_ALT_Q) {
            let d = seg.feature_data[s][SEG_LVL_ALT_Q] as i32;
            (if seg.abs_delta { d } else { h.base_q + d }).clamp(0, 255)
        } else {
            h.base_q
        };
        let look = |table: &[i16; 256], delta: i32| table[(q + delta).clamp(0, 255) as usize] as i32;
        *dq = [
            [look(&DC_QLOOKUP, h.y_dc_delta), look(&AC_QLOOKUP, 0)],
            [look(&DC_QLOOKUP, h.uv_dc_delta), look(&AC_QLOOKUP, h.uv_ac_delta)],
        ];
    }

    let mut lf_lvl = [[[0u8; 2]; 4]; 8];
    if h.filter_level != 0 {
        let scale = 1 << (h.filter_level >> 5);
        for (s, lvl) in lf_lvl.iter_mut().enumerate() {
            let mut lvl_seg = h.filter_level as i32;
            if seg.active(s, SEG_LVL_ALT_LF) {
                let d = seg.feature_data[s][SEG_LVL_ALT_LF] as i32;
                lvl_seg = (if seg.abs_delta { d } else { lvl_seg + d }).clamp(0, 63);
            }
            if !dec.mode_ref_delta_enabled {
                *lvl = [[lvl_seg as u8; 2]; 4];
            } else {
                lvl[0][0] = (lvl_seg + dec.ref_deltas[0] as i32 * scale).clamp(0, 63) as u8;
                for r in 1..4 {
                    for m in 0..2 {
                        let v = lvl_seg + dec.ref_deltas[r] as i32 * scale + dec.mode_deltas[m] as i32 * scale;
                        lvl[r][m] = v.clamp(0, 63) as u8;
                    }
                }
            }
        }
    }

    let mut refs: [Option<(Arc<Frame>, Option<Scale>)>; 3] = Default::default();
    if !h.intra() {
        for i in 0..3 {
            let f = dec.refs[h.ref_index[i]].clone().ok_or("a reference frame is missing")?;
            let s = Scale::new(f.width as i32, f.height as i32, h.width as i32, h.height as i32);
            refs[i] = Some((f, s));
        }
        if refs.iter().all(|r| r.as_ref().unwrap().1.is_none()) {
            return Err("the reference frames have unusable sizes");
        }
    }

    if dec.seg_map.len() != cells {
        dec.seg_map.resize(cells, 0);
    }
    if dec.last_seg_map.len() != cells {
        dec.last_seg_map.resize(cells, 0);
    }
    let prev_mvs = core::mem::take(&mut dec.prev_mvs);
    let aligned_cols = (mi_cols + 7) & !7;
    let sb_cols = aligned_cols >> 3;
    let sb_rows = mi_rows.div_ceil(8);
    let mut fs = Fs {
        h,
        fc,
        seg: &seg,
        mi_rows,
        mi_cols,
        dequant,
        lf_lvl,
        refs,
        prev_mvs: if use_prev_mvs && prev_mvs.len() == cells { Some(&prev_mvs) } else { None },
        last_seg_map: &dec.last_seg_map,
        seg_map: &mut dec.seg_map,
        mi: vec![Mi::default(); cells],
        mvs: vec![MvRef::default(); cells],
        lfm: vec![lf::Mask::default(); sb_cols * sb_rows],
        lfm_stride: sb_cols,
        above_partition: vec![0; aligned_cols + 8],
        above_nz: [vec![0; aligned_cols * 2 + 16], vec![0; aligned_cols + 8], vec![0; aligned_cols + 8]],
        frame,
        counts,
    };

    // Tile sizes: each tile but the last starts with a 4-byte size.
    let tile_cols = 1usize << h.tile_cols_log2;
    let tile_rows = 1usize << h.tile_rows_log2;
    let offset = |i: usize, mis: usize, log2: u32| -> usize { ((((i * ((mis + 7) >> 3)) >> log2) << 3)).min(mis) };
    let mut pos = 0usize;
    let mut end = 0usize;
    let mut scratch = Some(Scratch::new());
    let mut coefs = Some((Box::new([0i32; 1024]), Box::new([0i32; 1024]), Box::new([0u8; 1024])));
    for tr in 0..tile_rows {
        for tc in 0..tile_cols {
            let last = tr == tile_rows - 1 && tc == tile_cols - 1;
            let size = if last {
                data.len().checked_sub(pos).ok_or("truncated tile")?
            } else {
                let b = data.get(pos..pos + 4).ok_or("truncated tile size")?;
                pos += 4;
                u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
            };
            let tile_data = data.get(pos..pos + size).ok_or("truncated tile")?;
            let buffers = coefs.take().unwrap();
            let mut t = Tile {
                r: BoolDecoder::new(tile_data).ok_or("damaged tile")?,
                col_start: offset(tc, mi_cols, h.tile_cols_log2),
                col_end: offset(tc + 1, mi_cols, h.tile_cols_log2),
                left_partition: [0; 8],
                left_nz: [[0; 16]; 3],
                coefs: buffers.0,
                tx_tmp: buffers.1,
                token_cache: buffers.2,
                scratch: scratch.take().unwrap(),
            };
            let row_start = offset(tr, mi_rows, h.tile_rows_log2);
            let row_end = offset(tr + 1, mi_rows, h.tile_rows_log2);
            let mut mi_row = row_start;
            while mi_row < row_end {
                t.left_partition = [0; 8];
                t.left_nz = [[0; 16]; 3];
                let mut mi_col = t.col_start;
                while mi_col < t.col_end {
                    decode_partition(&mut fs, &mut t, mi_row, mi_col, BLOCK_64X64, 4);
                    mi_col += 8;
                }
                mi_row += 8;
            }
            if last {
                end = pos + t.r.end();
            }
            coefs = Some((t.coefs, t.tx_tmp, t.token_cache));
            scratch = Some(t.scratch);
            pos += size;
        }
    }

    if h.filter_level != 0 {
        time(Stage::LoopFilter, || loop_filter(&mut fs));
    }
    let mvs = core::mem::take(&mut fs.mvs);
    Ok((mvs, end))
}

fn loop_filter(fs: &mut Fs) {
    let th = lf::thresholds(fs.h.sharpness);
    let (mi_rows, mi_cols) = (fs.mi_rows, fs.mi_cols);
    let mut mi_row = 0;
    while mi_row < mi_rows {
        let mut mi_col = 0;
        while mi_col < mi_cols {
            let lfm = &mut fs.lfm[(mi_row >> 3) * fs.lfm_stride + (mi_col >> 3)];
            lf::adjust_mask(lfm, mi_row, mi_col, mi_rows, mi_cols);
            let lfm = *lfm;
            let [py, pu, pv] = &mut fs.frame.planes;
            let mut y = lf::PlaneBuf { data: &mut py.data, stride: py.stride };
            lf::filter_sb_y(&mut y, mi_row * 8 * py.stride + mi_col * 8, mi_row, mi_rows, &lfm, &th);
            for p in [pu, pv] {
                let origin = mi_row * 4 * p.stride + mi_col * 4;
                let mut b = lf::PlaneBuf { data: &mut p.data, stride: p.stride };
                lf::filter_sb_uv(&mut b, origin, mi_row, mi_rows, &lfm, &th);
            }
            mi_col += 8;
        }
        mi_row += 8;
    }
}

fn decode_partition(fs: &mut Fs, t: &mut Tile, mi_row: usize, mi_col: usize, bsize: u8, n4x4_l2: usize) {
    let n8x8_l2 = n4x4_l2 - 1;
    let num_8x8 = 1usize << n8x8_l2;
    let hbs = num_8x8 >> 1;
    if mi_row >= fs.mi_rows || mi_col >= fs.mi_cols {
        return;
    }
    let has_rows = mi_row + hbs < fs.mi_rows;
    let has_cols = mi_col + hbs < fs.mi_cols;
    let above = (fs.above_partition[mi_col] >> n8x8_l2) & 1;
    let left = (t.left_partition[mi_row & 7] >> n8x8_l2) & 1;
    let ctx = (left * 2 + above) as usize + n8x8_l2 * 4;
    let probs = if fs.h.intra() { &KF_PARTITION_PROBS[ctx] } else { &fs.fc.partition[ctx] };
    let p = if has_rows && has_cols {
        t.r.tree(&PARTITION_TREE, probs)
    } else if !has_rows && has_cols {
        if t.r.read(probs[1]) { 3 } else { 1 }
    } else if has_rows && !has_cols {
        if t.r.read(probs[2]) { 3 } else { 2 }
    } else {
        3
    };
    fs.counts.partition[ctx][p] += 1;
    let subsize = SUBSIZE_LOOKUP[p][bsize as usize];
    if hbs == 0 {
        decode_block(fs, t, mi_row, mi_col, subsize, 1, 1);
    } else {
        match p {
            0 => decode_block(fs, t, mi_row, mi_col, subsize, n4x4_l2, n4x4_l2),
            1 => {
                decode_block(fs, t, mi_row, mi_col, subsize, n4x4_l2, n8x8_l2);
                if has_rows {
                    decode_block(fs, t, mi_row + hbs, mi_col, subsize, n4x4_l2, n8x8_l2);
                }
            }
            2 => {
                decode_block(fs, t, mi_row, mi_col, subsize, n8x8_l2, n4x4_l2);
                if has_cols {
                    decode_block(fs, t, mi_row, mi_col + hbs, subsize, n8x8_l2, n4x4_l2);
                }
            }
            _ => {
                decode_partition(fs, t, mi_row, mi_col, subsize, n8x8_l2);
                decode_partition(fs, t, mi_row, mi_col + hbs, subsize, n8x8_l2);
                decode_partition(fs, t, mi_row + hbs, mi_col, subsize, n8x8_l2);
                decode_partition(fs, t, mi_row + hbs, mi_col + hbs, subsize, n8x8_l2);
            }
        }
    }
    if bsize == BLOCK_8X8 || p != 3 {
        let [a, l] = PARTITION_CONTEXT_LOOKUP[subsize as usize];
        fs.above_partition[mi_col..mi_col + num_8x8].fill(a);
        let lr = mi_row & 7;
        t.left_partition[lr..lr + num_8x8].fill(l);
    }
}

fn decode_block(fs: &mut Fs, t: &mut Tile, mi_row: usize, mi_col: usize, bsize: u8, bwl: usize, bhl: usize) {
    let bw = 1usize << (bwl - 1);
    let bh = 1usize << (bhl - 1);
    let (mi_rows, mi_cols) = (fs.mi_rows, fs.mi_cols);
    let b = Blk {
        sb_type: bsize,
        mi_row,
        mi_col,
        bw,
        bh,
        bwl,
        x_mis: bw.min(mi_cols - mi_col),
        y_mis: bh.min(mi_rows - mi_row),
        to_top: -((mi_row * 8 * 8) as i32),
        to_bottom: (mi_rows as i32 - bh as i32 - mi_row as i32) * 64,
        to_left: -((mi_col * 8 * 8) as i32),
        to_right: (mi_cols as i32 - bw as i32 - mi_col as i32) * 64,
        above: if mi_row != 0 { Some(fs.mi[(mi_row - 1) * mi_cols + mi_col]) } else { None },
        left: if mi_col > t.col_start { Some(fs.mi[mi_row * mi_cols + mi_col - 1]) } else { None },
    };
    let mut mi = Mi { sb_type: bsize, ..Mi::default() };
    if fs.h.intra() {
        time(Stage::Modes, || read_intra_frame_mode_info(fs, t, &b, &mut mi));
    } else {
        time(Stage::Modes, || read_inter_frame_mode_info(fs, t, &b, &mut mi));
        for y in 0..b.y_mis {
            for x in 0..b.x_mis {
                fs.mvs[(mi_row + y) * mi_cols + mi_col + x] = MvRef { ref_frame: mi.ref_frame, mv: mi.mv };
            }
        }
    }

    if mi.skip {
        // Reset the coefficient contexts the block covers.
        for p in 0..3 {
            let ss = (p > 0) as usize;
            let n4w = (bw << 1) >> ss;
            let n4h = (bh << 1) >> ss;
            let a = (mi_col * 2) >> ss;
            fs.above_nz[p][a..a + n4w].fill(0);
            let l = ((mi_row * 2) & 15) >> ss;
            t.left_nz[p][l..l + n4h].fill(0);
        }
    }

    if !mi.is_inter() {
        for p in 0..3 {
            let ss = (p > 0) as usize;
            let tx = if p == 0 { mi.tx_size as usize } else { uv_tx_size(&mi) };
            let (maxw, maxh) = max_blocks(&b, ss);
            let step = 1 << tx;
            let mut row = 0;
            while row < maxh.0 {
                let mut col = 0;
                while col < maxw.0 {
                    intra_block(fs, t, &b, &mi, p, row, col, tx, maxw.1, maxh.1);
                    col += step;
                }
                row += step;
            }
        }
    } else {
        time(Stage::Inter, || predict_inter(fs, t, &b, &mi));
        if !mi.skip {
            let mut eobtotal = 0;
            for p in 0..3 {
                let ss = (p > 0) as usize;
                let tx = if p == 0 { mi.tx_size as usize } else { uv_tx_size(&mi) };
                let (maxw, maxh) = max_blocks(&b, ss);
                let step = 1 << tx;
                let mut row = 0;
                while row < maxh.0 {
                    let mut col = 0;
                    while col < maxw.0 {
                        let eob = tokens(fs, t, &b, &mi, p, row, col, tx, 0, maxw.1, maxh.1);
                        if eob > 0 {
                            let lossless = fs.h.lossless;
                            let (plane, at) = dst_at(fs, &b, p, row, col);
                            time(Stage::Transform, || idct::inverse(&mut t.coefs[..], &mut t.tx_tmp, &mut plane.data, at, plane.stride, tx, 0, lossless, eob));
                        }
                        eobtotal += eob;
                        col += step;
                    }
                    row += step;
                }
            }
            if bsize >= BLOCK_8X8 && eobtotal == 0 {
                mi.skip = true;
            }
        }
    }

    for y in 0..b.y_mis {
        let at = (mi_row + y) * mi_cols + mi_col;
        fs.mi[at..at + b.x_mis].fill(mi);
    }
    if fs.h.filter_level != 0 {
        let lvl = fs.lf_lvl[mi.segment_id as usize][mi.ref_frame[0].max(0) as usize][MODE_LF_LUT[mi.mode as usize] as usize];
        let lfm = &mut fs.lfm[(mi_row >> 3) * fs.lfm_stride + (mi_col >> 3)];
        lf::build_mask(lfm, &mi, lvl, mi_row, mi_col, bw, bh);
    }
}

/// How many 4x4 columns and rows of the block are inside the frame, and the
/// same as libvpx's max_blocks_wide/high (0 when the block is wholly inside).
fn max_blocks(b: &Blk, ss: usize) -> ((usize, usize), (usize, usize)) {
    let n4w = ((b.bw << 1) >> ss) as i32;
    let n4h = ((b.bh << 1) >> ss) as i32;
    let w = n4w + if b.to_right >= 0 { 0 } else { b.to_right >> (5 + ss) };
    let h = n4h + if b.to_bottom >= 0 { 0 } else { b.to_bottom >> (5 + ss) };
    let mw = if b.to_right >= 0 { 0 } else { w as usize };
    let mh = if b.to_bottom >= 0 { 0 } else { h as usize };
    ((w as usize, mw), (h as usize, mh))
}

fn uv_tx_size(mi: &Mi) -> usize {
    UV_TXSIZE_LOOKUP[mi.sb_type as usize][mi.tx_size as usize][1][1] as usize
}

/// The plane and the offset of 4x4 unit (row, col) of the block.
fn dst_at<'b>(fs: &'b mut Fs, b: &Blk, p: usize, row: usize, col: usize) -> (&'b mut Plane, usize) {
    let ss = (p > 0) as usize;
    let plane = &mut fs.frame.planes[p];
    let x = ((b.mi_col * 8) >> ss) + col * 4;
    let y = ((b.mi_row * 8) >> ss) + row * 4;
    let at = y * plane.stride + x;
    (plane, at)
}

#[allow(clippy::too_many_arguments)]
fn intra_block(fs: &mut Fs, t: &mut Tile, b: &Blk, mi: &Mi, p: usize, row: usize, col: usize, tx: usize, maxw: usize, maxh: usize) {
    let ss = (p > 0) as usize;
    let mut mode = if p == 0 { mi.mode } else { mi.uv_mode };
    if mi.sb_type < BLOCK_8X8 && p == 0 {
        mode = mi.bmode[(row << 1) + col];
    }
    let n4_wl = b.bwl - ss;
    let x = ((b.mi_col * 8) >> ss) + col * 4;
    let y = ((b.mi_row * 8) >> ss) + row * 4;
    let e = Edges {
        x,
        y,
        have_top: row != 0 || b.above.is_some(),
        have_left: col != 0 || b.left.is_some(),
        have_right: col + (1 << tx) < (1 << n4_wl),
        frame_w: (fs.mi_cols * 8) >> ss,
        frame_h: (fs.mi_rows * 8) >> ss,
        crosses_right: b.to_right < 0,
        crosses_bottom: b.to_bottom < 0,
    };
    {
        let plane = &mut fs.frame.planes[p];
        time(Stage::Intra, || intra::predict(&mut plane.data, plane.stride, mode, tx, &e));
    }
    if !mi.skip {
        let lossless = fs.h.lossless;
        let tx_type = if p > 0 || lossless { 0 } else { INTRA_MODE_TO_TX_TYPE[mode as usize] as usize };
        let eob = tokens(fs, t, b, mi, p, row, col, tx, tx_type, maxw, maxh);
        if eob > 0 {
            let plane = &mut fs.frame.planes[p];
            let at = y * plane.stride + x;
            time(Stage::Transform, || idct::inverse(&mut t.coefs[..], &mut t.tx_tmp, &mut plane.data, at, plane.stride, tx, tx_type, lossless, eob));
        }
    }
}

/// The scan order for a transform size and type: (scan, neighbours).
fn scan(tx: usize, tx_type: usize) -> (&'static [i16], &'static [i16]) {
    match (tx, tx_type) {
        (0, 1) => (&ROW_SCAN_4X4, &ROW_SCAN_4X4_NEIGHBORS),
        (0, 2) => (&COL_SCAN_4X4, &COL_SCAN_4X4_NEIGHBORS),
        (0, _) => (&DEFAULT_SCAN_4X4, &DEFAULT_SCAN_4X4_NEIGHBORS),
        (1, 1) => (&ROW_SCAN_8X8, &ROW_SCAN_8X8_NEIGHBORS),
        (1, 2) => (&COL_SCAN_8X8, &COL_SCAN_8X8_NEIGHBORS),
        (1, _) => (&DEFAULT_SCAN_8X8, &DEFAULT_SCAN_8X8_NEIGHBORS),
        (2, 1) => (&ROW_SCAN_16X16, &ROW_SCAN_16X16_NEIGHBORS),
        (2, 2) => (&COL_SCAN_16X16, &COL_SCAN_16X16_NEIGHBORS),
        (2, _) => (&DEFAULT_SCAN_16X16, &DEFAULT_SCAN_16X16_NEIGHBORS),
        _ => (&DEFAULT_SCAN_32X32, &DEFAULT_SCAN_32X32_NEIGHBORS),
    }
}

/// Reads a transform block's coefficients into the tile's buffer (dequantized,
/// in raster order) and updates the nonzero contexts; returns the number of
/// coded positions.
#[allow(clippy::too_many_arguments)]
fn tokens(fs: &mut Fs, t: &mut Tile, b: &Blk, mi: &Mi, p: usize, row: usize, col: usize, tx: usize, tx_type: usize, maxw: usize, maxh: usize) -> usize {
    let ss = (p > 0) as usize;
    let a_at = ((b.mi_col * 2) >> ss) + col;
    let l_at = (((b.mi_row * 2) & 15) >> ss) + row;
    let n = 1usize << tx;
    let a = &fs.above_nz[p][a_at..a_at + n];
    let l = &t.left_nz[p][l_at..l_at + n];
    let ctx = a.iter().any(|&v| v != 0) as usize + l.iter().any(|&v| v != 0) as usize;
    let (sc, nb) = if p > 0 || fs.h.lossless { scan(tx, 0) } else { scan(tx, tx_type) };
    let plane_type = (p > 0) as usize;
    let inter = mi.is_inter() as usize;
    let dq = fs.dequant[mi.segment_id as usize][plane_type];
    let eob = time(Stage::Coefficients, || decode_coefs(
        &mut t.r,
        &fs.fc.coef[tx][plane_type][inter],
        &mut fs.counts.coef[tx][plane_type][inter],
        &mut fs.counts.eob_branch[tx][plane_type][inter],
        tx,
        dq,
        ctx,
        sc,
        nb,
        &mut t.coefs[..],
        &mut t.token_cache,
    ));
    let nz = (eob > 0) as u8;
    for i in 0..n {
        fs.above_nz[p][a_at + i] = if maxw != 0 && col + i >= maxw { 0 } else { nz };
        t.left_nz[p][l_at + i] = if maxh != 0 && row + i >= maxh { 0 } else { nz };
    }
    eob
}

#[allow(clippy::too_many_arguments)]
fn decode_coefs(
    r: &mut BoolDecoder,
    probs: &[[[u8; 3]; 6]; 6],
    counts: &mut [[[u32; 4]; 6]; 6],
    eob_counts: &mut [[u32; 6]; 6],
    tx: usize,
    dq: [i32; 2],
    mut ctx: usize,
    scan: &[i16],
    nb: &[i16],
    coefs: &mut [i32],
    cache: &mut [u8; 1024],
) -> usize {
    let max_eob = 16usize << (tx << 1);
    let bands: &[u8] = if tx == 0 { &COEFBAND_4X4 } else { &COEFBAND_8X8PLUS };
    let dq_shift = (tx == 3) as u32;
    // Contexts only look at earlier positions in the scan, which this block
    // has already written, so the cache needn't be cleared.
    let mut dqv = dq[0];
    let mut c = 0usize;
    let context = |cache: &[u8; 1024], c: usize| -> usize {
        (1 + cache[nb[2 * c] as usize] as usize + cache[nb[2 * c + 1] as usize] as usize) >> 1
    };
    while c < max_eob {
        let mut band = bands[c] as usize;
        let mut prob = &probs[band][ctx];
        eob_counts[band][ctx] += 1;
        if !r.read(prob[0]) {
            counts[band][ctx][3] += 1;
            break;
        }
        while !r.read(prob[1]) {
            counts[band][ctx][0] += 1;
            dqv = dq[1];
            cache[scan[c] as usize] = 0;
            c += 1;
            if c >= max_eob {
                return c;
            }
            ctx = context(cache, c);
            band = bands[c] as usize;
            prob = &probs[band][ctx];
        }
        let v: i32;
        if !r.read(prob[2]) {
            counts[band][ctx][1] += 1;
            cache[scan[c] as usize] = 1;
            v = dqv >> dq_shift;
        } else {
            counts[band][ctx][2] += 1;
            let pp = &PARETO8_FULL[prob[2] as usize - 1];
            if r.read(pp[0]) {
                let val;
                if r.read(pp[3]) {
                    cache[scan[c] as usize] = 5;
                    if r.read(pp[5]) {
                        if r.read(pp[7]) {
                            val = 67 + read_coeff(r, &CAT6_PROB);
                        } else {
                            val = 35 + read_coeff(r, &CAT5_PROB);
                        }
                    } else if r.read(pp[6]) {
                        val = 19 + read_coeff(r, &CAT4_PROB);
                    } else {
                        val = 11 + read_coeff(r, &CAT3_PROB);
                    }
                } else {
                    cache[scan[c] as usize] = 4;
                    if r.read(pp[4]) {
                        val = 7 + read_coeff(r, &CAT2_PROB);
                    } else {
                        val = 5 + read_coeff(r, &CAT1_PROB);
                    }
                }
                v = ((val as i64 * dqv as i64) >> dq_shift) as i32;
            } else if r.read(pp[1]) {
                cache[scan[c] as usize] = 3;
                v = ((3 + r.read(pp[2]) as i32) * dqv) >> dq_shift;
            } else {
                cache[scan[c] as usize] = 2;
                v = (2 * dqv) >> dq_shift;
            }
        }
        coefs[scan[c] as usize] = if r.read(128) { -v } else { v };
        c += 1;
        ctx = context(cache, c);
        dqv = dq[1];
    }
    c
}

fn read_coeff(r: &mut BoolDecoder, probs: &[u8]) -> i32 {
    probs.iter().fold(0, |v, &p| (v << 1) | r.read(p) as i32)
}

// ---- Mode info ----

fn read_segment_id(t: &mut Tile, seg: &Segmentation) -> u8 {
    t.r.tree(&SEGMENT_TREE, &seg.tree_probs) as u8
}

fn set_segment_id(fs: &mut Fs, b: &Blk, id: u8) {
    for y in 0..b.y_mis {
        let at = (b.mi_row + y) * fs.mi_cols + b.mi_col;
        fs.seg_map[at..at + b.x_mis].fill(id);
    }
}

fn copy_segment_ids(fs: &mut Fs, b: &Blk) {
    for y in 0..b.y_mis {
        let at = (b.mi_row + y) * fs.mi_cols + b.mi_col;
        fs.seg_map[at..at + b.x_mis].copy_from_slice(&fs.last_seg_map[at..at + b.x_mis]);
    }
}

fn read_skip(fs: &mut Fs, t: &mut Tile, b: &Blk, segment_id: u8) -> bool {
    if fs.seg.active(segment_id as usize, SEG_LVL_SKIP) {
        return true;
    }
    let ctx = b.above.map_or(0, |m| m.skip as usize) + b.left.map_or(0, |m| m.skip as usize);
    let skip = t.r.read(fs.fc.skip[ctx]);
    fs.counts.skip[ctx][skip as usize] += 1;
    skip
}

fn read_tx_size(fs: &mut Fs, t: &mut Tile, b: &Blk, bsize: u8, allow_select: bool) -> u8 {
    let max_tx = MAX_TXSIZE_LOOKUP[bsize as usize];
    let tx_mode = fs.h.tx_mode;
    if allow_select && tx_mode == TX_MODE_SELECT && bsize >= BLOCK_8X8 {
        let mut above = b.above.map_or(max_tx, |m| if m.skip { max_tx } else { m.tx_size });
        let mut left = b.left.map_or(max_tx, |m| if m.skip { max_tx } else { m.tx_size });
        if b.left.is_none() {
            left = above;
        }
        if b.above.is_none() {
            above = left;
        }
        let ctx = ((above + left) > max_tx) as usize;
        let probs: &[u8] = match max_tx {
            1 => &fs.fc.tx8[ctx],
            2 => &fs.fc.tx16[ctx],
            _ => &fs.fc.tx32[ctx],
        };
        let mut tx = t.r.read(probs[0]) as u8;
        if tx != 0 && max_tx >= 2 {
            tx += t.r.read(probs[1]) as u8;
            if tx != 1 && max_tx >= 3 {
                tx += t.r.read(probs[2]) as u8;
            }
        }
        match max_tx {
            1 => fs.counts.tx8[ctx][tx as usize] += 1,
            2 => fs.counts.tx16[ctx][tx as usize] += 1,
            _ => fs.counts.tx32[ctx][tx as usize] += 1,
        }
        tx
    } else {
        max_tx.min([0, 1, 2, 3, 3][tx_mode as usize])
    }
}

/// Keyframe luma mode probabilities for 4x4 sub-block `blk`: from the modes
/// above and to the left.
fn kf_y_probs(mi: &Mi, b: &Blk, blk: usize) -> &'static [u8; 9] {
    let above = if blk == 0 || blk == 1 {
        match b.above {
            Some(a) if !a.is_inter() => a.y_mode(blk + 2),
            _ => intra::DC_PRED,
        }
    } else {
        mi.bmode[blk - 2]
    };
    let left = if blk == 0 || blk == 2 {
        match b.left {
            Some(l) if !l.is_inter() => l.y_mode(blk + 1),
            _ => intra::DC_PRED,
        }
    } else {
        mi.bmode[blk - 1]
    };
    &KF_Y_MODE_PROB[above as usize][left as usize]
}

fn read_intra_frame_mode_info(fs: &mut Fs, t: &mut Tile, b: &Blk, mi: &mut Mi) {
    // Segment.
    mi.segment_id = 0;
    if fs.seg.enabled {
        if fs.seg.update_map {
            let id = read_segment_id(t, fs.seg);
            set_segment_id(fs, b, id);
            mi.segment_id = id;
        } else {
            copy_segment_ids(fs, b);
        }
    }
    mi.skip = read_skip(fs, t, b, mi.segment_id);
    mi.tx_size = read_tx_size(fs, t, b, mi.sb_type, true);
    mi.ref_frame = [INTRA_FRAME, NO_FRAME];
    let read = |mi: &Mi, blk: usize, t: &mut Tile| t.r.tree(&INTRA_MODE_TREE, kf_y_probs(mi, b, blk)) as u8;
    match mi.sb_type {
        0 => {
            for i in 0..4 {
                mi.bmode[i] = read(mi, i, t);
            }
            mi.mode = mi.bmode[3];
        }
        1 => {
            let m = read(mi, 0, t);
            mi.bmode[0] = m;
            mi.bmode[2] = m;
            let m = read(mi, 1, t);
            mi.bmode[1] = m;
            mi.bmode[3] = m;
            mi.mode = m;
        }
        2 => {
            let m = read(mi, 0, t);
            mi.bmode[0] = m;
            mi.bmode[1] = m;
            let m = read(mi, 2, t);
            mi.bmode[2] = m;
            mi.bmode[3] = m;
            mi.mode = m;
        }
        _ => mi.mode = read(mi, 0, t),
    }
    mi.uv_mode = t.r.tree(&INTRA_MODE_TREE, &KF_UV_MODE_PROB[mi.mode as usize]) as u8;
}

fn read_inter_frame_mode_info(fs: &mut Fs, t: &mut Tile, b: &Blk, mi: &mut Mi) {
    // Segment, predicted from the last frame's map.
    mi.segment_id = 0;
    if fs.seg.enabled {
        let mut predicted = 8u8;
        for y in 0..b.y_mis {
            let at = (b.mi_row + y) * fs.mi_cols + b.mi_col;
            for &s in &fs.last_seg_map[at..at + b.x_mis] {
                predicted = predicted.min(s);
            }
        }
        if !fs.seg.update_map {
            copy_segment_ids(fs, b);
            mi.segment_id = predicted;
        } else {
            let id = if fs.seg.temporal_update {
                let ctx = b.above.map_or(0, |m| m.seg_id_predicted as usize) + b.left.map_or(0, |m| m.seg_id_predicted as usize);
                mi.seg_id_predicted = t.r.read(fs.seg.pred_probs[ctx]);
                if mi.seg_id_predicted { predicted } else { read_segment_id(t, fs.seg) }
            } else {
                read_segment_id(t, fs.seg)
            };
            set_segment_id(fs, b, id);
            mi.segment_id = id;
        }
    }
    mi.skip = read_skip(fs, t, b, mi.segment_id);
    let inter = if fs.seg.active(mi.segment_id as usize, SEG_LVL_REF_FRAME) {
        fs.seg.feature_data[mi.segment_id as usize][SEG_LVL_REF_FRAME] != INTRA_FRAME as i16
    } else {
        let ctx = match (b.above, b.left) {
            (Some(a), Some(l)) => {
                let (ai, li) = (!a.is_inter(), !l.is_inter());
                if ai && li { 3 } else { (ai || li) as usize }
            }
            (Some(e), None) | (None, Some(e)) => 2 * (!e.is_inter()) as usize,
            (None, None) => 0,
        };
        let v = t.r.read(fs.fc.is_inter[ctx]);
        fs.counts.is_inter[ctx][v as usize] += 1;
        v
    };
    mi.tx_size = read_tx_size(fs, t, b, mi.sb_type, !mi.skip || !inter);
    if inter {
        read_inter_block_mode_info(fs, t, b, mi);
    } else {
        read_intra_block_mode_info(fs, t, mi);
    }
}

fn read_intra_block_mode_info(fs: &mut Fs, t: &mut Tile, mi: &mut Mi) {
    let read_y = |fs: &mut Fs, t: &mut Tile, group: usize| {
        let m = t.r.tree(&INTRA_MODE_TREE, &fs.fc.y_mode[group]) as u8;
        fs.counts.y_mode[group][m as usize] += 1;
        m
    };
    match mi.sb_type {
        0 => {
            for i in 0..4 {
                mi.bmode[i] = read_y(fs, t, 0);
            }
            mi.mode = mi.bmode[3];
        }
        1 => {
            let m = read_y(fs, t, 0);
            mi.bmode[0] = m;
            mi.bmode[2] = m;
            let m = read_y(fs, t, 0);
            mi.bmode[1] = m;
            mi.bmode[3] = m;
            mi.mode = m;
        }
        2 => {
            let m = read_y(fs, t, 0);
            mi.bmode[0] = m;
            mi.bmode[1] = m;
            let m = read_y(fs, t, 0);
            mi.bmode[2] = m;
            mi.bmode[3] = m;
            mi.mode = m;
        }
        s => mi.mode = read_y(fs, t, SIZE_GROUP_LOOKUP[s as usize] as usize),
    }
    let uv = t.r.tree(&INTRA_MODE_TREE, &fs.fc.uv_mode[mi.mode as usize]) as u8;
    fs.counts.uv_mode[mi.mode as usize][uv as usize] += 1;
    mi.uv_mode = uv;
    mi.interp_filter = 3;
    mi.ref_frame = [INTRA_FRAME, NO_FRAME];
}

fn read_ref_frames(fs: &mut Fs, t: &mut Tile, b: &Blk, segment_id: u8) -> [i8; 2] {
    if fs.seg.active(segment_id as usize, SEG_LVL_REF_FRAME) {
        return [fs.seg.feature_data[segment_id as usize][SEG_LVL_REF_FRAME] as i8, NO_FRAME];
    }
    let h = fs.h;
    let compound = match h.reference_mode {
        2 => {
            let ctx = comp_inter_ctx(h, b);
            let v = t.r.read(fs.fc.comp_inter[ctx]);
            fs.counts.comp_inter[ctx][v as usize] += 1;
            v
        }
        m => m == 1,
    };
    if compound {
        let idx = h.sign_bias[h.comp_fixed_ref as usize] as usize;
        let ctx = comp_ref_ctx(h, b);
        let bit = t.r.read(fs.fc.comp_ref[ctx]);
        fs.counts.comp_ref[ctx][bit as usize] += 1;
        let mut r = [0i8; 2];
        r[idx] = h.comp_fixed_ref;
        r[1 - idx] = h.comp_var_ref[bit as usize];
        r
    } else {
        let ctx0 = single_ref_p1_ctx(b);
        let bit0 = t.r.read(fs.fc.single_ref[ctx0][0]);
        fs.counts.single_ref[ctx0][0][bit0 as usize] += 1;
        let r0 = if bit0 {
            let ctx1 = single_ref_p2_ctx(b);
            let bit1 = t.r.read(fs.fc.single_ref[ctx1][1]);
            fs.counts.single_ref[ctx1][1][bit1 as usize] += 1;
            if bit1 { ALTREF_FRAME } else { GOLDEN_FRAME }
        } else {
            LAST_FRAME
        };
        [r0, NO_FRAME]
    }
}

fn comp_inter_ctx(h: &Header, b: &Blk) -> usize {
    let fixed = h.comp_fixed_ref;
    match (b.above, b.left) {
        (Some(a), Some(l)) => {
            if !a.has_second_ref() && !l.has_second_ref() {
                ((a.ref_frame[0] == fixed) ^ (l.ref_frame[0] == fixed)) as usize
            } else if !a.has_second_ref() {
                2 + (a.ref_frame[0] == fixed || !a.is_inter()) as usize
            } else if !l.has_second_ref() {
                2 + (l.ref_frame[0] == fixed || !l.is_inter()) as usize
            } else {
                4
            }
        }
        (Some(e), None) | (None, Some(e)) => {
            if !e.has_second_ref() { (e.ref_frame[0] == fixed) as usize } else { 3 }
        }
        (None, None) => 1,
    }
}

fn comp_ref_ctx(h: &Header, b: &Blk) -> usize {
    let fix_ref_idx = h.sign_bias[h.comp_fixed_ref as usize] as usize;
    let var_ref_idx = 1 - fix_ref_idx;
    let var1 = h.comp_var_ref[1];
    let var0 = h.comp_var_ref[0];
    let fixed = h.comp_fixed_ref;
    match (b.above, b.left) {
        (Some(a), Some(l)) => {
            let (ai, li) = (!a.is_inter(), !l.is_inter());
            if ai && li {
                2
            } else if ai || li {
                let e = if ai { l } else { a };
                if !e.has_second_ref() {
                    1 + 2 * (e.ref_frame[0] != var1) as usize
                } else {
                    1 + 2 * (e.ref_frame[var_ref_idx] != var1) as usize
                }
            } else {
                let l_sg = !l.has_second_ref();
                let a_sg = !a.has_second_ref();
                let vrfa = if a_sg { a.ref_frame[0] } else { a.ref_frame[var_ref_idx] };
                let vrfl = if l_sg { l.ref_frame[0] } else { l.ref_frame[var_ref_idx] };
                if vrfa == vrfl && var1 == vrfa {
                    0
                } else if l_sg && a_sg {
                    if (vrfa == fixed && vrfl == var0) || (vrfl == fixed && vrfa == var0) {
                        4
                    } else if vrfa == vrfl {
                        3
                    } else {
                        1
                    }
                } else if l_sg || a_sg {
                    let vrfc = if l_sg { vrfa } else { vrfl };
                    let rfs = if a_sg { vrfa } else { vrfl };
                    if vrfc == var1 && rfs != var1 {
                        1
                    } else if rfs == var1 && vrfc != var1 {
                        2
                    } else {
                        4
                    }
                } else if vrfa == vrfl {
                    4
                } else {
                    2
                }
            }
        }
        (Some(e), None) | (None, Some(e)) => {
            if !e.is_inter() {
                2
            } else if e.has_second_ref() {
                4 * (e.ref_frame[var_ref_idx] != var1) as usize
            } else {
                3 * (e.ref_frame[0] != var1) as usize
            }
        }
        (None, None) => 2,
    }
}

fn single_ref_p1_ctx(b: &Blk) -> usize {
    const L: i8 = LAST_FRAME;
    match (b.above, b.left) {
        (Some(a), Some(l)) => {
            let (ai, li) = (!a.is_inter(), !l.is_inter());
            if ai && li {
                2
            } else if ai || li {
                let e = if ai { l } else { a };
                if !e.has_second_ref() {
                    4 * (e.ref_frame[0] == L) as usize
                } else {
                    1 + (e.ref_frame[0] == L || e.ref_frame[1] == L) as usize
                }
            } else {
                let (a2, l2) = (a.has_second_ref(), l.has_second_ref());
                let (a0, a1, l0, l1) = (a.ref_frame[0], a.ref_frame[1], l.ref_frame[0], l.ref_frame[1]);
                if a2 && l2 {
                    1 + (a0 == L || a1 == L || l0 == L || l1 == L) as usize
                } else if a2 || l2 {
                    let rfs = if !a2 { a0 } else { l0 };
                    let crf1 = if a2 { a0 } else { l0 };
                    let crf2 = if a2 { a1 } else { l1 };
                    if rfs == L {
                        3 + (crf1 == L || crf2 == L) as usize
                    } else {
                        (crf1 == L || crf2 == L) as usize
                    }
                } else {
                    2 * (a0 == L) as usize + 2 * (l0 == L) as usize
                }
            }
        }
        (Some(e), None) | (None, Some(e)) => {
            if !e.is_inter() {
                2
            } else if !e.has_second_ref() {
                4 * (e.ref_frame[0] == L) as usize
            } else {
                1 + (e.ref_frame[0] == L || e.ref_frame[1] == L) as usize
            }
        }
        (None, None) => 2,
    }
}

fn single_ref_p2_ctx(b: &Blk) -> usize {
    const L: i8 = LAST_FRAME;
    const G: i8 = GOLDEN_FRAME;
    const A: i8 = ALTREF_FRAME;
    match (b.above, b.left) {
        (Some(a), Some(l)) => {
            let (ai, li) = (!a.is_inter(), !l.is_inter());
            if ai && li {
                2
            } else if ai || li {
                let e = if ai { l } else { a };
                if !e.has_second_ref() {
                    if e.ref_frame[0] == L { 3 } else { 4 * (e.ref_frame[0] == G) as usize }
                } else {
                    1 + 2 * (e.ref_frame[0] == G || e.ref_frame[1] == G) as usize
                }
            } else {
                let (a2, l2) = (a.has_second_ref(), l.has_second_ref());
                let (a0, a1, l0, l1) = (a.ref_frame[0], a.ref_frame[1], l.ref_frame[0], l.ref_frame[1]);
                if a2 && l2 {
                    if a0 == l0 && a1 == l1 {
                        3 * (a0 == G || a1 == G || l0 == G || l1 == G) as usize
                    } else {
                        2
                    }
                } else if a2 || l2 {
                    let rfs = if !a2 { a0 } else { l0 };
                    let crf1 = if a2 { a0 } else { l0 };
                    let crf2 = if a2 { a1 } else { l1 };
                    if rfs == G {
                        3 + (crf1 == G || crf2 == G) as usize
                    } else if rfs == A {
                        (crf1 == G || crf2 == G) as usize
                    } else {
                        1 + 2 * (crf1 == G || crf2 == G) as usize
                    }
                } else if a0 == L && l0 == L {
                    3
                } else if a0 == L || l0 == L {
                    let edge0 = if a0 == L { l0 } else { a0 };
                    4 * (edge0 == G) as usize
                } else {
                    2 * (a0 == G) as usize + 2 * (l0 == G) as usize
                }
            }
        }
        (Some(e), None) | (None, Some(e)) => {
            if !e.is_inter() || (e.ref_frame[0] == L && !e.has_second_ref()) {
                2
            } else if !e.has_second_ref() {
                4 * (e.ref_frame[0] == G) as usize
            } else {
                3 * (e.ref_frame[0] == G || e.ref_frame[1] == G) as usize
            }
        }
        (None, None) => 2,
    }
}

fn read_inter_mode(fs: &mut Fs, t: &mut Tile, ctx: usize) -> u8 {
    let m = t.r.tree(&INTER_MODE_TREE, &fs.fc.inter_mode[ctx]);
    fs.counts.inter_mode[ctx][m] += 1;
    NEARESTMV + m as u8
}

fn use_mv_hp(mv: Mv) -> bool {
    (mv.row as i32).abs() < 64 && (mv.col as i32).abs() < 64
}

fn lower_mv_precision(mv: &mut Mv, allow_hp: bool) {
    if !(allow_hp && use_mv_hp(*mv)) {
        if mv.row & 1 != 0 {
            mv.row += if mv.row > 0 { -1 } else { 1 };
        }
        if mv.col & 1 != 0 {
            mv.col += if mv.col > 0 { -1 } else { 1 };
        }
    }
}

fn read_mv_component(fs: &Fs, t: &mut Tile, comp: usize, use_hp: bool) -> i32 {
    let p = &fs.fc.mv[comp];
    let sign = t.r.read(p.sign);
    let class = t.r.tree(&MV_CLASS_TREE, &p.classes) as i32;
    let class0 = class == 0;
    let (d, mut mag) = if class0 {
        (t.r.read(p.class0[0]) as i32, 0)
    } else {
        let n = class as usize; // class + CLASS0_BITS - 1 bits
        let mut d = 0;
        for i in 0..n {
            d |= (t.r.read(p.bits[i]) as i32) << i;
        }
        (d, 2 << (class + 2))
    };
    let fr = t.r.tree(&MV_FP_TREE, if class0 { &p.class0_fp[d as usize] } else { &p.fp }) as i32;
    let hp = if use_hp { t.r.read(if class0 { p.class0_hp } else { p.hp }) as i32 } else { 1 };
    mag += ((d << 3) | (fr << 1) | hp) + 1;
    if sign { -mag } else { mag }
}

fn count_mv_component(c: &mut super::probs::MvComponentCounts, v: i32) {
    let s = (v < 0) as usize;
    c.sign[s] += 1;
    let z = v.abs() - 1;
    let class = if z >= 2 * 4096 { 10 } else { log2_floor((z >> 3) as u32) };
    let base = if class > 0 { 2 << (class + 2) } else { 0 };
    let o = z - base;
    c.classes[class as usize] += 1;
    let d = o >> 3;
    let f = ((o >> 1) & 3) as usize;
    let e = (o & 1) as usize;
    if class == 0 {
        c.class0[d as usize] += 1;
        c.class0_fp[d as usize][f] += 1;
        c.class0_hp[e] += 1;
    } else {
        for i in 0..class as usize {
            c.bits[i][((d >> i) & 1) as usize] += 1;
        }
        c.fp[f] += 1;
        c.hp[e] += 1;
    }
}

/// libvpx's log_in_base_2 table: floor(log2(n)) for n >= 1, 0 for n = 0.
fn log2_floor(n: u32) -> i32 {
    if n == 0 { 0 } else { 31 - n.leading_zeros() as i32 }
}

fn read_mv(fs: &mut Fs, t: &mut Tile, reference: Mv) -> Mv {
    let joint = t.r.tree(&MV_JOINT_TREE, &fs.fc.mv_joints);
    let use_hp = fs.h.allow_hp && use_mv_hp(reference);
    let mut diff = (0, 0);
    if joint == 2 || joint == 3 {
        diff.0 = read_mv_component(fs, t, 0, use_hp);
    }
    if joint == 1 || joint == 3 {
        diff.1 = read_mv_component(fs, t, 1, use_hp);
    }
    fs.counts.mv_joints[joint] += 1;
    if diff.0 != 0 {
        count_mv_component(&mut fs.counts.mv[0], diff.0);
    }
    if diff.1 != 0 {
        count_mv_component(&mut fs.counts.mv[1], diff.1);
    }
    Mv { row: (reference.row as i32 + diff.0) as i16, col: (reference.col as i32 + diff.1) as i16 }
}

/// The candidate block at an offset, if inside the frame and tile.
fn candidate(fs: &Fs, t: &Tile, b: &Blk, pos: [i8; 2]) -> Option<Mi> {
    let r = b.mi_row as i32 + pos[0] as i32;
    let c = b.mi_col as i32 + pos[1] as i32;
    if r < 0 || c < t.col_start as i32 || r >= fs.mi_rows as i32 || c >= t.col_end as i32 {
        return None;
    }
    Some(fs.mi[r as usize * fs.mi_cols + c as usize])
}

fn sub_block_mv(c: &Mi, which: usize, search_col: i8, block: i32) -> Mv {
    if block >= 0 && c.sb_type < BLOCK_8X8 {
        c.bmv[IDX_N_COLUMN_TO_SUBBLOCK[block as usize][(search_col == 0) as usize] as usize][which]
    } else {
        c.mv[which]
    }
}

fn scale_mv(c: &Mi, which: usize, ref_frame: i8, sign_bias: &[bool; 4]) -> Mv {
    let mut mv = c.mv[which];
    if sign_bias[c.ref_frame[which] as usize] != sign_bias[ref_frame as usize] {
        mv.row = -mv.row;
        mv.col = -mv.col;
    }
    mv
}

/// libvpx's dec_find_mv_refs: up to two candidate motion vectors for a
/// reference frame, from neighbouring blocks and the previous frame.
fn find_mv_refs(fs: &Fs, t: &Tile, b: &Blk, mode: u8, ref_frame: i8, block: i32) -> ([Mv; 2], usize) {
    let mut list = [Mv::default(); 2];
    let mut count = 0usize;
    let early_break = mode != NEARMV;
    let search = &MV_REF_BLOCKS[b.sb_type as usize];
    let sign_bias = &fs.h.sign_bias;
    let prev = fs.prev_mvs.map(|p| p[b.mi_row * fs.mi_cols + b.mi_col]);

    // Adds a vector; true when the search is done.
    let add = |mv: Mv, list: &mut [Mv; 2], count: &mut usize| -> bool {
        if *count > 0 {
            if mv != list[0] {
                list[*count] = mv;
                *count += 1;
                return true;
            }
            false
        } else {
            list[0] = mv;
            *count = 1;
            early_break
        }
    };

    let done = 'search: {
        let mut different_ref_found = false;
        let mut i = 0;
        if block >= 0 {
            while i < 2 {
                let pos = search[i];
                if let Some(c) = candidate(fs, t, b, pos) {
                    different_ref_found = true;
                    if c.ref_frame[0] == ref_frame {
                        if add(sub_block_mv(&c, 0, pos[1], block), &mut list, &mut count) {
                            break 'search true;
                        }
                    } else if c.ref_frame[1] == ref_frame && add(sub_block_mv(&c, 1, pos[1], block), &mut list, &mut count) {
                        break 'search true;
                    }
                }
                i += 1;
            }
        }
        while i < 8 {
            if let Some(c) = candidate(fs, t, b, search[i]) {
                different_ref_found = true;
                if c.ref_frame[0] == ref_frame {
                    if add(c.mv[0], &mut list, &mut count) {
                        break 'search true;
                    }
                } else if c.ref_frame[1] == ref_frame && add(c.mv[1], &mut list, &mut count) {
                    break 'search true;
                }
            }
            i += 1;
        }
        if let Some(p) = prev {
            if p.ref_frame[0] == ref_frame {
                if add(p.mv[0], &mut list, &mut count) {
                    break 'search true;
                }
            } else if p.ref_frame[1] == ref_frame && add(p.mv[1], &mut list, &mut count) {
                break 'search true;
            }
        }
        if different_ref_found {
            for &pos in search.iter() {
                if let Some(c) = candidate(fs, t, b, pos) {
                    if c.is_inter() {
                        if c.ref_frame[0] != ref_frame && add(scale_mv(&c, 0, ref_frame, sign_bias), &mut list, &mut count) {
                            break 'search true;
                        }
                        if c.has_second_ref()
                            && c.ref_frame[1] != ref_frame
                            && c.mv[1] != c.mv[0]
                            && add(scale_mv(&c, 1, ref_frame, sign_bias), &mut list, &mut count)
                        {
                            break 'search true;
                        }
                    }
                }
            }
        }
        if let Some(p) = prev {
            if p.ref_frame[0] != ref_frame && p.ref_frame[0] > INTRA_FRAME {
                let mut mv = p.mv[0];
                if sign_bias[p.ref_frame[0] as usize] != sign_bias[ref_frame as usize] {
                    mv.row = -mv.row;
                    mv.col = -mv.col;
                }
                if add(mv, &mut list, &mut count) {
                    break 'search true;
                }
            }
            if p.ref_frame[1] > INTRA_FRAME && p.ref_frame[1] != ref_frame && p.mv[1] != p.mv[0] {
                let mut mv = p.mv[1];
                if sign_bias[p.ref_frame[1] as usize] != sign_bias[ref_frame as usize] {
                    mv.row = -mv.row;
                    mv.col = -mv.col;
                }
                if add(mv, &mut list, &mut count) {
                    break 'search true;
                }
            }
        }
        false
    };
    if !done {
        count = if mode == NEARMV { 2 } else { 1 };
    }
    // Clamp to 16 pixels beyond the frame.
    for mv in list.iter_mut().take(count) {
        mv.col = (mv.col as i32).clamp(b.to_left - 128, b.to_right + 128) as i16;
        mv.row = (mv.row as i32).clamp(b.to_top - 128, b.to_bottom + 128) as i16;
    }
    (list, count)
}

fn mode_context(fs: &Fs, t: &Tile, b: &Blk, bsize: u8) -> usize {
    let search = &MV_REF_BLOCKS[bsize as usize];
    let mut counter = 0usize;
    for &pos in search.iter().take(2) {
        if let Some(c) = candidate(fs, t, b, pos) {
            counter += MODE_2_COUNTER[c.mode as usize] as usize;
        }
    }
    COUNTER_TO_CONTEXT[counter] as usize
}

fn append_sub8x8_mvs(fs: &Fs, t: &Tile, b: &Blk, mi: &Mi, b_mode: u8, block: usize, r: usize) -> Mv {
    let ref_frame = mi.ref_frame[r];
    match block {
        0 => {
            let (list, count) = find_mv_refs(fs, t, b, b_mode, ref_frame, 0);
            list[count - 1]
        }
        1 | 2 => {
            if b_mode == NEARESTMV {
                mi.bmv[0][r]
            } else {
                let (list, _) = find_mv_refs(fs, t, b, b_mode, ref_frame, block as i32);
                list.into_iter().find(|&m| m != mi.bmv[0][r]).unwrap_or_default()
            }
        }
        _ => {
            if b_mode == NEARESTMV {
                mi.bmv[2][r]
            } else if mi.bmv[2][r] != mi.bmv[1][r] {
                mi.bmv[1][r]
            } else if mi.bmv[2][r] != mi.bmv[0][r] {
                mi.bmv[0][r]
            } else {
                let (list, _) = find_mv_refs(fs, t, b, b_mode, ref_frame, block as i32);
                list.into_iter().find(|&m| m != mi.bmv[2][r]).unwrap_or_default()
            }
        }
    }
}

fn read_inter_block_mode_info(fs: &mut Fs, t: &mut Tile, b: &Blk, mi: &mut Mi) {
    let bsize = mi.sb_type;
    let allow_hp = fs.h.allow_hp;
    mi.ref_frame = read_ref_frames(fs, t, b, mi.segment_id);
    let compound = mi.has_second_ref();
    let nrefs = 1 + compound as usize;
    let ctx = mode_context(fs, t, b, bsize);
    if fs.seg.active(mi.segment_id as usize, SEG_LVL_SKIP) {
        mi.mode = ZEROMV;
    } else if bsize >= BLOCK_8X8 {
        mi.mode = read_inter_mode(fs, t, ctx);
    }
    mi.interp_filter = if fs.h.interp_filter == SWITCHABLE {
        let lt = b.left.map_or(3, |m| m.interp_filter);
        let at = b.above.map_or(3, |m| m.interp_filter);
        let fctx = if lt == at {
            lt
        } else if lt == 3 {
            at
        } else if at == 3 {
            lt
        } else {
            3
        } as usize;
        let f = t.r.tree(&SWITCHABLE_INTERP_TREE, &fs.fc.interp_filter[fctx]);
        fs.counts.interp_filter[fctx][f] += 1;
        f as u8
    } else {
        fs.h.interp_filter
    };

    let mut best = [Mv::default(); 2];
    if bsize < BLOCK_8X8 {
        let num_w = if bsize == 1 || bsize == 0 { 1 } else { 2 }; // 4x4 blocks across: 4X4, 4X8 -> 1
        let num_h = if bsize == 2 || bsize == 0 { 1 } else { 2 };
        // libvpx: num_4x4_w = 1 << bmode_blocks_wl (1 for 4-wide), etc.
        let (step_w, step_h) = (num_w, num_h);
        let mut got_new = false;
        let mut b_mode = 0;
        let mut idy = 0;
        while idy < 2 {
            let mut idx = 0;
            while idx < 2 {
                let j = idy * 2 + idx;
                b_mode = read_inter_mode(fs, t, ctx);
                let mut sub = [Mv::default(); 2];
                if b_mode == NEARESTMV || b_mode == NEARMV {
                    for r in 0..nrefs {
                        sub[r] = append_sub8x8_mvs(fs, t, b, mi, b_mode, j, r);
                    }
                } else if b_mode == NEWMV && !got_new {
                    for r in 0..nrefs {
                        let (list, _) = find_mv_refs(fs, t, b, NEWMV, mi.ref_frame[r], -1);
                        let mut m = list[0];
                        lower_mv_precision(&mut m, allow_hp);
                        best[r] = m;
                        got_new = true;
                    }
                }
                let mut mvs = [Mv::default(); 2];
                match b_mode {
                    NEWMV => {
                        for r in 0..nrefs {
                            mvs[r] = read_mv(fs, t, best[r]);
                        }
                    }
                    NEARESTMV | NEARMV => mvs = sub,
                    _ => {}
                }
                mi.bmv[j] = mvs;
                if step_h == 2 {
                    mi.bmv[j + 2] = mvs;
                }
                if step_w == 2 {
                    mi.bmv[j + 1] = mvs;
                }
                idx += step_w;
            }
            idy += step_h;
        }
        mi.mode = b_mode;
        mi.mv = mi.bmv[3];
    } else {
        if mi.mode != ZEROMV {
            for r in 0..nrefs {
                let (list, count) = find_mv_refs(fs, t, b, mi.mode, mi.ref_frame[r], -1);
                let mut m = list[count - 1];
                lower_mv_precision(&mut m, allow_hp);
                best[r] = m;
            }
        }
        match mi.mode {
            NEWMV => {
                for r in 0..nrefs {
                    mi.mv[r] = read_mv(fs, t, best[r]);
                }
            }
            NEARESTMV | NEARMV => mi.mv = best,
            _ => mi.mv = [Mv::default(); 2],
        }
    }
}

// ---- Inter prediction ----

fn predict_inter(fs: &mut Fs, t: &mut Tile, b: &Blk, mi: &Mi) {
    let kernel = KERNELS[mi.interp_filter as usize & 3];
    let nrefs = 1 + mi.has_second_ref() as usize;
    for r in 0..nrefs {
        let Some((rf, scale)) = fs.refs[(mi.ref_frame[r] - 1) as usize].clone() else { continue };
        let Some(scale) = scale else { continue };
        let scaled = scale.is_scaled();
        for p in 0..3 {
            let ss = (p > 0) as i32;
            let n4w = ((b.bw << 1) >> ss) as usize;
            let n4h = ((b.bh << 1) >> ss) as usize;
            let bx = ((b.mi_col * 8) >> ss) as i32;
            let by = ((b.mi_row * 8) >> ss) as i32;
            let rp = &rf.planes[p];
            let refp = RefPlane { data: &rp.data, stride: rp.stride, width: rp.width as i32, height: rp.height as i32, rows: rp.rows };
            let plane = &mut fs.frame.planes[p];
            // Blocks under 8x8 are predicted 4x4 at a time.
            let mut pieces = [(0usize, 0usize, 0usize, 0usize, Mv::default()); 4];
            let count = if mi.sb_type < BLOCK_8X8 {
                let mut i = 0;
                for y in 0..n4h {
                    for x in 0..n4w {
                        let mv = if p == 0 { mi.bmv[i][r] } else { average_mvs(mi, r) };
                        pieces[i] = (4 * x, 4 * y, 4, 4, mv);
                        i += 1;
                    }
                }
                i
            } else {
                pieces[0] = (0, 0, 4 * n4w, 4 * n4h, mi.mv[r]);
                1
            };
            for &(ox, oy, w, h, mv) in &pieces[..count] {
                let mut tg = Target {
                    dst: &mut plane.data,
                    stride: plane.stride,
                    x: bx as usize + ox,
                    y: by as usize + oy,
                    w,
                    h,
                    average: r == 1,
                };
                if scaled {
                    inter::predict_scaled(
                        &mut tg,
                        &mut t.scratch,
                        &refp,
                        &scale,
                        bx,
                        by,
                        (4 * n4w) as i32,
                        (4 * n4h) as i32,
                        ox as i32,
                        oy as i32,
                        (b.mi_col * 8) as i32,
                        (b.mi_row * 8) as i32,
                        (mv.row as i32, mv.col as i32),
                        (ss, ss),
                        [b.to_left, b.to_right, b.to_top, b.to_bottom],
                        kernel,
                    );
                } else {
                    let mv_row = mv.row as i32 * (1 << (1 - ss));
                    let mv_col = mv.col as i32 * (1 << (1 - ss));
                    inter::predict(&mut tg, &mut t.scratch, &refp, bx + ox as i32, by + oy as i32, mv_row, mv_col, kernel);
                }
            }
        }
    }
}

/// The chroma motion vector of a block under 8x8: its four luma vectors'
/// average.
fn average_mvs(mi: &Mi, r: usize) -> Mv {
    let round = |v: i32| (if v < 0 { v - 2 } else { v + 2 }) / 4;
    let row: i32 = (0..4).map(|i| mi.bmv[i][r].row as i32).sum();
    let col: i32 = (0..4).map(|i| mi.bmv[i][r].col as i32).sum();
    Mv { row: round(row) as i16, col: round(col) as i16 }
}
