//! Tile decoding: superblocks, partitions, and each block's mode info
//! (sections 5.11 and 8.3 of the specification).

use crate::cdf::CdfContext;
use crate::frame::{FrameState, Mv};
use crate::header::{FrameHeader, SequenceHeader};
use crate::symbol::SymbolDecoder;
use crate::tables::*;
use crate::RefSlot;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

pub const INTRA: i8 = 0;
pub const NONE_REF: i8 = -1;

pub(crate) fn block_width(bsize: usize) -> usize {
    4 * Num_4x4_Blocks_Wide[bsize] as usize
}

pub(crate) fn block_height(bsize: usize) -> usize {
    4 * Num_4x4_Blocks_High[bsize] as usize
}

/// Everything the specification computes for the block being decoded.
#[derive(Clone)]
pub struct Block {
    pub mi_row: usize,
    pub mi_col: usize,
    pub mi_size: usize,
    pub has_chroma: bool,
    pub avail_u: bool,
    pub avail_l: bool,
    pub avail_u_chroma: bool,
    pub avail_l_chroma: bool,
    pub skip: bool,
    pub skip_mode: bool,
    pub segment_id: usize,
    pub lossless: bool,
    pub is_inter: bool,
    pub use_intrabc: bool,
    pub y_mode: usize,
    pub uv_mode: usize,
    pub angle_delta_y: i32,
    pub angle_delta_uv: i32,
    pub cfl_alpha_u: i32,
    pub cfl_alpha_v: i32,
    pub use_filter_intra: bool,
    pub filter_intra_mode: usize,
    pub palette_size_y: usize,
    pub palette_size_uv: usize,
    pub palette_colors_y: [u16; 8],
    pub palette_colors_u: [u16; 8],
    pub palette_colors_v: [u16; 8],
    pub tx_size: usize,
    pub ref_frame: [i8; 2],
    pub mv: [Mv; 2],
    pub interp_filter: [u8; 2],
    pub motion_mode: usize,
    pub interintra: bool,
    pub interintra_mode: usize,
    pub wedge_interintra: bool,
    pub wedge_index: usize,
    pub wedge_sign: usize,
    pub mask_type: usize,
    pub compound_type: usize,
    pub comp_group_idx: usize,
    pub compound_idx: usize,
    pub ref_mv_idx: usize,
    pub max_luma_w: usize,
    pub max_luma_h: usize,
    // Inter frame neighbour summary.
    pub left_ref_frame: [i8; 2],
    pub above_ref_frame: [i8; 2],
    pub left_intra: bool,
    pub above_intra: bool,
    pub left_single: bool,
    pub above_single: bool,
    pub pred_mv: [Mv; 2],
}

impl Default for Block {
    fn default() -> Self {
        Block {
            mi_row: 0,
            mi_col: 0,
            mi_size: 0,
            has_chroma: false,
            avail_u: false,
            avail_l: false,
            avail_u_chroma: false,
            avail_l_chroma: false,
            skip: false,
            skip_mode: false,
            segment_id: 0,
            lossless: false,
            is_inter: false,
            use_intrabc: false,
            y_mode: 0,
            uv_mode: 0,
            angle_delta_y: 0,
            angle_delta_uv: 0,
            cfl_alpha_u: 0,
            cfl_alpha_v: 0,
            use_filter_intra: false,
            filter_intra_mode: 0,
            palette_size_y: 0,
            palette_size_uv: 0,
            palette_colors_y: [0; 8],
            palette_colors_u: [0; 8],
            palette_colors_v: [0; 8],
            tx_size: 0,
            ref_frame: [INTRA, NONE_REF],
            mv: [[0; 2]; 2],
            interp_filter: [0; 2],
            motion_mode: SIMPLE,
            interintra: false,
            interintra_mode: 0,
            wedge_interintra: false,
            wedge_index: 0,
            wedge_sign: 0,
            mask_type: 0,
            compound_type: COMPOUND_AVERAGE,
            comp_group_idx: 0,
            compound_idx: 0,
            ref_mv_idx: 0,
            max_luma_w: 0,
            max_luma_h: 0,
            left_ref_frame: [0; 2],
            above_ref_frame: [0; 2],
            left_intra: false,
            above_intra: false,
            left_single: false,
            above_single: false,
            pred_mv: [[0; 2]; 2],
        }
    }
}

/// The motion vector prediction state (section 7.10.2) for the block.
#[derive(Clone)]
pub struct MvPred {
    pub num_mv_found: usize,
    pub new_mv_count: usize,
    pub ref_stack_mv: [[Mv; 2]; MAX_REF_MV_STACK_SIZE + 1],
    pub weight_stack: [u32; MAX_REF_MV_STACK_SIZE + 1],
    pub global_mvs: [Mv; 2],
    pub new_mv_context: usize,
    pub ref_mv_context: usize,
    pub zero_mv_context: usize,
    pub drl_ctx_stack: [usize; MAX_REF_MV_STACK_SIZE + 1],
    pub found_match: bool,
    pub close_matches: usize,
    pub total_matches: usize,
    pub num_samples: usize,
    pub num_samples_scanned: usize,
    pub cand_list: [[i32; 4]; LEAST_SQUARES_SAMPLES_MAX],
    pub local_warp_params: [i32; 6],
    pub local_valid: bool,
}

impl Default for MvPred {
    fn default() -> Self {
        MvPred {
            num_mv_found: 0,
            new_mv_count: 0,
            ref_stack_mv: [[[0; 2]; 2]; MAX_REF_MV_STACK_SIZE + 1],
            weight_stack: [0; MAX_REF_MV_STACK_SIZE + 1],
            global_mvs: [[0; 2]; 2],
            new_mv_context: 0,
            ref_mv_context: 0,
            zero_mv_context: 0,
            drl_ctx_stack: [0; MAX_REF_MV_STACK_SIZE + 1],
            found_match: false,
            close_matches: 0,
            total_matches: 0,
            num_samples: 0,
            num_samples_scanned: 0,
            cand_list: [[0; 4]; LEAST_SQUARES_SAMPLES_MAX],
            local_warp_params: [0; 6],
            local_valid: false,
        }
    }
}

/// A tile being decoded.
pub struct TileDec<'a> {
    pub seq: &'a SequenceHeader,
    pub fh: &'a FrameHeader,
    pub refs: &'a [RefSlot; 8],
    pub f: &'a mut FrameState,
    pub sd: SymbolDecoder<'a>,
    pub cdf: Box<CdfContext>,
    pub mi_row_start: usize,
    pub mi_row_end: usize,
    pub mi_col_start: usize,
    pub mi_col_end: usize,
    pub current_q_index: i32,
    pub above_level_ctx: [Vec<u8>; 3],
    pub above_dc_ctx: [Vec<u8>; 3],
    pub above_seg_pred_ctx: Vec<u8>,
    pub left_level_ctx: [Vec<u8>; 3],
    pub left_dc_ctx: [Vec<u8>; 3],
    pub left_seg_pred_ctx: Vec<u8>,
    pub delta_lf: [i32; 4],
    pub ref_sgr_xqd: [[i32; 2]; 3],
    pub ref_lr_wiener: [[[i32; 3]; 2]; 3],
    pub read_deltas: bool,
    /// BlockDecoded[ plane ][ y + 1 ][ x + 1 ].
    pub block_decoded: [[[bool; 35]; 35]; 3],
    pub b: Block,
    pub mvp: MvPred,
    pub color_map_y: Vec<u8>,
    pub color_map_uv: Vec<u8>,
    /// Coefficients of the transform block being decoded (Quant).
    pub quant: Vec<i32>,
    pub plane_tx_type: usize,
    pub residual: Vec<i32>,
    pub dequant: Vec<i32>,
    /// Rows of `quant` the last coefficients read may be nonzero in.
    pub coeff_rows: usize,
    /// Coefficient levels while reading them, padded (see residual.rs).
    pub levels: Vec<u8>,
    /// Scratch for inter prediction.
    pub scratch: crate::inter::InterScratch,
}

pub const COLOR_MAP_STRIDE: usize = 128;

/// A tile decoder's larger buffers, kept from frame to frame (each is
/// written before it is read, so a kept one needs no clearing).
pub struct TileBufs {
    color_map_y: Vec<u8>,
    color_map_uv: Vec<u8>,
    quant: Vec<i32>,
    residual: Vec<i32>,
    dequant: Vec<i32>,
    scratch: crate::inter::InterScratch,
}

impl Default for TileBufs {
    fn default() -> Self {
        TileBufs {
            color_map_y: vec![0; COLOR_MAP_STRIDE * COLOR_MAP_STRIDE],
            color_map_uv: vec![0; COLOR_MAP_STRIDE * COLOR_MAP_STRIDE],
            quant: vec![0; 1024],
            residual: vec![0; 64 * 64],
            dequant: vec![0; 1024],
            scratch: Default::default(),
        }
    }
}

impl<'a> TileDec<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        seq: &'a SequenceHeader,
        fh: &'a FrameHeader,
        refs: &'a [RefSlot; 8],
        f: &'a mut FrameState,
        data: &'a [u8],
        tile_row: usize,
        tile_col: usize,
        bufs: TileBufs,
    ) -> TileDec<'a> {
        let mut cdf = Box::new((*f.cdf).clone());
        cdf.intra_frame_y_mode = Default_Intra_Frame_Y_Mode_Cdf;
        let cols = f.mi_stride + 64;
        let rows = f.mi_alloc_rows + 64;
        TileDec {
            seq,
            fh,
            refs,
            sd: SymbolDecoder::new(data, fh.disable_cdf_update),
            cdf,
            mi_row_start: fh.tile.mi_row_starts[tile_row],
            mi_row_end: fh.tile.mi_row_starts[tile_row + 1],
            mi_col_start: fh.tile.mi_col_starts[tile_col],
            mi_col_end: fh.tile.mi_col_starts[tile_col + 1],
            current_q_index: fh.base_q_idx as i32,
            above_level_ctx: [vec![0; cols], vec![0; cols], vec![0; cols]],
            above_dc_ctx: [vec![0; cols], vec![0; cols], vec![0; cols]],
            above_seg_pred_ctx: vec![0; cols],
            left_level_ctx: [vec![0; rows], vec![0; rows], vec![0; rows]],
            left_dc_ctx: [vec![0; rows], vec![0; rows], vec![0; rows]],
            left_seg_pred_ctx: vec![0; rows],
            delta_lf: [0; 4],
            ref_sgr_xqd: [[0; 2]; 3],
            ref_lr_wiener: [[[0; 3]; 2]; 3],
            read_deltas: false,
            block_decoded: [[[false; 35]; 35]; 3],
            b: Block::default(),
            mvp: MvPred::default(),
            color_map_y: bufs.color_map_y,
            color_map_uv: bufs.color_map_uv,
            quant: bufs.quant,
            plane_tx_type: 0,
            residual: bufs.residual,
            dequant: bufs.dequant,
            coeff_rows: 0,
            levels: vec![0; (32 + crate::residual::LEVEL_PAD) * (32 + crate::residual::LEVEL_PAD)],
            f,
            scratch: bufs.scratch,
        }
    }

    /// The buffers, for the next frame's tiles.
    pub fn into_bufs(self) -> TileBufs {
        TileBufs {
            color_map_y: self.color_map_y,
            color_map_uv: self.color_map_uv,
            quant: self.quant,
            residual: self.residual,
            dequant: self.dequant,
            scratch: self.scratch,
        }
    }

    #[inline]
    pub fn mi(&self, row: usize, col: usize) -> &crate::frame::MiInfo {
        self.f.mi(row, col)
    }

    pub fn is_inside(&self, r: isize, c: isize) -> bool {
        c >= self.mi_col_start as isize
            && c < self.mi_col_end as isize
            && r >= self.mi_row_start as isize
            && r < self.mi_row_end as isize
    }

    fn sb_size(&self) -> usize {
        if self.seq.use_128x128_superblock { BLOCK_128X128 } else { BLOCK_64X64 }
    }

    /// decode_tile( ).
    pub fn decode_tile(&mut self) {
        // clear_above_context( ): fresh vectors already.
        self.delta_lf = [0; 4];
        for plane in 0..self.seq.num_planes {
            for pass in 0..2 {
                self.ref_sgr_xqd[plane][pass] = Sgrproj_Xqd_Mid[pass] as i32;
                for i in 0..WIENER_COEFFS {
                    self.ref_lr_wiener[plane][pass][i] = Wiener_Taps_Mid[i] as i32;
                }
            }
        }
        let sb_size = self.sb_size();
        let sb_size4 = Num_4x4_Blocks_Wide[sb_size] as usize;
        let mut r = self.mi_row_start;
        while r < self.mi_row_end {
            // clear_left_context( )
            for p in 0..3 {
                self.left_level_ctx[p].iter_mut().for_each(|v| *v = 0);
                self.left_dc_ctx[p].iter_mut().for_each(|v| *v = 0);
            }
            self.left_seg_pred_ctx.iter_mut().for_each(|v| *v = 0);
            let mut c = self.mi_col_start;
            while c < self.mi_col_end {
                self.read_deltas = self.fh.delta_q_present;
                self.clear_cdef(r, c);
                self.clear_block_decoded_flags(r, c, sb_size4);
                self.read_lr(r, c, sb_size);
                self.decode_partition(r, c, sb_size);
                c += sb_size4;
            }
            r += sb_size4;
        }
    }

    fn clear_block_decoded_flags(&mut self, r: usize, c: usize, sb_size4: usize) {
        for plane in 0..self.seq.num_planes {
            let sub_x = if plane > 0 { self.seq.subsampling_x } else { 0 };
            let sub_y = if plane > 0 { self.seq.subsampling_y } else { 0 };
            let sb_width4 = ((self.mi_col_end - c) >> sub_x) as isize;
            let sb_height4 = ((self.mi_row_end - r) >> sub_y) as isize;
            let bd = &mut self.block_decoded[plane];
            for y in -1..=((sb_size4 >> sub_y) as isize) {
                for x in -1..=((sb_size4 >> sub_x) as isize) {
                    let v = if y < 0 && x < sb_width4 {
                        true
                    } else {
                        x < 0 && y < sb_height4
                    };
                    bd[(y + 1) as usize][(x + 1) as usize] = v;
                }
            }
            bd[(sb_size4 >> sub_y) + 1][0] = false;
        }
    }

    pub fn block_decoded(&self, plane: usize, y: isize, x: isize) -> bool {
        self.block_decoded[plane][(y + 1) as usize][(x + 1) as usize]
    }

    fn decode_partition(&mut self, r: usize, c: usize, bsize: usize) {
        if r >= self.fh.mi_rows || c >= self.fh.mi_cols {
            return;
        }
        let avail_u = self.is_inside(r as isize - 1, c as isize);
        let avail_l = self.is_inside(r as isize, c as isize - 1);
        let num4x4 = Num_4x4_Blocks_Wide[bsize] as usize;
        let half_block4x4 = num4x4 >> 1;
        let quarter_block4x4 = half_block4x4 >> 1;
        let has_rows = (r + half_block4x4) < self.fh.mi_rows;
        let has_cols = (c + half_block4x4) < self.fh.mi_cols;
        let partition = if bsize < BLOCK_8X8 {
            PARTITION_NONE
        } else if has_rows && has_cols {
            let ctx = self.partition_ctx(r, c, bsize, avail_u, avail_l);
            let bsl = Mi_Width_Log2[bsize];
            match bsl {
                1 => self.sd.read(&mut self.cdf.partition_w8[ctx]),
                2 => self.sd.read(&mut self.cdf.partition_w16[ctx]),
                3 => self.sd.read(&mut self.cdf.partition_w32[ctx]),
                4 => self.sd.read(&mut self.cdf.partition_w64[ctx]),
                _ => self.sd.read(&mut self.cdf.partition_w128[ctx]),
            }
        } else if has_cols {
            // split_or_horz
            let ctx = self.partition_ctx(r, c, bsize, avail_u, avail_l);
            let pcdf = self.partition_cdf(bsize, ctx);
            let p = |i: usize| -> u32 { pcdf[i] as u32 - if i > 0 { pcdf[i - 1] as u32 } else { 0 } };
            let mut psum = p(PARTITION_VERT) + p(PARTITION_SPLIT) + p(PARTITION_HORZ_A) + p(PARTITION_VERT_A) + p(PARTITION_VERT_B);
            if bsize != BLOCK_128X128 {
                psum += p(PARTITION_VERT_4);
            }
            // The spec's CDFs store 32768 minus the probability... see
            // note in partition_cdf: values here are the inverse form.
            let mut cdf = [((1u32 << 15) - psum) as u16, 1 << 15, 0];
            let split = self.sd.read(&mut cdf);
            if split != 0 { PARTITION_SPLIT } else { PARTITION_HORZ }
        } else if has_rows {
            let ctx = self.partition_ctx(r, c, bsize, avail_u, avail_l);
            let pcdf = self.partition_cdf(bsize, ctx);
            let p = |i: usize| -> u32 { pcdf[i] as u32 - if i > 0 { pcdf[i - 1] as u32 } else { 0 } };
            let mut psum = p(PARTITION_HORZ) + p(PARTITION_SPLIT) + p(PARTITION_HORZ_A) + p(PARTITION_HORZ_B) + p(PARTITION_VERT_A);
            if bsize != BLOCK_128X128 {
                psum += p(PARTITION_HORZ_4);
            }
            let mut cdf = [((1u32 << 15) - psum) as u16, 1 << 15, 0];
            let split = self.sd.read(&mut cdf);
            if split != 0 { PARTITION_SPLIT } else { PARTITION_VERT }
        } else {
            PARTITION_SPLIT
        };
        let sub_size = Partition_Subsize[partition][bsize] as usize;
        let split_size = Partition_Subsize[PARTITION_SPLIT][bsize] as usize;
        let h = half_block4x4;
        let q = quarter_block4x4;
        match partition {
            PARTITION_NONE => self.decode_block(r, c, sub_size),
            PARTITION_HORZ => {
                self.decode_block(r, c, sub_size);
                if has_rows {
                    self.decode_block(r + h, c, sub_size);
                }
            }
            PARTITION_VERT => {
                self.decode_block(r, c, sub_size);
                if has_cols {
                    self.decode_block(r, c + h, sub_size);
                }
            }
            PARTITION_SPLIT => {
                self.decode_partition(r, c, sub_size);
                self.decode_partition(r, c + h, sub_size);
                self.decode_partition(r + h, c, sub_size);
                self.decode_partition(r + h, c + h, sub_size);
            }
            PARTITION_HORZ_A => {
                self.decode_block(r, c, split_size);
                self.decode_block(r, c + h, split_size);
                self.decode_block(r + h, c, sub_size);
            }
            PARTITION_HORZ_B => {
                self.decode_block(r, c, sub_size);
                self.decode_block(r + h, c, split_size);
                self.decode_block(r + h, c + h, split_size);
            }
            PARTITION_VERT_A => {
                self.decode_block(r, c, split_size);
                self.decode_block(r + h, c, split_size);
                self.decode_block(r, c + h, sub_size);
            }
            PARTITION_VERT_B => {
                self.decode_block(r, c, sub_size);
                self.decode_block(r, c + h, split_size);
                self.decode_block(r + h, c + h, split_size);
            }
            PARTITION_HORZ_4 => {
                self.decode_block(r, c, sub_size);
                self.decode_block(r + q, c, sub_size);
                self.decode_block(r + q * 2, c, sub_size);
                if r + q * 3 < self.fh.mi_rows {
                    self.decode_block(r + q * 3, c, sub_size);
                }
            }
            _ => {
                self.decode_block(r, c, sub_size);
                self.decode_block(r, c + q, sub_size);
                self.decode_block(r, c + q * 2, sub_size);
                if c + q * 3 < self.fh.mi_cols {
                    self.decode_block(r, c + q * 3, sub_size);
                }
            }
        }
    }

    fn partition_ctx(&self, r: usize, c: usize, bsize: usize, avail_u: bool, avail_l: bool) -> usize {
        let bsl = Mi_Width_Log2[bsize];
        let above = avail_u && Mi_Width_Log2[self.mi(r - 1, c).mi_size as usize] < bsl;
        let left = avail_l && Mi_Height_Log2[self.mi(r, c - 1).mi_size as usize] < bsl;
        left as usize * 2 + above as usize
    }

    fn partition_cdf(&self, bsize: usize, ctx: usize) -> [u16; 11] {
        let mut out = [0u16; 11];
        let src: &[u16] = match Mi_Width_Log2[bsize] {
            2 => &self.cdf.partition_w16[ctx],
            3 => &self.cdf.partition_w32[ctx],
            4 => &self.cdf.partition_w64[ctx],
            _ => &self.cdf.partition_w128[ctx],
        };
        out[..src.len()].copy_from_slice(src);
        out
    }

    fn decode_block(&mut self, r: usize, c: usize, sub_size: usize) {
        let ssx = self.seq.subsampling_x;
        let ssy = self.seq.subsampling_y;
        let mut b = Block { mi_row: r, mi_col: c, mi_size: sub_size, ..Block::default() };
        let bw4 = Num_4x4_Blocks_Wide[sub_size] as usize;
        let bh4 = Num_4x4_Blocks_High[sub_size] as usize;
        b.has_chroma = if bh4 == 1 && ssy != 0 && (r & 1) == 0 {
            false
        } else if bw4 == 1 && ssx != 0 && (c & 1) == 0 {
            false
        } else {
            self.seq.num_planes > 1
        };
        b.avail_u = self.is_inside(r as isize - 1, c as isize);
        b.avail_l = self.is_inside(r as isize, c as isize - 1);
        b.avail_u_chroma = b.avail_u;
        b.avail_l_chroma = b.avail_l;
        if b.has_chroma {
            if ssy != 0 && bh4 == 1 {
                b.avail_u_chroma = self.is_inside(r as isize - 2, c as isize);
            }
            if ssx != 0 && bw4 == 1 {
                b.avail_l_chroma = self.is_inside(r as isize, c as isize - 2);
            }
        } else {
            b.avail_u_chroma = false;
            b.avail_l_chroma = false;
        }
        self.b = b;
        self.mode_info();
        self.palette_tokens();
        self.read_block_tx_size();
        if self.b.skip {
            self.reset_block_context(bw4, bh4);
        }
        let is_compound = self.b.ref_frame[1] > INTRA;
        let b = self.b.clone();
        for y in 0..bh4 {
            for x in 0..bw4 {
                let mi = self.f.mi_mut(r + y, c + x);
                mi.y_mode = b.y_mode as u8;
                if b.ref_frame[0] == INTRA && b.has_chroma {
                    mi.uv_mode = b.uv_mode as u8;
                }
                mi.ref_frame = b.ref_frame;
                mi.written = true;
                if b.is_inter {
                    if !b.use_intrabc {
                        mi.comp_group_idx = b.comp_group_idx as u8;
                        mi.compound_idx = b.compound_idx as u8;
                    }
                    mi.interp_filter = b.interp_filter;
                    mi.mv[0] = b.mv[0];
                    if is_compound {
                        mi.mv[1] = b.mv[1];
                    }
                }
            }
        }
        self.compute_prediction();
        self.residual();
        let b = &self.b;
        for y in 0..bh4 {
            for x in 0..bw4 {
                let idx = (r + y) * self.f.mi_stride + c + x;
                let mi = &mut self.f.mi[idx];
                mi.is_inter = b.is_inter;
                mi.skip_mode = b.skip_mode;
                mi.skip = b.skip;
                mi.tx_size = b.tx_size as u8;
                mi.mi_size = b.mi_size as u8;
                mi.segment_id = b.segment_id as u8;
                mi.palette_size = [b.palette_size_y as u8, b.palette_size_uv as u8];
                for i in 0..4 {
                    mi.delta_lf[i] = self.delta_lf[i] as i8;
                }
                if b.palette_size_y > 0 {
                    self.f.palette_colors[0][idx] = b.palette_colors_y;
                }
                if b.palette_size_uv > 0 {
                    self.f.palette_colors[1][idx] = b.palette_colors_u;
                }
            }
        }
    }

    fn reset_block_context(&mut self, bw4: usize, bh4: usize) {
        let planes = if self.b.has_chroma { 3 } else { 1 };
        for plane in 0..planes {
            let sub_x = if plane > 0 { self.seq.subsampling_x } else { 0 };
            let sub_y = if plane > 0 { self.seq.subsampling_y } else { 0 };
            for i in (self.b.mi_col >> sub_x)..((self.b.mi_col + bw4) >> sub_x) {
                self.above_level_ctx[plane][i] = 0;
                self.above_dc_ctx[plane][i] = 0;
            }
            for i in (self.b.mi_row >> sub_y)..((self.b.mi_row + bh4) >> sub_y) {
                self.left_level_ctx[plane][i] = 0;
                self.left_dc_ctx[plane][i] = 0;
            }
        }
    }

    fn mode_info(&mut self) {
        if self.fh.frame_is_intra {
            self.intra_frame_mode_info();
        } else {
            self.inter_frame_mode_info();
        }
    }

    fn intra_frame_mode_info(&mut self) {
        self.b.skip = false;
        if self.fh.seg_id_pre_skip {
            self.intra_segment_id();
        }
        self.b.skip_mode = false;
        self.read_skip();
        if !self.fh.seg_id_pre_skip {
            self.intra_segment_id();
        }
        self.read_cdef();
        self.read_delta_qindex();
        self.read_delta_lf();
        self.read_deltas = false;
        self.b.ref_frame = [INTRA, NONE_REF];
        self.b.use_intrabc = if self.fh.allow_intrabc { self.sd.read(&mut self.cdf.intrabc) != 0 } else { false };
        if self.b.use_intrabc {
            self.b.is_inter = true;
            self.b.y_mode = DC_PRED;
            self.b.uv_mode = DC_PRED;
            self.b.motion_mode = SIMPLE;
            self.b.compound_type = COMPOUND_AVERAGE;
            self.b.palette_size_y = 0;
            self.b.palette_size_uv = 0;
            self.b.interp_filter = [BILINEAR as u8; 2];
            self.find_mv_stack(false);
            self.assign_mv(false);
        } else {
            self.b.is_inter = false;
            let (r, c) = (self.b.mi_row, self.b.mi_col);
            let above = Intra_Mode_Context[if self.b.avail_u { self.mi(r - 1, c).y_mode as usize } else { DC_PRED }] as usize;
            let left = Intra_Mode_Context[if self.b.avail_l { self.mi(r, c - 1).y_mode as usize } else { DC_PRED }] as usize;
            self.b.y_mode = self.sd.read(&mut self.cdf.intra_frame_y_mode[above][left]);
            self.intra_angle_info_y();
            if self.b.has_chroma {
                self.read_uv_mode();
            }
            self.b.palette_size_y = 0;
            self.b.palette_size_uv = 0;
            if self.b.mi_size >= BLOCK_8X8
                && block_width(self.b.mi_size) <= 64
                && block_height(self.b.mi_size) <= 64
                && self.fh.allow_screen_content_tools
            {
                self.palette_mode_info();
            }
            self.filter_intra_mode_info();
        }
    }

    fn read_uv_mode(&mut self) {
        let cfl_allowed = if self.b.lossless && self.plane_residual_size(self.b.mi_size, 1) == BLOCK_4X4 {
            true
        } else {
            !self.b.lossless && block_width(self.b.mi_size).max(block_height(self.b.mi_size)) <= 32
        };
        self.b.uv_mode = if cfl_allowed {
            self.sd.read(&mut self.cdf.uv_mode_cfl_allowed[self.b.y_mode])
        } else {
            self.sd.read(&mut self.cdf.uv_mode_cfl_not_allowed[self.b.y_mode])
        };
        if self.b.uv_mode == UV_CFL_PRED {
            self.read_cfl_alphas();
        }
        self.intra_angle_info_uv();
    }

    fn intra_segment_id(&mut self) {
        if self.fh.segmentation_enabled {
            self.read_segment_id();
        } else {
            self.b.segment_id = 0;
        }
        self.b.lossless = self.fh.lossless_array[self.b.segment_id];
    }

    fn read_segment_id(&mut self) {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let prev_ul: i32 = if self.b.avail_u && self.b.avail_l { self.mi(r - 1, c - 1).segment_id as i32 } else { -1 };
        let prev_u: i32 = if self.b.avail_u { self.mi(r - 1, c).segment_id as i32 } else { -1 };
        let prev_l: i32 = if self.b.avail_l { self.mi(r, c - 1).segment_id as i32 } else { -1 };
        let pred = if prev_u == -1 {
            if prev_l == -1 { 0 } else { prev_l }
        } else if prev_l == -1 {
            prev_u
        } else if prev_ul == prev_u {
            prev_u
        } else {
            prev_l
        };
        if self.b.skip {
            self.b.segment_id = pred as usize;
        } else {
            let ctx = if prev_ul < 0 {
                0
            } else if prev_ul == prev_u && prev_ul == prev_l {
                2
            } else if prev_ul == prev_u || prev_ul == prev_l || prev_u == prev_l {
                1
            } else {
                0
            };
            let s = self.sd.read(&mut self.cdf.segment_id[ctx]) as i32;
            self.b.segment_id = neg_deinterleave(s, pred, self.fh.last_active_seg_id as i32 + 1) as usize;
        }
    }

    fn read_skip_mode(&mut self) {
        if self.seg_feature_active(SEG_LVL_SKIP)
            || self.seg_feature_active(SEG_LVL_REF_FRAME)
            || self.seg_feature_active(SEG_LVL_GLOBALMV)
            || !self.fh.skip_mode_present
            || block_width(self.b.mi_size) < 8
            || block_height(self.b.mi_size) < 8
        {
            self.b.skip_mode = false;
        } else {
            let (r, c) = (self.b.mi_row, self.b.mi_col);
            let mut ctx = 0;
            if self.b.avail_u {
                ctx += self.mi(r - 1, c).skip_mode as usize;
            }
            if self.b.avail_l {
                ctx += self.mi(r, c - 1).skip_mode as usize;
            }
            self.b.skip_mode = self.sd.read(&mut self.cdf.skip_mode[ctx]) != 0;
        }
    }

    fn read_skip(&mut self) {
        if self.fh.seg_id_pre_skip && self.seg_feature_active(SEG_LVL_SKIP) {
            self.b.skip = true;
        } else {
            let (r, c) = (self.b.mi_row, self.b.mi_col);
            let mut ctx = 0;
            if self.b.avail_u {
                ctx += self.mi(r - 1, c).skip as usize;
            }
            if self.b.avail_l {
                ctx += self.mi(r, c - 1).skip as usize;
            }
            self.b.skip = self.sd.read(&mut self.cdf.skip[ctx]) != 0;
        }
    }

    fn read_delta_qindex(&mut self) {
        if self.b.mi_size == self.sb_size() && self.b.skip {
            return;
        }
        if self.read_deltas {
            let mut delta_q_abs = self.sd.read(&mut self.cdf.delta_q) as i32;
            if delta_q_abs == DELTA_Q_SMALL as i32 {
                let rem_bits = self.sd.read_literal(3) + 1;
                let abs_bits = self.sd.read_literal(rem_bits) as i32;
                delta_q_abs = abs_bits + (1 << rem_bits) + 1;
            }
            if delta_q_abs != 0 {
                let sign = self.sd.read_literal(1) != 0;
                let reduced = if sign { -delta_q_abs } else { delta_q_abs };
                self.current_q_index = (self.current_q_index + (reduced << self.fh.delta_q_res)).clamp(1, 255);
            }
        }
    }

    fn read_delta_lf(&mut self) {
        if self.b.mi_size == self.sb_size() && self.b.skip {
            return;
        }
        if self.read_deltas && self.fh.delta_lf_present {
            let mut frame_lf_count = 1;
            if self.fh.delta_lf_multi {
                frame_lf_count = if self.seq.num_planes > 1 { FRAME_LF_COUNT } else { FRAME_LF_COUNT - 2 };
            }
            for i in 0..frame_lf_count {
                let delta_lf_abs = if self.fh.delta_lf_multi {
                    self.sd.read(&mut self.cdf.delta_lf_multi[i])
                } else {
                    self.sd.read(&mut self.cdf.delta_lf)
                } as i32;
                let abs = if delta_lf_abs == DELTA_LF_SMALL as i32 {
                    let n = self.sd.read_literal(3) + 1;
                    let bits = self.sd.read_literal(n) as i32;
                    bits + (1 << n) + 1
                } else {
                    delta_lf_abs
                };
                if abs != 0 {
                    let sign = self.sd.read_literal(1) != 0;
                    let reduced = if sign { -abs } else { abs };
                    self.delta_lf[i] = (self.delta_lf[i] + (reduced << self.fh.delta_lf_res))
                        .clamp(-(MAX_LOOP_FILTER as i32), MAX_LOOP_FILTER as i32);
                }
            }
        }
    }

    pub fn seg_feature_active_idx(&self, idx: usize, feature: usize) -> bool {
        self.fh.segmentation_enabled && self.fh.feature_enabled[idx][feature]
    }

    pub fn seg_feature_active(&self, feature: usize) -> bool {
        self.seg_feature_active_idx(self.b.segment_id, feature)
    }

    fn read_tx_size(&mut self, allow_select: bool) {
        if self.b.lossless {
            self.b.tx_size = TX_4X4;
            return;
        }
        let max_rect_tx_size = Max_Tx_Size_Rect[self.b.mi_size] as usize;
        let max_tx_depth = Max_Tx_Depth[self.b.mi_size];
        self.b.tx_size = max_rect_tx_size;
        if self.b.mi_size > BLOCK_4X4 && allow_select && self.fh.tx_mode == TX_MODE_SELECT as u8 {
            let ctx = self.tx_depth_ctx(max_rect_tx_size);
            let tx_depth = match max_tx_depth {
                4 => self.sd.read(&mut self.cdf.tx_64x64[ctx]),
                3 => self.sd.read(&mut self.cdf.tx_32x32[ctx]),
                2 => self.sd.read(&mut self.cdf.tx_16x16[ctx]),
                _ => self.sd.read(&mut self.cdf.tx_8x8[ctx]),
            };
            for _ in 0..tx_depth {
                self.b.tx_size = Split_Tx_Size[self.b.tx_size] as usize;
            }
        }
    }

    fn tx_depth_ctx(&self, max_rect_tx_size: usize) -> usize {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let max_tx_width = Tx_Width[max_rect_tx_size] as usize;
        let max_tx_height = Tx_Height[max_rect_tx_size] as usize;
        let above_w = if self.b.avail_u && self.mi(r - 1, c).is_inter {
            block_width(self.mi(r - 1, c).mi_size as usize)
        } else if self.b.avail_u {
            self.get_above_tx_width(r, c)
        } else {
            0
        };
        let left_h = if self.b.avail_l && self.mi(r, c - 1).is_inter {
            block_height(self.mi(r, c - 1).mi_size as usize)
        } else if self.b.avail_l {
            self.get_left_tx_height(r, c)
        } else {
            0
        };
        (above_w >= max_tx_width) as usize + (left_h >= max_tx_height) as usize
    }

    fn get_above_tx_width(&self, row: usize, col: usize) -> usize {
        if row == self.b.mi_row {
            if !self.b.avail_u {
                return 64;
            } else if self.mi(row - 1, col).skip && self.mi(row - 1, col).is_inter {
                return block_width(self.mi(row - 1, col).mi_size as usize);
            }
        }
        Tx_Width[self.mi(row - 1, col).inter_tx_size as usize] as usize
    }

    fn get_left_tx_height(&self, row: usize, col: usize) -> usize {
        if col == self.b.mi_col {
            if !self.b.avail_l {
                return 64;
            } else if self.mi(row, col - 1).skip && self.mi(row, col - 1).is_inter {
                return block_height(self.mi(row, col - 1).mi_size as usize);
            }
        }
        Tx_Height[self.mi(row, col - 1).inter_tx_size as usize] as usize
    }

    fn read_block_tx_size(&mut self) {
        let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
        let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
        let (mi_row, mi_col) = (self.b.mi_row, self.b.mi_col);
        if self.fh.tx_mode == TX_MODE_SELECT as u8
            && self.b.mi_size > BLOCK_4X4
            && self.b.is_inter
            && !self.b.skip
            && !self.b.lossless
        {
            let max_tx_sz = Max_Tx_Size_Rect[self.b.mi_size] as usize;
            let tx_w4 = Tx_Width[max_tx_sz] as usize / MI_SIZE;
            let tx_h4 = Tx_Height[max_tx_sz] as usize / MI_SIZE;
            let mut row = mi_row;
            while row < mi_row + bh4 {
                let mut col = mi_col;
                while col < mi_col + bw4 {
                    self.read_var_tx_size(row, col, max_tx_sz, 0);
                    col += tx_w4;
                }
                row += tx_h4;
            }
        } else {
            self.read_tx_size(!self.b.skip || !self.b.is_inter);
            for row in mi_row..mi_row + bh4 {
                for col in mi_col..mi_col + bw4 {
                    self.f.mi_mut(row, col).inter_tx_size = self.b.tx_size as u8;
                }
            }
        }
    }

    fn read_var_tx_size(&mut self, row: usize, col: usize, tx_sz: usize, depth: usize) {
        if row >= self.fh.mi_rows || col >= self.fh.mi_cols {
            return;
        }
        let txfm_split = if tx_sz == TX_4X4 || depth == MAX_VARTX_DEPTH {
            false
        } else {
            let above = self.get_above_tx_width(row, col) < Tx_Width[tx_sz] as usize;
            let left = self.get_left_tx_height(row, col) < Tx_Height[tx_sz] as usize;
            let size = 64.min(block_width(self.b.mi_size).max(block_height(self.b.mi_size)));
            let max_tx_sz = find_tx_size(size, size);
            let tx_sz_sqr_up = Tx_Size_Sqr_Up[tx_sz] as usize;
            let ctx = (tx_sz_sqr_up != max_tx_sz) as usize * 3 + (TX_SIZES - 1 - max_tx_sz) * 6 + above as usize + left as usize;
            self.sd.read(&mut self.cdf.txfm_split[ctx]) != 0
        };
        let w4 = Tx_Width[tx_sz] as usize / MI_SIZE;
        let h4 = Tx_Height[tx_sz] as usize / MI_SIZE;
        if txfm_split {
            let sub = Split_Tx_Size[tx_sz] as usize;
            let step_w = Tx_Width[sub] as usize / MI_SIZE;
            let step_h = Tx_Height[sub] as usize / MI_SIZE;
            let mut i = 0;
            while i < h4 {
                let mut j = 0;
                while j < w4 {
                    self.read_var_tx_size(row + i, col + j, sub, depth + 1);
                    j += step_w;
                }
                i += step_h;
            }
        } else {
            for i in 0..h4 {
                for j in 0..w4 {
                    self.f.mi_mut(row + i, col + j).inter_tx_size = tx_sz as u8;
                }
            }
            self.b.tx_size = tx_sz;
        }
    }

    fn inter_frame_mode_info(&mut self) {
        self.b.use_intrabc = false;
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        self.b.left_ref_frame[0] = if self.b.avail_l { self.mi(r, c - 1).ref_frame[0] } else { INTRA };
        self.b.above_ref_frame[0] = if self.b.avail_u { self.mi(r - 1, c).ref_frame[0] } else { INTRA };
        self.b.left_ref_frame[1] = if self.b.avail_l { self.mi(r, c - 1).ref_frame[1] } else { NONE_REF };
        self.b.above_ref_frame[1] = if self.b.avail_u { self.mi(r - 1, c).ref_frame[1] } else { NONE_REF };
        self.b.left_intra = self.b.left_ref_frame[0] <= INTRA;
        self.b.above_intra = self.b.above_ref_frame[0] <= INTRA;
        self.b.left_single = self.b.left_ref_frame[1] <= INTRA;
        self.b.above_single = self.b.above_ref_frame[1] <= INTRA;
        self.b.skip = false;
        self.inter_segment_id(true);
        self.read_skip_mode();
        if self.b.skip_mode {
            self.b.skip = true;
        } else {
            self.read_skip();
        }
        if !self.fh.seg_id_pre_skip {
            self.inter_segment_id(false);
        }
        self.b.lossless = self.fh.lossless_array[self.b.segment_id];
        self.read_cdef();
        self.read_delta_qindex();
        self.read_delta_lf();
        self.read_deltas = false;
        self.read_is_inter();
        if self.b.is_inter {
            self.inter_block_mode_info();
        } else {
            self.intra_block_mode_info();
        }
    }

    fn inter_segment_id(&mut self, pre_skip: bool) {
        if self.fh.segmentation_enabled {
            let predicted_segment_id = self.get_segment_id();
            if self.fh.segmentation_update_map {
                if pre_skip && !self.fh.seg_id_pre_skip {
                    self.b.segment_id = 0;
                    return;
                }
                let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
                let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
                if !pre_skip && self.b.skip {
                    for i in 0..bw4 {
                        self.above_seg_pred_ctx[self.b.mi_col + i] = 0;
                    }
                    for i in 0..bh4 {
                        self.left_seg_pred_ctx[self.b.mi_row + i] = 0;
                    }
                    self.read_segment_id();
                    return;
                }
                if self.fh.segmentation_temporal_update {
                    let ctx = self.left_seg_pred_ctx[self.b.mi_row] as usize + self.above_seg_pred_ctx[self.b.mi_col] as usize;
                    let seg_id_predicted = self.sd.read(&mut self.cdf.segment_id_predicted[ctx]) as u8;
                    if seg_id_predicted != 0 {
                        self.b.segment_id = predicted_segment_id;
                    } else {
                        self.read_segment_id();
                    }
                    for i in 0..bw4 {
                        self.above_seg_pred_ctx[self.b.mi_col + i] = seg_id_predicted;
                    }
                    for i in 0..bh4 {
                        self.left_seg_pred_ctx[self.b.mi_row + i] = seg_id_predicted;
                    }
                } else {
                    self.read_segment_id();
                }
            } else {
                self.b.segment_id = predicted_segment_id;
            }
        } else {
            self.b.segment_id = 0;
        }
    }

    fn get_segment_id(&self) -> usize {
        let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
        let bh4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
        let x_mis = (self.fh.mi_cols - self.b.mi_col).min(bw4);
        let y_mis = (self.fh.mi_rows - self.b.mi_row).min(bh4);
        let mut seg = 7;
        for y in 0..y_mis {
            for x in 0..x_mis {
                seg = seg.min(self.f.prev_segment_ids[(self.b.mi_row + y) * self.f.mi_stride + self.b.mi_col + x] as usize);
            }
        }
        seg
    }

    fn read_is_inter(&mut self) {
        if self.b.skip_mode {
            self.b.is_inter = true;
        } else if self.seg_feature_active(SEG_LVL_REF_FRAME) {
            self.b.is_inter = self.fh.feature_data[self.b.segment_id][SEG_LVL_REF_FRAME] != INTRA_FRAME as i32;
        } else if self.seg_feature_active(SEG_LVL_GLOBALMV) {
            self.b.is_inter = true;
        } else {
            let b = &self.b;
            let ctx = if b.avail_u && b.avail_l {
                if b.left_intra && b.above_intra { 3 } else { (b.left_intra || b.above_intra) as usize }
            } else if b.avail_u || b.avail_l {
                2 * (if b.avail_u { b.above_intra } else { b.left_intra }) as usize
            } else {
                0
            };
            self.b.is_inter = self.sd.read(&mut self.cdf.is_inter[ctx]) != 0;
        }
    }

    fn intra_block_mode_info(&mut self) {
        self.b.ref_frame = [INTRA, NONE_REF];
        let ctx = Size_Group[self.b.mi_size] as usize;
        self.b.y_mode = self.sd.read(&mut self.cdf.y_mode[ctx]);
        self.intra_angle_info_y();
        if self.b.has_chroma {
            self.read_uv_mode();
        }
        self.b.palette_size_y = 0;
        self.b.palette_size_uv = 0;
        if self.b.mi_size >= BLOCK_8X8
            && block_width(self.b.mi_size) <= 64
            && block_height(self.b.mi_size) <= 64
            && self.fh.allow_screen_content_tools
        {
            self.palette_mode_info();
        }
        self.filter_intra_mode_info();
    }

    fn inter_block_mode_info(&mut self) {
        self.b.palette_size_y = 0;
        self.b.palette_size_uv = 0;
        self.read_ref_frames();
        let is_compound = self.b.ref_frame[1] > INTRA;
        self.find_mv_stack(is_compound);
        if self.b.skip_mode {
            self.b.y_mode = NEAREST_NEARESTMV;
        } else if self.seg_feature_active(SEG_LVL_SKIP) || self.seg_feature_active(SEG_LVL_GLOBALMV) {
            self.b.y_mode = GLOBALMV;
        } else if is_compound {
            let ctx = Compound_Mode_Ctx_Map[self.mvp.ref_mv_context >> 1][self.mvp.new_mv_context.min(COMP_NEWMV_CTXS - 1)] as usize;
            self.b.y_mode = NEAREST_NEARESTMV + self.sd.read(&mut self.cdf.compound_mode[ctx]);
        } else {
            let new_mv = self.sd.read(&mut self.cdf.new_mv[self.mvp.new_mv_context]);
            if new_mv == 0 {
                self.b.y_mode = NEWMV;
            } else {
                let zero_mv = self.sd.read(&mut self.cdf.zero_mv[self.mvp.zero_mv_context]);
                if zero_mv == 0 {
                    self.b.y_mode = GLOBALMV;
                } else {
                    let ref_mv = self.sd.read(&mut self.cdf.ref_mv[self.mvp.ref_mv_context]);
                    self.b.y_mode = if ref_mv == 0 { NEARESTMV } else { NEARMV };
                }
            }
        }
        self.b.ref_mv_idx = 0;
        if self.b.y_mode == NEWMV || self.b.y_mode == NEW_NEWMV {
            for idx in 0..2 {
                if self.mvp.num_mv_found > idx + 1 {
                    let drl_mode = self.sd.read(&mut self.cdf.drl_mode[self.mvp.drl_ctx_stack[idx]]);
                    if drl_mode == 0 {
                        self.b.ref_mv_idx = idx;
                        break;
                    }
                    self.b.ref_mv_idx = idx + 1;
                }
            }
        } else if self.has_nearmv() {
            self.b.ref_mv_idx = 1;
            for idx in 1..3 {
                if self.mvp.num_mv_found > idx + 1 {
                    let drl_mode = self.sd.read(&mut self.cdf.drl_mode[self.mvp.drl_ctx_stack[idx]]);
                    if drl_mode == 0 {
                        self.b.ref_mv_idx = idx;
                        break;
                    }
                    self.b.ref_mv_idx = idx + 1;
                }
            }
        }
        self.assign_mv(is_compound);
        self.read_interintra_mode(is_compound);
        self.read_motion_mode(is_compound);
        self.read_compound_type(is_compound);
        if self.fh.interpolation_filter == SWITCHABLE as u8 {
            let dirs = if self.seq.enable_dual_filter { 2 } else { 1 };
            for dir in 0..dirs {
                if self.needs_interp_filter() {
                    let ctx = self.interp_filter_ctx(dir);
                    self.b.interp_filter[dir] = self.sd.read(&mut self.cdf.interp_filter[ctx]) as u8;
                } else {
                    self.b.interp_filter[dir] = EIGHTTAP as u8;
                }
            }
            if !self.seq.enable_dual_filter {
                self.b.interp_filter[1] = self.b.interp_filter[0];
            }
        } else {
            self.b.interp_filter = [self.fh.interpolation_filter; 2];
        }
    }

    fn has_nearmv(&self) -> bool {
        let m = self.b.y_mode;
        m == NEARMV || m == NEAR_NEARMV || m == NEAR_NEWMV || m == NEW_NEARMV
    }

    fn needs_interp_filter(&self) -> bool {
        let large = block_width(self.b.mi_size).min(block_height(self.b.mi_size)) >= 8;
        if self.b.skip_mode || self.b.motion_mode == LOCALWARP {
            false
        } else if large && self.b.y_mode == GLOBALMV {
            self.fh.gm_type[self.b.ref_frame[0] as usize] == TRANSLATION as u8
        } else if large && self.b.y_mode == GLOBAL_GLOBALMV {
            self.fh.gm_type[self.b.ref_frame[0] as usize] == TRANSLATION as u8
                || self.fh.gm_type[self.b.ref_frame[1] as usize] == TRANSLATION as u8
        } else {
            true
        }
    }

    fn interp_filter_ctx(&self, dir: usize) -> usize {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let mut ctx = ((dir & 1) * 2 + (self.b.ref_frame[1] > INTRA) as usize) * 4;
        let mut left_type = 3;
        let mut above_type = 3;
        if self.b.avail_l {
            let m = self.mi(r, c - 1);
            if m.ref_frame[0] == self.b.ref_frame[0] || m.ref_frame[1] == self.b.ref_frame[0] {
                left_type = m.interp_filter[dir] as usize;
            }
        }
        if self.b.avail_u {
            let m = self.mi(r - 1, c);
            if m.ref_frame[0] == self.b.ref_frame[0] || m.ref_frame[1] == self.b.ref_frame[0] {
                above_type = m.interp_filter[dir] as usize;
            }
        }
        if left_type == above_type {
            ctx += left_type;
        } else if left_type == 3 {
            ctx += above_type;
        } else if above_type == 3 {
            ctx += left_type;
        } else {
            ctx += 3;
        }
        ctx
    }

    fn filter_intra_mode_info(&mut self) {
        self.b.use_filter_intra = false;
        if self.seq.enable_filter_intra
            && self.b.y_mode == DC_PRED
            && self.b.palette_size_y == 0
            && block_width(self.b.mi_size).max(block_height(self.b.mi_size)) <= 32
        {
            self.b.use_filter_intra = self.sd.read(&mut self.cdf.filter_intra[self.b.mi_size]) != 0;
            if self.b.use_filter_intra {
                self.b.filter_intra_mode = self.sd.read(&mut self.cdf.filter_intra_mode);
            }
        }
    }

    fn count_refs(&self, frame_type: i8) -> usize {
        let b = &self.b;
        let mut c = 0;
        if b.avail_u {
            c += (b.above_ref_frame[0] == frame_type) as usize + (b.above_ref_frame[1] == frame_type) as usize;
        }
        if b.avail_l {
            c += (b.left_ref_frame[0] == frame_type) as usize + (b.left_ref_frame[1] == frame_type) as usize;
        }
        c
    }

    fn ref_count_ctx(c0: usize, c1: usize) -> usize {
        if c0 < c1 {
            0
        } else if c0 == c1 {
            1
        } else {
            2
        }
    }

    fn ctx_comp_ref(&self) -> usize {
        let a = self.count_refs(LAST_FRAME as i8) + self.count_refs(LAST2_FRAME as i8);
        let b = self.count_refs(LAST3_FRAME as i8) + self.count_refs(GOLDEN_FRAME as i8);
        Self::ref_count_ctx(a, b)
    }

    fn ctx_comp_ref_p1(&self) -> usize {
        Self::ref_count_ctx(self.count_refs(LAST_FRAME as i8), self.count_refs(LAST2_FRAME as i8))
    }

    fn ctx_comp_ref_p2(&self) -> usize {
        Self::ref_count_ctx(self.count_refs(LAST3_FRAME as i8), self.count_refs(GOLDEN_FRAME as i8))
    }

    fn ctx_comp_bwdref(&self) -> usize {
        let a = self.count_refs(BWDREF_FRAME as i8) + self.count_refs(ALTREF2_FRAME as i8);
        Self::ref_count_ctx(a, self.count_refs(ALTREF_FRAME as i8))
    }

    fn ctx_comp_bwdref_p1(&self) -> usize {
        Self::ref_count_ctx(self.count_refs(BWDREF_FRAME as i8), self.count_refs(ALTREF2_FRAME as i8))
    }

    fn ctx_single_ref_p1(&self) -> usize {
        let fwd = self.count_refs(LAST_FRAME as i8)
            + self.count_refs(LAST2_FRAME as i8)
            + self.count_refs(LAST3_FRAME as i8)
            + self.count_refs(GOLDEN_FRAME as i8);
        let bwd = self.count_refs(BWDREF_FRAME as i8) + self.count_refs(ALTREF2_FRAME as i8) + self.count_refs(ALTREF_FRAME as i8);
        Self::ref_count_ctx(fwd, bwd)
    }

    fn ctx_comp_mode(&self) -> usize {
        let b = &self.b;
        let check_backward = |r: i8| r >= BWDREF_FRAME as i8 && r <= ALTREF_FRAME as i8;
        if b.avail_u && b.avail_l {
            if b.above_single && b.left_single {
                (check_backward(b.above_ref_frame[0]) ^ check_backward(b.left_ref_frame[0])) as usize
            } else if b.above_single {
                2 + (check_backward(b.above_ref_frame[0]) || b.above_intra) as usize
            } else if b.left_single {
                2 + (check_backward(b.left_ref_frame[0]) || b.left_intra) as usize
            } else {
                4
            }
        } else if b.avail_u {
            if b.above_single { check_backward(b.above_ref_frame[0]) as usize } else { 3 }
        } else if b.avail_l {
            if b.left_single { check_backward(b.left_ref_frame[0]) as usize } else { 3 }
        } else {
            1
        }
    }

    fn ctx_comp_ref_type(&self) -> usize {
        let b = &self.b;
        let above0 = b.above_ref_frame[0];
        let above1 = b.above_ref_frame[1];
        let left0 = b.left_ref_frame[0];
        let left1 = b.left_ref_frame[1];
        let samedir = |r0: i8, r1: i8| (r0 >= BWDREF_FRAME as i8) == (r1 >= BWDREF_FRAME as i8);
        let above_comp_inter = b.avail_u && !b.above_intra && !b.above_single;
        let left_comp_inter = b.avail_l && !b.left_intra && !b.left_single;
        let above_uni_comp = above_comp_inter && samedir(above0, above1);
        let left_uni_comp = left_comp_inter && samedir(left0, left1);
        if b.avail_u && !b.above_intra && b.avail_l && !b.left_intra {
            let sd = samedir(above0, left0) as usize;
            if !above_comp_inter && !left_comp_inter {
                1 + 2 * sd
            } else if !above_comp_inter {
                if !left_uni_comp { 1 } else { 3 + sd }
            } else if !left_comp_inter {
                if !above_uni_comp { 1 } else { 3 + sd }
            } else if !above_uni_comp && !left_uni_comp {
                0
            } else if !above_uni_comp || !left_uni_comp {
                2
            } else {
                3 + ((above0 == BWDREF_FRAME as i8) == (left0 == BWDREF_FRAME as i8)) as usize
            }
        } else if b.avail_u && b.avail_l {
            if above_comp_inter {
                1 + 2 * above_uni_comp as usize
            } else if left_comp_inter {
                1 + 2 * left_uni_comp as usize
            } else {
                2
            }
        } else if above_comp_inter {
            4 * above_uni_comp as usize
        } else if left_comp_inter {
            4 * left_uni_comp as usize
        } else {
            2
        }
    }

    fn ctx_uni_comp_ref_p1(&self) -> usize {
        let last2 = self.count_refs(LAST2_FRAME as i8);
        let last3_gold = self.count_refs(LAST3_FRAME as i8) + self.count_refs(GOLDEN_FRAME as i8);
        Self::ref_count_ctx(last2, last3_gold)
    }

    fn read_ref_frames(&mut self) {
        if self.b.skip_mode {
            self.b.ref_frame = [self.fh.skip_mode_frame[0] as i8, self.fh.skip_mode_frame[1] as i8];
        } else if self.seg_feature_active(SEG_LVL_REF_FRAME) {
            self.b.ref_frame = [self.fh.feature_data[self.b.segment_id][SEG_LVL_REF_FRAME] as i8, NONE_REF];
        } else if self.seg_feature_active(SEG_LVL_SKIP) || self.seg_feature_active(SEG_LVL_GLOBALMV) {
            self.b.ref_frame = [LAST_FRAME as i8, NONE_REF];
        } else {
            let bw4 = Num_4x4_Blocks_Wide[self.b.mi_size];
            let bh4 = Num_4x4_Blocks_High[self.b.mi_size];
            let comp_mode = if self.fh.reference_select && bw4.min(bh4) >= 2 {
                let ctx = self.ctx_comp_mode();
                self.sd.read(&mut self.cdf.comp_mode[ctx])
            } else {
                SINGLE_REFERENCE
            };
            if comp_mode == COMPOUND_REFERENCE {
                let ctx = self.ctx_comp_ref_type();
                let comp_ref_type = self.sd.read(&mut self.cdf.comp_ref_type[ctx]);
                if comp_ref_type == UNIDIR_COMP_REFERENCE {
                    let ctx = self.ctx_single_ref_p1();
                    if self.sd.read(&mut self.cdf.uni_comp_ref[ctx][0]) != 0 {
                        self.b.ref_frame = [BWDREF_FRAME as i8, ALTREF_FRAME as i8];
                    } else {
                        let ctx = self.ctx_uni_comp_ref_p1();
                        if self.sd.read(&mut self.cdf.uni_comp_ref[ctx][1]) != 0 {
                            let ctx = self.ctx_comp_ref_p2();
                            if self.sd.read(&mut self.cdf.uni_comp_ref[ctx][2]) != 0 {
                                self.b.ref_frame = [LAST_FRAME as i8, GOLDEN_FRAME as i8];
                            } else {
                                self.b.ref_frame = [LAST_FRAME as i8, LAST3_FRAME as i8];
                            }
                        } else {
                            self.b.ref_frame = [LAST_FRAME as i8, LAST2_FRAME as i8];
                        }
                    }
                } else {
                    let ctx = self.ctx_comp_ref();
                    if self.sd.read(&mut self.cdf.comp_ref[ctx][0]) == 0 {
                        let ctx = self.ctx_comp_ref_p1();
                        let p1 = self.sd.read(&mut self.cdf.comp_ref[ctx][1]);
                        self.b.ref_frame[0] = if p1 != 0 { LAST2_FRAME } else { LAST_FRAME } as i8;
                    } else {
                        let ctx = self.ctx_comp_ref_p2();
                        let p2 = self.sd.read(&mut self.cdf.comp_ref[ctx][2]);
                        self.b.ref_frame[0] = if p2 != 0 { GOLDEN_FRAME } else { LAST3_FRAME } as i8;
                    }
                    let ctx = self.ctx_comp_bwdref();
                    if self.sd.read(&mut self.cdf.comp_bwd_ref[ctx][0]) == 0 {
                        let ctx = self.ctx_comp_bwdref_p1();
                        let p1 = self.sd.read(&mut self.cdf.comp_bwd_ref[ctx][1]);
                        self.b.ref_frame[1] = if p1 != 0 { ALTREF2_FRAME } else { BWDREF_FRAME } as i8;
                    } else {
                        self.b.ref_frame[1] = ALTREF_FRAME as i8;
                    }
                }
            } else {
                let ctx = self.ctx_single_ref_p1();
                if self.sd.read(&mut self.cdf.single_ref[ctx][0]) != 0 {
                    let ctx = self.ctx_comp_bwdref();
                    if self.sd.read(&mut self.cdf.single_ref[ctx][1]) == 0 {
                        let ctx = self.ctx_comp_bwdref_p1();
                        let p6 = self.sd.read(&mut self.cdf.single_ref[ctx][5]);
                        self.b.ref_frame[0] = if p6 != 0 { ALTREF2_FRAME } else { BWDREF_FRAME } as i8;
                    } else {
                        self.b.ref_frame[0] = ALTREF_FRAME as i8;
                    }
                } else {
                    let ctx = self.ctx_comp_ref();
                    if self.sd.read(&mut self.cdf.single_ref[ctx][2]) != 0 {
                        let ctx = self.ctx_comp_ref_p2();
                        let p5 = self.sd.read(&mut self.cdf.single_ref[ctx][4]);
                        self.b.ref_frame[0] = if p5 != 0 { GOLDEN_FRAME } else { LAST3_FRAME } as i8;
                    } else {
                        let ctx = self.ctx_comp_ref_p1();
                        let p4 = self.sd.read(&mut self.cdf.single_ref[ctx][3]);
                        self.b.ref_frame[0] = if p4 != 0 { LAST2_FRAME } else { LAST_FRAME } as i8;
                    }
                }
                self.b.ref_frame[1] = NONE_REF;
            }
        }
    }

    fn get_mode(&self, ref_list: usize) -> usize {
        let y = self.b.y_mode;
        if ref_list == 0 {
            if y < NEAREST_NEARESTMV {
                y
            } else if y == NEW_NEWMV || y == NEW_NEARESTMV || y == NEW_NEARMV {
                NEWMV
            } else if y == NEAREST_NEARESTMV || y == NEAREST_NEWMV {
                NEARESTMV
            } else if y == NEAR_NEARMV || y == NEAR_NEWMV {
                NEARMV
            } else {
                GLOBALMV
            }
        } else if y == NEW_NEWMV || y == NEAREST_NEWMV || y == NEAR_NEWMV {
            NEWMV
        } else if y == NEAREST_NEARESTMV || y == NEW_NEARESTMV {
            NEARESTMV
        } else if y == NEAR_NEARMV || y == NEW_NEARMV {
            NEARMV
        } else {
            GLOBALMV
        }
    }

    fn assign_mv(&mut self, is_compound: bool) {
        for i in 0..1 + is_compound as usize {
            let comp_mode = if self.b.use_intrabc { NEWMV } else { self.get_mode(i) };
            if self.b.use_intrabc {
                self.b.pred_mv[0] = self.mvp.ref_stack_mv[0][0];
                if self.b.pred_mv[0] == [0, 0] {
                    self.b.pred_mv[0] = self.mvp.ref_stack_mv[1][0];
                }
                if self.b.pred_mv[0] == [0, 0] {
                    let sb_size4 = Num_4x4_Blocks_High[self.sb_size()] as i32;
                    if (self.b.mi_row as i32) - sb_size4 < self.mi_row_start as i32 {
                        self.b.pred_mv[0] = [0, -(sb_size4 * MI_SIZE as i32 + INTRABC_DELAY_PIXELS as i32) * 8];
                    } else {
                        self.b.pred_mv[0] = [-(sb_size4 * MI_SIZE as i32 * 8), 0];
                    }
                }
            } else if comp_mode == GLOBALMV {
                self.b.pred_mv[i] = self.mvp.global_mvs[i];
            } else {
                let mut pos = if comp_mode == NEARESTMV { 0 } else { self.b.ref_mv_idx };
                if comp_mode == NEWMV && self.mvp.num_mv_found <= 1 {
                    pos = 0;
                }
                self.b.pred_mv[i] = self.mvp.ref_stack_mv[pos][i];
            }
            if comp_mode == NEWMV {
                self.read_mv(i);
            } else {
                self.b.mv[i] = self.b.pred_mv[i];
            }
        }
    }

    fn read_mv(&mut self, r: usize) {
        let mut diff_mv = [0i32; 2];
        let mv_ctx = if self.b.use_intrabc { MV_INTRABC_CONTEXT } else { 0 };
        let mv_joint = self.sd.read(&mut self.cdf.mv_joint[mv_ctx]);
        if mv_joint == MV_JOINT_HZVNZ || mv_joint == MV_JOINT_HNZVNZ {
            diff_mv[0] = self.read_mv_component(mv_ctx, 0);
        }
        if mv_joint == MV_JOINT_HNZVZ || mv_joint == MV_JOINT_HNZVNZ {
            diff_mv[1] = self.read_mv_component(mv_ctx, 1);
        }
        self.b.mv[r] = [self.b.pred_mv[r][0] + diff_mv[0], self.b.pred_mv[r][1] + diff_mv[1]];
    }

    fn read_mv_component(&mut self, ctx: usize, comp: usize) -> i32 {
        let mv_sign = self.sd.read(&mut self.cdf.mv_sign[ctx][comp]) != 0;
        let mv_class = self.sd.read(&mut self.cdf.mv_class[ctx][comp]);
        
        let mag = if mv_class == MV_CLASS_0 {
            let mv_class0_bit = self.sd.read(&mut self.cdf.mv_class0_bit[ctx][comp]) as i32;
            let fr = if self.fh.force_integer_mv {
                3
            } else {
                self.sd.read(&mut self.cdf.mv_class0_fr[ctx][comp][mv_class0_bit as usize]) as i32
            };
            let hp = if self.fh.allow_high_precision_mv { self.sd.read(&mut self.cdf.mv_class0_hp[ctx][comp]) as i32 } else { 1 };
            ((mv_class0_bit << 3) | (fr << 1) | hp) + 1
        } else {
            let mut d = 0;
            for i in 0..mv_class {
                let bit = self.sd.read(&mut self.cdf.mv_bit[ctx][comp][i]) as i32;
                d |= bit << i;
            }
            let mut m = (CLASS0_SIZE as i32) << (mv_class + 2);
            let fr = if self.fh.force_integer_mv { 3 } else { self.sd.read(&mut self.cdf.mv_fr[ctx][comp]) as i32 };
            let hp = if self.fh.allow_high_precision_mv { self.sd.read(&mut self.cdf.mv_hp[ctx][comp]) as i32 } else { 1 };
            m += ((d << 3) | (fr << 1) | hp) + 1;
            m
        };
        if mv_sign { -mag } else { mag }
    }

    fn read_motion_mode(&mut self, is_compound: bool) {
        self.b.motion_mode = SIMPLE;
        if self.b.skip_mode || !self.fh.is_motion_mode_switchable {
            return;
        }
        if block_width(self.b.mi_size).min(block_height(self.b.mi_size)) < 8 {
            return;
        }
        if !self.fh.force_integer_mv
            && (self.b.y_mode == GLOBALMV || self.b.y_mode == GLOBAL_GLOBALMV)
            && self.fh.gm_type[self.b.ref_frame[0] as usize] > TRANSLATION as u8
        {
            return;
        }
        if is_compound || self.b.ref_frame[1] == INTRA || !self.has_overlappable_candidates() {
            return;
        }
        self.find_warp_samples();
        if self.fh.force_integer_mv
            || self.mvp.num_samples == 0
            || !self.fh.allow_warped_motion
            || self.is_scaled(self.b.ref_frame[0] as usize)
        {
            let use_obmc = self.sd.read(&mut self.cdf.use_obmc[self.b.mi_size]);
            self.b.motion_mode = if use_obmc != 0 { OBMC } else { SIMPLE };
        } else {
            self.b.motion_mode = self.sd.read(&mut self.cdf.motion_mode[self.b.mi_size]);
        }
    }

    pub fn is_scaled(&self, ref_frame: usize) -> bool {
        let r = &self.refs[self.fh.ref_frame_idx[ref_frame - LAST_FRAME]];
        let fw = self.fh.frame_width;
        let fh = self.fh.frame_height;
        let x_scale = ((r.upscaled_width << REF_SCALE_SHIFT) + fw / 2) / fw;
        let y_scale = ((r.frame_height << REF_SCALE_SHIFT) + fh / 2) / fh;
        let no_scale = 1 << REF_SCALE_SHIFT;
        x_scale != no_scale || y_scale != no_scale
    }

    fn read_interintra_mode(&mut self, is_compound: bool) {
        if !self.b.skip_mode
            && self.seq.enable_interintra_compound
            && !is_compound
            && self.b.mi_size >= BLOCK_8X8
            && self.b.mi_size <= BLOCK_32X32
        {
            let ctx = Size_Group[self.b.mi_size] as usize - 1;
            self.b.interintra = self.sd.read(&mut self.cdf.inter_intra[ctx]) != 0;
            if self.b.interintra {
                self.b.interintra_mode = self.sd.read(&mut self.cdf.inter_intra_mode[ctx]);
                self.b.ref_frame[1] = INTRA;
                self.b.angle_delta_y = 0;
                self.b.angle_delta_uv = 0;
                self.b.use_filter_intra = false;
                self.b.wedge_interintra = self.sd.read(&mut self.cdf.wedge_inter_intra[self.b.mi_size]) != 0;
                if self.b.wedge_interintra {
                    self.b.wedge_index = self.sd.read(&mut self.cdf.wedge_index[self.b.mi_size]);
                    self.b.wedge_sign = 0;
                }
            }
        } else {
            self.b.interintra = false;
        }
    }

    fn read_compound_type(&mut self, is_compound: bool) {
        self.b.comp_group_idx = 0;
        self.b.compound_idx = 1;
        if self.b.skip_mode {
            self.b.compound_type = COMPOUND_AVERAGE;
            return;
        }
        if is_compound {
            let n = Wedge_Bits[self.b.mi_size];
            if self.seq.enable_masked_compound {
                let ctx = self.ctx_comp_group_idx();
                self.b.comp_group_idx = self.sd.read(&mut self.cdf.comp_group_idx[ctx]);
            }
            if self.b.comp_group_idx == 0 {
                if self.seq.enable_jnt_comp {
                    let ctx = self.ctx_compound_idx();
                    self.b.compound_idx = self.sd.read(&mut self.cdf.compound_idx[ctx]);
                    self.b.compound_type = if self.b.compound_idx != 0 { COMPOUND_AVERAGE } else { COMPOUND_DISTANCE };
                } else {
                    self.b.compound_type = COMPOUND_AVERAGE;
                }
            } else if n == 0 {
                self.b.compound_type = COMPOUND_DIFFWTD;
            } else {
                self.b.compound_type = self.sd.read(&mut self.cdf.compound_type[self.b.mi_size]);
            }
            if self.b.compound_type == COMPOUND_WEDGE {
                self.b.wedge_index = self.sd.read(&mut self.cdf.wedge_index[self.b.mi_size]);
                self.b.wedge_sign = self.sd.read_literal(1) as usize;
            } else if self.b.compound_type == COMPOUND_DIFFWTD {
                self.b.mask_type = self.sd.read_literal(1) as usize;
            }
        } else if self.b.interintra {
            self.b.compound_type = if self.b.wedge_interintra { COMPOUND_WEDGE } else { COMPOUND_INTRA };
        } else {
            self.b.compound_type = COMPOUND_AVERAGE;
        }
    }

    fn ctx_comp_group_idx(&self) -> usize {
        let b = &self.b;
        let (r, c) = (b.mi_row, b.mi_col);
        let mut ctx = 0;
        if b.avail_u {
            if !b.above_single {
                ctx += self.mi(r - 1, c).comp_group_idx as usize;
            } else if b.above_ref_frame[0] == ALTREF_FRAME as i8 {
                ctx += 3;
            }
        }
        if b.avail_l {
            if !b.left_single {
                ctx += self.mi(r, c - 1).comp_group_idx as usize;
            } else if b.left_ref_frame[0] == ALTREF_FRAME as i8 {
                ctx += 3;
            }
        }
        ctx.min(5)
    }

    fn ctx_compound_idx(&self) -> usize {
        let b = &self.b;
        let (r, c) = (b.mi_row, b.mi_col);
        let fwd = crate::header::get_relative_dist(self.seq, self.fh.order_hints[b.ref_frame[0] as usize], self.fh.order_hint).abs();
        let bck = crate::header::get_relative_dist(self.seq, self.fh.order_hints[b.ref_frame[1] as usize], self.fh.order_hint).abs();
        let mut ctx = if fwd == bck { 3 } else { 0 };
        if b.avail_u {
            if !b.above_single {
                ctx += self.mi(r - 1, c).compound_idx as usize;
            } else if b.above_ref_frame[0] == ALTREF_FRAME as i8 {
                ctx += 1;
            }
        }
        if b.avail_l {
            if !b.left_single {
                ctx += self.mi(r, c - 1).compound_idx as usize;
            } else if b.left_ref_frame[0] == ALTREF_FRAME as i8 {
                ctx += 1;
            }
        }
        ctx
    }

    fn intra_angle_info_y(&mut self) {
        self.b.angle_delta_y = 0;
        if self.b.mi_size >= BLOCK_8X8 && is_directional_mode(self.b.y_mode) {
            let v = self.sd.read(&mut self.cdf.angle_delta[self.b.y_mode - V_PRED]) as i32;
            self.b.angle_delta_y = v - MAX_ANGLE_DELTA as i32;
        }
    }

    fn intra_angle_info_uv(&mut self) {
        self.b.angle_delta_uv = 0;
        if self.b.mi_size >= BLOCK_8X8 && is_directional_mode(self.b.uv_mode) {
            let v = self.sd.read(&mut self.cdf.angle_delta[self.b.uv_mode - V_PRED]) as i32;
            self.b.angle_delta_uv = v - MAX_ANGLE_DELTA as i32;
        }
    }

    fn read_cfl_alphas(&mut self) {
        let signs = self.sd.read(&mut self.cdf.cfl_sign) as i32;
        let sign_u = (signs + 1) / 3;
        let sign_v = (signs + 1) % 3;
        if sign_u != CFL_SIGN_ZERO as i32 {
            let ctx = ((sign_u - 1) * 3 + sign_v) as usize;
            let a = 1 + self.sd.read(&mut self.cdf.cfl_alpha[ctx]) as i32;
            self.b.cfl_alpha_u = if sign_u == CFL_SIGN_NEG as i32 { -a } else { a };
        } else {
            self.b.cfl_alpha_u = 0;
        }
        if sign_v != CFL_SIGN_ZERO as i32 {
            let ctx = ((sign_v - 1) * 3 + sign_u) as usize;
            let a = 1 + self.sd.read(&mut self.cdf.cfl_alpha[ctx]) as i32;
            self.b.cfl_alpha_v = if sign_v == CFL_SIGN_NEG as i32 { -a } else { a };
        } else {
            self.b.cfl_alpha_v = 0;
        }
    }

    fn palette_mode_info(&mut self) {
        let bd = self.seq.bit_depth;
        let bsize_ctx = Mi_Width_Log2[self.b.mi_size] as usize + Mi_Height_Log2[self.b.mi_size] as usize - 2;
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        if self.b.y_mode == DC_PRED {
            let mut ctx = 0;
            if self.b.avail_u && self.mi(r - 1, c).palette_size[0] > 0 {
                ctx += 1;
            }
            if self.b.avail_l && self.mi(r, c - 1).palette_size[0] > 0 {
                ctx += 1;
            }
            let has_palette_y = self.sd.read(&mut self.cdf.palette_y_mode[bsize_ctx][ctx]) != 0;
            if has_palette_y {
                let n = self.sd.read(&mut self.cdf.palette_y_size[bsize_ctx]) + 2;
                self.b.palette_size_y = n;
                let (cache, cache_n) = self.get_palette_cache(0);
                let mut colors = [0u16; 8];
                let mut idx = 0;
                let mut i = 0;
                while i < cache_n && idx < n {
                    if self.sd.read_literal(1) != 0 {
                        colors[idx] = cache[i];
                        idx += 1;
                    }
                    i += 1;
                }
                if idx < n {
                    colors[idx] = self.sd.read_literal(bd) as u16;
                    idx += 1;
                }
                let mut palette_bits = 0;
                if idx < n {
                    let min_bits = bd - 3;
                    palette_bits = min_bits + self.sd.read_literal(2);
                }
                while idx < n {
                    let delta = self.sd.read_literal(palette_bits) as i32 + 1;
                    let v = (colors[idx - 1] as i32 + delta).min((1 << bd) - 1);
                    colors[idx] = v as u16;
                    let range = (1i32 << bd) - v - 1;
                    palette_bits = palette_bits.min(ceil_log2(range.max(0) as u32));
                    idx += 1;
                }
                colors[..n].sort_unstable();
                self.b.palette_colors_y = colors;
            }
        }
        if self.b.has_chroma && self.b.uv_mode == DC_PRED {
            let ctx = (self.b.palette_size_y > 0) as usize;
            let has_palette_uv = self.sd.read(&mut self.cdf.palette_uv_mode[ctx]) != 0;
            if has_palette_uv {
                let n = self.sd.read(&mut self.cdf.palette_uv_size[bsize_ctx]) + 2;
                self.b.palette_size_uv = n;
                let (cache, cache_n) = self.get_palette_cache(1);
                let mut colors = [0u16; 8];
                let mut idx = 0;
                let mut i = 0;
                while i < cache_n && idx < n {
                    if self.sd.read_literal(1) != 0 {
                        colors[idx] = cache[i];
                        idx += 1;
                    }
                    i += 1;
                }
                if idx < n {
                    colors[idx] = self.sd.read_literal(bd) as u16;
                    idx += 1;
                }
                let mut palette_bits = 0;
                if idx < n {
                    let min_bits = bd - 3;
                    palette_bits = min_bits + self.sd.read_literal(2);
                }
                while idx < n {
                    let delta = self.sd.read_literal(palette_bits) as i32;
                    let v = (colors[idx - 1] as i32 + delta).min((1 << bd) - 1);
                    colors[idx] = v as u16;
                    let range = (1i32 << bd) - v;
                    palette_bits = palette_bits.min(ceil_log2(range.max(0) as u32));
                    idx += 1;
                }
                colors[..n].sort_unstable();
                self.b.palette_colors_u = colors;
                // V
                let mut v_colors = [0u16; 8];
                if self.sd.read_literal(1) != 0 {
                    let min_bits = bd - 4;
                    let max_val = 1i32 << bd;
                    let bits = min_bits + self.sd.read_literal(2);
                    v_colors[0] = self.sd.read_literal(bd) as u16;
                    for idx in 1..n {
                        let mut delta = self.sd.read_literal(bits) as i32;
                        if delta != 0 && self.sd.read_literal(1) != 0 {
                            delta = -delta;
                        }
                        let mut val = v_colors[idx - 1] as i32 + delta;
                        if val < 0 {
                            val += max_val;
                        }
                        if val >= max_val {
                            val -= max_val;
                        }
                        v_colors[idx] = val.clamp(0, max_val - 1) as u16;
                    }
                } else {
                    for v in v_colors.iter_mut().take(n) {
                        *v = self.sd.read_literal(bd) as u16;
                    }
                }
                self.b.palette_colors_v = v_colors;
            }
        }
    }

    fn get_palette_cache(&self, plane: usize) -> ([u16; 16], usize) {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let mut above_n = 0;
        if (r * MI_SIZE) % 64 != 0 {
            above_n = self.mi(r - 1, c).palette_size[plane] as usize;
        }
        let mut left_n = 0;
        if self.b.avail_l {
            left_n = self.mi(r, c - 1).palette_size[plane] as usize;
        }
        let above = if above_n > 0 { self.f.palette_colors[plane][(r - 1) * self.f.mi_stride + c] } else { [0; 8] };
        let left = if left_n > 0 { self.f.palette_colors[plane][r * self.f.mi_stride + c - 1] } else { [0; 8] };
        let mut cache = [0u16; 16];
        let mut n = 0;
        let (mut ai, mut li) = (0, 0);
        while ai < above_n && li < left_n {
            let above_c = above[ai];
            let left_c = left[li];
            if left_c < above_c {
                if n == 0 || left_c != cache[n - 1] {
                    cache[n] = left_c;
                    n += 1;
                }
                li += 1;
            } else {
                if n == 0 || above_c != cache[n - 1] {
                    cache[n] = above_c;
                    n += 1;
                }
                ai += 1;
                if left_c == above_c {
                    li += 1;
                }
            }
        }
        while ai < above_n {
            let v = above[ai];
            ai += 1;
            if n == 0 || v != cache[n - 1] {
                cache[n] = v;
                n += 1;
            }
        }
        while li < left_n {
            let v = left[li];
            li += 1;
            if n == 0 || v != cache[n - 1] {
                cache[n] = v;
                n += 1;
            }
        }
        (cache, n)
    }

    fn palette_tokens(&mut self) {
        let mut block_height = block_height(self.b.mi_size);
        let mut block_width = block_width(self.b.mi_size);
        let mut onscreen_height = block_height.min((self.fh.mi_rows - self.b.mi_row) * MI_SIZE);
        let mut onscreen_width = block_width.min((self.fh.mi_cols - self.b.mi_col) * MI_SIZE);
        let s = COLOR_MAP_STRIDE;
        if self.b.palette_size_y != 0 {
            let n = self.b.palette_size_y;
            self.color_map_y[0] = self.sd.read_ns(n as u32) as u8;
            self.read_color_map(true, n, onscreen_width, onscreen_height);
            let map = &mut self.color_map_y;
            for i in 0..onscreen_height {
                for j in onscreen_width..block_width {
                    map[i * s + j] = map[i * s + onscreen_width - 1];
                }
            }
            for i in onscreen_height..block_height {
                for j in 0..block_width {
                    map[i * s + j] = map[(onscreen_height - 1) * s + j];
                }
            }
        }
        if self.b.palette_size_uv != 0 {
            let n = self.b.palette_size_uv;
            self.color_map_uv[0] = self.sd.read_ns(n as u32) as u8;
            block_height >>= self.seq.subsampling_y;
            block_width >>= self.seq.subsampling_x;
            onscreen_height >>= self.seq.subsampling_y;
            onscreen_width >>= self.seq.subsampling_x;
            if block_width < 4 {
                block_width += 2;
                onscreen_width += 2;
            }
            if block_height < 4 {
                block_height += 2;
                onscreen_height += 2;
            }
            self.read_color_map(false, n, onscreen_width, onscreen_height);
            let map = &mut self.color_map_uv;
            for i in 0..onscreen_height {
                for j in onscreen_width..block_width {
                    map[i * s + j] = map[i * s + onscreen_width - 1];
                }
            }
            for i in onscreen_height..block_height {
                for j in 0..block_width {
                    map[i * s + j] = map[(onscreen_height - 1) * s + j];
                }
            }
        }
    }

    fn read_color_map(&mut self, luma: bool, n: usize, onscreen_width: usize, onscreen_height: usize) {
        let s = COLOR_MAP_STRIDE;
        for i in 1..onscreen_height + onscreen_width - 1 {
            let j_max = i.min(onscreen_width - 1) as isize;
            let j_min = (i as isize - onscreen_height as isize + 1).max(0);
            let mut j = j_max;
            while j >= j_min {
                let (row, col) = (i - j as usize, j as usize);
                let map = if luma { &self.color_map_y } else { &self.color_map_uv };
                let (order, hash) = get_palette_color_context(map, row, col, n);
                let ctx = Palette_Color_Context[hash] as usize;
                let idx = if luma {
                    match n {
                        2 => self.sd.read(&mut self.cdf.palette_2_y[ctx]),
                        3 => self.sd.read(&mut self.cdf.palette_3_y[ctx]),
                        4 => self.sd.read(&mut self.cdf.palette_4_y[ctx]),
                        5 => self.sd.read(&mut self.cdf.palette_5_y[ctx]),
                        6 => self.sd.read(&mut self.cdf.palette_6_y[ctx]),
                        7 => self.sd.read(&mut self.cdf.palette_7_y[ctx]),
                        _ => self.sd.read(&mut self.cdf.palette_8_y[ctx]),
                    }
                } else {
                    match n {
                        2 => self.sd.read(&mut self.cdf.palette_2_uv[ctx]),
                        3 => self.sd.read(&mut self.cdf.palette_3_uv[ctx]),
                        4 => self.sd.read(&mut self.cdf.palette_4_uv[ctx]),
                        5 => self.sd.read(&mut self.cdf.palette_5_uv[ctx]),
                        6 => self.sd.read(&mut self.cdf.palette_6_uv[ctx]),
                        7 => self.sd.read(&mut self.cdf.palette_7_uv[ctx]),
                        _ => self.sd.read(&mut self.cdf.palette_8_uv[ctx]),
                    }
                };
                let map = if luma { &mut self.color_map_y } else { &mut self.color_map_uv };
                map[row * s + col] = order[idx];
                j -= 1;
            }
        }
    }

    pub fn plane_residual_size(&self, subsize: usize, plane: usize) -> usize {
        let subx = if plane > 0 { self.seq.subsampling_x } else { 0 };
        let suby = if plane > 0 { self.seq.subsampling_y } else { 0 };
        Subsampled_Size[subsize][subx][suby] as usize
    }

    fn clear_cdef(&mut self, r: usize, c: usize) {
        let s = self.f.cdef_stride;
        self.f.cdef_idx[(r >> 4) * s + (c >> 4)] = -1;
        if self.seq.use_128x128_superblock {
            self.f.cdef_idx[(r >> 4) * s + (c >> 4) + 1] = -1;
            self.f.cdef_idx[((r >> 4) + 1) * s + (c >> 4)] = -1;
            self.f.cdef_idx[((r >> 4) + 1) * s + (c >> 4) + 1] = -1;
        }
    }

    fn read_cdef(&mut self) {
        if self.b.skip || self.fh.coded_lossless || !self.seq.enable_cdef || self.fh.allow_intrabc {
            return;
        }
        let cdef_size4 = Num_4x4_Blocks_Wide[BLOCK_64X64] as usize;
        let mask = !(cdef_size4 - 1);
        let r = self.b.mi_row & mask;
        let c = self.b.mi_col & mask;
        let s = self.f.cdef_stride;
        if self.f.cdef_idx[(r >> 4) * s + (c >> 4)] == -1 {
            let v = self.sd.read_literal(self.fh.cdef_bits) as i8;
            self.f.cdef_idx[(r >> 4) * s + (c >> 4)] = v;
            let w4 = Num_4x4_Blocks_Wide[self.b.mi_size] as usize;
            let h4 = Num_4x4_Blocks_High[self.b.mi_size] as usize;
            let mut i = r;
            while i < r + h4 {
                let mut j = c;
                while j < c + w4 {
                    self.f.cdef_idx[(i >> 4) * s + (j >> 4)] = v;
                    j += cdef_size4;
                }
                i += cdef_size4;
            }
        }
    }

    fn read_lr(&mut self, r: usize, c: usize, bsize: usize) {
        if self.fh.allow_intrabc {
            return;
        }
        let w = Num_4x4_Blocks_Wide[bsize] as usize;
        let h = Num_4x4_Blocks_High[bsize] as usize;
        for plane in 0..self.seq.num_planes {
            if self.fh.frame_restoration_type[plane] != RESTORE_NONE as u8 {
                let sub_x = if plane == 0 { 0 } else { self.seq.subsampling_x };
                let sub_y = if plane == 0 { 0 } else { self.seq.subsampling_y };
                let unit_size = self.fh.loop_restoration_size[plane];
                let unit_rows = self.f.lr[plane].unit_rows;
                let unit_cols = self.f.lr[plane].unit_cols;
                let unit_row_start = (r * (MI_SIZE >> sub_y)).div_ceil(unit_size);
                let unit_row_end = unit_rows.min(((r + h) * (MI_SIZE >> sub_y)).div_ceil(unit_size));
                let (numerator, denominator) = if self.fh.use_superres {
                    ((MI_SIZE >> sub_x) * self.fh.superres_denom, unit_size * SUPERRES_NUM)
                } else {
                    (MI_SIZE >> sub_x, unit_size)
                };
                let unit_col_start = (c * numerator).div_ceil(denominator);
                let unit_col_end = unit_cols.min(((c + w) * numerator).div_ceil(denominator));
                for unit_row in unit_row_start..unit_row_end {
                    for unit_col in unit_col_start..unit_col_end {
                        self.read_lr_unit(plane, unit_row, unit_col);
                    }
                }
            }
        }
    }

    fn read_lr_unit(&mut self, plane: usize, unit_row: usize, unit_col: usize) {
        let frt = self.fh.frame_restoration_type[plane] as usize;
        let restoration_type = if frt == RESTORE_WIENER {
            if self.sd.read(&mut self.cdf.use_wiener) != 0 { RESTORE_WIENER } else { RESTORE_NONE }
        } else if frt == RESTORE_SGRPROJ {
            if self.sd.read(&mut self.cdf.use_sgrproj) != 0 { RESTORE_SGRPROJ } else { RESTORE_NONE }
        } else {
            self.sd.read(&mut self.cdf.restoration_type)
        };
        let idx = unit_row * self.f.lr[plane].unit_cols + unit_col;
        self.f.lr[plane].lr_type[idx] = restoration_type as u8;
        if restoration_type == RESTORE_WIENER {
            for pass in 0..2 {
                let first_coeff = if plane != 0 {
                    self.f.lr[plane].wiener[idx][pass][0] = 0;
                    1
                } else {
                    0
                };
                for j in first_coeff..3 {
                    let min = Wiener_Taps_Min[j] as i32;
                    let max = Wiener_Taps_Max[j] as i32;
                    let k = Wiener_Taps_K[j] as i32;
                    let v = self.decode_signed_subexp_with_ref_bool(min, max + 1, k, self.ref_lr_wiener[plane][pass][j]);
                    self.f.lr[plane].wiener[idx][pass][j] = v;
                    self.ref_lr_wiener[plane][pass][j] = v;
                }
            }
        } else if restoration_type == RESTORE_SGRPROJ {
            let set = self.sd.read_literal(SGRPROJ_PARAMS_BITS as u32) as usize;
            self.f.lr[plane].sgr_set[idx] = set as u8;
            for i in 0..2 {
                let radius = Sgr_Params[set][i * 2];
                let min = Sgrproj_Xqd_Min[i] as i32;
                let max = Sgrproj_Xqd_Max[i] as i32;
                let v = if radius != 0 {
                    self.decode_signed_subexp_with_ref_bool(min, max + 1, SGRPROJ_PRJ_SUBEXP_K as i32, self.ref_sgr_xqd[plane][i])
                } else if i == 1 {
                    ((1 << SGRPROJ_PRJ_BITS) - self.ref_sgr_xqd[plane][0]).clamp(min, max)
                } else {
                    0
                };
                self.f.lr[plane].sgr_xqd[idx][i] = v;
                self.ref_sgr_xqd[plane][i] = v;
            }
        }
    }

    fn decode_signed_subexp_with_ref_bool(&mut self, low: i32, high: i32, k: i32, r: i32) -> i32 {
        let x = self.decode_unsigned_subexp_with_ref_bool(high - low, k, r - low);
        x + low
    }

    fn decode_unsigned_subexp_with_ref_bool(&mut self, mx: i32, k: i32, r: i32) -> i32 {
        let v = self.decode_subexp_bool(mx, k);
        if (r << 1) <= mx {
            inverse_recenter(r, v)
        } else {
            mx - 1 - inverse_recenter(mx - 1 - r, v)
        }
    }

    fn decode_subexp_bool(&mut self, num_syms: i32, k: i32) -> i32 {
        let mut i = 0;
        let mut mk = 0;
        loop {
            let b2 = if i != 0 { k + i - 1 } else { k };
            let a = 1 << b2;
            if num_syms <= mk + 3 * a {
                return self.sd.read_ns((num_syms - mk) as u32) as i32 + mk;
            } else if self.sd.read_literal(1) != 0 {
                i += 1;
                mk += a;
            } else {
                return self.sd.read_literal(b2 as u32) as i32 + mk;
            }
        }
    }
}

pub fn is_directional_mode(mode: usize) -> bool {
    (V_PRED..=D67_PRED).contains(&mode)
}

fn inverse_recenter(r: i32, v: i32) -> i32 {
    if v > 2 * r {
        v
    } else if v & 1 != 0 {
        r - ((v + 1) >> 1)
    } else {
        r + (v >> 1)
    }
}

fn neg_deinterleave(diff: i32, r: i32, max: i32) -> i32 {
    if r == 0 {
        return diff;
    }
    if r >= max - 1 {
        return max - diff - 1;
    }
    if 2 * r < max {
        if diff <= 2 * r {
            if diff & 1 != 0 {
                return r + ((diff + 1) >> 1);
            } else {
                return r - (diff >> 1);
            }
        }
        diff
    } else {
        if diff <= 2 * (max - r - 1) {
            if diff & 1 != 0 {
                return r + ((diff + 1) >> 1);
            } else {
                return r - (diff >> 1);
            }
        }
        max - (diff + 1)
    }
}

pub fn ceil_log2(x: u32) -> u32 {
    if x < 2 {
        return 0;
    }
    let mut i = 1;
    let mut p = 2u32;
    while p < x {
        i += 1;
        p <<= 1;
    }
    i
}

pub fn find_tx_size(w: usize, h: usize) -> usize {
    let mut tx_sz = 0;
    while tx_sz < TX_SIZES_ALL {
        if Tx_Width[tx_sz] as usize == w && Tx_Height[tx_sz] as usize == h {
            break;
        }
        tx_sz += 1;
    }
    tx_sz
}

fn get_palette_color_context(map: &[u8], r: usize, c: usize, n: usize) -> ([u8; 8], usize) {
    let s = COLOR_MAP_STRIDE;
    let mut scores = [0i32; PALETTE_COLORS];
    let mut order = [0u8; 8];
    for (i, o) in order.iter_mut().enumerate() {
        *o = i as u8;
    }
    if c > 0 {
        scores[map[r * s + c - 1] as usize] += 2;
    }
    if r > 0 && c > 0 {
        scores[map[(r - 1) * s + c - 1] as usize] += 1;
    }
    if r > 0 {
        scores[map[(r - 1) * s + c] as usize] += 2;
    }
    for i in 0..PALETTE_NUM_NEIGHBORS {
        let mut max_score = scores[i];
        let mut max_idx = i;
        for j in i + 1..n {
            if scores[j] > max_score {
                max_score = scores[j];
                max_idx = j;
            }
        }
        if max_idx != i {
            let max_score = scores[max_idx];
            let max_color_order = order[max_idx];
            let mut k = max_idx;
            while k > i {
                scores[k] = scores[k - 1];
                order[k] = order[k - 1];
                k -= 1;
            }
            scores[i] = max_score;
            order[i] = max_color_order;
        }
    }
    let mut hash = 0;
    for i in 0..PALETTE_NUM_NEIGHBORS {
        hash += scores[i] as usize * Palette_Color_Hash_Multipliers[i] as usize;
    }
    (order, hash)
}
