//! Motion vector prediction (section 7.10), and motion field estimation
//! (section 7.9).

use crate::decode::{block_height, block_width, TileDec, INTRA, NONE_REF};
use crate::frame::{Mv, INVALID_MV};
use crate::header::get_relative_dist;
use crate::tables::*;
use crate::Decoder;
use alloc::vec;

#[inline]
fn round2signed(x: i64, n: u32) -> i64 {
    if x >= 0 { (x + (1 << (n - 1))) >> n } else { -((-x + (1 << (n - 1))) >> n) }
}

fn has_newmv(mode: usize) -> bool {
    mode == NEWMV || mode == NEW_NEWMV || mode == NEAR_NEWMV || mode == NEW_NEARMV || mode == NEAREST_NEWMV || mode == NEW_NEARESTMV
}

impl TileDec<'_> {
    fn lower_mv_precision(&self, mv: &mut Mv) {
        if self.fh.allow_high_precision_mv {
            return;
        }
        for v in mv.iter_mut() {
            if self.fh.force_integer_mv {
                let a = v.abs();
                let a_int = (a + 3) >> 3;
                *v = if *v > 0 { a_int << 3 } else { -(a_int << 3) };
            } else if *v & 1 != 0 {
                if *v > 0 {
                    *v -= 1;
                } else {
                    *v += 1;
                }
            }
        }
    }

    fn setup_global_mv(&self, ref_list: usize) -> Mv {
        let r = self.b.ref_frame[ref_list];
        let mut mv = [0i32; 2];
        let typ = if r != INTRA { self.fh.gm_type[r as usize] as usize } else { IDENTITY };
        if r == INTRA || typ == IDENTITY {
            mv = [0, 0];
        } else if typ == TRANSLATION {
            let gm = &self.fh.gm_params[r as usize];
            mv[0] = gm[0] >> (WARPEDMODEL_PREC_BITS - 3);
            mv[1] = gm[1] >> (WARPEDMODEL_PREC_BITS - 3);
        } else {
            let gm = &self.fh.gm_params[r as usize];
            let bw = block_width(self.b.mi_size) as i64;
            let bh = block_height(self.b.mi_size) as i64;
            let x = (self.b.mi_col * MI_SIZE) as i64 + bw / 2 - 1;
            let y = (self.b.mi_row * MI_SIZE) as i64 + bh / 2 - 1;
            let xc = (gm[2] as i64 - (1 << WARPEDMODEL_PREC_BITS)) * x + gm[3] as i64 * y + gm[0] as i64;
            let yc = gm[4] as i64 * x + (gm[5] as i64 - (1 << WARPEDMODEL_PREC_BITS)) * y + gm[1] as i64;
            if self.fh.allow_high_precision_mv {
                mv[0] = round2signed(yc, WARPEDMODEL_PREC_BITS as u32 - 3) as i32;
                mv[1] = round2signed(xc, WARPEDMODEL_PREC_BITS as u32 - 3) as i32;
            } else {
                mv[0] = round2signed(yc, WARPEDMODEL_PREC_BITS as u32 - 2) as i32 * 2;
                mv[1] = round2signed(xc, WARPEDMODEL_PREC_BITS as u32 - 2) as i32 * 2;
            }
        }
        self.lower_mv_precision(&mut mv);
        mv
    }

    /// find_mv_stack( isCompound ) (section 7.10.2).
    pub fn find_mv_stack(&mut self, is_compound: bool) {
        let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
        let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
        self.mvp.num_mv_found = 0;
        self.mvp.new_mv_count = 0;
        self.mvp.global_mvs[0] = self.setup_global_mv(0);
        if is_compound {
            self.mvp.global_mvs[1] = self.setup_global_mv(1);
        }
        self.mvp.found_match = false;
        self.scan_row(-1, is_compound);
        let mut found_above_match = self.mvp.found_match;
        self.mvp.found_match = false;
        self.scan_col(-1, is_compound);
        let mut found_left_match = self.mvp.found_match;
        self.mvp.found_match = false;
        if bw4.max(bh4) <= 16 {
            self.scan_point(-1, bw4 as isize, is_compound);
        }
        if self.mvp.found_match {
            found_above_match = true;
        }
        self.mvp.close_matches = found_above_match as usize + found_left_match as usize;
        let num_nearest = self.mvp.num_mv_found;
        let num_new = self.mvp.new_mv_count;
        for idx in 0..num_nearest {
            self.mvp.weight_stack[idx] += REF_CAT_LEVEL as u32;
        }
        self.mvp.zero_mv_context = 0;
        if self.fh.use_ref_frame_mvs {
            self.temporal_scan(is_compound);
        }
        self.scan_point(-1, -1, is_compound);
        if self.mvp.found_match {
            found_above_match = true;
        }
        self.mvp.found_match = false;
        self.scan_row(-3, is_compound);
        if self.mvp.found_match {
            found_above_match = true;
        }
        self.mvp.found_match = false;
        self.scan_col(-3, is_compound);
        if self.mvp.found_match {
            found_left_match = true;
        }
        self.mvp.found_match = false;
        if bh4 > 1 {
            self.scan_row(-5, is_compound);
        }
        if self.mvp.found_match {
            found_above_match = true;
        }
        self.mvp.found_match = false;
        if bw4 > 1 {
            self.scan_col(-5, is_compound);
        }
        if self.mvp.found_match {
            found_left_match = true;
        }
        self.mvp.total_matches = found_above_match as usize + found_left_match as usize;
        self.sort_stack(0, num_nearest, is_compound);
        self.sort_stack(num_nearest, self.mvp.num_mv_found, is_compound);
        if self.mvp.num_mv_found < 2 {
            self.extra_search(is_compound);
        }
        self.context_and_clamping(is_compound, num_new);
    }

    fn scan_row(&mut self, delta_row: isize, is_compound: bool) {
        let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
        let end4 = bw4.min(self.fh.mi_cols - self.b.mi_col).min(16);
        let mut delta_col = 0isize;
        let use_step16 = bw4 >= 16;
        let mut delta_row = delta_row;
        if delta_row.abs() > 1 {
            delta_row += (self.b.mi_row & 1) as isize;
            delta_col = 1 - (self.b.mi_col & 1) as isize;
        }
        let mut i = 0;
        while i < end4 {
            let mv_row = self.b.mi_row as isize + delta_row;
            let mv_col = self.b.mi_col as isize + delta_col + i as isize;
            if !self.is_inside(mv_row, mv_col) {
                break;
            }
            let mut len = bw4.min(Num_4x4_Blocks_Wide[self.mi(mv_row as usize, mv_col as usize).mi_size as usize] as usize);
            if delta_row.abs() > 1 {
                len = len.max(2);
            }
            if use_step16 {
                len = len.max(4);
            }
            let weight = len as u32 * 2;
            self.add_ref_mv_candidate(mv_row as usize, mv_col as usize, is_compound, weight);
            i += len;
        }
    }

    fn scan_col(&mut self, delta_col: isize, is_compound: bool) {
        let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
        let end4 = bh4.min(self.fh.mi_rows - self.b.mi_row).min(16);
        let mut delta_row = 0isize;
        let use_step16 = bh4 >= 16;
        let mut delta_col = delta_col;
        if delta_col.abs() > 1 {
            delta_row = 1 - (self.b.mi_row & 1) as isize;
            delta_col += (self.b.mi_col & 1) as isize;
        }
        let mut i = 0;
        while i < end4 {
            let mv_row = self.b.mi_row as isize + delta_row + i as isize;
            let mv_col = self.b.mi_col as isize + delta_col;
            if !self.is_inside(mv_row, mv_col) {
                break;
            }
            let mut len = bh4.min(Num_4x4_Blocks_High[self.mi(mv_row as usize, mv_col as usize).mi_size as usize] as usize);
            if delta_col.abs() > 1 {
                len = len.max(2);
            }
            if use_step16 {
                len = len.max(4);
            }
            let weight = len as u32 * 2;
            self.add_ref_mv_candidate(mv_row as usize, mv_col as usize, is_compound, weight);
            i += len;
        }
    }

    fn scan_point(&mut self, delta_row: isize, delta_col: isize, is_compound: bool) {
        let mv_row = self.b.mi_row as isize + delta_row;
        let mv_col = self.b.mi_col as isize + delta_col;
        if self.is_inside(mv_row, mv_col) && self.mi(mv_row as usize, mv_col as usize).written {
            self.add_ref_mv_candidate(mv_row as usize, mv_col as usize, is_compound, 4);
        }
    }

    fn temporal_scan(&mut self, is_compound: bool) {
        let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as isize;
        let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as isize;
        let step_w4 = if bw4 >= 16 { 4 } else { 2 };
        let step_h4 = if bh4 >= 16 { 4 } else { 2 };
        let mut delta_row = 0;
        while delta_row < bh4.min(16) {
            let mut delta_col = 0;
            while delta_col < bw4.min(16) {
                self.add_tpl_ref_mv(delta_row, delta_col, is_compound);
                delta_col += step_w4;
            }
            delta_row += step_h4;
        }
        let allow_extension = bh4 >= Num_4x4_Blocks_High[BLOCK_8X8] as isize
            && bh4 < Num_4x4_Blocks_High[BLOCK_64X64] as isize
            && bw4 >= Num_4x4_Blocks_Wide[BLOCK_8X8] as isize
            && bw4 < Num_4x4_Blocks_Wide[BLOCK_64X64] as isize;
        if allow_extension {
            let pos = [[bh4, -2], [bh4, bw4], [bh4 - 2, bw4]];
            for p in pos {
                let row = (self.b.mi_row & 15) as isize + p[0];
                let col = (self.b.mi_col & 15) as isize + p[1];
                if (0..16).contains(&row) && (0..16).contains(&col) {
                    self.add_tpl_ref_mv(p[0], p[1], is_compound);
                }
            }
        }
    }

    fn add_tpl_ref_mv(&mut self, delta_row: isize, delta_col: isize, is_compound: bool) {
        let mv_row = (self.b.mi_row as isize + delta_row) | 1;
        let mv_col = (self.b.mi_col as isize + delta_col) | 1;
        if !self.is_inside(mv_row, mv_col) {
            return;
        }
        let x8 = (mv_col >> 1) as usize;
        let y8 = (mv_row >> 1) as usize;
        let mfi = y8 * self.f.mf_stride + x8;
        if delta_row == 0 && delta_col == 0 {
            self.mvp.zero_mv_context = 1;
        }
        let n = self.mvp.num_mv_found;
        if !is_compound {
            let mut cand = self.f.motion_field_mvs[self.b.ref_frame[0] as usize][mfi];
            if cand[0] == INVALID_MV {
                return;
            }
            self.lower_mv_precision(&mut cand);
            if delta_row == 0 && delta_col == 0 {
                let g = self.mvp.global_mvs[0];
                self.mvp.zero_mv_context = ((cand[0] - g[0]).abs() >= 16 || (cand[1] - g[1]).abs() >= 16) as usize;
            }
            let idx = (0..n).find(|&i| self.mvp.ref_stack_mv[i][0] == cand).unwrap_or(n);
            if idx < n {
                self.mvp.weight_stack[idx] += 2;
            } else if n < MAX_REF_MV_STACK_SIZE {
                self.mvp.ref_stack_mv[n][0] = cand;
                self.mvp.weight_stack[n] = 2;
                self.mvp.num_mv_found += 1;
            }
        } else {
            let mut c0 = self.f.motion_field_mvs[self.b.ref_frame[0] as usize][mfi];
            if c0[0] == INVALID_MV {
                return;
            }
            let mut c1 = self.f.motion_field_mvs[self.b.ref_frame[1] as usize][mfi];
            if c1[0] == INVALID_MV {
                return;
            }
            self.lower_mv_precision(&mut c0);
            self.lower_mv_precision(&mut c1);
            if delta_row == 0 && delta_col == 0 {
                let g = self.mvp.global_mvs;
                self.mvp.zero_mv_context = ((c0[0] - g[0][0]).abs() >= 16
                    || (c0[1] - g[0][1]).abs() >= 16
                    || (c1[0] - g[1][0]).abs() >= 16
                    || (c1[1] - g[1][1]).abs() >= 16) as usize;
            }
            let idx = (0..n).find(|&i| self.mvp.ref_stack_mv[i][0] == c0 && self.mvp.ref_stack_mv[i][1] == c1).unwrap_or(n);
            if idx < n {
                self.mvp.weight_stack[idx] += 2;
            } else if n < MAX_REF_MV_STACK_SIZE {
                self.mvp.ref_stack_mv[n] = [c0, c1];
                self.mvp.weight_stack[n] = 2;
                self.mvp.num_mv_found += 1;
            }
        }
    }

    fn add_ref_mv_candidate(&mut self, mv_row: usize, mv_col: usize, is_compound: bool, weight: u32) {
        let m = *self.mi(mv_row, mv_col);
        if !m.is_inter {
            return;
        }
        if !is_compound {
            for cand_list in 0..2 {
                if m.ref_frame[cand_list] == self.b.ref_frame[0] {
                    self.search_stack(mv_row, mv_col, cand_list, weight);
                }
            }
        } else if m.ref_frame[0] == self.b.ref_frame[0] && m.ref_frame[1] == self.b.ref_frame[1] {
            self.compound_search_stack(mv_row, mv_col, weight);
        }
    }

    fn search_stack(&mut self, mv_row: usize, mv_col: usize, cand_list: usize, weight: u32) {
        let m = *self.mi(mv_row, mv_col);
        let cand_mode = m.y_mode as usize;
        let cand_size = m.mi_size as usize;
        let large = block_width(cand_size).min(block_height(cand_size)) >= 8;
        let mut cand_mv = if (cand_mode == GLOBALMV || cand_mode == GLOBAL_GLOBALMV)
            && self.fh.gm_type[self.b.ref_frame[0] as usize] > TRANSLATION as u8
            && large
        {
            self.mvp.global_mvs[0]
        } else {
            m.mv[cand_list]
        };
        self.lower_mv_precision(&mut cand_mv);
        if has_newmv(cand_mode) {
            self.mvp.new_mv_count += 1;
        }
        self.mvp.found_match = true;
        let n = self.mvp.num_mv_found;
        let idx = (0..n).find(|&i| self.mvp.ref_stack_mv[i][0] == cand_mv).unwrap_or(n);
        if idx < n {
            self.mvp.weight_stack[idx] += weight;
        } else if n < MAX_REF_MV_STACK_SIZE {
            self.mvp.ref_stack_mv[n][0] = cand_mv;
            self.mvp.weight_stack[n] = weight;
            self.mvp.num_mv_found += 1;
        }
    }

    fn compound_search_stack(&mut self, mv_row: usize, mv_col: usize, weight: u32) {
        let m = *self.mi(mv_row, mv_col);
        let mut cand_mvs = m.mv;
        let cand_mode = m.y_mode as usize;
        if cand_mode == GLOBAL_GLOBALMV {
            for ref_list in 0..2 {
                if self.fh.gm_type[self.b.ref_frame[ref_list] as usize] > TRANSLATION as u8 {
                    cand_mvs[ref_list] = self.mvp.global_mvs[ref_list];
                }
            }
        }
        for mv in cand_mvs.iter_mut() {
            self.lower_mv_precision(mv);
        }
        self.mvp.found_match = true;
        let n = self.mvp.num_mv_found;
        let idx = (0..n)
            .find(|&i| self.mvp.ref_stack_mv[i][0] == cand_mvs[0] && self.mvp.ref_stack_mv[i][1] == cand_mvs[1])
            .unwrap_or(n);
        if idx < n {
            self.mvp.weight_stack[idx] += weight;
        } else if n < MAX_REF_MV_STACK_SIZE {
            self.mvp.ref_stack_mv[n] = cand_mvs;
            self.mvp.weight_stack[n] = weight;
            self.mvp.num_mv_found += 1;
        }
        if has_newmv(cand_mode) {
            self.mvp.new_mv_count += 1;
        }
    }

    fn sort_stack(&mut self, start: usize, end: usize, is_compound: bool) {
        let mut end = end;
        while end > start {
            let mut new_end = start;
            for idx in start + 1..end {
                if self.mvp.weight_stack[idx - 1] < self.mvp.weight_stack[idx] {
                    self.mvp.weight_stack.swap(idx - 1, idx);
                    for list in 0..1 + is_compound as usize {
                        let t = self.mvp.ref_stack_mv[idx - 1][list];
                        self.mvp.ref_stack_mv[idx - 1][list] = self.mvp.ref_stack_mv[idx][list];
                        self.mvp.ref_stack_mv[idx][list] = t;
                    }
                    new_end = idx;
                }
            }
            end = new_end;
        }
    }

    fn extra_search(&mut self, is_compound: bool) {
        let mut ref_id_count = [0usize; 2];
        let mut ref_diff_count = [0usize; 2];
        let mut ref_id_mvs = [[[0i32; 2]; 2]; 2];
        let mut ref_diff_mvs = [[[0i32; 2]; 2]; 2];
        let mut w4 = 16.min(Num_4x4_Blocks_Wide[self.b.mi_size] as usize);
        let mut h4 = 16.min(Num_4x4_Blocks_High[self.b.mi_size] as usize);
        w4 = w4.min(self.fh.mi_cols - self.b.mi_col);
        h4 = h4.min(self.fh.mi_rows - self.b.mi_row);
        let num4x4 = w4.min(h4);
        for pass in 0..2 {
            let mut idx = 0;
            while idx < num4x4 && self.mvp.num_mv_found < 2 {
                let (mv_row, mv_col) = if pass == 0 {
                    (self.b.mi_row as isize - 1, (self.b.mi_col + idx) as isize)
                } else {
                    ((self.b.mi_row + idx) as isize, self.b.mi_col as isize - 1)
                };
                if !self.is_inside(mv_row, mv_col) {
                    break;
                }
                let (mv_row, mv_col) = (mv_row as usize, mv_col as usize);
                // add_extra_mv_candidate
                let m = *self.mi(mv_row, mv_col);
                if is_compound {
                    for cand_list in 0..2 {
                        let cand_ref = m.ref_frame[cand_list];
                        if cand_ref > INTRA {
                            for list in 0..2 {
                                let mut cand_mv = m.mv[cand_list];
                                if cand_ref == self.b.ref_frame[list] && ref_id_count[list] < 2 {
                                    ref_id_mvs[list][ref_id_count[list]] = cand_mv;
                                    ref_id_count[list] += 1;
                                } else if ref_diff_count[list] < 2 {
                                    if self.fh.ref_frame_sign_bias[cand_ref as usize]
                                        != self.fh.ref_frame_sign_bias[self.b.ref_frame[list] as usize]
                                    {
                                        cand_mv[0] *= -1;
                                        cand_mv[1] *= -1;
                                    }
                                    ref_diff_mvs[list][ref_diff_count[list]] = cand_mv;
                                    ref_diff_count[list] += 1;
                                }
                            }
                        }
                    }
                } else {
                    for cand_list in 0..2 {
                        let cand_ref = m.ref_frame[cand_list];
                        if cand_ref > INTRA {
                            let mut cand_mv = m.mv[cand_list];
                            if self.fh.ref_frame_sign_bias[cand_ref as usize] != self.fh.ref_frame_sign_bias[self.b.ref_frame[0] as usize] {
                                cand_mv[0] *= -1;
                                cand_mv[1] *= -1;
                            }
                            let n = self.mvp.num_mv_found;
                            let i = (0..n).find(|&i| self.mvp.ref_stack_mv[i][0] == cand_mv).unwrap_or(n);
                            if i == n {
                                self.mvp.ref_stack_mv[i][0] = cand_mv;
                                self.mvp.weight_stack[i] = 2;
                                self.mvp.num_mv_found += 1;
                            }
                        }
                    }
                }
                idx += if pass == 0 {
                    Num_4x4_Blocks_Wide[m.mi_size as usize] as usize
                } else {
                    Num_4x4_Blocks_High[m.mi_size as usize] as usize
                };
            }
        }
        if is_compound {
            let mut combined = [[[0i32; 2]; 2]; 2];
            for list in 0..2 {
                let mut comp_count = 0;
                for idx in 0..ref_id_count[list] {
                    combined[comp_count][list] = ref_id_mvs[list][idx];
                    comp_count += 1;
                }
                let mut idx = 0;
                while idx < ref_diff_count[list] && comp_count < 2 {
                    combined[comp_count][list] = ref_diff_mvs[list][idx];
                    comp_count += 1;
                    idx += 1;
                }
                while comp_count < 2 {
                    combined[comp_count][list] = self.mvp.global_mvs[list];
                    comp_count += 1;
                }
            }
            let n = self.mvp.num_mv_found;
            if n == 1 {
                if combined[0][0] == self.mvp.ref_stack_mv[0][0] && combined[0][1] == self.mvp.ref_stack_mv[0][1] {
                    self.mvp.ref_stack_mv[n] = combined[1];
                } else {
                    self.mvp.ref_stack_mv[n] = combined[0];
                }
                self.mvp.weight_stack[n] = 2;
                self.mvp.num_mv_found += 1;
            } else {
                for c in combined {
                    let n = self.mvp.num_mv_found;
                    self.mvp.ref_stack_mv[n] = c;
                    self.mvp.weight_stack[n] = 2;
                    self.mvp.num_mv_found += 1;
                }
            }
        } else {
            for idx in self.mvp.num_mv_found..2 {
                self.mvp.ref_stack_mv[idx][0] = self.mvp.global_mvs[0];
            }
        }
    }

    pub fn clamp_mv_row(&self, mvec: i32, border: i32) -> i32 {
        let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as i32;
        let mb_to_top_edge = -((self.b.mi_row as i32 * MI_SIZE as i32) * 8);
        let mb_to_bottom_edge = ((self.fh.mi_rows as i32 - bh4 - self.b.mi_row as i32) * MI_SIZE as i32) * 8;
        mvec.clamp(mb_to_top_edge - border, mb_to_bottom_edge + border)
    }

    pub fn clamp_mv_col(&self, mvec: i32, border: i32) -> i32 {
        let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as i32;
        let mb_to_left_edge = -((self.b.mi_col as i32 * MI_SIZE as i32) * 8);
        let mb_to_right_edge = ((self.fh.mi_cols as i32 - bw4 - self.b.mi_col as i32) * MI_SIZE as i32) * 8;
        mvec.clamp(mb_to_left_edge - border, mb_to_right_edge + border)
    }

    fn context_and_clamping(&mut self, is_compound: bool, num_new: usize) {
        let bw = block_width(self.b.mi_size) as i32;
        let bh = block_height(self.b.mi_size) as i32;
        let n = self.mvp.num_mv_found;
        for idx in 0..n {
            let mut z = 0;
            if idx + 1 < n {
                let w0 = self.mvp.weight_stack[idx];
                let w1 = self.mvp.weight_stack[idx + 1];
                if w0 >= REF_CAT_LEVEL as u32 {
                    if w1 < REF_CAT_LEVEL as u32 {
                        z = 1;
                    }
                } else {
                    z = 2;
                }
            }
            self.mvp.drl_ctx_stack[idx] = z;
        }
        for list in 0..1 + is_compound as usize {
            for idx in 0..n {
                let mut mv = self.mvp.ref_stack_mv[idx][list];
                mv[0] = self.clamp_mv_row(mv[0], MV_BORDER as i32 + bh * 8);
                mv[1] = self.clamp_mv_col(mv[1], MV_BORDER as i32 + bw * 8);
                self.mvp.ref_stack_mv[idx][list] = mv;
            }
        }
        let total = self.mvp.total_matches;
        match self.mvp.close_matches {
            0 => {
                self.mvp.new_mv_context = total.min(1);
                self.mvp.ref_mv_context = total;
            }
            1 => {
                self.mvp.new_mv_context = 3 - num_new.min(1);
                self.mvp.ref_mv_context = 2 + total;
            }
            _ => {
                self.mvp.new_mv_context = 5 - num_new.min(1);
                self.mvp.ref_mv_context = 5;
            }
        }
    }

    /// has_overlappable_candidates( ).
    pub fn has_overlappable_candidates(&self) -> bool {
        if self.b.avail_u {
            let w4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
            let mut x4 = self.b.mi_col;
            while x4 < self.fh.mi_cols.min(self.b.mi_col + w4) {
                if self.mi(self.b.mi_row - 1, x4 | 1).ref_frame[0] > INTRA {
                    return true;
                }
                x4 += 2;
            }
        }
        if self.b.avail_l {
            let h4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
            let mut y4 = self.b.mi_row;
            while y4 < self.fh.mi_rows.min(self.b.mi_row + h4) {
                if self.mi(y4 | 1, self.b.mi_col - 1).ref_frame[0] > INTRA {
                    return true;
                }
                y4 += 2;
            }
        }
        false
    }

    /// find_warp_samples( ) (section 7.10.4).
    pub fn find_warp_samples(&mut self) {
        self.mvp.num_samples = 0;
        self.mvp.num_samples_scanned = 0;
        let w4 = Num_4x4_Blocks_Wide[self.b.mi_size] as isize;
        let h4 = Num_4x4_Blocks_High[self.b.mi_size] as isize;
        let (mi_row, mi_col) = (self.b.mi_row, self.b.mi_col);
        let mut do_top_left = true;
        let mut do_top_right = true;
        if self.b.avail_u {
            let src_w = Num_4x4_Blocks_Wide[self.mi(mi_row - 1, mi_col).mi_size as usize] as isize;
            if w4 <= src_w {
                let col_offset = -((mi_col as isize) & (src_w - 1));
                if col_offset < 0 {
                    do_top_left = false;
                }
                if col_offset + src_w > w4 {
                    do_top_right = false;
                }
                self.add_sample(-1, 0);
            } else {
                let mut i = 0;
                while i < w4.min((self.fh.mi_cols - mi_col) as isize) {
                    let src_w = Num_4x4_Blocks_Wide[self.mi(mi_row - 1, mi_col + i as usize).mi_size as usize] as isize;
                    let step = w4.min(src_w);
                    self.add_sample(-1, i);
                    i += step;
                }
            }
        }
        if self.b.avail_l {
            let src_h = Num_4x4_Blocks_High[self.mi(mi_row, mi_col - 1).mi_size as usize] as isize;
            if h4 <= src_h {
                let row_offset = -((mi_row as isize) & (src_h - 1));
                if row_offset < 0 {
                    do_top_left = false;
                }
                self.add_sample(0, -1);
            } else {
                let mut i = 0;
                while i < h4.min((self.fh.mi_rows - mi_row) as isize) {
                    let src_h = Num_4x4_Blocks_High[self.mi(mi_row + i as usize, mi_col - 1).mi_size as usize] as isize;
                    let step = h4.min(src_h);
                    self.add_sample(i, -1);
                    i += step;
                }
            }
        }
        if do_top_left {
            self.add_sample(-1, -1);
        }
        if do_top_right && w4.max(h4) <= 16 {
            self.add_sample(-1, w4);
        }
        if self.mvp.num_samples == 0 && self.mvp.num_samples_scanned > 0 {
            self.mvp.num_samples = 1;
        }
    }

    fn add_sample(&mut self, delta_row: isize, delta_col: isize) {
        if self.mvp.num_samples_scanned >= LEAST_SQUARES_SAMPLES_MAX {
            return;
        }
        let mv_row = self.b.mi_row as isize + delta_row;
        let mv_col = self.b.mi_col as isize + delta_col;
        if !self.is_inside(mv_row, mv_col) {
            return;
        }
        let m = *self.mi(mv_row as usize, mv_col as usize);
        if !m.written || m.ref_frame[0] != self.b.ref_frame[0] || m.ref_frame[1] != NONE_REF {
            return;
        }
        let cand_sz = m.mi_size as usize;
        let cand_w4 = Num_4x4_Blocks_Wide[cand_sz] as isize;
        let cand_h4 = Num_4x4_Blocks_High[cand_sz] as isize;
        let cand_row = mv_row & !(cand_h4 - 1);
        let cand_col = mv_col & !(cand_w4 - 1);
        let mid_y = cand_row * 4 + cand_h4 * 2 - 1;
        let mid_x = cand_col * 4 + cand_w4 * 2 - 1;
        let threshold = (block_width(self.b.mi_size).max(block_height(self.b.mi_size)) as i32).clamp(16, 112);
        let cmv = self.mi(cand_row as usize, cand_col as usize).mv[0];
        let mv_diff_row = (cmv[0] - self.b.mv[0][0]).abs();
        let mv_diff_col = (cmv[1] - self.b.mv[0][1]).abs();
        let valid = mv_diff_row + mv_diff_col <= threshold;
        let cand = [mid_y as i32 * 8, mid_x as i32 * 8, mid_y as i32 * 8 + cmv[0], mid_x as i32 * 8 + cmv[1]];
        self.mvp.num_samples_scanned += 1;
        if !valid && self.mvp.num_samples_scanned > 1 {
            return;
        }
        self.mvp.cand_list[self.mvp.num_samples] = cand;
        if valid {
            self.mvp.num_samples += 1;
        }
    }
}

impl Decoder {
    /// The motion field estimation process (section 7.9).
    pub(crate) fn motion_field_estimation(&mut self) {
        let seq = self.seq.as_ref().unwrap();
        let fh = &self.fh;
        let f = self.frame.as_mut().unwrap();
        let w8 = fh.mi_cols >> 1;
        let h8 = fh.mi_rows >> 1;
        let n = f.mf_stride * (f.mi_alloc_rows >> 1);
        for r in LAST_FRAME..=ALTREF_FRAME {
            f.motion_field_mvs[r] = vec![[INVALID_MV, INVALID_MV]; n];
        }
        let last_idx = fh.ref_frame_idx[0];
        let cur_gold_order_hint = fh.order_hints[GOLDEN_FRAME];
        let last_alt_order_hint = self.refs[last_idx].saved_order_hints[ALTREF_FRAME];
        let use_last = last_alt_order_hint != cur_gold_order_hint;
        let refs = &self.refs;
        let mut project = |src: usize, dst_sign: i32| -> bool {
            let src_idx = fh.ref_frame_idx[src - LAST_FRAME];
            let slot = &refs[src_idx];
            if slot.mi_rows != fh.mi_rows
                || slot.mi_cols != fh.mi_cols
                || slot.frame_type == crate::header::INTRA_ONLY_FRAME_T
                || slot.frame_type == crate::header::KEY_FRAME_T
            {
                return false;
            }
            let (Some(saved_refs), Some(saved_mvs)) = (&slot.saved_ref_frames, &slot.saved_mvs) else {
                return false;
            };
            for y8 in 0..h8 {
                for x8 in 0..w8 {
                    let si = y8 * slot.saved_mf_stride + x8;
                    let src_ref = saved_refs[si];
                    if src_ref > INTRA {
                        let ref_to_cur = get_relative_dist(seq, fh.order_hints[src], fh.order_hint);
                        let ref_offset = get_relative_dist(seq, fh.order_hints[src], slot.saved_order_hints[src_ref as usize]);
                        let pos_valid = ref_to_cur.abs() <= MAX_FRAME_DISTANCE as i32
                            && ref_offset.abs() <= MAX_FRAME_DISTANCE as i32
                            && ref_offset > 0;
                        if pos_valid {
                            let mv = saved_mvs[si];
                            let proj_mv = get_mv_projection(mv, ref_to_cur * dst_sign, ref_offset);
                            let (pos_y8, vy) = project_pos(y8 as i32, proj_mv[0], dst_sign, h8 as i32, MAX_OFFSET_HEIGHT as i32);
                            let (pos_x8, vx) = project_pos(x8 as i32, proj_mv[1], dst_sign, w8 as i32, MAX_OFFSET_WIDTH as i32);
                            if vy && vx {
                                for dst in LAST_FRAME..=ALTREF_FRAME {
                                    let ref_to_dst = get_relative_dist(seq, fh.order_hint, fh.order_hints[dst]);
                                    let p = get_mv_projection(mv, ref_to_dst, ref_offset);
                                    f.motion_field_mvs[dst][pos_y8 as usize * f.mf_stride + pos_x8 as usize] = p;
                                }
                            }
                        }
                    }
                }
            }
            true
        };
        if use_last {
            project(LAST_FRAME, -1);
        }
        let mut ref_stamp = MFMV_STACK_SIZE as i32 - 2;
        if get_relative_dist(seq, fh.order_hints[BWDREF_FRAME], fh.order_hint) > 0 && project(BWDREF_FRAME, 1) {
            ref_stamp -= 1;
        }
        if get_relative_dist(seq, fh.order_hints[ALTREF2_FRAME], fh.order_hint) > 0 && project(ALTREF2_FRAME, 1) {
            ref_stamp -= 1;
        }
        if get_relative_dist(seq, fh.order_hints[ALTREF_FRAME], fh.order_hint) > 0 && ref_stamp >= 0 && project(ALTREF_FRAME, 1) {
            ref_stamp -= 1;
        }
        if ref_stamp >= 0 {
            project(LAST2_FRAME, -1);
        }
    }
}

fn get_mv_projection(mv: Mv, numerator: i32, denominator: i32) -> Mv {
    let clipped_denominator = denominator.min(MAX_FRAME_DISTANCE as i32);
    let clipped_numerator = numerator.clamp(-(MAX_FRAME_DISTANCE as i32), MAX_FRAME_DISTANCE as i32);
    let mut out = [0; 2];
    for i in 0..2 {
        let scaled = round2signed(mv[i] as i64 * clipped_numerator as i64 * Div_Mult[clipped_denominator as usize] as i64, 14);
        out[i] = scaled.clamp(-(1 << 14) + 1, (1 << 14) - 1) as i32;
    }
    out
}

fn project_pos(v8: i32, delta: i32, dst_sign: i32, max8: i32, max_off8: i32) -> (i32, bool) {
    let base8 = (v8 >> 3) << 3;
    let offset8 = if delta >= 0 { delta >> (3 + 1 + MI_SIZE_LOG2) } else { -((-delta) >> (3 + 1 + MI_SIZE_LOG2)) };
    let v8 = v8 + dst_sign * offset8;
    let valid = !(v8 < 0 || v8 >= max8 || v8 < base8 - max_off8 || v8 >= base8 + 8 + max_off8);
    (v8, valid)
}
