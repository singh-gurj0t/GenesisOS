//! Prediction calls, residual syntax, coefficient reading and
//! reconstruction for a block (sections 5.11.33-5.11.39, 7.12).

use crate::decode::{block_height, block_width, TileDec, INTRA};
use crate::tables::*;

fn get_tx_class(tx_type: usize) -> usize {
    match tx_type {
        V_DCT | V_ADST | V_FLIPADST => TX_CLASS_VERT,
        H_DCT | H_ADST | H_FLIPADST => TX_CLASS_HORIZ,
        _ => TX_CLASS_2D,
    }
}

/// Columns and rows of zeros after a block in `TileDec::levels`.
pub const LEVEL_PAD: usize = 4;

/// The neighbour tables the contexts above hard-code.
const _: () = {
    let s = Sig_Ref_Diff_Offset;
    let m = Mag_Ref_Offset_With_Tx_Class;
    let mut c = 0;
    while c < 3 {
        // Every class starts with (0, 1) and (1, 0).
        assert!(s[c][0][0] == 0 && s[c][0][1] == 1 && s[c][1][0] == 1 && s[c][1][1] == 0);
        assert!(m[c][0][0] == 0 && m[c][0][1] == 1 && m[c][1][0] == 1 && m[c][1][1] == 0);
        c += 1;
    }
    assert!(s[0][2][0] == 1 && s[0][2][1] == 1 && s[0][3][1] == 2 && s[0][4][0] == 2);
    assert!(s[1][2][1] == 2 && s[1][3][1] == 3 && s[1][4][1] == 4);
    assert!(s[2][2][0] == 2 && s[2][3][0] == 3 && s[2][4][0] == 4);
    assert!(m[0][2][0] == 1 && m[0][2][1] == 1 && m[1][2][1] == 2 && m[2][2][0] == 2);
    assert!(TX_CLASS_2D == 0 && TX_CLASS_HORIZ == 1 && TX_CLASS_VERT == 2);
};

fn scan_table(tx_sz: usize, tx_type: usize) -> &'static [u16] {
    // Scans are returned as u16 slices; the u8 tables are widened once.
    use crate::scans::*;
    if tx_sz == TX_16X64 {
        return &DEFAULT_16X32;
    }
    if tx_sz == TX_64X16 {
        return &DEFAULT_32X16;
    }
    if Tx_Size_Sqr_Up[tx_sz] as usize == TX_64X64 {
        return &DEFAULT_32X32;
    }
    if tx_type == IDTX {
        return default_scan(tx_sz);
    }
    let prefer_row = tx_type == V_DCT || tx_type == V_ADST || tx_type == V_FLIPADST;
    let prefer_col = tx_type == H_DCT || tx_type == H_ADST || tx_type == H_FLIPADST;
    if prefer_row {
        mrow_scan(tx_sz)
    } else if prefer_col {
        mcol_scan(tx_sz)
    } else {
        default_scan(tx_sz)
    }
}

impl TileDec<'_> {
    /// compute_prediction( ).
    pub fn compute_prediction(&mut self) {
        let sb_mask = if self.seq.use_128x128_superblock { 31 } else { 15 };
        let sub_block_mi_row = self.b.mi_row & sb_mask;
        let sub_block_mi_col = self.b.mi_col & sb_mask;
        let planes = 1 + if self.b.has_chroma { 2 } else { 0 };
        for plane in 0..planes {
            let plane_sz = self.plane_residual_size(self.b.mi_size, plane);
            let num4x4w = Num_4x4_Blocks_Wide[plane_sz] as usize;
            let num4x4h = Num_4x4_Blocks_High[plane_sz] as usize;
            let log2w = MI_SIZE_LOG2 + Mi_Width_Log2[plane_sz] as usize;
            let log2h = MI_SIZE_LOG2 + Mi_Height_Log2[plane_sz] as usize;
            let sub_x = if plane > 0 { self.seq.subsampling_x } else { 0 };
            let sub_y = if plane > 0 { self.seq.subsampling_y } else { 0 };
            let base_x = (self.b.mi_col >> sub_x) * MI_SIZE;
            let base_y = (self.b.mi_row >> sub_y) * MI_SIZE;
            let mut cand_row = (self.b.mi_row >> sub_y) << sub_y;
            let mut cand_col = (self.b.mi_col >> sub_x) << sub_x;
            let is_inter_intra = self.b.is_inter && self.b.ref_frame[1] == INTRA;
            if is_inter_intra {
                let mode = match self.b.interintra_mode {
                    II_DC_PRED => DC_PRED,
                    II_V_PRED => V_PRED,
                    II_H_PRED => H_PRED,
                    _ => SMOOTH_PRED,
                };
                let row = (sub_block_mi_row >> sub_y) as isize;
                let col = (sub_block_mi_col >> sub_x) as isize;
                let above_right = self.block_decoded(plane, row - 1, col + num4x4w as isize);
                let below_left = self.block_decoded(plane, row + num4x4h as isize, col - 1);
                let (have_left, have_above) =
                    if plane == 0 { (self.b.avail_l, self.b.avail_u) } else { (self.b.avail_l_chroma, self.b.avail_u_chroma) };
                self.predict_intra(plane, base_x, base_y, have_left, have_above, above_right, below_left, mode, log2w, log2h);
            }
            if self.b.is_inter {
                let mut pred_w = block_width(self.b.mi_size) >> sub_x;
                let mut pred_h = block_height(self.b.mi_size) >> sub_y;
                let mut some_use_intra = false;
                for r in 0..(num4x4h << sub_y) {
                    for c in 0..(num4x4w << sub_x) {
                        if self.mi(cand_row + r, cand_col + c).ref_frame[0] == INTRA {
                            some_use_intra = true;
                        }
                    }
                }
                if some_use_intra {
                    pred_w = num4x4w * 4;
                    pred_h = num4x4h * 4;
                    cand_row = self.b.mi_row;
                    cand_col = self.b.mi_col;
                }
                let mut r = 0;
                let mut y = 0;
                while y < num4x4h * 4 {
                    let mut c = 0;
                    let mut x = 0;
                    while x < num4x4w * 4 {
                        crate::profile::time(crate::profile::Stage::Inter, || {
                            self.predict_inter(plane, base_x + x, base_y + y, pred_w, pred_h, cand_row + r, cand_col + c)
                        });
                        x += pred_w;
                        c += 1;
                    }
                    y += pred_h;
                    r += 1;
                }
            }
        }
    }

    /// residual( ).
    pub fn residual(&mut self) {
        let sb_mask = if self.seq.use_128x128_superblock { 31 } else { 15 };
        let width_chunks = (block_width(self.b.mi_size) >> 6).max(1);
        let height_chunks = (block_height(self.b.mi_size) >> 6).max(1);
        let mi_size_chunk = if width_chunks > 1 || height_chunks > 1 { BLOCK_64X64 } else { self.b.mi_size };
        for chunk_y in 0..height_chunks {
            for chunk_x in 0..width_chunks {
                let mi_row_chunk = self.b.mi_row + (chunk_y << 4);
                let mi_col_chunk = self.b.mi_col + (chunk_x << 4);
                let _ = (mi_row_chunk & sb_mask, mi_col_chunk & sb_mask);
                let planes = 1 + if self.b.has_chroma { 2 } else { 0 };
                for plane in 0..planes {
                    let tx_sz = if self.b.lossless { TX_4X4 } else { self.get_tx_size(plane, self.b.tx_size) };
                    let step_x = Tx_Width[tx_sz] as usize >> 2;
                    let step_y = Tx_Height[tx_sz] as usize >> 2;
                    let plane_sz = self.plane_residual_size(mi_size_chunk, plane);
                    let num4x4w = Num_4x4_Blocks_Wide[plane_sz] as usize;
                    let num4x4h = Num_4x4_Blocks_High[plane_sz] as usize;
                    let sub_x = if plane > 0 { self.seq.subsampling_x } else { 0 };
                    let sub_y = if plane > 0 { self.seq.subsampling_y } else { 0 };
                    let base_x = (mi_col_chunk >> sub_x) * MI_SIZE;
                    let base_y = (mi_row_chunk >> sub_y) * MI_SIZE;
                    if self.b.is_inter && !self.b.lossless && plane == 0 {
                        self.transform_tree(base_x, base_y, num4x4w * 4, num4x4h * 4);
                    } else {
                        let base_x_block = (self.b.mi_col >> sub_x) * MI_SIZE;
                        let base_y_block = (self.b.mi_row >> sub_y) * MI_SIZE;
                        let mut y = 0;
                        while y < num4x4h {
                            let mut x = 0;
                            while x < num4x4w {
                                self.transform_block(
                                    plane,
                                    base_x_block,
                                    base_y_block,
                                    tx_sz,
                                    x + ((chunk_x << 4) >> sub_x),
                                    y + ((chunk_y << 4) >> sub_y),
                                );
                                x += step_x;
                            }
                            y += step_y;
                        }
                    }
                }
            }
        }
    }

    fn get_tx_size(&self, plane: usize, tx_sz: usize) -> usize {
        if plane == 0 {
            return tx_sz;
        }
        let uv_tx = Max_Tx_Size_Rect[self.plane_residual_size(self.b.mi_size, plane)] as usize;
        if Tx_Width[uv_tx] == 64 || Tx_Height[uv_tx] == 64 {
            if Tx_Width[uv_tx] == 16 {
                return TX_16X32;
            }
            if Tx_Height[uv_tx] == 16 {
                return TX_32X16;
            }
            return TX_32X32;
        }
        uv_tx
    }

    fn transform_tree(&mut self, start_x: usize, start_y: usize, w: usize, h: usize) {
        let max_x = self.fh.mi_cols * MI_SIZE;
        let max_y = self.fh.mi_rows * MI_SIZE;
        if start_x >= max_x || start_y >= max_y {
            return;
        }
        let row = start_y >> MI_SIZE_LOG2;
        let col = start_x >> MI_SIZE_LOG2;
        let luma_tx_sz = self.mi(row, col).inter_tx_size as usize;
        let luma_w = Tx_Width[luma_tx_sz] as usize;
        let luma_h = Tx_Height[luma_tx_sz] as usize;
        if w <= luma_w && h <= luma_h {
            let tx_sz = crate::decode::find_tx_size(w, h);
            self.transform_block(0, start_x, start_y, tx_sz, 0, 0);
        } else if w > h {
            self.transform_tree(start_x, start_y, w / 2, h);
            self.transform_tree(start_x + w / 2, start_y, w / 2, h);
        } else if w < h {
            self.transform_tree(start_x, start_y, w, h / 2);
            self.transform_tree(start_x, start_y + h / 2, w, h / 2);
        } else {
            self.transform_tree(start_x, start_y, w / 2, h / 2);
            self.transform_tree(start_x + w / 2, start_y, w / 2, h / 2);
            self.transform_tree(start_x, start_y + h / 2, w / 2, h / 2);
            self.transform_tree(start_x + w / 2, start_y + h / 2, w / 2, h / 2);
        }
    }

    fn transform_block(&mut self, plane: usize, base_x: usize, base_y: usize, tx_sz: usize, x: usize, y: usize) {
        let start_x = base_x + 4 * x;
        let start_y = base_y + 4 * y;
        let sub_x = if plane > 0 { self.seq.subsampling_x } else { 0 };
        let sub_y = if plane > 0 { self.seq.subsampling_y } else { 0 };
        let row = (start_y << sub_y) >> MI_SIZE_LOG2;
        let col = (start_x << sub_x) >> MI_SIZE_LOG2;
        let sb_mask = if self.seq.use_128x128_superblock { 31 } else { 15 };
        let sub_block_mi_row = row & sb_mask;
        let sub_block_mi_col = col & sb_mask;
        let step_x = Tx_Width[tx_sz] as usize >> MI_SIZE_LOG2;
        let step_y = Tx_Height[tx_sz] as usize >> MI_SIZE_LOG2;
        let max_x = (self.fh.mi_cols * MI_SIZE) >> sub_x;
        let max_y = (self.fh.mi_rows * MI_SIZE) >> sub_y;
        if start_x >= max_x || start_y >= max_y {
            return;
        }
        if !self.b.is_inter {
            if (plane == 0 && self.b.palette_size_y != 0) || (plane != 0 && self.b.palette_size_uv != 0) {
                self.predict_palette(plane, start_x, start_y, x, y, tx_sz);
            } else {
                let is_cfl = plane > 0 && self.b.uv_mode == UV_CFL_PRED;
                let mode = if plane == 0 {
                    self.b.y_mode
                } else if is_cfl {
                    DC_PRED
                } else {
                    self.b.uv_mode
                };
                let log2w = Tx_Width_Log2[tx_sz] as usize;
                let log2h = Tx_Height_Log2[tx_sz] as usize;
                let have_left = (if plane == 0 { self.b.avail_l } else { self.b.avail_l_chroma }) || x > 0;
                let have_above = (if plane == 0 { self.b.avail_u } else { self.b.avail_u_chroma }) || y > 0;
                let r = (sub_block_mi_row >> sub_y) as isize;
                let c = (sub_block_mi_col >> sub_x) as isize;
                let above_right = self.block_decoded(plane, r - 1, c + step_x as isize);
                let below_left = self.block_decoded(plane, r + step_y as isize, c - 1);
                crate::profile::time(crate::profile::Stage::Intra, || {
                    self.predict_intra(plane, start_x, start_y, have_left, have_above, above_right, below_left, mode, log2w, log2h)
                });
                if is_cfl {
                    self.predict_chroma_from_luma(plane, start_x, start_y, tx_sz);
                }
            }
            if plane == 0 {
                self.b.max_luma_w = start_x + step_x * 4;
                self.b.max_luma_h = start_y + step_y * 4;
            }
        }
        if !self.b.skip {
            let eob = crate::profile::time(crate::profile::Stage::Coefficients, || self.coeffs(plane, start_x, start_y, tx_sz));
            if eob > 0 {
                crate::profile::time(crate::profile::Stage::Reconstruct, || self.reconstruct(plane, start_x, start_y, tx_sz, eob));
            }
        }
        for i in 0..step_y {
            for j in 0..step_x {
                let idx = ((row >> sub_y) + i) * self.f.mi_stride + (col >> sub_x) + j;
                self.f.lf_tx_size[plane][idx] = tx_sz as u8;
                let r = (sub_block_mi_row >> sub_y) + i;
                let c = (sub_block_mi_col >> sub_x) + j;
                self.block_decoded[plane][r + 1][c + 1] = true;
            }
        }
    }

    fn get_tx_set(&self, tx_sz: usize) -> usize {
        let tx_sz_sqr = Tx_Size_Sqr[tx_sz] as usize;
        let tx_sz_sqr_up = Tx_Size_Sqr_Up[tx_sz] as usize;
        if tx_sz_sqr_up > TX_32X32 {
            return TX_SET_DCTONLY;
        }
        if self.b.is_inter {
            if self.fh.reduced_tx_set || tx_sz_sqr_up == TX_32X32 {
                TX_SET_INTER_3
            } else if tx_sz_sqr == TX_16X16 {
                TX_SET_INTER_2
            } else {
                TX_SET_INTER_1
            }
        } else if tx_sz_sqr_up == TX_32X32 {
            TX_SET_DCTONLY
        } else if self.fh.reduced_tx_set || tx_sz_sqr == TX_16X16 {
            TX_SET_INTRA_2
        } else {
            TX_SET_INTRA_1
        }
    }

    fn is_tx_type_in_set(&self, tx_set: usize, tx_type: usize) -> bool {
        if self.b.is_inter {
            Tx_Type_In_Set_Inter[tx_set][tx_type] != 0
        } else {
            Tx_Type_In_Set_Intra[tx_set][tx_type] != 0
        }
    }

    fn compute_tx_type(&self, plane: usize, tx_sz: usize, block_x: usize, block_y: usize) -> usize {
        let tx_sz_sqr_up = Tx_Size_Sqr_Up[tx_sz] as usize;
        if self.b.lossless || tx_sz_sqr_up > TX_32X32 {
            return DCT_DCT;
        }
        let tx_set = self.get_tx_set(tx_sz);
        if plane == 0 {
            return self.mi(block_y, block_x).tx_type as usize;
        }
        if self.b.is_inter {
            let x4 = self.b.mi_col.max(block_x << self.seq.subsampling_x);
            let y4 = self.b.mi_row.max(block_y << self.seq.subsampling_y);
            let tx_type = self.mi(y4, x4).tx_type as usize;
            if !self.is_tx_type_in_set(tx_set, tx_type) {
                return DCT_DCT;
            }
            return tx_type;
        }
        let tx_type = Mode_To_Txfm[self.b.uv_mode] as usize;
        if !self.is_tx_type_in_set(tx_set, tx_type) {
            return DCT_DCT;
        }
        tx_type
    }

    fn transform_type(&mut self, x4: usize, y4: usize, tx_sz: usize) {
        let set = self.get_tx_set(tx_sz);
        let qidx = if self.fh.segmentation_enabled {
            self.fh.get_qindex(true, self.b.segment_id, self.current_q_index)
        } else {
            self.fh.base_q_idx as i32
        };
        let tx_type = if set > 0 && qidx > 0 {
            let sqr = Tx_Size_Sqr[tx_sz] as usize;
            if self.b.is_inter {
                if set == TX_SET_INTER_1 {
                    Tx_Type_Inter_Inv_Set1[self.sd.read(&mut self.cdf.inter_tx_type_set1[sqr])] as usize
                } else if set == TX_SET_INTER_2 {
                    Tx_Type_Inter_Inv_Set2[self.sd.read(&mut self.cdf.inter_tx_type_set2)] as usize
                } else {
                    Tx_Type_Inter_Inv_Set3[self.sd.read(&mut self.cdf.inter_tx_type_set3[sqr])] as usize
                }
            } else {
                let intra_dir = if self.b.use_filter_intra {
                    Filter_Intra_Mode_To_Intra_Dir[self.b.filter_intra_mode] as usize
                } else {
                    self.b.y_mode
                };
                if set == TX_SET_INTRA_1 {
                    Tx_Type_Intra_Inv_Set1[self.sd.read(&mut self.cdf.intra_tx_type_set1[sqr][intra_dir])] as usize
                } else {
                    Tx_Type_Intra_Inv_Set2[self.sd.read(&mut self.cdf.intra_tx_type_set2[sqr][intra_dir])] as usize
                }
            }
        } else {
            DCT_DCT
        };
        for i in 0..(Tx_Width[tx_sz] as usize >> 2) {
            for j in 0..(Tx_Height[tx_sz] as usize >> 2) {
                self.f.mi_mut(y4 + j, x4 + i).tx_type = tx_type as u8;
            }
        }
    }

    /// coeffs( plane, startX, startY, txSz ): reads a transform block's
    /// coefficients into `quant`; returns eob.
    fn coeffs(&mut self, plane: usize, start_x: usize, start_y: usize, tx_sz: usize) -> usize {
        let x4 = start_x >> 2;
        let y4 = start_y >> 2;
        let w4 = Tx_Width[tx_sz] as usize >> 2;
        let h4 = Tx_Height[tx_sz] as usize >> 2;
        let tx_sz_ctx = (Tx_Size_Sqr[tx_sz] as usize + Tx_Size_Sqr_Up[tx_sz] as usize + 1) >> 1;
        let ptype = (plane > 0) as usize;
        let seg_eob = if tx_sz == TX_16X64 || tx_sz == TX_64X16 {
            512
        } else {
            1024.min(Tx_Width[tx_sz] as usize * Tx_Height[tx_sz] as usize)
        };
        self.quant[..seg_eob].fill(0);
        let mut eob = 0;
        let mut cul_level = 0u32;
        let mut dc_category = 0u8;
        let ctx = self.all_zero_ctx(plane, tx_sz, x4, y4, w4, h4);
        let all_zero = self.sd.read(&mut self.cdf.txb_skip[tx_sz_ctx][ctx]) != 0;
        if all_zero {
            if plane == 0 {
                for i in 0..w4 {
                    for j in 0..h4 {
                        self.f.mi_mut(y4 + j, x4 + i).tx_type = DCT_DCT as u8;
                    }
                }
            }
        } else {
            if plane == 0 {
                self.transform_type(x4, y4, tx_sz);
            }
            self.plane_tx_type = self.compute_tx_type(plane, tx_sz, x4, y4);
            let tx_class = get_tx_class(self.plane_tx_type);
            let scan = scan_table(tx_sz, self.plane_tx_type);
            let eob_multisize = (Tx_Width_Log2[tx_sz] as usize).min(5) + (Tx_Height_Log2[tx_sz] as usize).min(5) - 4;
            let eob_ctx = if tx_class == TX_CLASS_2D { 0 } else { 1 };
            let eob_pt = 1 + match eob_multisize {
                0 => self.sd.read(&mut self.cdf.eob_pt_16[ptype][eob_ctx]),
                1 => self.sd.read(&mut self.cdf.eob_pt_32[ptype][eob_ctx]),
                2 => self.sd.read(&mut self.cdf.eob_pt_64[ptype][eob_ctx]),
                3 => self.sd.read(&mut self.cdf.eob_pt_128[ptype][eob_ctx]),
                4 => self.sd.read(&mut self.cdf.eob_pt_256[ptype][eob_ctx]),
                5 => self.sd.read(&mut self.cdf.eob_pt_512[ptype]),
                _ => self.sd.read(&mut self.cdf.eob_pt_1024[ptype]),
            };
            eob = if eob_pt < 2 { eob_pt } else { (1 << (eob_pt - 2)) + 1 };
            let eob_shift = eob_pt as i32 - 3;
            if eob_shift >= 0 {
                let eob_extra = self.sd.read(&mut self.cdf.eob_extra[tx_sz_ctx][ptype][eob_pt - 3]);
                if eob_extra != 0 {
                    eob += 1 << eob_shift;
                }
                for i in 1..(eob_pt as i32 - 2).max(0) {
                    let eob_shift = (eob_pt as i32 - 2).max(0) - 1 - i;
                    if self.sd.read_literal(1) != 0 {
                        eob += 1 << eob_shift;
                    }
                }
            }
            let adj_tx_sz = Adjusted_Tx_Size[tx_sz] as usize;
            let bwl = Tx_Width_Log2[adj_tx_sz] as usize;
            let width = 1usize << bwl;
            let height = Tx_Height[adj_tx_sz] as usize;
            // The levels read so far (at most 15 in this pass), with 4
            // columns and rows of zeros after the block: every neighbour
            // the contexts look at (right and down, up to 4 away) is then
            // inside, and counts 0 when outside the block.
            let stride = width + LEVEL_PAD;
            self.levels[..(height + LEVEL_PAD) * stride].fill(0);
            let mut c = eob as isize - 1;
            while c >= 0 {
                let cu = c as usize;
                let pos = scan[cu] as usize;
                let mut level;
                if cu == eob - 1 {
                    // get_coeff_base_ctx( .., isEob = 1 ) gives SIG_COEF_CONTEXTS
                    // - 4..-1; minus SIG_COEF_CONTEXTS plus
                    // SIG_COEF_CONTEXTS_EOB (4) that is 0..3.
                    let ctx = if cu == 0 {
                        0
                    } else if cu <= (height << bwl) / 8 {
                        1
                    } else if cu <= (height << bwl) / 4 {
                        2
                    } else {
                        3
                    };
                    level = self.sd.read(&mut self.cdf.coeff_base_eob[tx_sz_ctx][ptype][ctx]) as i32 + 1;
                } else {
                    let ctx = Self::coeff_base_ctx(&self.levels, stride, tx_sz, tx_class, bwl, pos);
                    level = self.sd.read(&mut self.cdf.coeff_base[tx_sz_ctx][ptype][ctx]) as i32;
                }
                if level > NUM_BASE_LEVELS as i32 {
                    let ctx = Self::coeff_br_ctx(&self.levels, stride, tx_class, bwl, pos);
                    for _ in 0..COEFF_BASE_RANGE / (BR_CDF_SIZE - 1) {
                        let coeff_br = self.sd.read(&mut self.cdf.coeff_br[tx_sz_ctx.min(TX_32X32)][ptype][ctx]) as i32;
                        level += coeff_br;
                        if coeff_br < (BR_CDF_SIZE - 1) as i32 {
                            break;
                        }
                    }
                }
                self.quant[pos] = level;
                self.levels[(pos >> bwl) * stride + (pos & (width - 1))] = level.min(15) as u8;
                c -= 1;
            }
            let mut last_row = 0;
            for c in 0..eob {
                let pos = scan[c] as usize;
                last_row = last_row.max(pos >> bwl);
                let sign = if self.quant[pos] != 0 {
                    if c == 0 {
                        let ctx = self.dc_sign_ctx(plane, x4, y4, w4, h4);
                        self.sd.read(&mut self.cdf.dc_sign[ptype][ctx]) != 0
                    } else {
                        self.sd.read_literal(1) != 0
                    }
                } else {
                    false
                };
                if self.quant[pos] > (NUM_BASE_LEVELS + COEFF_BASE_RANGE) as i32 {
                    let mut length = 0;
                    loop {
                        length += 1;
                        let golomb_length_bit = self.sd.read_literal(1);
                        if golomb_length_bit != 0 {
                            break;
                        }
                        if length > 32 {
                            // Damaged: a conformant stream stops at 20.
                            break;
                        }
                    }
                    let mut x: u32 = 1;
                    let mut i = length - 2;
                    while i >= 0 {
                        x = (x << 1) | self.sd.read_literal(1);
                        i -= 1;
                    }
                    self.quant[pos] = (x as i64 + COEFF_BASE_RANGE as i64 + NUM_BASE_LEVELS as i64).min(i32::MAX as i64) as i32;
                }
                if pos == 0 && self.quant[pos] > 0 {
                    dc_category = if sign { 1 } else { 2 };
                }
                self.quant[pos] &= 0xFFFFF;
                cul_level += self.quant[pos] as u32;
                if sign {
                    self.quant[pos] = -self.quant[pos];
                }
            }
            cul_level = cul_level.min(63);
            self.coeff_rows = last_row + 1;
        }
        for i in 0..w4 {
            self.above_level_ctx[plane][x4 + i] = cul_level as u8;
            self.above_dc_ctx[plane][x4 + i] = dc_category;
        }
        for i in 0..h4 {
            self.left_level_ctx[plane][y4 + i] = cul_level as u8;
            self.left_dc_ctx[plane][y4 + i] = dc_category;
        }
        eob
    }

    fn all_zero_ctx(&self, plane: usize, tx_sz: usize, x4: usize, y4: usize, w4: usize, h4: usize) -> usize {
        let mut max_x4 = self.fh.mi_cols;
        let mut max_y4 = self.fh.mi_rows;
        if plane > 0 {
            max_x4 >>= self.seq.subsampling_x;
            max_y4 >>= self.seq.subsampling_y;
        }
        let w = Tx_Width[tx_sz] as usize;
        let h = Tx_Height[tx_sz] as usize;
        let bsize = self.plane_residual_size(self.b.mi_size, plane);
        let bw = block_width(bsize);
        let bh = block_height(bsize);
        if plane == 0 {
            let mut top = 0u8;
            let mut left = 0u8;
            for k in 0..w4 {
                if x4 + k < max_x4 {
                    top = top.max(self.above_level_ctx[plane][x4 + k]);
                }
            }
            for k in 0..h4 {
                if y4 + k < max_y4 {
                    left = left.max(self.left_level_ctx[plane][y4 + k]);
                }
            }
            let top = top as usize;
            let left = left as usize;
            if bw == w && bh == h {
                0
            } else if top == 0 && left == 0 {
                1
            } else if top == 0 || left == 0 {
                2 + (top.max(left) > 3) as usize
            } else if top.max(left) <= 3 {
                4
            } else if top.min(left) <= 3 {
                5
            } else {
                6
            }
        } else {
            let mut above = 0u8;
            let mut left = 0u8;
            for i in 0..w4 {
                if x4 + i < max_x4 {
                    above |= self.above_level_ctx[plane][x4 + i];
                    above |= self.above_dc_ctx[plane][x4 + i];
                }
            }
            for i in 0..h4 {
                if y4 + i < max_y4 {
                    left |= self.left_level_ctx[plane][y4 + i];
                    left |= self.left_dc_ctx[plane][y4 + i];
                }
            }
            let mut ctx = (above != 0) as usize + (left != 0) as usize;
            ctx += 7;
            if bw * bh > w * h {
                ctx += 3;
            }
            ctx
        }
    }

    /// get_coeff_base_ctx( ) (not for the last coefficient), from the
    /// levels read so far (rows of `stride`, padded): the neighbours of
    /// Sig_Ref_Diff_Offset.
    #[inline]
    fn coeff_base_ctx(levels: &[u8], stride: usize, tx_sz: usize, tx_class: usize, bwl: usize, pos: usize) -> usize {
        let row = pos >> bwl;
        let col = pos - (row << bwl);
        let at = row * stride + col;
        let l = |dr: usize, dc: usize| levels[at + dr * stride + dc].min(3) as u32;
        let mag = match tx_class {
            TX_CLASS_2D => l(0, 1) + l(1, 0) + l(1, 1) + l(0, 2) + l(2, 0),
            TX_CLASS_HORIZ => l(0, 1) + l(1, 0) + l(0, 2) + l(0, 3) + l(0, 4),
            _ => l(0, 1) + l(1, 0) + l(2, 0) + l(3, 0) + l(4, 0),
        };
        let ctx = ((mag + 1) >> 1).min(4) as usize;
        if tx_class == TX_CLASS_2D {
            if row == 0 && col == 0 {
                return 0;
            }
            return ctx + Coeff_Base_Ctx_Offset[tx_sz][row.min(4)][col.min(4)] as usize;
        }
        let idx = if tx_class == TX_CLASS_VERT { row } else { col };
        ctx + Coeff_Base_Pos_Ctx_Offset[idx.min(2)] as usize
    }

    /// The coeff_br context, from the levels read so far (already at most
    /// COEFF_BASE_RANGE + NUM_BASE_LEVELS + 1): the neighbours of
    /// Mag_Ref_Offset_With_Tx_Class.
    #[inline]
    fn coeff_br_ctx(levels: &[u8], stride: usize, tx_class: usize, bwl: usize, pos: usize) -> usize {
        let row = pos >> bwl;
        let col = pos - (row << bwl);
        let at = row * stride + col;
        let l = |dr: usize, dc: usize| levels[at + dr * stride + dc] as u32;
        let mag = match tx_class {
            TX_CLASS_2D => l(0, 1) + l(1, 0) + l(1, 1),
            TX_CLASS_HORIZ => l(0, 1) + l(1, 0) + l(0, 2),
            _ => l(0, 1) + l(1, 0) + l(2, 0),
        };
        let mag = ((mag + 1) >> 1).min(6) as usize;
        if pos == 0 {
            mag
        } else if tx_class == 0 {
            if row < 2 && col < 2 { mag + 7 } else { mag + 14 }
        } else if tx_class == 1 {
            if col == 0 { mag + 7 } else { mag + 14 }
        } else if row == 0 {
            mag + 7
        } else {
            mag + 14
        }
    }

    fn dc_sign_ctx(&self, plane: usize, x4: usize, y4: usize, w4: usize, h4: usize) -> usize {
        let mut max_x4 = self.fh.mi_cols;
        let mut max_y4 = self.fh.mi_rows;
        if plane > 0 {
            max_x4 >>= self.seq.subsampling_x;
            max_y4 >>= self.seq.subsampling_y;
        }
        let mut dc_sign = 0i32;
        for k in 0..w4 {
            if x4 + k < max_x4 {
                match self.above_dc_ctx[plane][x4 + k] {
                    1 => dc_sign -= 1,
                    2 => dc_sign += 1,
                    _ => {}
                }
            }
        }
        for k in 0..h4 {
            if y4 + k < max_y4 {
                match self.left_dc_ctx[plane][y4 + k] {
                    1 => dc_sign -= 1,
                    2 => dc_sign += 1,
                    _ => {}
                }
            }
        }
        if dc_sign < 0 {
            1
        } else if dc_sign > 0 {
            2
        } else {
            0
        }
    }

    fn dc_q(&self, b: i32) -> i32 {
        Dc_Qlookup[((self.seq.bit_depth - 8) >> 1) as usize][b.clamp(0, 255) as usize] as i32
    }

    fn ac_q(&self, b: i32) -> i32 {
        Ac_Qlookup[((self.seq.bit_depth - 8) >> 1) as usize][b.clamp(0, 255) as usize] as i32
    }

    /// reconstruct( plane, x, y, txSz ), for a block with `eob`
    /// coefficients in its first `coeff_rows` rows.
    fn reconstruct(&mut self, plane: usize, x: usize, y: usize, tx_sz: usize, eob: usize) {
        let dq_denom = match tx_sz {
            TX_32X32 | TX_16X32 | TX_32X16 | TX_16X64 | TX_64X16 => 2,
            TX_64X64 | TX_32X64 | TX_64X32 => 4,
            _ => 1,
        };
        let log2w = Tx_Width_Log2[tx_sz] as usize;
        let log2h = Tx_Height_Log2[tx_sz] as usize;
        let w = 1usize << log2w;
        let h = 1usize << log2h;
        let tw = w.min(32);
        let th = h.min(32);
        let t = self.plane_tx_type;
        let flip_ud = matches!(t, FLIPADST_DCT | FLIPADST_ADST | V_FLIPADST | FLIPADST_FLIPADST);
        let flip_lr = matches!(t, DCT_FLIPADST | ADST_FLIPADST | H_FLIPADST | FLIPADST_FLIPADST);
        let qindex = self.fh.get_qindex(false, self.b.segment_id, self.current_q_index);
        let (dc_delta, ac_delta) = match plane {
            0 => (self.fh.delta_q_y_dc, 0),
            1 => (self.fh.delta_q_u_dc, self.fh.delta_q_u_ac),
            _ => (self.fh.delta_q_v_dc, self.fh.delta_q_v_ac),
        };
        let dc_quant = self.dc_q(qindex + dc_delta) as i64;
        let ac_quant = self.ac_q(qindex + ac_delta) as i64;
        let bd = self.seq.bit_depth;
        let qm_level = self.fh.seg_qm_level[plane][self.b.segment_id] as usize;
        let use_qm = self.fh.using_qmatrix && t < IDTX && qm_level < 15;
        let lim_lo = -(1i64 << (7 + bd));
        let lim_hi = (1i64 << (7 + bd)) - 1;
        let rows = self.coeff_rows.min(th);
        for i in 0..rows {
            for j in 0..tw {
                let q = if i == 0 && j == 0 { dc_quant } else { ac_quant };
                let q2 = if use_qm {
                    let m = Quantizer_Matrix[qm_level][(plane > 0) as usize][Qm_Offset[tx_sz] as usize + i * tw + j] as i64;
                    (q * m + 16) >> 5
                } else {
                    q
                };
                let qv = self.quant[i * tw + j] as i64;
                let dq = qv * q2;
                let mag = (dq.abs() & 0xFFFFFF) / dq_denom;
                let dq2 = if dq < 0 { -mag } else { mag };
                self.dequant[i * tw + j] = dq2.clamp(lim_lo, lim_hi) as i32;
            }
        }
        crate::txfm::inverse_transform_2d(&self.dequant, &mut self.residual, tx_sz, t, self.b.lossless, bd, rows, eob == 1);
        let max = (1i32 << bd) - 1;
        let p = &mut self.f.cur.planes[plane];
        for i in 0..h {
            let yy = if flip_ud { h - i - 1 } else { i };
            let row = p.row_mut(y + yy);
            for j in 0..w {
                let xx = if flip_lr { w - j - 1 } else { j };
                let v = row[x + xx] as i32 + self.residual[i * w + j];
                row[x + xx] = v.clamp(0, max) as u16;
            }
        }
    }
}
