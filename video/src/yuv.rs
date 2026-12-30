//! Showing decoded frames: YUV to 0x00RRGGBB pixels, scaled to the size
//! wanted (each output pixel takes the nearest source pixel), with the
//! stream's colour matrix (BT.601, BT.709 or BT.2020; studio or full range).
//! VP9 frames (`to_rgb`: 8-bit 4:2:0) and 16-bit planes of any bit depth and
//! subsampling (`planes_to_rgb`, for AV1). The colour arithmetic runs 8
//! pixels at a time with AVX2 where there is.

use crate::vp9::{simd, Frame};
use alloc::vec;
use alloc::vec::Vec;

/// YUV to RGB in 16-bit fixed point.
#[derive(Clone, Copy, Debug)]
pub struct Matrix {
    y_scale: i32,
    y_offset: i32,
    r_v: i32,
    g_u: i32,
    g_v: i32,
    b_u: i32,
}

impl Matrix {
    pub fn for_frame(frame: &Frame) -> Matrix {
        // Kr and Kb (x 10000) of BT.601, BT.709 and BT.2020.
        let (kr, kb) = match frame.color_space {
            1 | 3 => (2990, 1140),
            2 | 4 => (2126, 722),
            5 => (2627, 593),
            // Unknown: the usual guess by size.
            _ if frame.height >= 720 => (2126, 722),
            _ => (2990, 1140),
        };
        Matrix::new(kr, kb, frame.full_range)
    }

    /// For a stream that gives its matrix as CICP matrix_coefficients (as
    /// AV1 does): 1 BT.709, 5 and 6 BT.601, 9 and 10 BT.2020; otherwise
    /// (2, unspecified, or one not handled) the usual guess by size.
    pub fn for_cicp(matrix_coefficients: u32, height: usize, full_range: bool) -> Matrix {
        let (kr, kb) = match matrix_coefficients {
            1 => (2126, 722),
            5 | 6 => (2990, 1140),
            9 | 10 => (2627, 593),
            _ if height >= 720 => (2126, 722),
            _ => (2990, 1140),
        };
        Matrix::new(kr, kb, full_range)
    }

    /// From Kr and Kb (x 10000).
    fn new(kr: i32, kb: i32, full_range: bool) -> Matrix {
        let kg = 10000 - kr - kb;
        // Chroma's range: 224 of 255 in studio range.
        let (y_scale, y_offset, c_scale) =
            if full_range { (65536, 0, 65536i64) } else { (255 * 65536 / 219, 16, 255 * 65536 / 224) };
        let f = |v: i64| (v * c_scale / 10000) as i32;
        Matrix {
            y_scale,
            y_offset,
            r_v: f(2 * (10000 - kr as i64)),
            b_u: f(2 * (10000 - kb as i64)),
            g_u: f(2 * (10000 - kb as i64) * kb as i64 / kg as i64),
            g_v: f(2 * (10000 - kr as i64) * kr as i64 / kg as i64),
        }
    }

    #[inline(always)]
    pub fn rgb(&self, y: u8, u: u8, v: u8) -> u32 {
        let y = (y as i32 - self.y_offset) * self.y_scale + 32768;
        let (u, v) = (u as i32 - 128, v as i32 - 128);
        let r = ((y + self.r_v * v) >> 16).clamp(0, 255) as u32;
        let g = ((y - self.g_u * u - self.g_v * v) >> 16).clamp(0, 255) as u32;
        let b = ((y + self.b_u * u) >> 16).clamp(0, 255) as u32;
        r << 16 | g << 8 | b
    }

    /// The constants as the AVX2 row kernel reads them.
    fn packed(&self) -> [i32; 8] {
        [self.y_offset, self.y_scale, 32768, 128, self.r_v, self.g_u, self.g_v, self.b_u]
    }
}

/// The frame scaled to `w` by `h` pixels (0x00RRGGBB, row by row).
pub fn to_rgb(frame: &Frame, w: usize, h: usize) -> Vec<u32> {
    let mut out = vec![0u32; w * h];
    if w == 0 || h == 0 || frame.width == 0 || frame.height == 0 {
        return out;
    }
    let m = Matrix::for_frame(frame);
    let avx2 = simd::avx2();
    let packed = m.packed();
    let xs: Vec<usize> = (0..w).map(|x| (x * frame.width / w).min(frame.width - 1)).collect();
    // One output row's samples, gathered (with 8 of slack for the kernel).
    let mut ys = vec![0u8; w + 8];
    let mut us = vec![0u8; w + 8];
    let mut vs = vec![0u8; w + 8];
    let [py, pu, pv] = &frame.planes;
    for y in 0..h {
        let sy = (y * frame.height / h).min(frame.height - 1);
        let yrow = &py.data[sy * py.stride..];
        let urow = &pu.data[(sy / 2) * pu.stride..];
        let vrow = &pv.data[(sy / 2) * pv.stride..];
        let row = &mut out[y * w..(y + 1) * w];
        if !avx2 {
            for (o, &sx) in row.iter_mut().zip(&xs) {
                *o = m.rgb(yrow[sx], urow[sx / 2], vrow[sx / 2]);
            }
            continue;
        }
        for (i, &sx) in xs.iter().enumerate() {
            ys[i] = yrow[sx];
            us[i] = urow[sx / 2];
            vs[i] = vrow[sx / 2];
        }
        let whole = w & !7;
        if whole > 0 {
            // SAFETY: AVX2 is there; the kernel reads and writes `whole`
            // pixels, which the buffers hold.
            unsafe { simd::yuv_to_rgb(ys.as_ptr(), us.as_ptr(), vs.as_ptr(), row.as_mut_ptr(), whole, packed.as_ptr()) };
        }
        for i in whole..w {
            row[i] = m.rgb(ys[i], us[i], vs[i]);
        }
    }
    out
}

/// Planes of 16-bit samples, as an AV1 decoder gives them.
pub struct Planes16<'a> {
    /// Y, U, V (U and V unused for monochrome).
    pub planes: [&'a [u16]; 3],
    pub strides: [usize; 3],
    /// Luma size.
    pub width: usize,
    pub height: usize,
    pub bit_depth: u32,
    pub subsampling_x: usize,
    pub subsampling_y: usize,
    pub mono_chrome: bool,
    /// CICP matrix_coefficients (see `Matrix::for_cicp`).
    pub matrix_coefficients: u32,
    pub full_range: bool,
}

/// 16-bit planes scaled to `w` by `h` pixels (0x00RRGGBB, row by row):
/// samples are narrowed to 8 bits (rounded, for 10- and 12-bit video) as
/// they're gathered, then converted as `to_rgb` does.
pub fn planes_to_rgb(f: &Planes16, w: usize, h: usize) -> Vec<u32> {
    let mut out = vec![0u32; w * h];
    if w == 0 || h == 0 || f.width == 0 || f.height == 0 {
        return out;
    }
    let m = Matrix::for_cicp(f.matrix_coefficients, f.height, f.full_range);
    let avx2 = simd::avx2();
    let packed = m.packed();
    let shift = f.bit_depth.saturating_sub(8);
    let half = if shift > 0 { 1u32 << (shift - 1) } else { 0 };
    let narrow = |v: u16| ((v as u32 + half) >> shift).min(255) as u8;
    let xs: Vec<usize> = (0..w).map(|x| (x * f.width / w).min(f.width - 1)).collect();
    let mut ys = vec![0u8; w + 8];
    let mut us = vec![128u8; w + 8];
    let mut vs = vec![128u8; w + 8];
    for y in 0..h {
        let sy = (y * f.height / h).min(f.height - 1);
        let yrow = &f.planes[0][sy * f.strides[0]..];
        for (i, &sx) in xs.iter().enumerate() {
            ys[i] = narrow(yrow[sx]);
        }
        if !f.mono_chrome {
            let cy = sy >> f.subsampling_y;
            let urow = &f.planes[1][cy * f.strides[1]..];
            let vrow = &f.planes[2][cy * f.strides[2]..];
            for (i, &sx) in xs.iter().enumerate() {
                let cx = sx >> f.subsampling_x;
                us[i] = narrow(urow[cx]);
                vs[i] = narrow(vrow[cx]);
            }
        }
        let row = &mut out[y * w..(y + 1) * w];
        let whole = if avx2 { w & !7 } else { 0 };
        if whole > 0 {
            // SAFETY: AVX2 is there; the kernel reads and writes `whole`
            // pixels, which the buffers hold.
            unsafe { simd::yuv_to_rgb(ys.as_ptr(), us.as_ptr(), vs.as_ptr(), row.as_mut_ptr(), whole, packed.as_ptr()) };
        }
        for i in whole..w {
            row[i] = m.rgb(ys[i], us[i], vs[i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_match_vp9_frames() {
        // An 8-bit 4:2:0 picture as a VP9 frame and as 16-bit planes,
        // with a 10-bit copy (samples x 4) too: the same pixels.
        let (fw, fh) = (37, 23);
        let mut frame = crate::vp9::Frame::blank(fw, fh);
        frame.color_space = 2;
        let mut p16: [Vec<u16>; 3] = Default::default();
        let mut p10: [Vec<u16>; 3] = Default::default();
        let mut strides = [0; 3];
        for (i, plane) in frame.planes.iter_mut().enumerate() {
            let (pw, ph) = (plane.width, plane.height);
            strides[i] = pw;
            for y in 0..ph {
                for x in 0..pw {
                    let v = ((x * 7 + y * 13 + i * 50) % 256) as u8;
                    plane.data[y * plane.stride + x] = v;
                    p16[i].push(v as u16);
                    p10[i].push((v as u16) << 2);
                }
            }
        }
        for (bd, planes) in [(8, &p16), (10, &p10)] {
            let f = Planes16 {
                planes: [&planes[0], &planes[1], &planes[2]],
                strides,
                width: fw,
                height: fh,
                bit_depth: bd,
                subsampling_x: 1,
                subsampling_y: 1,
                mono_chrome: false,
                matrix_coefficients: 1,
                full_range: false,
            };
            for (w, h) in [(37, 23), (80, 50), (16, 9)] {
                assert_eq!(planes_to_rgb(&f, w, h), to_rgb(&frame, w, h), "{bd}-bit at {w}x{h}");
            }
        }
    }

    #[test]
    fn avx2_matches_plain() {
        if !simd::avx2() {
            return;
        }
        for full_range in [false, true] {
            for space in [1u8, 2, 5] {
                let mut m_frame = crate::vp9::Frame::blank(16, 16);
                m_frame.color_space = space;
                m_frame.full_range = full_range;
                let m = Matrix::for_frame(&m_frame);
                let packed = m.packed();
                // Every Y with a spread of U and V, 8 at a time.
                let mut ys = Vec::new();
                let mut us = Vec::new();
                let mut vs = Vec::new();
                for y in 0..256u32 {
                    for c in 0..64u32 {
                        ys.push(y as u8);
                        us.push((c * 4 + y) as u8);
                        vs.push((c * 37 + y * 3) as u8);
                    }
                }
                let mut out = vec![0u32; ys.len()];
                unsafe { simd::yuv_to_rgb(ys.as_ptr(), us.as_ptr(), vs.as_ptr(), out.as_mut_ptr(), ys.len(), packed.as_ptr()) };
                for i in 0..ys.len() {
                    assert_eq!(out[i], m.rgb(ys[i], us[i], vs[i]), "pixel {i}");
                }
            }
        }
    }
}
