//! Intra prediction (section 7.11.2), palette prediction (7.11.4) and
//! chroma from luma (7.11.5).

use crate::decode::{is_directional_mode, TileDec, COLOR_MAP_STRIDE};
use crate::tables::*;

/// Offset of index 0 in the AboveRow/LeftCol buffers (they're read from -2).
const O: usize = 16;
const EDGE_LEN: usize = 320;

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

fn sm_weights(log2: usize) -> &'static [u8] {
    match log2 {
        2 => &Sm_Weights_Tx_4x4,
        3 => &Sm_Weights_Tx_8x8,
        4 => &Sm_Weights_Tx_16x16,
        5 => &Sm_Weights_Tx_32x32,
        _ => &Sm_Weights_Tx_64x64,
    }
}

impl TileDec<'_> {
    /// predict_intra( plane, x, y, haveLeft, haveAbove, haveAboveRight,
    /// haveBelowLeft, mode, log2W, log2H ).
    #[allow(clippy::too_many_arguments)]
    pub fn predict_intra(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        have_left: bool,
        have_above: bool,
        have_above_right: bool,
        have_below_left: bool,
        mode: usize,
        log2w: usize,
        log2h: usize,
    ) {
        let bd = self.seq.bit_depth;
        let w = 1usize << log2w;
        let h = 1usize << log2h;
        let (max_x, max_y) = if plane > 0 {
            (((self.fh.mi_cols * MI_SIZE) >> self.seq.subsampling_x) - 1, ((self.fh.mi_rows * MI_SIZE) >> self.seq.subsampling_y) - 1)
        } else {
            (self.fh.mi_cols * MI_SIZE - 1, self.fh.mi_rows * MI_SIZE - 1)
        };
        let mut above = [0i32; EDGE_LEN];
        let mut left = [0i32; EDGE_LEN];
        {
            let p = &self.f.cur.planes[plane];
            let n = w + h;
            if !have_above && have_left {
                let v = p.get(x - 1, y) as i32;
                above[O..O + n].fill(v);
            } else if !have_above && !have_left {
                above[O..O + n].fill((1 << (bd - 1)) - 1);
            } else {
                let above_limit = max_x.min(x + if have_above_right { 2 * w } else { w } - 1);
                let row = p.row(y - 1);
                for i in 0..n {
                    above[O + i] = row[above_limit.min(x + i)] as i32;
                }
            }
            if !have_left && have_above {
                let v = p.get(x, y - 1) as i32;
                left[O..O + n].fill(v);
            } else if !have_left && !have_above {
                left[O..O + n].fill((1 << (bd - 1)) + 1);
            } else {
                let left_limit = max_y.min(y + if have_below_left { 2 * h } else { h } - 1);
                for i in 0..n {
                    left[O + i] = p.get(x - 1, left_limit.min(y + i)) as i32;
                }
            }
            let corner = if have_above && have_left {
                p.get(x - 1, y - 1) as i32
            } else if have_above {
                p.get(x, y - 1) as i32
            } else if have_left {
                p.get(x - 1, y) as i32
            } else {
                1 << (bd - 1)
            };
            above[O - 1] = corner;
            left[O - 1] = corner;
        }
        let mut pred = [0u16; 64 * 64];
        let max = (1i32 << bd) - 1;
        if plane == 0 && self.b.use_filter_intra {
            // Recursive intra prediction.
            let w4 = w >> 2;
            let h2 = h >> 1;
            for i2 in 0..h2 {
                for j4 in 0..w4 {
                    let mut p = [0i32; 7];
                    for (i, pv) in p.iter_mut().enumerate() {
                        *pv = if i < 5 {
                            if i2 == 0 {
                                above[O + (j4 << 2) + i - 1]
                            } else if j4 == 0 && i == 0 {
                                left[O + (i2 << 1) - 1]
                            } else {
                                pred[((i2 << 1) - 1) * w + (j4 << 2) + i - 1] as i32
                            }
                        } else if j4 == 0 {
                            left[O + (i2 << 1) + i - 5]
                        } else {
                            pred[((i2 << 1) + i - 5) * w + (j4 << 2) - 1] as i32
                        };
                    }
                    for i1 in 0..2 {
                        for j1 in 0..4 {
                            let mut pr = 0;
                            for (i, pv) in p.iter().enumerate() {
                                pr += Intra_Filter_Taps[self.b.filter_intra_mode][(i1 << 2) + j1][i] as i32 * pv;
                            }
                            let v = if pr >= 0 {
                                round2(pr, INTRA_FILTER_SCALE_BITS as u32)
                            } else {
                                -round2(-pr, INTRA_FILTER_SCALE_BITS as u32)
                            };
                            pred[((i2 << 1) + i1) * w + (j4 << 2) + j1] = v.clamp(0, max) as u16;
                        }
                    }
                }
            }
        } else if is_directional_mode(mode) {
            self.directional(plane, x, y, have_left, have_above, mode, w, h, max_x, max_y, &mut above, &mut left, &mut pred);
        } else if mode == SMOOTH_PRED {
            let wx = sm_weights(log2w);
            let wy = sm_weights(log2h);
            for i in 0..h {
                for j in 0..w {
                    let s = wy[i] as i32 * above[O + j]
                        + (256 - wy[i] as i32) * left[O + h - 1]
                        + wx[j] as i32 * left[O + i]
                        + (256 - wx[j] as i32) * above[O + w - 1];
                    pred[i * w + j] = round2(s, 9) as u16;
                }
            }
        } else if mode == SMOOTH_V_PRED {
            let wy = sm_weights(log2h);
            for i in 0..h {
                for j in 0..w {
                    let s = wy[i] as i32 * above[O + j] + (256 - wy[i] as i32) * left[O + h - 1];
                    pred[i * w + j] = round2(s, 8) as u16;
                }
            }
        } else if mode == SMOOTH_H_PRED {
            let wx = sm_weights(log2w);
            for i in 0..h {
                for j in 0..w {
                    let s = wx[j] as i32 * left[O + i] + (256 - wx[j] as i32) * above[O + w - 1];
                    pred[i * w + j] = round2(s, 8) as u16;
                }
            }
        } else if mode == DC_PRED {
            let v = if have_left && have_above {
                let mut sum = 0i32;
                for k in 0..h {
                    sum += left[O + k];
                }
                for k in 0..w {
                    sum += above[O + k];
                }
                sum += ((w + h) >> 1) as i32;
                sum / (w + h) as i32
            } else if have_left {
                let mut sum = 0i32;
                for k in 0..h {
                    sum += left[O + k];
                }
                ((sum + (h >> 1) as i32) >> log2h).clamp(0, max)
            } else if have_above {
                let mut sum = 0i32;
                for k in 0..w {
                    sum += above[O + k];
                }
                ((sum + (w >> 1) as i32) >> log2w).clamp(0, max)
            } else {
                1 << (bd - 1)
            };
            pred[..w * h].fill(v as u16);
        } else {
            // PAETH_PRED
            let tl = above[O - 1];
            for i in 0..h {
                for j in 0..w {
                    let base = above[O + j] + left[O + i] - tl;
                    let p_left = (base - left[O + i]).abs();
                    let p_top = (base - above[O + j]).abs();
                    let p_top_left = (base - tl).abs();
                    pred[i * w + j] = if p_left <= p_top && p_left <= p_top_left {
                        left[O + i]
                    } else if p_top <= p_top_left {
                        above[O + j]
                    } else {
                        tl
                    } as u16;
                }
            }
        }
        let p = &mut self.f.cur.planes[plane];
        for i in 0..h {
            let row = p.row_mut(y + i);
            row[x..x + w].copy_from_slice(&pred[i * w..i * w + w]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn directional(
        &self,
        plane: usize,
        x: usize,
        y: usize,
        have_left: bool,
        have_above: bool,
        mode: usize,
        w: usize,
        h: usize,
        max_x: usize,
        max_y: usize,
        above: &mut [i32; EDGE_LEN],
        left: &mut [i32; EDGE_LEN],
        pred: &mut [u16; 64 * 64],
    ) {
        let bd = self.seq.bit_depth;
        let max = (1i32 << bd) - 1;
        let angle_delta = if plane == 0 { self.b.angle_delta_y } else { self.b.angle_delta_uv };
        let p_angle = Mode_To_Angle[mode] as i32 + angle_delta * ANGLE_STEP as i32;
        let mut upsample_above = 0u32;
        let mut upsample_left = 0u32;
        if self.seq.enable_intra_edge_filter {
            if p_angle != 90 && p_angle != 180 {
                if p_angle > 90 && p_angle < 180 && (w + h) >= 24 {
                    // Filter corner.
                    let s = left[O] * 5 + above[O - 1] * 6 + above[O] * 5;
                    let v = round2(s, 4);
                    left[O - 1] = v;
                    above[O - 1] = v;
                }
                let filter_type = self.get_filter_type(plane);
                if have_above {
                    let strength = edge_filter_strength(w, h, filter_type, p_angle - 90);
                    let num_px = w.min(max_x - x + 1) + if p_angle < 90 { h } else { 0 } + 1;
                    edge_filter(above, num_px, strength);
                }
                if have_left {
                    let strength = edge_filter_strength(w, h, filter_type, p_angle - 180);
                    let num_px = h.min(max_y - y + 1) + if p_angle > 180 { w } else { 0 } + 1;
                    edge_filter(left, num_px, strength);
                }
            }
            let filter_type = self.get_filter_type(plane);
            upsample_above = use_upsample(w, h, filter_type, p_angle - 90) as u32;
            let num_px = w + if p_angle < 90 { h } else { 0 };
            if upsample_above != 0 {
                edge_upsample(above, num_px, max);
            }
            upsample_left = use_upsample(w, h, filter_type, p_angle - 180) as u32;
            let num_px = h + if p_angle > 180 { w } else { 0 };
            if upsample_left != 0 {
                edge_upsample(left, num_px, max);
            }
        }
        let dx = if p_angle < 90 {
            Dr_Intra_Derivative[p_angle as usize] as i32
        } else if p_angle > 90 && p_angle < 180 {
            Dr_Intra_Derivative[(180 - p_angle) as usize] as i32
        } else {
            0
        };
        let dy = if p_angle > 90 && p_angle < 180 {
            Dr_Intra_Derivative[(p_angle - 90) as usize] as i32
        } else if p_angle > 180 {
            Dr_Intra_Derivative[(270 - p_angle) as usize] as i32
        } else {
            0
        };
        let at = |buf: &[i32; EDGE_LEN], i: i32| buf[(O as i32 + i) as usize];
        if p_angle < 90 {
            let max_base_x = ((w + h - 1) << upsample_above) as i32;
            for i in 0..h {
                let idx = (i as i32 + 1) * dx;
                let shift = ((idx << upsample_above) >> 1) & 0x1f;
                for j in 0..w {
                    let base = (idx >> (6 - upsample_above)) + ((j as i32) << upsample_above);
                    pred[i * w + j] = if base < max_base_x {
                        round2(at(above, base) * (32 - shift) + at(above, base + 1) * shift, 5)
                    } else {
                        at(above, max_base_x)
                    } as u16;
                }
            }
        } else if p_angle > 90 && p_angle < 180 {
            for i in 0..h {
                for j in 0..w {
                    let idx = ((j as i32) << 6) - (i as i32 + 1) * dx;
                    let base = idx >> (6 - upsample_above);
                    pred[i * w + j] = if base >= -(1 << upsample_above) {
                        let shift = ((idx << upsample_above) >> 1) & 0x1f;
                        round2(at(above, base) * (32 - shift) + at(above, base + 1) * shift, 5)
                    } else {
                        let idx = ((i as i32) << 6) - (j as i32 + 1) * dy;
                        let base = idx >> (6 - upsample_left);
                        let shift = ((idx << upsample_left) >> 1) & 0x1f;
                        round2(at(left, base) * (32 - shift) + at(left, base + 1) * shift, 5)
                    } as u16;
                }
            }
        } else if p_angle > 180 {
            for j in 0..w {
                let idx = (j as i32 + 1) * dy;
                let shift = ((idx << upsample_left) >> 1) & 0x1f;
                for i in 0..h {
                    let base = (idx >> (6 - upsample_left)) + ((i as i32) << upsample_left);
                    pred[i * w + j] = round2(at(left, base) * (32 - shift) + at(left, base + 1) * shift, 5) as u16;
                }
            }
        } else if p_angle == 90 {
            for i in 0..h {
                for j in 0..w {
                    pred[i * w + j] = above[O + j] as u16;
                }
            }
        } else {
            for i in 0..h {
                for j in 0..w {
                    pred[i * w + j] = left[O + i] as u16;
                }
            }
        }
    }

    fn get_filter_type(&self, plane: usize) -> bool {
        let b = &self.b;
        let ssx = self.seq.subsampling_x;
        let ssy = self.seq.subsampling_y;
        let mut above_smooth = false;
        let mut left_smooth = false;
        if if plane == 0 { b.avail_u } else { b.avail_u_chroma } {
            let mut r = b.mi_row - 1;
            let mut c = b.mi_col;
            if plane > 0 {
                if ssx != 0 && (b.mi_col & 1) == 0 {
                    c += 1;
                }
                if ssy != 0 && (b.mi_row & 1) != 0 {
                    r -= 1;
                }
            }
            above_smooth = self.is_smooth(r, c, plane);
        }
        if if plane == 0 { b.avail_l } else { b.avail_l_chroma } {
            let mut r = b.mi_row;
            let mut c = b.mi_col - 1;
            if plane > 0 {
                if ssx != 0 && (b.mi_col & 1) != 0 {
                    c -= 1;
                }
                if ssy != 0 && (b.mi_row & 1) == 0 {
                    r += 1;
                }
            }
            left_smooth = self.is_smooth(r, c, plane);
        }
        above_smooth || left_smooth
    }

    fn is_smooth(&self, row: usize, col: usize, plane: usize) -> bool {
        let m = self.mi(row, col);
        let mode = if plane == 0 {
            m.y_mode as usize
        } else {
            if m.ref_frame[0] > 0 {
                return false;
            }
            m.uv_mode as usize
        };
        mode == SMOOTH_PRED || mode == SMOOTH_V_PRED || mode == SMOOTH_H_PRED
    }

    /// predict_palette( plane, startX, startY, x, y, txSz ).
    pub fn predict_palette(&mut self, plane: usize, start_x: usize, start_y: usize, x: usize, y: usize, tx_sz: usize) {
        let w = Tx_Width[tx_sz] as usize;
        let h = Tx_Height[tx_sz] as usize;
        let palette = match plane {
            0 => self.b.palette_colors_y,
            1 => self.b.palette_colors_u,
            _ => self.b.palette_colors_v,
        };
        let map = if plane == 0 { &self.color_map_y } else { &self.color_map_uv };
        let p = &mut self.f.cur.planes[plane];
        for i in 0..h {
            for j in 0..w {
                let idx = map[(y * 4 + i) * COLOR_MAP_STRIDE + x * 4 + j] as usize;
                p.set(start_x + j, start_y + i, palette[idx]);
            }
        }
    }

    /// predict_chroma_from_luma( plane, startX, startY, txSz ).
    pub fn predict_chroma_from_luma(&mut self, plane: usize, start_x: usize, start_y: usize, tx_sz: usize) {
        let w = Tx_Width[tx_sz] as usize;
        let h = Tx_Height[tx_sz] as usize;
        let sub_x = self.seq.subsampling_x;
        let sub_y = self.seq.subsampling_y;
        let alpha = if plane == 1 { self.b.cfl_alpha_u } else { self.b.cfl_alpha_v };
        let max = (1i32 << self.seq.bit_depth) - 1;
        let mut l = [0i32; 32 * 32];
        let mut luma_avg = 0i32;
        {
            let luma = &self.f.cur.planes[0];
            for i in 0..h {
                let luma_y = ((start_y + i) << sub_y).min(self.b.max_luma_h - (1 << sub_y));
                for j in 0..w {
                    let luma_x = ((start_x + j) << sub_x).min(self.b.max_luma_w - (1 << sub_x));
                    let mut t = 0i32;
                    for dy in 0..=sub_y {
                        for dx in 0..=sub_x {
                            t += luma.get(luma_x + dx, luma_y + dy) as i32;
                        }
                    }
                    let v = t << (3 - sub_x - sub_y);
                    l[i * w + j] = v;
                    luma_avg += v;
                }
            }
        }
        luma_avg = round2(luma_avg, Tx_Width_Log2[tx_sz] as u32 + Tx_Height_Log2[tx_sz] as u32);
        let p = &mut self.f.cur.planes[plane];
        for i in 0..h {
            for j in 0..w {
                let dc = p.get(start_x + j, start_y + i) as i32;
                let s = alpha * (l[i * w + j] - luma_avg);
                let scaled = if s >= 0 { round2(s, 6) } else { -round2(-s, 6) };
                p.set(start_x + j, start_y + i, (dc + scaled).clamp(0, max) as u16);
            }
        }
    }
}

fn edge_filter_strength(w: usize, h: usize, filter_type: bool, delta: i32) -> usize {
    let d = delta.abs();
    let blk_wh = w + h;
    let mut strength = 0;
    if !filter_type {
        if blk_wh <= 8 {
            if d >= 56 {
                strength = 1;
            }
        } else if blk_wh <= 12 {
            if d >= 40 {
                strength = 1;
            }
        } else if blk_wh <= 16 {
            if d >= 40 {
                strength = 1;
            }
        } else if blk_wh <= 24 {
            if d >= 8 {
                strength = 1;
            }
            if d >= 16 {
                strength = 2;
            }
            if d >= 32 {
                strength = 3;
            }
        } else if blk_wh <= 32 {
            strength = 1;
            if d >= 4 {
                strength = 2;
            }
            if d >= 32 {
                strength = 3;
            }
        } else {
            strength = 3;
        }
    } else if blk_wh <= 8 {
        if d >= 40 {
            strength = 1;
        }
        if d >= 64 {
            strength = 2;
        }
    } else if blk_wh <= 16 {
        if d >= 20 {
            strength = 1;
        }
        if d >= 48 {
            strength = 2;
        }
    } else if blk_wh <= 24 {
        if d >= 4 {
            strength = 3;
        }
    } else {
        strength = 3;
    }
    strength
}

fn use_upsample(w: usize, h: usize, filter_type: bool, delta: i32) -> bool {
    let d = delta.abs();
    let blk_wh = w + h;
    if d <= 0 || d >= 40 {
        false
    } else if !filter_type {
        blk_wh <= 16
    } else {
        blk_wh <= 8
    }
}

/// The intra edge filter process on buf[-1..sz-1].
fn edge_filter(buf: &mut [i32; EDGE_LEN], sz: usize, strength: usize) {
    if strength == 0 {
        return;
    }
    let mut edge = [0i32; EDGE_LEN];
    for i in 0..sz {
        edge[i] = buf[O + i - 1];
    }
    for i in 1..sz {
        let mut s = 0;
        for j in 0..INTRA_EDGE_TAPS {
            let k = (i as i32 - 2 + j as i32).clamp(0, sz as i32 - 1) as usize;
            s += Intra_Edge_Kernel[strength - 1][j] as i32 * edge[k];
        }
        buf[O + i - 1] = (s + 8) >> 4;
    }
}

fn edge_upsample(buf: &mut [i32; EDGE_LEN], num_px: usize, max: i32) {
    let mut dup = [0i32; EDGE_LEN];
    dup[0] = buf[O - 1];
    for i in -1..num_px as i32 {
        dup[(i + 2) as usize] = buf[(O as i32 + i) as usize];
    }
    dup[num_px + 2] = buf[O + num_px - 1];
    buf[O - 2] = dup[0];
    for i in 0..num_px {
        let s = -dup[i] + 9 * dup[i + 1] + 9 * dup[i + 2] - dup[i + 3];
        let s = round2(s, 4).clamp(0, max);
        buf[O + 2 * i - 1] = s;
        buf[O + 2 * i] = dup[i + 2];
    }
}
