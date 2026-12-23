//! VP9's probabilities ("frame contexts"), the symbol counts a frame keeps
//! while it decodes, and the end-of-frame adaptation that blends the two.

use super::tables::*;

#[derive(Clone, Copy, Default)]
pub struct MvComponentProbs {
    pub sign: u8,
    pub classes: [u8; 10],
    pub class0: [u8; 1],
    pub bits: [u8; 10],
    pub class0_fp: [[u8; 3]; 2],
    pub fp: [u8; 3],
    pub class0_hp: u8,
    pub hp: u8,
}

/// Coefficient probabilities: [tx size][plane type][intra/inter][band]
/// [context][node].
pub type CoefProbs = [[[[[[u8; 3]; 6]; 6]; 2]; 2]; 4];

#[derive(Clone)]
pub struct FrameContext {
    pub tx8: [[u8; 1]; 2],
    pub tx16: [[u8; 2]; 2],
    pub tx32: [[u8; 3]; 2],
    pub coef: CoefProbs,
    pub skip: [u8; 3],
    pub inter_mode: [[u8; 3]; 7],
    pub interp_filter: [[u8; 2]; 4],
    pub is_inter: [u8; 4],
    pub comp_inter: [u8; 5],
    pub single_ref: [[u8; 2]; 5],
    pub comp_ref: [u8; 5],
    pub y_mode: [[u8; 9]; 4],
    pub uv_mode: [[u8; 9]; 10],
    pub partition: [[u8; 3]; 16],
    pub mv_joints: [u8; 3],
    pub mv: [MvComponentProbs; 2],
}

impl FrameContext {
    /// The defaults every keyframe (and error-resilient frame) starts from.
    pub fn defaults() -> FrameContext {
        let mv = |k: usize| MvComponentProbs {
            sign: [DEFAULT_MV_SIGN_0, DEFAULT_MV_SIGN_1][k],
            classes: [DEFAULT_MV_CLASSES_0, DEFAULT_MV_CLASSES_1][k],
            class0: [DEFAULT_MV_CLASS0_0, DEFAULT_MV_CLASS0_1][k],
            bits: [DEFAULT_MV_BITS_0, DEFAULT_MV_BITS_1][k],
            class0_fp: [DEFAULT_MV_CLASS0_FP_0, DEFAULT_MV_CLASS0_FP_1][k],
            fp: [DEFAULT_MV_FP_0, DEFAULT_MV_FP_1][k],
            class0_hp: [DEFAULT_MV_CLASS0_HP_0, DEFAULT_MV_CLASS0_HP_1][k],
            hp: [DEFAULT_MV_HP_0, DEFAULT_MV_HP_1][k],
        };
        FrameContext {
            tx8: DEFAULT_TX_PROBS_8X8,
            tx16: DEFAULT_TX_PROBS_16X16,
            tx32: DEFAULT_TX_PROBS_32X32,
            coef: [DEFAULT_COEF_PROBS_4X4, DEFAULT_COEF_PROBS_8X8, DEFAULT_COEF_PROBS_16X16, DEFAULT_COEF_PROBS_32X32],
            skip: DEFAULT_SKIP_PROBS,
            inter_mode: DEFAULT_INTER_MODE_PROBS,
            interp_filter: DEFAULT_SWITCHABLE_INTERP_PROB,
            is_inter: DEFAULT_INTRA_INTER_P,
            comp_inter: DEFAULT_COMP_INTER_P,
            single_ref: DEFAULT_SINGLE_REF_P,
            comp_ref: DEFAULT_COMP_REF_P,
            y_mode: DEFAULT_IF_Y_PROBS,
            uv_mode: DEFAULT_IF_UV_PROBS,
            partition: DEFAULT_PARTITION_PROBS,
            mv_joints: DEFAULT_MV_JOINTS,
            mv: [mv(0), mv(1)],
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct MvComponentCounts {
    pub sign: [u32; 2],
    pub classes: [u32; 11],
    pub class0: [u32; 2],
    pub bits: [[u32; 2]; 10],
    pub class0_fp: [[u32; 4]; 2],
    pub fp: [u32; 4],
    pub class0_hp: [u32; 2],
    pub hp: [u32; 2],
}

/// How often each symbol was decoded in a frame. Coefficient tokens are
/// counted as ZERO, ONE, TWO (two or more) and EOB.
#[derive(Clone)]
pub struct Counts {
    pub coef: [[[[[[u32; 4]; 6]; 6]; 2]; 2]; 4],
    pub eob_branch: [[[[[u32; 6]; 6]; 2]; 2]; 4],
    pub skip: [[u32; 2]; 3],
    pub tx8: [[u32; 2]; 2],
    pub tx16: [[u32; 3]; 2],
    pub tx32: [[u32; 4]; 2],
    pub inter_mode: [[u32; 4]; 7],
    pub interp_filter: [[u32; 3]; 4],
    pub is_inter: [[u32; 2]; 4],
    pub comp_inter: [[u32; 2]; 5],
    pub single_ref: [[[u32; 2]; 2]; 5],
    pub comp_ref: [[u32; 2]; 5],
    pub y_mode: [[u32; 10]; 4],
    pub uv_mode: [[u32; 10]; 10],
    pub partition: [[u32; 4]; 16],
    pub mv_joints: [u32; 4],
    pub mv: [MvComponentCounts; 2],
}

impl Counts {
    pub fn new() -> Counts {
        Counts {
            coef: [[[[[[0; 4]; 6]; 6]; 2]; 2]; 4],
            eob_branch: [[[[[0; 6]; 6]; 2]; 2]; 4],
            skip: [[0; 2]; 3],
            tx8: [[0; 2]; 2],
            tx16: [[0; 3]; 2],
            tx32: [[0; 4]; 2],
            inter_mode: [[0; 4]; 7],
            interp_filter: [[0; 3]; 4],
            is_inter: [[0; 2]; 4],
            comp_inter: [[0; 2]; 5],
            single_ref: [[[0; 2]; 2]; 5],
            comp_ref: [[0; 2]; 5],
            y_mode: [[0; 10]; 4],
            uv_mode: [[0; 10]; 10],
            partition: [[0; 4]; 16],
            mv_joints: [0; 4],
            mv: [MvComponentCounts::default(); 2],
        }
    }

    /// Adds another tile's counts (for decoding tiles in parallel).
    #[allow(dead_code)]
    pub fn add(&mut self, o: &Counts) {
        fn add<const N: usize>(a: &mut [u32; N], b: &[u32; N]) {
            for (x, y) in a.iter_mut().zip(b) {
                *x += y;
            }
        }
        for t in 0..4 {
            for p in 0..2 {
                for r in 0..2 {
                    for b in 0..6 {
                        add(&mut self.eob_branch[t][p][r][b], &o.eob_branch[t][p][r][b]);
                        for c in 0..6 {
                            add(&mut self.coef[t][p][r][b][c], &o.coef[t][p][r][b][c]);
                        }
                    }
                }
            }
        }
        for i in 0..3 {
            add(&mut self.skip[i], &o.skip[i]);
        }
        for i in 0..2 {
            add(&mut self.tx8[i], &o.tx8[i]);
            add(&mut self.tx16[i], &o.tx16[i]);
            add(&mut self.tx32[i], &o.tx32[i]);
        }
        for i in 0..7 {
            add(&mut self.inter_mode[i], &o.inter_mode[i]);
        }
        for i in 0..4 {
            add(&mut self.interp_filter[i], &o.interp_filter[i]);
            add(&mut self.is_inter[i], &o.is_inter[i]);
            add(&mut self.y_mode[i], &o.y_mode[i]);
        }
        for i in 0..5 {
            add(&mut self.comp_inter[i], &o.comp_inter[i]);
            add(&mut self.comp_ref[i], &o.comp_ref[i]);
            add(&mut self.single_ref[i][0], &o.single_ref[i][0]);
            add(&mut self.single_ref[i][1], &o.single_ref[i][1]);
        }
        for i in 0..10 {
            add(&mut self.uv_mode[i], &o.uv_mode[i]);
        }
        for i in 0..16 {
            add(&mut self.partition[i], &o.partition[i]);
        }
        add(&mut self.mv_joints, &o.mv_joints);
        for k in 0..2 {
            let (a, b) = (&mut self.mv[k], &o.mv[k]);
            add(&mut a.sign, &b.sign);
            add(&mut a.classes, &b.classes);
            add(&mut a.class0, &b.class0);
            for i in 0..10 {
                add(&mut a.bits[i], &b.bits[i]);
            }
            add(&mut a.class0_fp[0], &b.class0_fp[0]);
            add(&mut a.class0_fp[1], &b.class0_fp[1]);
            add(&mut a.fp, &b.fp);
            add(&mut a.class0_hp, &b.class0_hp);
            add(&mut a.hp, &b.hp);
        }
    }
}

fn get_prob(num: u32, den: u32) -> u8 {
    let p = ((num as u64 * 256 + (den >> 1) as u64) / den as u64) as i64;
    p.clamp(1, 255) as u8
}

fn get_binary_prob(n0: u32, n1: u32) -> u8 {
    let den = n0 + n1;
    if den == 0 { 128 } else { get_prob(n0, den) }
}

fn weighted_prob(a: u32, b: u32, factor: u32) -> u8 {
    ((a * (256 - factor) + b * factor + 128) >> 8) as u8
}

fn merge_probs(pre: u8, ct: [u32; 2], count_sat: u32, max_update_factor: u32) -> u8 {
    let prob = get_binary_prob(ct[0], ct[1]);
    let count = (ct[0] + ct[1]).min(count_sat);
    let factor = max_update_factor * count / count_sat;
    weighted_prob(pre as u32, prob as u32, factor)
}

/// MODE_MV_MAX_UPDATE_FACTOR (128) * count / MODE_MV_COUNT_SAT (20).
const COUNT_TO_UPDATE_FACTOR: [u32; 21] =
    [0, 6, 12, 19, 25, 32, 38, 44, 51, 57, 64, 70, 76, 83, 89, 96, 102, 108, 115, 121, 128];

pub fn mode_mv_merge(pre: u8, ct: [u32; 2]) -> u8 {
    let den = ct[0] + ct[1];
    if den == 0 {
        return pre;
    }
    let factor = COUNT_TO_UPDATE_FACTOR[den.min(20) as usize];
    weighted_prob(pre as u32, get_prob(ct[0], den) as u32, factor)
}

/// Adapts the probabilities of a tree from the counts of its leaves.
fn merge_tree(tree: &[i8], pre: &[u8], counts: &[u32], out: &mut [u8]) {
    fn walk(i: usize, tree: &[i8], pre: &[u8], counts: &[u32], out: &mut [u8]) -> u32 {
        let side = |n: i8, out: &mut [u8]| {
            if n <= 0 { counts[(-(n as i32)) as usize] } else { walk(n as usize, tree, pre, counts, out) }
        };
        let left = side(tree[i], out);
        let right = side(tree[i + 1], out);
        out[i >> 1] = mode_mv_merge(pre[i >> 1], [left, right]);
        left + right
    }
    walk(0, tree, pre, counts, out);
}

/// Adapts the coefficient probabilities after a frame.
pub fn adapt_coef(fc: &mut FrameContext, pre: &FrameContext, counts: &Counts, intra_only: bool, last_was_key: bool) {
    let (count_sat, update_factor) = if intra_only {
        (24, 112)
    } else if last_was_key {
        (24, 128)
    } else {
        (24, 112)
    };
    for t in 0..4 {
        for i in 0..2 {
            for j in 0..2 {
                for k in 0..6 {
                    for l in 0..if k == 0 { 3 } else { 6 } {
                        let c = &counts.coef[t][i][j][k][l];
                        let (n0, n1, n2, neob) = (c[0], c[1], c[2], c[3]);
                        let eob = counts.eob_branch[t][i][j][k][l];
                        let branch = [[neob, eob.wrapping_sub(neob)], [n0, n1 + n2], [n1, n2]];
                        for m in 0..3 {
                            fc.coef[t][i][j][k][l][m] =
                                merge_probs(pre.coef[t][i][j][k][l][m], branch[m], count_sat, update_factor);
                        }
                    }
                }
            }
        }
    }
}

/// Adapts the mode probabilities after an inter frame.
pub fn adapt_modes(
    fc: &mut FrameContext,
    pre: &FrameContext,
    counts: &Counts,
    switchable_filter: bool,
    tx_select: bool,
) {
    for i in 0..4 {
        fc.is_inter[i] = mode_mv_merge(pre.is_inter[i], counts.is_inter[i]);
    }
    for i in 0..5 {
        fc.comp_inter[i] = mode_mv_merge(pre.comp_inter[i], counts.comp_inter[i]);
        fc.comp_ref[i] = mode_mv_merge(pre.comp_ref[i], counts.comp_ref[i]);
        for j in 0..2 {
            fc.single_ref[i][j] = mode_mv_merge(pre.single_ref[i][j], counts.single_ref[i][j]);
        }
    }
    for i in 0..7 {
        merge_tree(&INTER_MODE_TREE, &pre.inter_mode[i], &counts.inter_mode[i], &mut fc.inter_mode[i]);
    }
    for i in 0..4 {
        merge_tree(&INTRA_MODE_TREE, &pre.y_mode[i], &counts.y_mode[i], &mut fc.y_mode[i]);
    }
    for i in 0..10 {
        merge_tree(&INTRA_MODE_TREE, &pre.uv_mode[i], &counts.uv_mode[i], &mut fc.uv_mode[i]);
    }
    for i in 0..16 {
        merge_tree(&PARTITION_TREE, &pre.partition[i], &counts.partition[i], &mut fc.partition[i]);
    }
    if switchable_filter {
        for i in 0..4 {
            merge_tree(&SWITCHABLE_INTERP_TREE, &pre.interp_filter[i], &counts.interp_filter[i], &mut fc.interp_filter[i]);
        }
    }
    if tx_select {
        for i in 0..2 {
            let c = &counts.tx8[i];
            fc.tx8[i][0] = mode_mv_merge(pre.tx8[i][0], [c[0], c[1]]);
            let c = &counts.tx16[i];
            fc.tx16[i][0] = mode_mv_merge(pre.tx16[i][0], [c[0], c[1] + c[2]]);
            fc.tx16[i][1] = mode_mv_merge(pre.tx16[i][1], [c[1], c[2]]);
            let c = &counts.tx32[i];
            fc.tx32[i][0] = mode_mv_merge(pre.tx32[i][0], [c[0], c[1] + c[2] + c[3]]);
            fc.tx32[i][1] = mode_mv_merge(pre.tx32[i][1], [c[1], c[2] + c[3]]);
            fc.tx32[i][2] = mode_mv_merge(pre.tx32[i][2], [c[2], c[3]]);
        }
    }
    for i in 0..3 {
        fc.skip[i] = mode_mv_merge(pre.skip[i], counts.skip[i]);
    }
}

/// Adapts the motion vector probabilities after an inter frame.
pub fn adapt_mv(fc: &mut FrameContext, pre: &FrameContext, counts: &Counts, allow_hp: bool) {
    merge_tree(&MV_JOINT_TREE, &pre.mv_joints, &counts.mv_joints, &mut fc.mv_joints);
    for i in 0..2 {
        let (comp, p, c) = (&mut fc.mv[i], &pre.mv[i], &counts.mv[i]);
        comp.sign = mode_mv_merge(p.sign, c.sign);
        merge_tree(&MV_CLASS_TREE, &p.classes, &c.classes, &mut comp.classes);
        merge_tree(&MV_CLASS0_TREE, &p.class0, &c.class0, &mut comp.class0);
        for j in 0..10 {
            comp.bits[j] = mode_mv_merge(p.bits[j], c.bits[j]);
        }
        for j in 0..2 {
            merge_tree(&MV_FP_TREE, &p.class0_fp[j], &c.class0_fp[j], &mut comp.class0_fp[j]);
        }
        merge_tree(&MV_FP_TREE, &p.fp, &c.fp, &mut comp.fp);
        if allow_hp {
            comp.class0_hp = mode_mv_merge(p.class0_hp, c.class0_hp);
            comp.hp = mode_mv_merge(p.hp, c.hp);
        }
    }
}
