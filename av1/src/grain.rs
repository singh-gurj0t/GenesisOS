//! Film grain synthesis (section 7.18.3), applied to output frames.

use crate::header::{FilmGrainParams, SequenceHeader};
use crate::tables::*;
use crate::frame::FrameBuf;
use alloc::vec;
use alloc::vec::Vec;

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

struct Rng(u32);

impl Rng {
    fn get(&mut self, bits: u32) -> u32 {
        let r = self.0;
        let bit = (r ^ (r >> 1) ^ (r >> 3) ^ (r >> 12)) & 1;
        let r = (r >> 1) | (bit << 15);
        self.0 = r;
        (r >> (16 - bits)) & ((1 << bits) - 1)
    }
}

/// Adds film grain to the visible `w` x `h` of a picture.
pub fn apply(seq: &SequenceHeader, g: &FilmGrainParams, out: &mut FrameBuf, w: usize, h: usize) {
    let bd = out.bit_depth;
    let sub_x = out.subsampling_x;
    let sub_y = out.subsampling_y;
    let num_planes = if seq.mono_chrome { 1 } else { 3 };
    let mut rng = Rng(g.grain_seed);
    let grain_center = 128i32 << (bd - 8);
    let grain_min = -grain_center;
    let grain_max = (256i32 << (bd - 8)) - 1 - grain_center;

    // Generate grain.
    let mut luma_grain = [[0i32; 82]; 73];
    let shift = 12 - bd + g.grain_scale_shift;
    for row in luma_grain.iter_mut() {
        for v in row.iter_mut() {
            let gs = if g.num_y_points > 0 { Gaussian_Sequence[rng.get(11) as usize] as i32 } else { 0 };
            *v = round2(gs, shift);
        }
    }
    let ar_shift = g.ar_coeff_shift_minus_6 + 6;
    let lag = g.ar_coeff_lag as i32;
    for y in 3..73 {
        for x in 3..82 - 3 {
            let mut s = 0;
            let mut pos = 0;
            'outer: for dr in -lag..=0 {
                for dc in -lag..=lag {
                    if dr == 0 && dc == 0 {
                        break 'outer;
                    }
                    let c = g.ar_coeffs_y_plus_128[pos] as i32 - 128;
                    s += luma_grain[(y as i32 + dr) as usize][(x as i32 + dc) as usize] * c;
                    pos += 1;
                }
            }
            luma_grain[y][x] = (luma_grain[y][x] + round2(s, ar_shift)).clamp(grain_min, grain_max);
        }
    }
    let chroma_w = if sub_x != 0 { 44 } else { 82 };
    let chroma_h = if sub_y != 0 { 38 } else { 73 };
    let mut cb_grain = [[0i32; 82]; 73];
    let mut cr_grain = [[0i32; 82]; 73];
    if !seq.mono_chrome {
        rng.0 = g.grain_seed ^ 0xb524;
        for y in 0..chroma_h {
            for x in 0..chroma_w {
                let gs = if g.num_cb_points > 0 || g.chroma_scaling_from_luma {
                    Gaussian_Sequence[rng.get(11) as usize] as i32
                } else {
                    0
                };
                cb_grain[y][x] = round2(gs, shift);
            }
        }
        rng.0 = g.grain_seed ^ 0x49d8;
        for y in 0..chroma_h {
            for x in 0..chroma_w {
                let gs = if g.num_cr_points > 0 || g.chroma_scaling_from_luma {
                    Gaussian_Sequence[rng.get(11) as usize] as i32
                } else {
                    0
                };
                cr_grain[y][x] = round2(gs, shift);
            }
        }
        for y in 3..chroma_h {
            for x in 3..chroma_w - 3 {
                let mut s0 = 0;
                let mut s1 = 0;
                let mut pos = 0;
                'outer2: for dr in -lag..=0 {
                    for dc in -lag..=lag {
                        let c0 = g.ar_coeffs_cb_plus_128[pos] as i32 - 128;
                        let c1 = g.ar_coeffs_cr_plus_128[pos] as i32 - 128;
                        if dr == 0 && dc == 0 {
                            if g.num_y_points > 0 {
                                let mut luma = 0;
                                let luma_x = ((x - 3) << sub_x) + 3;
                                let luma_y = ((y - 3) << sub_y) + 3;
                                for i in 0..=sub_y {
                                    for j in 0..=sub_x {
                                        luma += luma_grain[luma_y + i][luma_x + j];
                                    }
                                }
                                luma = round2(luma, (sub_x + sub_y) as u32);
                                s0 += luma * c0;
                                s1 += luma * c1;
                            }
                            break 'outer2;
                        }
                        let yy = (y as i32 + dr) as usize;
                        let xx = (x as i32 + dc) as usize;
                        s0 += cb_grain[yy][xx] * c0;
                        s1 += cr_grain[yy][xx] * c1;
                        pos += 1;
                    }
                }
                cb_grain[y][x] = (cb_grain[y][x] + round2(s0, ar_shift)).clamp(grain_min, grain_max);
                cr_grain[y][x] = (cr_grain[y][x] + round2(s1, ar_shift)).clamp(grain_min, grain_max);
            }
        }
    }

    // Scaling lookup tables.
    let mut scaling_lut = [[0i32; 256]; 3];
    for (plane, lut) in scaling_lut.iter_mut().enumerate().take(num_planes) {
        let (num_points, xs, ys) = if plane == 0 || g.chroma_scaling_from_luma {
            (g.num_y_points, &g.point_y_value, &g.point_y_scaling)
        } else if plane == 1 {
            (g.num_cb_points, &g.point_cb_value, &g.point_cb_scaling)
        } else {
            (g.num_cr_points, &g.point_cr_value, &g.point_cr_scaling)
        };
        if num_points == 0 {
            continue;
        }
        for x in 0..xs[0] as usize {
            lut[x] = ys[0] as i32;
        }
        for i in 0..num_points - 1 {
            let delta_y = ys[i + 1] as i32 - ys[i] as i32;
            let delta_x = xs[i + 1] as i32 - xs[i] as i32;
            let delta = delta_y * ((65536 + (delta_x >> 1)) / delta_x);
            for x in 0..delta_x {
                let v = ys[i] as i32 + ((x * delta + 32768) >> 16);
                lut[xs[i] as usize + x as usize] = v;
            }
        }
        for x in xs[num_points - 1] as usize..256 {
            lut[x] = ys[num_points - 1] as i32;
        }
    }
    let scale_lut = |plane: usize, index: i32| -> i32 {
        let shift = bd - 8;
        let x = index >> shift;
        let rem = index - (x << shift);
        if bd == 8 || x == 255 {
            scaling_lut[plane][x as usize]
        } else {
            let start = scaling_lut[plane][x as usize];
            let end = scaling_lut[plane][x as usize + 1];
            start + round2((end - start) * rem, shift)
        }
    };

    // Noise stripes.
    let stripes = h.div_ceil(2).div_ceil(16) + 1;
    let stripe_w = w + 64;
    let mut noise_stripe: Vec<[Vec<i32>; 3]> = Vec::with_capacity(stripes);
    let mut luma_num = 0u32;
    let mut y = 0;
    while y < h.div_ceil(2) {
        let mut ns = [vec![0i32; 34 * stripe_w], vec![0i32; 34 * stripe_w], vec![0i32; 34 * stripe_w]];
        rng.0 = g.grain_seed;
        rng.0 ^= ((luma_num * 37 + 178) & 255) << 8;
        rng.0 ^= (luma_num * 173 + 105) & 255;
        let mut x = 0;
        while x < w.div_ceil(2) {
            let rand = rng.get(8) as usize;
            let offset_x = rand >> 4;
            let offset_y = rand & 15;
            for (plane, stripe) in ns.iter_mut().enumerate().take(num_planes) {
                let psx = if plane > 0 { sub_x } else { 0 };
                let psy = if plane > 0 { sub_y } else { 0 };
                let pox = if psx != 0 { 6 + offset_x } else { 9 + offset_x * 2 };
                let poy = if psy != 0 { 6 + offset_y } else { 9 + offset_y * 2 };
                for i in 0..(34 >> psy) {
                    for j in 0..(34 >> psx) {
                        let mut gv = match plane {
                            0 => luma_grain[poy + i][pox + j],
                            1 => cb_grain[poy + i][pox + j],
                            _ => cr_grain[poy + i][pox + j],
                        };
                        if psx == 0 {
                            let idx = i * stripe_w + x * 2 + j;
                            if j < 2 && g.overlap_flag && x > 0 {
                                let old = stripe[idx];
                                gv = if j == 0 { old * 27 + gv * 17 } else { old * 17 + gv * 27 };
                                gv = round2(gv, 5).clamp(grain_min, grain_max);
                            }
                            stripe[idx] = gv;
                        } else {
                            let idx = i * stripe_w + x + j;
                            if j == 0 && g.overlap_flag && x > 0 {
                                let old = stripe[idx];
                                gv = old * 23 + gv * 22;
                                gv = round2(gv, 5).clamp(grain_min, grain_max);
                            }
                            stripe[idx] = gv;
                        }
                    }
                }
            }
            x += 16;
        }
        noise_stripe.push(ns);
        luma_num += 1;
        y += 16;
    }

    // The noise image.
    let mut noise_image: [Vec<i32>; 3] = Default::default();
    for (plane, img) in noise_image.iter_mut().enumerate().take(num_planes) {
        let psx = if plane > 0 { sub_x } else { 0 };
        let psy = if plane > 0 { sub_y } else { 0 };
        let pw = (w + psx) >> psx;
        let ph = (h + psy) >> psy;
        *img = vec![0; pw * ph];
        for y in 0..ph {
            let ln = y >> (5 - psy);
            let i = y - (ln << (5 - psy));
            for x in 0..pw {
                let mut gv = noise_stripe[ln][plane][i * stripe_w + x];
                if psy == 0 {
                    if i < 2 && ln > 0 && g.overlap_flag {
                        let old = noise_stripe[ln - 1][plane][(i + 32) * stripe_w + x];
                        gv = if i == 0 { old * 27 + gv * 17 } else { old * 17 + gv * 27 };
                        gv = round2(gv, 5).clamp(grain_min, grain_max);
                    }
                } else if i < 1 && ln > 0 && g.overlap_flag {
                    let old = noise_stripe[ln - 1][plane][(i + 16) * stripe_w + x];
                    gv = old * 23 + gv * 22;
                    gv = round2(gv, 5).clamp(grain_min, grain_max);
                }
                img[y * pw + x] = gv;
            }
        }
    }

    // Blend.
    let (min_value, max_luma, max_chroma) = if g.clip_to_restricted_range {
        let max_luma = 235i32 << (bd - 8);
        (16i32 << (bd - 8), max_luma, if seq.matrix_coefficients == MC_IDENTITY as u32 { max_luma } else { 240 << (bd - 8) })
    } else {
        let m = (256i32 << (bd - 8)) - 1;
        (0, m, m)
    };
    let scaling_shift = g.grain_scaling_minus_8 + 8;
    let max = (1i32 << bd) - 1;
    if num_planes > 1 {
        let cw = (w + sub_x) >> sub_x;
        let ch = (h + sub_y) >> sub_y;
        let ys = out.planes[0].stride;
        let cs = out.planes[1].stride;
        for y in 0..ch {
            for x in 0..cw {
                let luma_x = x << sub_x;
                let luma_y = y << sub_y;
                let luma_next_x = (luma_x + 1).min(w - 1);
                let average_luma = if sub_x != 0 {
                    round2(out.planes[0].data[luma_y * ys + luma_x] as i32 + out.planes[0].data[luma_y * ys + luma_next_x] as i32, 1)
                } else {
                    out.planes[0].data[luma_y * ys + luma_x] as i32
                };
                if g.num_cb_points > 0 || g.chroma_scaling_from_luma {
                    let orig = out.planes[1].data[y * cs + x] as i32;
                    let merged = if g.chroma_scaling_from_luma {
                        average_luma
                    } else {
                        let combined = average_luma * (g.cb_luma_mult as i32 - 128) + orig * (g.cb_mult as i32 - 128);
                        ((combined >> 6) + ((g.cb_offset as i32 - 256) << (bd - 8))).clamp(0, max)
                    };
                    let noise = noise_image[1][y * cw + x];
                    let noise = round2(scale_lut(1, merged) * noise, scaling_shift);
                    out.planes[1].data[y * cs + x] = (orig + noise).clamp(min_value, max_chroma) as u16;
                }
                if g.num_cr_points > 0 || g.chroma_scaling_from_luma {
                    let orig = out.planes[2].data[y * cs + x] as i32;
                    let merged = if g.chroma_scaling_from_luma {
                        average_luma
                    } else {
                        let combined = average_luma * (g.cr_luma_mult as i32 - 128) + orig * (g.cr_mult as i32 - 128);
                        ((combined >> 6) + ((g.cr_offset as i32 - 256) << (bd - 8))).clamp(0, max)
                    };
                    let noise = noise_image[2][y * cw + x];
                    let noise = round2(scale_lut(2, merged) * noise, scaling_shift);
                    out.planes[2].data[y * cs + x] = (orig + noise).clamp(min_value, max_chroma) as u16;
                }
            }
        }
    }
    if g.num_y_points > 0 {
        let ys = out.planes[0].stride;
        for y in 0..h {
            for x in 0..w {
                let orig = out.planes[0].data[y * ys + x] as i32;
                let noise = noise_image[0][y * w + x];
                let noise = round2(scale_lut(0, orig) * noise, scaling_shift);
                out.planes[0].data[y * ys + x] = (orig + noise).clamp(min_value, max_luma) as u16;
            }
        }
    }
}
