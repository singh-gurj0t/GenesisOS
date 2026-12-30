//! The adaptive CDFs a frame (and each tile) carries: every array named in
//! the semantics of init_non_coeff_cdfs and init_coeff_cdfs (section 6.8.2),
//! in the specification's layout, initialised from its default tables.

use crate::tables::*;

/// Visits every CDF in a (nested) array.
pub trait Cdfs {
    /// Sets each CDF's adaptation counter (its last entry) to 0.
    fn clear_counts(&mut self);
}

impl<const N: usize> Cdfs for [u16; N] {
    fn clear_counts(&mut self) {
        self[N - 1] = 0;
    }
}

impl<T: Cdfs, const M: usize> Cdfs for [T; M] {
    fn clear_counts(&mut self) {
        for x in self.iter_mut() {
            x.clear_counts();
        }
    }
}

macro_rules! cdf_context {
    ($($field:ident: $ty:ty,)*) => {
        #[derive(Clone)]
        pub struct CdfContext {
            $(pub $field: $ty,)*
        }

        impl CdfContext {
            /// load_cdfs' last step: every counter back to 0.
            pub fn clear_counts(&mut self) {
                $(self.$field.clear_counts();)*
            }
        }
    };
}

cdf_context! {
    intra_frame_y_mode: [[[u16; 14]; 5]; 5],
    y_mode: [[u16; 14]; 4],
    uv_mode_cfl_not_allowed: [[u16; 14]; 13],
    uv_mode_cfl_allowed: [[u16; 15]; 13],
    angle_delta: [[u16; 8]; 8],
    intrabc: [u16; 3],
    partition_w8: [[u16; 5]; 4],
    partition_w16: [[u16; 11]; 4],
    partition_w32: [[u16; 11]; 4],
    partition_w64: [[u16; 11]; 4],
    partition_w128: [[u16; 9]; 4],
    segment_id: [[u16; 9]; 3],
    segment_id_predicted: [[u16; 3]; 3],
    tx_8x8: [[u16; 3]; 3],
    tx_16x16: [[u16; 4]; 3],
    tx_32x32: [[u16; 4]; 3],
    tx_64x64: [[u16; 4]; 3],
    txfm_split: [[u16; 3]; 21],
    filter_intra_mode: [u16; 6],
    filter_intra: [[u16; 3]; 22],
    interp_filter: [[u16; 4]; 16],
    motion_mode: [[u16; 4]; 22],
    new_mv: [[u16; 3]; 6],
    zero_mv: [[u16; 3]; 2],
    ref_mv: [[u16; 3]; 6],
    compound_mode: [[u16; 9]; 8],
    drl_mode: [[u16; 3]; 3],
    is_inter: [[u16; 3]; 4],
    comp_mode: [[u16; 3]; 5],
    skip_mode: [[u16; 3]; 3],
    skip: [[u16; 3]; 3],
    comp_ref: [[[u16; 3]; 3]; 3],
    comp_bwd_ref: [[[u16; 3]; 2]; 3],
    single_ref: [[[u16; 3]; 6]; 3],
    mv_joint: [[u16; 5]; 2],
    mv_class: [[[u16; 12]; 2]; 2],
    mv_class0_bit: [[[u16; 3]; 2]; 2],
    mv_fr: [[[u16; 5]; 2]; 2],
    mv_class0_fr: [[[[u16; 5]; 2]; 2]; 2],
    mv_class0_hp: [[[u16; 3]; 2]; 2],
    mv_sign: [[[u16; 3]; 2]; 2],
    mv_bit: [[[[u16; 3]; 10]; 2]; 2],
    mv_hp: [[[u16; 3]; 2]; 2],
    palette_y_mode: [[[u16; 3]; 3]; 7],
    palette_uv_mode: [[u16; 3]; 2],
    palette_y_size: [[u16; 8]; 7],
    palette_uv_size: [[u16; 8]; 7],
    palette_2_y: [[u16; 3]; 5],
    palette_3_y: [[u16; 4]; 5],
    palette_4_y: [[u16; 5]; 5],
    palette_5_y: [[u16; 6]; 5],
    palette_6_y: [[u16; 7]; 5],
    palette_7_y: [[u16; 8]; 5],
    palette_8_y: [[u16; 9]; 5],
    palette_2_uv: [[u16; 3]; 5],
    palette_3_uv: [[u16; 4]; 5],
    palette_4_uv: [[u16; 5]; 5],
    palette_5_uv: [[u16; 6]; 5],
    palette_6_uv: [[u16; 7]; 5],
    palette_7_uv: [[u16; 8]; 5],
    palette_8_uv: [[u16; 9]; 5],
    delta_q: [u16; 5],
    delta_lf: [u16; 5],
    delta_lf_multi: [[u16; 5]; 4],
    intra_tx_type_set1: [[[u16; 8]; 13]; 2],
    intra_tx_type_set2: [[[u16; 6]; 13]; 3],
    inter_tx_type_set1: [[u16; 17]; 2],
    inter_tx_type_set2: [u16; 13],
    inter_tx_type_set3: [[u16; 3]; 4],
    use_obmc: [[u16; 3]; 22],
    inter_intra: [[u16; 3]; 3],
    comp_ref_type: [[u16; 3]; 5],
    cfl_sign: [u16; 9],
    uni_comp_ref: [[[u16; 3]; 3]; 3],
    wedge_inter_intra: [[u16; 3]; 22],
    comp_group_idx: [[u16; 3]; 6],
    compound_idx: [[u16; 3]; 6],
    compound_type: [[u16; 3]; 22],
    inter_intra_mode: [[u16; 5]; 3],
    wedge_index: [[u16; 17]; 22],
    cfl_alpha: [[u16; 17]; 6],
    use_wiener: [u16; 3],
    use_sgrproj: [u16; 3],
    restoration_type: [u16; 4],
    txb_skip: [[[u16; 3]; 13]; 5],
    eob_pt_16: [[[u16; 6]; 2]; 2],
    eob_pt_32: [[[u16; 7]; 2]; 2],
    eob_pt_64: [[[u16; 8]; 2]; 2],
    eob_pt_128: [[[u16; 9]; 2]; 2],
    eob_pt_256: [[[u16; 10]; 2]; 2],
    eob_pt_512: [[u16; 11]; 2],
    eob_pt_1024: [[u16; 12]; 2],
    eob_extra: [[[[u16; 3]; 9]; 2]; 5],
    dc_sign: [[[u16; 3]; 3]; 2],
    coeff_base_eob: [[[[u16; 4]; 4]; 2]; 5],
    coeff_base: [[[[u16; 5]; 42]; 2]; 5],
    coeff_br: [[[[u16; 5]; 21]; 2]; 5],
}

impl CdfContext {
    /// init_non_coeff_cdfs( ) and init_coeff_cdfs( ) for `base_q_idx`.
    pub fn new(base_q_idx: u32) -> CdfContext {
        let q = coeff_cdf_q_ctx(base_q_idx);
        CdfContext {
            intra_frame_y_mode: Default_Intra_Frame_Y_Mode_Cdf,
            y_mode: Default_Y_Mode_Cdf,
            uv_mode_cfl_not_allowed: Default_Uv_Mode_Cfl_Not_Allowed_Cdf,
            uv_mode_cfl_allowed: Default_Uv_Mode_Cfl_Allowed_Cdf,
            angle_delta: Default_Angle_Delta_Cdf,
            intrabc: Default_Intrabc_Cdf,
            partition_w8: Default_Partition_W8_Cdf,
            partition_w16: Default_Partition_W16_Cdf,
            partition_w32: Default_Partition_W32_Cdf,
            partition_w64: Default_Partition_W64_Cdf,
            partition_w128: Default_Partition_W128_Cdf,
            segment_id: Default_Segment_Id_Cdf,
            segment_id_predicted: Default_Segment_Id_Predicted_Cdf,
            tx_8x8: Default_Tx_8x8_Cdf,
            tx_16x16: Default_Tx_16x16_Cdf,
            tx_32x32: Default_Tx_32x32_Cdf,
            tx_64x64: Default_Tx_64x64_Cdf,
            txfm_split: Default_Txfm_Split_Cdf,
            filter_intra_mode: Default_Filter_Intra_Mode_Cdf,
            filter_intra: Default_Filter_Intra_Cdf,
            interp_filter: Default_Interp_Filter_Cdf,
            motion_mode: Default_Motion_Mode_Cdf,
            new_mv: Default_New_Mv_Cdf,
            zero_mv: Default_Zero_Mv_Cdf,
            ref_mv: Default_Ref_Mv_Cdf,
            compound_mode: Default_Compound_Mode_Cdf,
            drl_mode: Default_Drl_Mode_Cdf,
            is_inter: Default_Is_Inter_Cdf,
            comp_mode: Default_Comp_Mode_Cdf,
            skip_mode: Default_Skip_Mode_Cdf,
            skip: Default_Skip_Cdf,
            comp_ref: Default_Comp_Ref_Cdf,
            comp_bwd_ref: Default_Comp_Bwd_Ref_Cdf,
            single_ref: Default_Single_Ref_Cdf,
            mv_joint: [Default_Mv_Joint_Cdf; 2],
            mv_class: [Default_Mv_Class_Cdf; 2],
            mv_class0_bit: [[Default_Mv_Class0_Bit_Cdf; 2]; 2],
            mv_fr: [Default_Mv_Fr_Cdf; 2],
            mv_class0_fr: [Default_Mv_Class0_Fr_Cdf; 2],
            mv_class0_hp: [[Default_Mv_Class0_Hp_Cdf; 2]; 2],
            mv_sign: [[Default_Mv_Sign_Cdf; 2]; 2],
            mv_bit: [[Default_Mv_Bit_Cdf; 2]; 2],
            mv_hp: [[Default_Mv_Hp_Cdf; 2]; 2],
            palette_y_mode: Default_Palette_Y_Mode_Cdf,
            palette_uv_mode: Default_Palette_Uv_Mode_Cdf,
            palette_y_size: Default_Palette_Y_Size_Cdf,
            palette_uv_size: Default_Palette_Uv_Size_Cdf,
            palette_2_y: Default_Palette_Size_2_Y_Color_Cdf,
            palette_3_y: Default_Palette_Size_3_Y_Color_Cdf,
            palette_4_y: Default_Palette_Size_4_Y_Color_Cdf,
            palette_5_y: Default_Palette_Size_5_Y_Color_Cdf,
            palette_6_y: Default_Palette_Size_6_Y_Color_Cdf,
            palette_7_y: Default_Palette_Size_7_Y_Color_Cdf,
            palette_8_y: Default_Palette_Size_8_Y_Color_Cdf,
            palette_2_uv: Default_Palette_Size_2_Uv_Color_Cdf,
            palette_3_uv: Default_Palette_Size_3_Uv_Color_Cdf,
            palette_4_uv: Default_Palette_Size_4_Uv_Color_Cdf,
            palette_5_uv: Default_Palette_Size_5_Uv_Color_Cdf,
            palette_6_uv: Default_Palette_Size_6_Uv_Color_Cdf,
            palette_7_uv: Default_Palette_Size_7_Uv_Color_Cdf,
            palette_8_uv: Default_Palette_Size_8_Uv_Color_Cdf,
            delta_q: Default_Delta_Q_Cdf,
            delta_lf: Default_Delta_Lf_Cdf,
            delta_lf_multi: [Default_Delta_Lf_Cdf; 4],
            intra_tx_type_set1: Default_Intra_Tx_Type_Set1_Cdf,
            intra_tx_type_set2: Default_Intra_Tx_Type_Set2_Cdf,
            inter_tx_type_set1: Default_Inter_Tx_Type_Set1_Cdf,
            inter_tx_type_set2: Default_Inter_Tx_Type_Set2_Cdf,
            inter_tx_type_set3: Default_Inter_Tx_Type_Set3_Cdf,
            use_obmc: Default_Use_Obmc_Cdf,
            inter_intra: Default_Inter_Intra_Cdf,
            comp_ref_type: Default_Comp_Ref_Type_Cdf,
            cfl_sign: Default_Cfl_Sign_Cdf,
            uni_comp_ref: Default_Uni_Comp_Ref_Cdf,
            wedge_inter_intra: Default_Wedge_Inter_Intra_Cdf,
            comp_group_idx: Default_Comp_Group_Idx_Cdf,
            compound_idx: Default_Compound_Idx_Cdf,
            compound_type: Default_Compound_Type_Cdf,
            inter_intra_mode: Default_Inter_Intra_Mode_Cdf,
            wedge_index: Default_Wedge_Index_Cdf,
            cfl_alpha: Default_Cfl_Alpha_Cdf,
            use_wiener: Default_Use_Wiener_Cdf,
            use_sgrproj: Default_Use_Sgrproj_Cdf,
            restoration_type: Default_Restoration_Type_Cdf,
            txb_skip: Default_Txb_Skip_Cdf[q],
            eob_pt_16: Default_Eob_Pt_16_Cdf[q],
            eob_pt_32: Default_Eob_Pt_32_Cdf[q],
            eob_pt_64: Default_Eob_Pt_64_Cdf[q],
            eob_pt_128: Default_Eob_Pt_128_Cdf[q],
            eob_pt_256: Default_Eob_Pt_256_Cdf[q],
            eob_pt_512: Default_Eob_Pt_512_Cdf[q],
            eob_pt_1024: Default_Eob_Pt_1024_Cdf[q],
            eob_extra: Default_Eob_Extra_Cdf[q],
            dc_sign: Default_Dc_Sign_Cdf[q],
            coeff_base_eob: Default_Coeff_Base_Eob_Cdf[q],
            coeff_base: Default_Coeff_Base_Cdf[q],
            coeff_br: Default_Coeff_Br_Cdf[q],
        }
    }
}

fn coeff_cdf_q_ctx(base_q_idx: u32) -> usize {
    if base_q_idx <= 20 {
        0
    } else if base_q_idx <= 60 {
        1
    } else if base_q_idx <= 120 {
        2
    } else {
        3
    }
}
