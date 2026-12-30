//! Sequence headers and frame headers (sections 5.5 and 5.9 of the
//! specification), with the reference-state processes the frame header
//! triggers (set_frame_refs, setup_past_independence, load_previous, ...).

use crate::bits::BitReader;
use crate::tables::*;
use crate::{Decoder, Result};

pub const KEY_FRAME_T: u8 = 0;
pub const INTER_FRAME_T: u8 = 1;
pub const INTRA_ONLY_FRAME_T: u8 = 2;
pub const SWITCH_FRAME_T: u8 = 3;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u32,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub timing_info_present: bool,
    pub decoder_model_info_present: bool,
    pub equal_picture_interval: bool,
    pub buffer_removal_time_length_minus_1: u32,
    pub frame_presentation_time_length_minus_1: u32,
    pub operating_points_cnt_minus_1: usize,
    pub operating_point_idc: [u32; 32],
    pub decoder_model_present_for_this_op: [bool; 32],
    pub frame_width_bits_minus_1: u32,
    pub frame_height_bits_minus_1: u32,
    pub max_frame_width_minus_1: u32,
    pub max_frame_height_minus_1: u32,
    pub frame_id_numbers_present: bool,
    pub delta_frame_id_length_minus_2: u32,
    pub additional_frame_id_length_minus_1: u32,
    pub use_128x128_superblock: bool,
    pub enable_filter_intra: bool,
    pub enable_intra_edge_filter: bool,
    pub enable_interintra_compound: bool,
    pub enable_masked_compound: bool,
    pub enable_warped_motion: bool,
    pub enable_dual_filter: bool,
    pub enable_order_hint: bool,
    pub enable_jnt_comp: bool,
    pub enable_ref_frame_mvs: bool,
    pub seq_force_screen_content_tools: u32,
    pub seq_force_integer_mv: u32,
    pub order_hint_bits: u32,
    pub enable_superres: bool,
    pub enable_cdef: bool,
    pub enable_restoration: bool,
    pub bit_depth: u32,
    pub mono_chrome: bool,
    pub num_planes: usize,
    pub color_primaries: u32,
    pub transfer_characteristics: u32,
    pub matrix_coefficients: u32,
    pub color_range: bool,
    pub subsampling_x: usize,
    pub subsampling_y: usize,
    pub chroma_sample_position: u32,
    pub separate_uv_delta_q: bool,
    pub film_grain_params_present: bool,
}

impl SequenceHeader {
    pub fn parse(br: &mut BitReader) -> Result<SequenceHeader> {
        let mut s = SequenceHeader { profile: br.f(3)?, ..Default::default() };
        if s.profile > 2 {
            return Err("unknown AV1 profile");
        }
        s.still_picture = br.flag()?;
        s.reduced_still_picture_header = br.flag()?;
        if s.reduced_still_picture_header {
            s.operating_point_idc[0] = 0;
            br.f(5)?; // seq_level_idx[ 0 ]
        } else {
            s.timing_info_present = br.flag()?;
            let mut buffer_delay_length_minus_1 = 0;
            if s.timing_info_present {
                br.f(32)?; // num_units_in_display_tick
                br.f(32)?; // time_scale
                s.equal_picture_interval = br.flag()?;
                if s.equal_picture_interval {
                    br.uvlc()?;
                }
                s.decoder_model_info_present = br.flag()?;
                if s.decoder_model_info_present {
                    buffer_delay_length_minus_1 = br.f(5)?;
                    br.f(32)?; // num_units_in_decoding_tick
                    s.buffer_removal_time_length_minus_1 = br.f(5)?;
                    s.frame_presentation_time_length_minus_1 = br.f(5)?;
                }
            }
            let initial_display_delay_present = br.flag()?;
            s.operating_points_cnt_minus_1 = br.f(5)? as usize;
            for i in 0..=s.operating_points_cnt_minus_1 {
                s.operating_point_idc[i] = br.f(12)?;
                let seq_level_idx = br.f(5)?;
                if seq_level_idx > 7 {
                    br.f(1)?; // seq_tier
                }
                if s.decoder_model_info_present {
                    s.decoder_model_present_for_this_op[i] = br.flag()?;
                    if s.decoder_model_present_for_this_op[i] {
                        let n = buffer_delay_length_minus_1 + 1;
                        br.f(n)?; // decoder_buffer_delay
                        br.f(n)?; // encoder_buffer_delay
                        br.f(1)?; // low_delay_mode_flag
                    }
                }
                if initial_display_delay_present && br.flag()? {
                    br.f(4)?;
                }
            }
        }
        s.frame_width_bits_minus_1 = br.f(4)?;
        s.frame_height_bits_minus_1 = br.f(4)?;
        s.max_frame_width_minus_1 = br.f(s.frame_width_bits_minus_1 + 1)?;
        s.max_frame_height_minus_1 = br.f(s.frame_height_bits_minus_1 + 1)?;
        s.frame_id_numbers_present = if s.reduced_still_picture_header { false } else { br.flag()? };
        if s.frame_id_numbers_present {
            s.delta_frame_id_length_minus_2 = br.f(4)?;
            s.additional_frame_id_length_minus_1 = br.f(3)?;
        }
        s.use_128x128_superblock = br.flag()?;
        s.enable_filter_intra = br.flag()?;
        s.enable_intra_edge_filter = br.flag()?;
        if s.reduced_still_picture_header {
            s.seq_force_screen_content_tools = SELECT_SCREEN_CONTENT_TOOLS as u32;
            s.seq_force_integer_mv = SELECT_INTEGER_MV as u32;
        } else {
            s.enable_interintra_compound = br.flag()?;
            s.enable_masked_compound = br.flag()?;
            s.enable_warped_motion = br.flag()?;
            s.enable_dual_filter = br.flag()?;
            s.enable_order_hint = br.flag()?;
            if s.enable_order_hint {
                s.enable_jnt_comp = br.flag()?;
                s.enable_ref_frame_mvs = br.flag()?;
            }
            let seq_choose_screen_content_tools = br.flag()?;
            s.seq_force_screen_content_tools =
                if seq_choose_screen_content_tools { SELECT_SCREEN_CONTENT_TOOLS as u32 } else { br.f(1)? };
            if s.seq_force_screen_content_tools > 0 {
                let seq_choose_integer_mv = br.flag()?;
                s.seq_force_integer_mv = if seq_choose_integer_mv { SELECT_INTEGER_MV as u32 } else { br.f(1)? };
            } else {
                s.seq_force_integer_mv = SELECT_INTEGER_MV as u32;
            }
            if s.enable_order_hint {
                s.order_hint_bits = br.f(3)? + 1;
            }
        }
        s.enable_superres = br.flag()?;
        s.enable_cdef = br.flag()?;
        s.enable_restoration = br.flag()?;
        s.color_config(br)?;
        s.film_grain_params_present = br.flag()?;
        Ok(s)
    }

    fn color_config(&mut self, br: &mut BitReader) -> Result<()> {
        let high_bitdepth = br.flag()?;
        if self.profile == 2 && high_bitdepth {
            let twelve_bit = br.flag()?;
            self.bit_depth = if twelve_bit { 12 } else { 10 };
        } else {
            self.bit_depth = if high_bitdepth { 10 } else { 8 };
        }
        self.mono_chrome = if self.profile == 1 { false } else { br.flag()? };
        self.num_planes = if self.mono_chrome { 1 } else { 3 };
        let color_description_present = br.flag()?;
        if color_description_present {
            self.color_primaries = br.f(8)?;
            self.transfer_characteristics = br.f(8)?;
            self.matrix_coefficients = br.f(8)?;
        } else {
            self.color_primaries = CP_UNSPECIFIED as u32;
            self.transfer_characteristics = TC_UNSPECIFIED as u32;
            self.matrix_coefficients = MC_UNSPECIFIED as u32;
        }
        if self.mono_chrome {
            self.color_range = br.flag()?;
            self.subsampling_x = 1;
            self.subsampling_y = 1;
            self.chroma_sample_position = CSP_UNKNOWN as u32;
            self.separate_uv_delta_q = false;
            return Ok(());
        } else if self.color_primaries == CP_BT_709 as u32
            && self.transfer_characteristics == TC_SRGB as u32
            && self.matrix_coefficients == MC_IDENTITY as u32
        {
            self.color_range = true;
            self.subsampling_x = 0;
            self.subsampling_y = 0;
        } else {
            self.color_range = br.flag()?;
            if self.profile == 0 {
                self.subsampling_x = 1;
                self.subsampling_y = 1;
            } else if self.profile == 1 {
                self.subsampling_x = 0;
                self.subsampling_y = 0;
            } else if self.bit_depth == 12 {
                self.subsampling_x = br.f(1)? as usize;
                self.subsampling_y = if self.subsampling_x != 0 { br.f(1)? as usize } else { 0 };
            } else {
                self.subsampling_x = 1;
                self.subsampling_y = 0;
            }
            if self.subsampling_x != 0 && self.subsampling_y != 0 {
                self.chroma_sample_position = br.f(2)?;
            }
        }
        self.separate_uv_delta_q = br.flag()?;
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct FilmGrainParams {
    pub apply_grain: bool,
    pub grain_seed: u32,
    pub update_grain: bool,
    pub num_y_points: usize,
    pub point_y_value: [u8; 16],
    pub point_y_scaling: [u8; 16],
    pub chroma_scaling_from_luma: bool,
    pub num_cb_points: usize,
    pub point_cb_value: [u8; 16],
    pub point_cb_scaling: [u8; 16],
    pub num_cr_points: usize,
    pub point_cr_value: [u8; 16],
    pub point_cr_scaling: [u8; 16],
    pub grain_scaling_minus_8: u32,
    pub ar_coeff_lag: usize,
    pub ar_coeffs_y_plus_128: [u8; 24],
    pub ar_coeffs_cb_plus_128: [u8; 25],
    pub ar_coeffs_cr_plus_128: [u8; 25],
    pub ar_coeff_shift_minus_6: u32,
    pub grain_scale_shift: u32,
    pub cb_mult: u32,
    pub cb_luma_mult: u32,
    pub cb_offset: u32,
    pub cr_mult: u32,
    pub cr_luma_mult: u32,
    pub cr_offset: u32,
    pub overlap_flag: bool,
    pub clip_to_restricted_range: bool,
}

#[derive(Clone)]
pub struct TileInfo {
    pub cols: usize,
    pub rows: usize,
    pub cols_log2: u32,
    pub rows_log2: u32,
    pub mi_col_starts: [usize; 65],
    pub mi_row_starts: [usize; 65],
    pub context_update_tile_id: usize,
    pub tile_size_bytes: u32,
}

impl Default for TileInfo {
    fn default() -> Self {
        TileInfo {
            cols: 0,
            rows: 0,
            cols_log2: 0,
            rows_log2: 0,
            mi_col_starts: [0; 65],
            mi_row_starts: [0; 65],
            context_update_tile_id: 0,
            tile_size_bytes: 0,
        }
    }
}

/// The current frame's header, with everything derived from it.
#[derive(Clone, Default)]
pub struct FrameHeader {
    pub show_existing_frame: bool,
    pub frame_to_show_map_idx: usize,
    pub frame_type: u8,
    pub frame_is_intra: bool,
    pub show_frame: bool,
    pub showable_frame: bool,
    pub error_resilient_mode: bool,
    pub disable_cdf_update: bool,
    pub allow_screen_content_tools: bool,
    pub force_integer_mv: bool,
    pub current_frame_id: u32,
    pub frame_size_override_flag: bool,
    pub order_hint: u32,
    pub primary_ref_frame: usize,
    pub refresh_frame_flags: u32,
    pub allow_intrabc: bool,
    pub ref_frame_idx: [usize; 7],
    pub allow_high_precision_mv: bool,
    pub interpolation_filter: u8,
    pub is_motion_mode_switchable: bool,
    pub use_ref_frame_mvs: bool,
    /// Indexed by reference frame (LAST_FRAME..ALTREF_FRAME).
    pub order_hints: [u32; 8],
    pub ref_frame_sign_bias: [bool; 8],
    pub disable_frame_end_update_cdf: bool,

    pub frame_width: usize,
    pub frame_height: usize,
    pub upscaled_width: usize,
    pub render_width: usize,
    pub render_height: usize,
    pub use_superres: bool,
    pub superres_denom: usize,
    pub mi_cols: usize,
    pub mi_rows: usize,

    pub tile: TileInfo,

    pub base_q_idx: u32,
    pub delta_q_y_dc: i32,
    pub delta_q_u_dc: i32,
    pub delta_q_u_ac: i32,
    pub delta_q_v_dc: i32,
    pub delta_q_v_ac: i32,
    pub using_qmatrix: bool,
    pub qm_y: u32,
    pub qm_u: u32,
    pub qm_v: u32,

    pub segmentation_enabled: bool,
    pub segmentation_update_map: bool,
    pub segmentation_temporal_update: bool,
    pub segmentation_update_data: bool,
    pub feature_enabled: [[bool; 8]; 8],
    pub feature_data: [[i32; 8]; 8],
    pub seg_id_pre_skip: bool,
    pub last_active_seg_id: usize,

    pub delta_q_present: bool,
    pub delta_q_res: u32,
    pub delta_lf_present: bool,
    pub delta_lf_res: u32,
    pub delta_lf_multi: bool,

    pub coded_lossless: bool,
    pub all_lossless: bool,
    pub lossless_array: [bool; 8],
    pub seg_qm_level: [[u32; 8]; 3],

    pub loop_filter_level: [u32; 4],
    pub loop_filter_sharpness: u32,
    pub loop_filter_delta_enabled: bool,
    pub loop_filter_ref_deltas: [i32; 8],
    pub loop_filter_mode_deltas: [i32; 2],

    pub cdef_damping: u32,
    pub cdef_bits: u32,
    pub cdef_y_pri_strength: [u32; 8],
    pub cdef_y_sec_strength: [u32; 8],
    pub cdef_uv_pri_strength: [u32; 8],
    pub cdef_uv_sec_strength: [u32; 8],

    pub frame_restoration_type: [u8; 3],
    pub loop_restoration_size: [usize; 3],
    pub uses_lr: bool,

    pub tx_mode: u8,
    pub reference_select: bool,
    pub skip_mode_present: bool,
    pub skip_mode_frame: [usize; 2],
    pub allow_warped_motion: bool,
    pub reduced_tx_set: bool,
    pub gm_type: [u8; 8],
    pub gm_params: [[i32; 6]; 8],
    /// PrevGmParams: the reference gm_params are coded against.
    pub prev_gm_params: [[i32; 6]; 8],
    pub film_grain: FilmGrainParams,

    pub temporal_id: u32,
    pub spatial_id: u32,
}

impl FrameHeader {
    pub fn get_relative_dist(&self, seq: &SequenceHeader, a: u32, b: u32) -> i32 {
        get_relative_dist(seq, a, b)
    }

    /// get_qindex( ignoreDeltaQ, segmentId ) with CurrentQIndex.
    pub fn get_qindex(&self, ignore_delta_q: bool, segment_id: usize, current_q_index: i32) -> i32 {
        if self.segmentation_enabled && self.feature_enabled[segment_id][SEG_LVL_ALT_Q] {
            let data = self.feature_data[segment_id][SEG_LVL_ALT_Q];
            let mut qindex = self.base_q_idx as i32 + data;
            if !ignore_delta_q && self.delta_q_present {
                qindex = current_q_index + data;
            }
            return qindex.clamp(0, 255);
        }
        if !ignore_delta_q && self.delta_q_present {
            return current_q_index;
        }
        self.base_q_idx as i32
    }
}

pub fn get_relative_dist(seq: &SequenceHeader, a: u32, b: u32) -> i32 {
    if !seq.enable_order_hint {
        return 0;
    }
    let diff = a as i32 - b as i32;
    let m = 1i32 << (seq.order_hint_bits - 1);
    (diff & (m - 1)) - (diff & m)
}

fn tile_log2(blk_size: usize, target: usize) -> u32 {
    let mut k = 0;
    while (blk_size << k) < target {
        k += 1;
    }
    k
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

fn decode_subexp(br: &mut BitReader, num_syms: i32) -> Result<i32> {
    let mut i = 0;
    let mut mk = 0;
    let k = 3;
    loop {
        let b2 = if i != 0 { k + i - 1 } else { k };
        let a = 1 << b2;
        if num_syms <= mk + 3 * a {
            return Ok(br.ns((num_syms - mk) as u32)? as i32 + mk);
        } else if br.flag()? {
            i += 1;
            mk += a;
        } else {
            return Ok(br.f(b2 as u32)? as i32 + mk);
        }
    }
}

fn decode_unsigned_subexp_with_ref(br: &mut BitReader, mx: i32, r: i32) -> Result<i32> {
    let v = decode_subexp(br, mx)?;
    Ok(if (r << 1) <= mx { inverse_recenter(r, v) } else { mx - 1 - inverse_recenter(mx - 1 - r, v) })
}

fn decode_signed_subexp_with_ref(br: &mut BitReader, low: i32, high: i32, r: i32) -> Result<i32> {
    Ok(decode_unsigned_subexp_with_ref(br, high - low, r - low)? + low)
}

impl Decoder {
    /// uncompressed_header( ). On return `self.fh` holds the frame header;
    /// for a frame (not show_existing_frame) the frame's starting CDFs and
    /// the previous-frame state are loaded into `self.frame`.
    pub(crate) fn uncompressed_header(&mut self, br: &mut BitReader, temporal_id: u32, spatial_id: u32) -> Result<()> {
        let seq = self.seq.clone().ok_or("a frame header came before any sequence header")?;
        let mut fh = FrameHeader { temporal_id, spatial_id, ..Default::default() };
        let mut id_len = 0;
        if seq.frame_id_numbers_present {
            id_len = seq.additional_frame_id_length_minus_1 + seq.delta_frame_id_length_minus_2 + 3;
        }
        let all_frames = (1u32 << NUM_REF_FRAMES) - 1;
        if seq.reduced_still_picture_header {
            fh.show_existing_frame = false;
            fh.frame_type = KEY_FRAME_T;
            fh.frame_is_intra = true;
            fh.show_frame = true;
            fh.showable_frame = false;
        } else {
            fh.show_existing_frame = br.flag()?;
            if fh.show_existing_frame {
                fh.frame_to_show_map_idx = br.f(3)? as usize;
                if seq.decoder_model_info_present && !seq.equal_picture_interval {
                    br.f(seq.frame_presentation_time_length_minus_1 + 1)?;
                }
                fh.refresh_frame_flags = 0;
                if seq.frame_id_numbers_present {
                    br.f(id_len)?; // display_frame_id
                }
                let slot = &self.refs[fh.frame_to_show_map_idx];
                if !slot.valid {
                    return Err("show_existing_frame names an empty reference slot");
                }
                fh.frame_type = slot.frame_type;
                if fh.frame_type == KEY_FRAME_T {
                    fh.refresh_frame_flags = all_frames;
                }
                if seq.film_grain_params_present {
                    fh.film_grain = slot.film_grain;
                }
                self.fh = fh;
                return Ok(());
            }
            fh.frame_type = br.f(2)? as u8;
            fh.frame_is_intra = fh.frame_type == INTRA_ONLY_FRAME_T || fh.frame_type == KEY_FRAME_T;
            fh.show_frame = br.flag()?;
            if fh.show_frame && seq.decoder_model_info_present && !seq.equal_picture_interval {
                br.f(seq.frame_presentation_time_length_minus_1 + 1)?;
            }
            fh.showable_frame = if fh.show_frame { fh.frame_type != KEY_FRAME_T } else { br.flag()? };
            fh.error_resilient_mode = if fh.frame_type == SWITCH_FRAME_T || (fh.frame_type == KEY_FRAME_T && fh.show_frame) {
                true
            } else {
                br.flag()?
            };
        }
        if fh.frame_type == KEY_FRAME_T && fh.show_frame {
            for slot in self.refs.iter_mut() {
                slot.valid = false;
                slot.order_hint = 0;
            }
            for i in 0..REFS_PER_FRAME {
                fh.order_hints[LAST_FRAME + i] = 0;
            }
        }
        fh.disable_cdf_update = br.flag()?;
        fh.allow_screen_content_tools = if seq.seq_force_screen_content_tools == SELECT_SCREEN_CONTENT_TOOLS as u32 {
            br.flag()?
        } else {
            seq.seq_force_screen_content_tools != 0
        };
        if fh.allow_screen_content_tools {
            fh.force_integer_mv =
                if seq.seq_force_integer_mv == SELECT_INTEGER_MV as u32 { br.flag()? } else { seq.seq_force_integer_mv != 0 };
        } else {
            fh.force_integer_mv = false;
        }
        if fh.frame_is_intra {
            fh.force_integer_mv = true;
        }
        if seq.frame_id_numbers_present {
            fh.current_frame_id = br.f(id_len)?;
            // mark_ref_frames( idLen )
            let diff_len = seq.delta_frame_id_length_minus_2 + 2;
            for slot in self.refs.iter_mut() {
                let cur = fh.current_frame_id as i64;
                let id = slot.frame_id as i64;
                if fh.current_frame_id > (1 << diff_len) {
                    if id > cur || id < cur - (1 << diff_len) {
                        slot.valid = false;
                    }
                } else if id > cur && id < (1i64 << id_len) + cur - (1 << diff_len) {
                    slot.valid = false;
                }
            }
        }
        fh.frame_size_override_flag = if fh.frame_type == SWITCH_FRAME_T {
            true
        } else if seq.reduced_still_picture_header {
            false
        } else {
            br.flag()?
        };
        fh.order_hint = br.f(seq.order_hint_bits)?;
        fh.primary_ref_frame =
            if fh.frame_is_intra || fh.error_resilient_mode { PRIMARY_REF_NONE } else { br.f(3)? as usize };
        if seq.decoder_model_info_present {
            let buffer_removal_time_present = br.flag()?;
            if buffer_removal_time_present {
                for op in 0..=seq.operating_points_cnt_minus_1 {
                    if seq.decoder_model_present_for_this_op[op] {
                        let idc = seq.operating_point_idc[op];
                        let in_t = (idc >> temporal_id) & 1 != 0;
                        let in_s = (idc >> (spatial_id + 8)) & 1 != 0;
                        if idc == 0 || (in_t && in_s) {
                            br.f(seq.buffer_removal_time_length_minus_1 + 1)?;
                        }
                    }
                }
            }
        }
        fh.allow_high_precision_mv = false;
        fh.use_ref_frame_mvs = false;
        fh.allow_intrabc = false;
        fh.refresh_frame_flags = if fh.frame_type == SWITCH_FRAME_T || (fh.frame_type == KEY_FRAME_T && fh.show_frame) {
            all_frames
        } else {
            br.f(8)?
        };
        if (!fh.frame_is_intra || fh.refresh_frame_flags != all_frames) && fh.error_resilient_mode && seq.enable_order_hint {
            for i in 0..NUM_REF_FRAMES {
                let ref_order_hint = br.f(seq.order_hint_bits)?;
                if ref_order_hint != self.refs[i].order_hint {
                    self.refs[i].valid = false;
                }
            }
        }
        if fh.frame_is_intra {
            self.frame_size(br, &seq, &mut fh)?;
            self.render_size(br, &mut fh)?;
            if fh.allow_screen_content_tools && fh.upscaled_width == fh.frame_width {
                fh.allow_intrabc = br.flag()?;
            }
        } else {
            let mut frame_refs_short_signaling = false;
            if seq.enable_order_hint {
                frame_refs_short_signaling = br.flag()?;
                if frame_refs_short_signaling {
                    let last_frame_idx = br.f(3)? as usize;
                    let gold_frame_idx = br.f(3)? as usize;
                    self.set_frame_refs(&seq, &mut fh, last_frame_idx, gold_frame_idx);
                }
            }
            for i in 0..REFS_PER_FRAME {
                if !frame_refs_short_signaling {
                    fh.ref_frame_idx[i] = br.f(3)? as usize;
                }
                if seq.frame_id_numbers_present {
                    br.f(seq.delta_frame_id_length_minus_2 + 2)?;
                }
            }
            for i in 0..REFS_PER_FRAME {
                if !self.refs[fh.ref_frame_idx[i]].valid || self.refs[fh.ref_frame_idx[i]].frame.is_none() {
                    return Err("an inter frame refers to an empty reference slot");
                }
            }
            if fh.frame_size_override_flag && !fh.error_resilient_mode {
                // frame_size_with_refs( )
                let mut found_ref = false;
                for i in 0..REFS_PER_FRAME {
                    found_ref = br.flag()?;
                    if found_ref {
                        let r = &self.refs[fh.ref_frame_idx[i]];
                        fh.upscaled_width = r.upscaled_width;
                        fh.frame_width = fh.upscaled_width;
                        fh.frame_height = r.frame_height;
                        fh.render_width = r.render_width;
                        fh.render_height = r.render_height;
                        break;
                    }
                }
                if !found_ref {
                    self.frame_size(br, &seq, &mut fh)?;
                    self.render_size(br, &mut fh)?;
                } else {
                    superres_params(br, &seq, &mut fh)?;
                    compute_image_size(&mut fh);
                }
            } else {
                self.frame_size(br, &seq, &mut fh)?;
                self.render_size(br, &mut fh)?;
            }
            fh.allow_high_precision_mv = if fh.force_integer_mv { false } else { br.flag()? };
            // read_interpolation_filter( )
            let is_filter_switchable = br.flag()?;
            fh.interpolation_filter = if is_filter_switchable { SWITCHABLE as u8 } else { br.f(2)? as u8 };
            fh.is_motion_mode_switchable = br.flag()?;
            fh.use_ref_frame_mvs =
                if fh.error_resilient_mode || !seq.enable_ref_frame_mvs { false } else { br.flag()? };
            for i in 0..REFS_PER_FRAME {
                let ref_frame = LAST_FRAME + i;
                let hint = self.refs[fh.ref_frame_idx[i]].order_hint;
                fh.order_hints[ref_frame] = hint;
                fh.ref_frame_sign_bias[ref_frame] =
                    if !seq.enable_order_hint { false } else { get_relative_dist(&seq, hint, fh.order_hint) > 0 };
            }
            for i in 0..REFS_PER_FRAME {
                let r = &self.refs[fh.ref_frame_idx[i]];
                if 2 * fh.frame_width < r.upscaled_width
                    || 2 * fh.frame_height < r.frame_height
                    || fh.frame_width > 16 * r.upscaled_width
                    || fh.frame_height > 16 * r.frame_height
                {
                    return Err("a reference frame's size is out of the range that can be scaled");
                }
            }
        }
        fh.disable_frame_end_update_cdf =
            if seq.reduced_still_picture_header || fh.disable_cdf_update { true } else { br.flag()? };
        if fh.primary_ref_frame == PRIMARY_REF_NONE {
            // init_non_coeff_cdfs( ) happens with init_coeff_cdfs below.
            self.setup_past_independence(&mut fh);
        } else {
            // load_cdfs( ) happens below; load_previous( ):
            let prev = &self.refs[fh.ref_frame_idx[fh.primary_ref_frame]];
            if prev.cdfs.is_none() {
                return Err("the primary reference frame has no saved state");
            }
            fh.prev_gm_params = prev.saved_gm_params;
            fh.loop_filter_ref_deltas = prev.loop_filter_ref_deltas;
            fh.loop_filter_mode_deltas = prev.loop_filter_mode_deltas;
            fh.feature_enabled = prev.feature_enabled;
            fh.feature_data = prev.feature_data;
        }
        // use_ref_frame_mvs: motion_field_estimation( ) runs once the frame
        // state is set up (see Decoder::start_frame).
        self.tile_info(br, &seq, &mut fh)?;
        quantization_params(br, &seq, &mut fh)?;
        segmentation_params(br, &mut fh)?;
        // delta_q_params( )
        fh.delta_q_res = 0;
        fh.delta_q_present = false;
        if fh.base_q_idx > 0 {
            fh.delta_q_present = br.flag()?;
        }
        if fh.delta_q_present {
            fh.delta_q_res = br.f(2)?;
        }
        // delta_lf_params( )
        fh.delta_lf_present = false;
        fh.delta_lf_res = 0;
        fh.delta_lf_multi = false;
        if fh.delta_q_present {
            if !fh.allow_intrabc {
                fh.delta_lf_present = br.flag()?;
            }
            if fh.delta_lf_present {
                fh.delta_lf_res = br.f(2)?;
                fh.delta_lf_multi = br.flag()?;
            }
        }
        fh.coded_lossless = true;
        for segment_id in 0..MAX_SEGMENTS {
            let qindex = fh.get_qindex(true, segment_id, 0);
            fh.lossless_array[segment_id] = qindex == 0
                && fh.delta_q_y_dc == 0
                && fh.delta_q_u_ac == 0
                && fh.delta_q_u_dc == 0
                && fh.delta_q_v_ac == 0
                && fh.delta_q_v_dc == 0;
            if !fh.lossless_array[segment_id] {
                fh.coded_lossless = false;
            }
            if fh.using_qmatrix {
                if fh.lossless_array[segment_id] {
                    fh.seg_qm_level[0][segment_id] = 15;
                    fh.seg_qm_level[1][segment_id] = 15;
                    fh.seg_qm_level[2][segment_id] = 15;
                } else {
                    fh.seg_qm_level[0][segment_id] = fh.qm_y;
                    fh.seg_qm_level[1][segment_id] = fh.qm_u;
                    fh.seg_qm_level[2][segment_id] = fh.qm_v;
                }
            }
        }
        fh.all_lossless = fh.coded_lossless && fh.frame_width == fh.upscaled_width;
        loop_filter_params(br, &seq, &mut fh)?;
        cdef_params(br, &seq, &mut fh)?;
        lr_params(br, &seq, &mut fh)?;
        // read_tx_mode( )
        fh.tx_mode = if fh.coded_lossless {
            ONLY_4X4 as u8
        } else if br.flag()? {
            TX_MODE_SELECT as u8
        } else {
            TX_MODE_LARGEST as u8
        };
        // frame_reference_mode( )
        fh.reference_select = if fh.frame_is_intra { false } else { br.flag()? };
        self.skip_mode_params(br, &seq, &mut fh)?;
        fh.allow_warped_motion = if fh.frame_is_intra || fh.error_resilient_mode || !seq.enable_warped_motion {
            false
        } else {
            br.flag()?
        };
        fh.reduced_tx_set = br.flag()?;
        global_motion_params(br, &mut fh)?;
        self.film_grain_params(br, &seq, &mut fh)?;
        self.fh = fh;
        Ok(())
    }

    fn frame_size(&self, br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
        if fh.frame_size_override_flag {
            fh.frame_width = br.f(seq.frame_width_bits_minus_1 + 1)? as usize + 1;
            fh.frame_height = br.f(seq.frame_height_bits_minus_1 + 1)? as usize + 1;
        } else {
            fh.frame_width = seq.max_frame_width_minus_1 as usize + 1;
            fh.frame_height = seq.max_frame_height_minus_1 as usize + 1;
        }
        if fh.frame_width * fh.frame_height > crate::MAX_PIXELS {
            return Err("the frame is too big");
        }
        superres_params(br, seq, fh)?;
        compute_image_size(fh);
        Ok(())
    }

    fn render_size(&self, br: &mut BitReader, fh: &mut FrameHeader) -> Result<()> {
        if br.flag()? {
            fh.render_width = br.f(16)? as usize + 1;
            fh.render_height = br.f(16)? as usize + 1;
        } else {
            fh.render_width = fh.upscaled_width;
            fh.render_height = fh.frame_height;
        }
        Ok(())
    }

    /// The set frame refs process (section 7.8).
    fn set_frame_refs(&self, seq: &SequenceHeader, fh: &mut FrameHeader, last_frame_idx: usize, gold_frame_idx: usize) {
        let mut idx = [-1i32; REFS_PER_FRAME];
        idx[0] = last_frame_idx as i32;
        idx[GOLDEN_FRAME - LAST_FRAME] = gold_frame_idx as i32;
        let mut used = [false; NUM_REF_FRAMES];
        used[last_frame_idx] = true;
        used[gold_frame_idx] = true;
        let cur_frame_hint = 1i32 << (seq.order_hint_bits - 1);
        let mut shifted = [0i32; NUM_REF_FRAMES];
        for (i, s) in shifted.iter_mut().enumerate() {
            *s = cur_frame_hint + get_relative_dist(seq, self.refs[i].order_hint, fh.order_hint);
        }
        // find_latest_backward
        {
            let mut r = -1i32;
            let mut latest = 0;
            for i in 0..NUM_REF_FRAMES {
                let hint = shifted[i];
                if !used[i] && hint >= cur_frame_hint && (r < 0 || hint >= latest) {
                    r = i as i32;
                    latest = hint;
                }
            }
            if r >= 0 {
                idx[ALTREF_FRAME - LAST_FRAME] = r;
                used[r as usize] = true;
            }
        }
        // find_earliest_backward, for BWDREF then ALTREF2
        for target in [BWDREF_FRAME, ALTREF2_FRAME] {
            let mut r = -1i32;
            let mut earliest = 0;
            for i in 0..NUM_REF_FRAMES {
                let hint = shifted[i];
                if !used[i] && hint >= cur_frame_hint && (r < 0 || hint < earliest) {
                    r = i as i32;
                    earliest = hint;
                }
            }
            if r >= 0 {
                idx[target - LAST_FRAME] = r;
                used[r as usize] = true;
            }
        }
        for &ref_frame in Ref_Frame_List.iter() {
            let ref_frame = ref_frame as usize;
            if idx[ref_frame - LAST_FRAME] < 0 {
                // find_latest_forward
                let mut r = -1i32;
                let mut latest = 0;
                for i in 0..NUM_REF_FRAMES {
                    let hint = shifted[i];
                    if !used[i] && hint < cur_frame_hint && (r < 0 || hint >= latest) {
                        r = i as i32;
                        latest = hint;
                    }
                }
                if r >= 0 {
                    idx[ref_frame - LAST_FRAME] = r;
                    used[r as usize] = true;
                }
            }
        }
        let mut r = -1i32;
        let mut earliest = 0;
        for i in 0..NUM_REF_FRAMES {
            let hint = shifted[i];
            if r < 0 || hint < earliest {
                r = i as i32;
                earliest = hint;
            }
        }
        for i in 0..REFS_PER_FRAME {
            if idx[i] < 0 {
                idx[i] = r;
            }
            fh.ref_frame_idx[i] = idx[i] as usize;
        }
    }

    fn setup_past_independence(&mut self, fh: &mut FrameHeader) {
        fh.feature_data = [[0; 8]; 8];
        fh.feature_enabled = [[false; 8]; 8];
        for r in LAST_FRAME..=ALTREF_FRAME {
            for i in 0..6 {
                fh.prev_gm_params[r][i] = if i % 3 == 2 { 1 << WARPEDMODEL_PREC_BITS } else { 0 };
            }
        }
        fh.loop_filter_delta_enabled = true;
        fh.loop_filter_ref_deltas = [1, 0, 0, 0, -1, 0, -1, -1];
        fh.loop_filter_mode_deltas = [0, 0];
    }

    fn tile_info(&self, br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
        let sb128 = seq.use_128x128_superblock;
        let sb_cols = if sb128 { (fh.mi_cols + 31) >> 5 } else { (fh.mi_cols + 15) >> 4 };
        let sb_rows = if sb128 { (fh.mi_rows + 31) >> 5 } else { (fh.mi_rows + 15) >> 4 };
        let sb_shift = if sb128 { 5 } else { 4 };
        let sb_size = sb_shift + 2;
        let max_tile_width_sb = MAX_TILE_WIDTH >> sb_size;
        let mut max_tile_area_sb = MAX_TILE_AREA >> (2 * sb_size);
        let min_log2_tile_cols = tile_log2(max_tile_width_sb, sb_cols);
        let max_log2_tile_cols = tile_log2(1, sb_cols.min(MAX_TILE_COLS));
        let max_log2_tile_rows = tile_log2(1, sb_rows.min(MAX_TILE_ROWS));
        let min_log2_tiles = min_log2_tile_cols.max(tile_log2(max_tile_area_sb, sb_rows * sb_cols));
        let t = &mut fh.tile;
        let uniform = br.flag()?;
        if uniform {
            t.cols_log2 = min_log2_tile_cols;
            while t.cols_log2 < max_log2_tile_cols {
                if br.flag()? {
                    t.cols_log2 += 1;
                } else {
                    break;
                }
            }
            let tile_width_sb = (sb_cols + (1 << t.cols_log2) - 1) >> t.cols_log2;
            let mut i = 0;
            let mut start_sb = 0;
            while start_sb < sb_cols {
                t.mi_col_starts[i] = start_sb << sb_shift;
                i += 1;
                start_sb += tile_width_sb;
            }
            t.mi_col_starts[i] = fh.mi_cols;
            t.cols = i;
            let min_log2_tile_rows = min_log2_tiles.saturating_sub(t.cols_log2);
            t.rows_log2 = min_log2_tile_rows;
            while t.rows_log2 < max_log2_tile_rows {
                if br.flag()? {
                    t.rows_log2 += 1;
                } else {
                    break;
                }
            }
            let tile_height_sb = (sb_rows + (1 << t.rows_log2) - 1) >> t.rows_log2;
            let mut i = 0;
            let mut start_sb = 0;
            while start_sb < sb_rows {
                t.mi_row_starts[i] = start_sb << sb_shift;
                i += 1;
                start_sb += tile_height_sb;
            }
            t.mi_row_starts[i] = fh.mi_rows;
            t.rows = i;
        } else {
            let mut widest_tile_sb = 0;
            let mut start_sb = 0;
            let mut i = 0;
            while start_sb < sb_cols {
                if i >= MAX_TILE_COLS {
                    return Err("too many tile columns");
                }
                t.mi_col_starts[i] = start_sb << sb_shift;
                let max_width = (sb_cols - start_sb).min(max_tile_width_sb);
                let size_sb = br.ns(max_width as u32)? as usize + 1;
                widest_tile_sb = widest_tile_sb.max(size_sb);
                start_sb += size_sb;
                i += 1;
            }
            t.mi_col_starts[i] = fh.mi_cols;
            t.cols = i;
            t.cols_log2 = tile_log2(1, t.cols);
            if min_log2_tiles > 0 {
                max_tile_area_sb = (sb_rows * sb_cols) >> (min_log2_tiles + 1);
            } else {
                max_tile_area_sb = sb_rows * sb_cols;
            }
            let max_tile_height_sb = (max_tile_area_sb / widest_tile_sb).max(1);
            let mut start_sb = 0;
            let mut i = 0;
            while start_sb < sb_rows {
                if i >= MAX_TILE_ROWS {
                    return Err("too many tile rows");
                }
                t.mi_row_starts[i] = start_sb << sb_shift;
                let max_height = (sb_rows - start_sb).min(max_tile_height_sb);
                let size_sb = br.ns(max_height as u32)? as usize + 1;
                start_sb += size_sb;
                i += 1;
            }
            t.mi_row_starts[i] = fh.mi_rows;
            t.rows = i;
            t.rows_log2 = tile_log2(1, t.rows);
        }
        if t.cols_log2 > 0 || t.rows_log2 > 0 {
            t.context_update_tile_id = br.f(t.rows_log2 + t.cols_log2)? as usize;
            t.tile_size_bytes = br.f(2)? + 1;
            if t.context_update_tile_id >= t.cols * t.rows {
                return Err("context_update_tile_id names no tile");
            }
        } else {
            t.context_update_tile_id = 0;
        }
        Ok(())
    }

    fn skip_mode_params(&self, br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
        let mut skip_mode_allowed = false;
        if !(fh.frame_is_intra || !fh.reference_select || !seq.enable_order_hint) {
            let mut forward_idx = -1i32;
            let mut backward_idx = -1i32;
            let mut forward_hint = 0;
            let mut backward_hint = 0;
            for i in 0..REFS_PER_FRAME {
                let ref_hint = self.refs[fh.ref_frame_idx[i]].order_hint;
                if get_relative_dist(seq, ref_hint, fh.order_hint) < 0 {
                    if forward_idx < 0 || get_relative_dist(seq, ref_hint, forward_hint) > 0 {
                        forward_idx = i as i32;
                        forward_hint = ref_hint;
                    }
                } else if get_relative_dist(seq, ref_hint, fh.order_hint) > 0
                    && (backward_idx < 0 || get_relative_dist(seq, ref_hint, backward_hint) < 0)
                {
                    backward_idx = i as i32;
                    backward_hint = ref_hint;
                }
            }
            if forward_idx < 0 {
                skip_mode_allowed = false;
            } else if backward_idx >= 0 {
                skip_mode_allowed = true;
                fh.skip_mode_frame[0] = LAST_FRAME + forward_idx.min(backward_idx) as usize;
                fh.skip_mode_frame[1] = LAST_FRAME + forward_idx.max(backward_idx) as usize;
            } else {
                let mut second_forward_idx = -1i32;
                let mut second_forward_hint = 0;
                for i in 0..REFS_PER_FRAME {
                    let ref_hint = self.refs[fh.ref_frame_idx[i]].order_hint;
                    if get_relative_dist(seq, ref_hint, forward_hint) < 0
                        && (second_forward_idx < 0 || get_relative_dist(seq, ref_hint, second_forward_hint) > 0)
                    {
                        second_forward_idx = i as i32;
                        second_forward_hint = ref_hint;
                    }
                }
                if second_forward_idx >= 0 {
                    skip_mode_allowed = true;
                    fh.skip_mode_frame[0] = LAST_FRAME + forward_idx.min(second_forward_idx) as usize;
                    fh.skip_mode_frame[1] = LAST_FRAME + forward_idx.max(second_forward_idx) as usize;
                }
            }
        }
        fh.skip_mode_present = if skip_mode_allowed { br.flag()? } else { false };
        Ok(())
    }

    fn film_grain_params(&self, br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
        if !seq.film_grain_params_present || (!fh.show_frame && !fh.showable_frame) {
            fh.film_grain = FilmGrainParams::default();
            return Ok(());
        }
        let mut g = FilmGrainParams { apply_grain: br.flag()?, ..Default::default() };
        if !g.apply_grain {
            fh.film_grain = FilmGrainParams::default();
            return Ok(());
        }
        g.grain_seed = br.f(16)?;
        g.update_grain = if fh.frame_type == INTER_FRAME_T { br.flag()? } else { true };
        if !g.update_grain {
            let film_grain_params_ref_idx = br.f(3)? as usize;
            if !fh.ref_frame_idx.contains(&film_grain_params_ref_idx) {
                return Err("film grain parameters come from a frame that isn't a reference");
            }
            let seed = g.grain_seed;
            g = self.refs[film_grain_params_ref_idx].film_grain;
            g.grain_seed = seed;
            fh.film_grain = g;
            return Ok(());
        }
        g.num_y_points = br.f(4)? as usize;
        if g.num_y_points > 14 {
            return Err("too many film grain points");
        }
        for i in 0..g.num_y_points {
            g.point_y_value[i] = br.f(8)? as u8;
            g.point_y_scaling[i] = br.f(8)? as u8;
        }
        g.chroma_scaling_from_luma = if seq.mono_chrome { false } else { br.flag()? };
        if seq.mono_chrome
            || g.chroma_scaling_from_luma
            || (seq.subsampling_x == 1 && seq.subsampling_y == 1 && g.num_y_points == 0)
        {
            g.num_cb_points = 0;
            g.num_cr_points = 0;
        } else {
            g.num_cb_points = br.f(4)? as usize;
            if g.num_cb_points > 10 {
                return Err("too many film grain points");
            }
            for i in 0..g.num_cb_points {
                g.point_cb_value[i] = br.f(8)? as u8;
                g.point_cb_scaling[i] = br.f(8)? as u8;
            }
            g.num_cr_points = br.f(4)? as usize;
            if g.num_cr_points > 10 {
                return Err("too many film grain points");
            }
            for i in 0..g.num_cr_points {
                g.point_cr_value[i] = br.f(8)? as u8;
                g.point_cr_scaling[i] = br.f(8)? as u8;
            }
        }
        g.grain_scaling_minus_8 = br.f(2)?;
        g.ar_coeff_lag = br.f(2)? as usize;
        let num_pos_luma = 2 * g.ar_coeff_lag * (g.ar_coeff_lag + 1);
        let num_pos_chroma;
        if g.num_y_points != 0 {
            num_pos_chroma = num_pos_luma + 1;
            for i in 0..num_pos_luma {
                g.ar_coeffs_y_plus_128[i] = br.f(8)? as u8;
            }
        } else {
            num_pos_chroma = num_pos_luma;
        }
        if g.chroma_scaling_from_luma || g.num_cb_points != 0 {
            for i in 0..num_pos_chroma {
                g.ar_coeffs_cb_plus_128[i] = br.f(8)? as u8;
            }
        }
        if g.chroma_scaling_from_luma || g.num_cr_points != 0 {
            for i in 0..num_pos_chroma {
                g.ar_coeffs_cr_plus_128[i] = br.f(8)? as u8;
            }
        }
        g.ar_coeff_shift_minus_6 = br.f(2)?;
        g.grain_scale_shift = br.f(2)?;
        if g.num_cb_points != 0 {
            g.cb_mult = br.f(8)?;
            g.cb_luma_mult = br.f(8)?;
            g.cb_offset = br.f(9)?;
        }
        if g.num_cr_points != 0 {
            g.cr_mult = br.f(8)?;
            g.cr_luma_mult = br.f(8)?;
            g.cr_offset = br.f(9)?;
        }
        g.overlap_flag = br.flag()?;
        g.clip_to_restricted_range = br.flag()?;
        fh.film_grain = g;
        Ok(())
    }
}

fn superres_params(br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
    fh.use_superres = if seq.enable_superres { br.flag()? } else { false };
    if fh.use_superres {
        let coded_denom = br.f(SUPERRES_DENOM_BITS as u32)? as usize;
        fh.superres_denom = coded_denom + SUPERRES_DENOM_MIN;
    } else {
        fh.superres_denom = SUPERRES_NUM;
    }
    fh.upscaled_width = fh.frame_width;
    fh.frame_width = (fh.upscaled_width * SUPERRES_NUM + (fh.superres_denom / 2)) / fh.superres_denom;
    Ok(())
}

fn compute_image_size(fh: &mut FrameHeader) {
    fh.mi_cols = 2 * ((fh.frame_width + 7) >> 3);
    fh.mi_rows = 2 * ((fh.frame_height + 7) >> 3);
}

fn read_delta_q(br: &mut BitReader) -> Result<i32> {
    if br.flag()? { br.su(7) } else { Ok(0) }
}

fn quantization_params(br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
    fh.base_q_idx = br.f(8)?;
    fh.delta_q_y_dc = read_delta_q(br)?;
    if seq.num_planes > 1 {
        let diff_uv_delta = if seq.separate_uv_delta_q { br.flag()? } else { false };
        fh.delta_q_u_dc = read_delta_q(br)?;
        fh.delta_q_u_ac = read_delta_q(br)?;
        if diff_uv_delta {
            fh.delta_q_v_dc = read_delta_q(br)?;
            fh.delta_q_v_ac = read_delta_q(br)?;
        } else {
            fh.delta_q_v_dc = fh.delta_q_u_dc;
            fh.delta_q_v_ac = fh.delta_q_u_ac;
        }
    } else {
        fh.delta_q_u_dc = 0;
        fh.delta_q_u_ac = 0;
        fh.delta_q_v_dc = 0;
        fh.delta_q_v_ac = 0;
    }
    fh.using_qmatrix = br.flag()?;
    if fh.using_qmatrix {
        fh.qm_y = br.f(4)?;
        fh.qm_u = br.f(4)?;
        fh.qm_v = if !seq.separate_uv_delta_q { fh.qm_u } else { br.f(4)? };
    }
    Ok(())
}

fn segmentation_params(br: &mut BitReader, fh: &mut FrameHeader) -> Result<()> {
    fh.segmentation_enabled = br.flag()?;
    if fh.segmentation_enabled {
        if fh.primary_ref_frame == PRIMARY_REF_NONE {
            fh.segmentation_update_map = true;
            fh.segmentation_temporal_update = false;
            fh.segmentation_update_data = true;
        } else {
            fh.segmentation_update_map = br.flag()?;
            fh.segmentation_temporal_update = if fh.segmentation_update_map { br.flag()? } else { false };
            fh.segmentation_update_data = br.flag()?;
        }
        if fh.segmentation_update_data {
            for i in 0..MAX_SEGMENTS {
                for j in 0..SEG_LVL_MAX {
                    let enabled = br.flag()?;
                    fh.feature_enabled[i][j] = enabled;
                    let mut clipped = 0;
                    if enabled {
                        let bits = Segmentation_Feature_Bits[j] as u32;
                        let limit = Segmentation_Feature_Max[j] as i32;
                        if Segmentation_Feature_Signed[j] == 1 {
                            clipped = br.su(1 + bits)?.clamp(-limit, limit);
                        } else {
                            clipped = (br.f(bits)? as i32).clamp(0, limit);
                        }
                    }
                    fh.feature_data[i][j] = clipped;
                }
            }
        }
    } else {
        fh.feature_enabled = [[false; 8]; 8];
        fh.feature_data = [[0; 8]; 8];
    }
    fh.seg_id_pre_skip = false;
    fh.last_active_seg_id = 0;
    for i in 0..MAX_SEGMENTS {
        for j in 0..SEG_LVL_MAX {
            if fh.feature_enabled[i][j] {
                fh.last_active_seg_id = i;
                if j >= SEG_LVL_REF_FRAME {
                    fh.seg_id_pre_skip = true;
                }
            }
        }
    }
    Ok(())
}

fn loop_filter_params(br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
    if fh.coded_lossless || fh.allow_intrabc {
        fh.loop_filter_level[0] = 0;
        fh.loop_filter_level[1] = 0;
        fh.loop_filter_ref_deltas = [1, 0, 0, 0, -1, 0, -1, -1];
        fh.loop_filter_mode_deltas = [0, 0];
        return Ok(());
    }
    fh.loop_filter_level[0] = br.f(6)?;
    fh.loop_filter_level[1] = br.f(6)?;
    if seq.num_planes > 1 && (fh.loop_filter_level[0] != 0 || fh.loop_filter_level[1] != 0) {
        fh.loop_filter_level[2] = br.f(6)?;
        fh.loop_filter_level[3] = br.f(6)?;
    }
    fh.loop_filter_sharpness = br.f(3)?;
    fh.loop_filter_delta_enabled = br.flag()?;
    if fh.loop_filter_delta_enabled {
        let update = br.flag()?;
        if update {
            for i in 0..TOTAL_REFS_PER_FRAME {
                if br.flag()? {
                    fh.loop_filter_ref_deltas[i] = br.su(7)?;
                }
            }
            for i in 0..2 {
                if br.flag()? {
                    fh.loop_filter_mode_deltas[i] = br.su(7)?;
                }
            }
        }
    }
    Ok(())
}

fn cdef_params(br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
    if fh.coded_lossless || fh.allow_intrabc || !seq.enable_cdef {
        fh.cdef_bits = 0;
        fh.cdef_y_pri_strength[0] = 0;
        fh.cdef_y_sec_strength[0] = 0;
        fh.cdef_uv_pri_strength[0] = 0;
        fh.cdef_uv_sec_strength[0] = 0;
        fh.cdef_damping = 3;
        return Ok(());
    }
    fh.cdef_damping = br.f(2)? + 3;
    fh.cdef_bits = br.f(2)?;
    for i in 0..(1 << fh.cdef_bits) {
        fh.cdef_y_pri_strength[i] = br.f(4)?;
        fh.cdef_y_sec_strength[i] = br.f(2)?;
        if fh.cdef_y_sec_strength[i] == 3 {
            fh.cdef_y_sec_strength[i] += 1;
        }
        if seq.num_planes > 1 {
            fh.cdef_uv_pri_strength[i] = br.f(4)?;
            fh.cdef_uv_sec_strength[i] = br.f(2)?;
            if fh.cdef_uv_sec_strength[i] == 3 {
                fh.cdef_uv_sec_strength[i] += 1;
            }
        }
    }
    Ok(())
}

fn lr_params(br: &mut BitReader, seq: &SequenceHeader, fh: &mut FrameHeader) -> Result<()> {
    if fh.all_lossless || fh.allow_intrabc || !seq.enable_restoration {
        fh.frame_restoration_type = [RESTORE_NONE as u8; 3];
        fh.uses_lr = false;
        return Ok(());
    }
    fh.uses_lr = false;
    let mut uses_chroma_lr = false;
    for i in 0..seq.num_planes {
        let lr_type = br.f(2)? as usize;
        fh.frame_restoration_type[i] = Remap_Lr_Type[lr_type];
        if fh.frame_restoration_type[i] != RESTORE_NONE as u8 {
            fh.uses_lr = true;
            if i > 0 {
                uses_chroma_lr = true;
            }
        }
    }
    if fh.uses_lr {
        let mut lr_unit_shift = br.f(1)?;
        if seq.use_128x128_superblock {
            lr_unit_shift += 1;
        } else if lr_unit_shift != 0 {
            lr_unit_shift += br.f(1)?;
        }
        fh.loop_restoration_size[0] = RESTORATION_TILESIZE_MAX >> (2 - lr_unit_shift);
        let lr_uv_shift =
            if seq.subsampling_x != 0 && seq.subsampling_y != 0 && uses_chroma_lr { br.f(1)? } else { 0 };
        fh.loop_restoration_size[1] = fh.loop_restoration_size[0] >> lr_uv_shift;
        fh.loop_restoration_size[2] = fh.loop_restoration_size[0] >> lr_uv_shift;
    }
    Ok(())
}

fn global_motion_params(br: &mut BitReader, fh: &mut FrameHeader) -> Result<()> {
    for r in LAST_FRAME..=ALTREF_FRAME {
        fh.gm_type[r] = IDENTITY as u8;
        for i in 0..6 {
            fh.gm_params[r][i] = if i % 3 == 2 { 1 << WARPEDMODEL_PREC_BITS } else { 0 };
        }
    }
    if fh.frame_is_intra {
        return Ok(());
    }
    for r in LAST_FRAME..=ALTREF_FRAME {
        let typ = if br.flag()? {
            if br.flag()? {
                ROTZOOM
            } else if br.flag()? {
                TRANSLATION
            } else {
                AFFINE
            }
        } else {
            IDENTITY
        };
        fh.gm_type[r] = typ as u8;
        if typ >= ROTZOOM {
            read_global_param(br, fh, typ, r, 2)?;
            read_global_param(br, fh, typ, r, 3)?;
            if typ == AFFINE {
                read_global_param(br, fh, typ, r, 4)?;
                read_global_param(br, fh, typ, r, 5)?;
            } else {
                fh.gm_params[r][4] = -fh.gm_params[r][3];
                fh.gm_params[r][5] = fh.gm_params[r][2];
            }
        }
        if typ >= TRANSLATION {
            read_global_param(br, fh, typ, r, 0)?;
            read_global_param(br, fh, typ, r, 1)?;
        }
    }
    Ok(())
}

fn read_global_param(br: &mut BitReader, fh: &mut FrameHeader, typ: usize, r: usize, idx: usize) -> Result<()> {
    let mut abs_bits = GM_ABS_ALPHA_BITS as i32;
    let mut prec_bits = GM_ALPHA_PREC_BITS as i32;
    if idx < 2 {
        if typ == TRANSLATION {
            let hp = !fh.allow_high_precision_mv as i32;
            abs_bits = GM_ABS_TRANS_ONLY_BITS as i32 - hp;
            prec_bits = GM_TRANS_ONLY_PREC_BITS as i32 - hp;
        } else {
            abs_bits = GM_ABS_TRANS_BITS as i32;
            prec_bits = GM_TRANS_PREC_BITS as i32;
        }
    }
    let prec_diff = WARPEDMODEL_PREC_BITS as i32 - prec_bits;
    let round = if idx % 3 == 2 { 1 << WARPEDMODEL_PREC_BITS } else { 0 };
    let sub = if idx % 3 == 2 { 1 << prec_bits } else { 0 };
    let mx = 1 << abs_bits;
    let rr = (fh.prev_gm_params[r][idx] >> prec_diff) - sub;
    fh.gm_params[r][idx] = (decode_signed_subexp_with_ref(br, -mx, mx + 1, rr)? << prec_diff) + round;
    Ok(())
}
