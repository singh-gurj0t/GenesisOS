//! Picture buffers and the per-frame state the tile decoder fills in.

use crate::cdf::CdfContext;
use alloc::vec;
use alloc::vec::Vec;

/// One plane of samples (8-bit video is kept in 16-bit samples too).
#[derive(Clone)]
pub struct Plane {
    pub data: Vec<u16>,
    pub stride: usize,
    /// Allocated size.
    #[allow(dead_code)]
    pub width: usize,
    #[allow(dead_code)]
    pub height: usize,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Plane {
        Plane { data: vec![0; width * height], stride: width, width, height }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> u16 {
        self.data[y * self.stride + x]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, v: u16) {
        self.data[y * self.stride + x] = v;
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[u16] {
        &self.data[y * self.stride..(y + 1) * self.stride]
    }

    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [u16] {
        &mut self.data[y * self.stride..(y + 1) * self.stride]
    }
}

/// A picture: up to three planes.
#[derive(Clone)]
#[allow(dead_code)]
pub struct FrameBuf {
    pub planes: Vec<Plane>,
    pub bit_depth: u32,
    pub subsampling_x: usize,
    pub subsampling_y: usize,
}

impl FrameBuf {
    /// A picture for `width` x `height` luma samples (allocated sizes are
    /// rounded up so whole superblocks fit).
    pub fn new(width: usize, height: usize, num_planes: usize, bit_depth: u32, ssx: usize, ssy: usize) -> FrameBuf {
        let aw = (width + 127) & !127;
        let ah = (height + 127) & !127;
        let mut planes = Vec::with_capacity(num_planes);
        planes.push(Plane::new(aw, ah));
        for _ in 1..num_planes {
            planes.push(Plane::new(aw >> ssx, ah >> ssy));
        }
        FrameBuf { planes, bit_depth, subsampling_x: ssx, subsampling_y: ssy }
    }

    /// No planes (a placeholder while the real picture is moved out).
    pub fn empty() -> FrameBuf {
        FrameBuf { planes: Vec::new(), bit_depth: 8, subsampling_x: 0, subsampling_y: 0 }
    }

    /// Whether this picture is what `new` would make for these arguments.
    pub fn fits(&self, width: usize, height: usize, num_planes: usize, bit_depth: u32, ssx: usize, ssy: usize) -> bool {
        let aw = (width + 127) & !127;
        let ah = (height + 127) & !127;
        self.planes.len() == num_planes
            && self.bit_depth == bit_depth
            && self.subsampling_x == ssx
            && self.subsampling_y == ssy
            && self.planes[0].width == aw
            && self.planes[0].height == ah
    }

    /// Copies `src`, a picture of the same geometry, into this one.
    pub fn copy_from(&mut self, src: &FrameBuf) {
        for (d, s) in self.planes.iter_mut().zip(&src.planes) {
            d.data.copy_from_slice(&s.data);
        }
    }
}

/// Pictures kept for reuse: decoding writes every sample it later reads,
/// so a picture from the pool needs no clearing.
#[derive(Default)]
pub struct PicturePool {
    free: Vec<FrameBuf>,
}

impl PicturePool {
    /// A picture as `FrameBuf::new` makes, reused when one fits.
    pub fn take(&mut self, width: usize, height: usize, num_planes: usize, bit_depth: u32, ssx: usize, ssy: usize) -> FrameBuf {
        match self.free.iter().position(|b| b.fits(width, height, num_planes, bit_depth, ssx, ssy)) {
            Some(i) => self.free.swap_remove(i),
            None => FrameBuf::new(width, height, num_planes, bit_depth, ssx, ssy),
        }
    }

    /// A copy of `src` in a pooled picture.
    pub fn copy_of(&mut self, src: &FrameBuf) -> FrameBuf {
        let p = &src.planes[0];
        let mut b = match self.free.iter().position(|b| {
            b.planes.len() == src.planes.len()
                && b.bit_depth == src.bit_depth
                && b.subsampling_x == src.subsampling_x
                && b.subsampling_y == src.subsampling_y
                && b.planes[0].width == p.width
                && b.planes[0].height == p.height
                && b.planes.iter().zip(&src.planes).all(|(x, y)| x.data.len() == y.data.len())
        }) {
            Some(i) => self.free.swap_remove(i),
            None => return src.clone(),
        };
        b.copy_from(src);
        b
    }

    /// Keeps a picture no longer used (the last few: older ones, perhaps
    /// of another size, go).
    pub fn give(&mut self, b: FrameBuf) {
        if !b.planes.is_empty() {
            if self.free.len() == 6 {
                self.free.remove(0);
            }
            self.free.push(b);
        }
    }

    /// Keeps a shared picture once nothing else holds it.
    pub fn give_shared(&mut self, b: Option<alloc::sync::Arc<FrameBuf>>) {
        if let Some(b) = b.and_then(|a| alloc::sync::Arc::try_unwrap(a).ok()) {
            self.give(b);
        }
    }
}

/// A motion vector, [row, col] in 1/8 luma samples.
pub type Mv = [i32; 2];

/// What the decoder keeps for each 4x4 luma block (the specification's
/// per-position arrays: YModes, RefFrames, Mvs, IsInters, ...).
#[derive(Clone, Copy)]
pub struct MiInfo {
    pub y_mode: u8,
    pub uv_mode: u8,
    pub ref_frame: [i8; 2],
    pub comp_group_idx: u8,
    pub compound_idx: u8,
    pub interp_filter: [u8; 2],
    pub mv: [Mv; 2],
    pub is_inter: bool,
    pub skip_mode: bool,
    pub skip: bool,
    pub tx_size: u8,
    pub mi_size: u8,
    pub segment_id: u8,
    pub palette_size: [u8; 2],
    pub delta_lf: [i8; 4],
    pub inter_tx_size: u8,
    pub tx_type: u8,
    /// RefFrames has been written for this position in this frame.
    pub written: bool,
}

impl Default for MiInfo {
    fn default() -> Self {
        MiInfo {
            y_mode: 0,
            uv_mode: 0,
            ref_frame: [0, -1],
            comp_group_idx: 0,
            compound_idx: 0,
            interp_filter: [0; 2],
            mv: [[0; 2]; 2],
            is_inter: false,
            skip_mode: false,
            skip: false,
            tx_size: 0,
            mi_size: 0,
            segment_id: 0,
            palette_size: [0; 2],
            delta_lf: [0; 4],
            inter_tx_size: 0,
            tx_type: 0,
            written: false,
        }
    }
}

/// Loop restoration choices for one plane: one entry per restoration unit.
#[derive(Clone, Default)]
pub struct LrPlane {
    pub unit_rows: usize,
    pub unit_cols: usize,
    pub lr_type: Vec<u8>,
    pub wiener: Vec<[[i32; 3]; 2]>,
    pub sgr_set: Vec<u8>,
    pub sgr_xqd: Vec<[i32; 2]>,
}

/// The state of the frame being decoded.
pub struct FrameState {
    pub cur: FrameBuf,
    /// Allocated MI grid (rounded up to whole 128x128 superblocks).
    pub mi_stride: usize,
    pub mi_alloc_rows: usize,
    pub mi: Vec<MiInfo>,
    /// PaletteColors[ plane type ][ row ][ col ].
    pub palette_colors: [Vec<[u16; 8]>; 2],
    /// LoopfilterTxSizes[ plane ][ row ][ col ] (in each plane's 4x4 units).
    pub lf_tx_size: [Vec<u8>; 3],
    pub prev_segment_ids: Vec<u8>,
    /// cdef_idx per 64x64 block (-1: not read).
    pub cdef_idx: Vec<i8>,
    pub cdef_stride: usize,
    pub lr: [LrPlane; 3],
    /// The frame's CDFs, and the ones saved from context_update_tile_id.
    pub cdf: alloc::boxed::Box<CdfContext>,
    pub saved_cdf: Option<alloc::boxed::Box<CdfContext>>,
    /// Motion field estimation's result per 8x8 position: the motion
    /// vector projected last and the distance it spans (0: none). The
    /// specification's MotionFieldMvs[ ref ] is that vector projected to
    /// ref, `mf_ref_dist[ ref ]` away: done when a block asks for it.
    pub mf: Vec<(Mv, i32)>,
    pub mf_ref_dist: [i32; 8],
    pub mf_stride: usize,
    /// Use the AVX2 code (`simd.rs`).
    pub avx2: bool,
}

/// MI grid allocation: whole 128x128 superblocks.
fn mi_alloc(mi_rows: usize, mi_cols: usize) -> (usize, usize) {
    ((mi_cols + 31) & !31, (mi_rows + 31) & !31)
}


impl FrameState {
    /// The state for a frame of `mi_rows` x `mi_cols`, decoding into `cur`
    /// (a picture of at least that size).
    pub fn new(mi_rows: usize, mi_cols: usize, cur: FrameBuf, cdf: alloc::boxed::Box<CdfContext>) -> FrameState {
        let (mi_stride, mi_alloc_rows) = mi_alloc(mi_rows, mi_cols);
        let n = mi_stride * mi_alloc_rows;
        let cdef_stride = mi_stride >> 4;
        let mf_stride = mi_stride >> 1;
        FrameState {
            cur,
            mi_stride,
            mi_alloc_rows,
            mi: vec![MiInfo::default(); n],
            palette_colors: [vec![[0; 8]; n], vec![[0; 8]; n]],
            lf_tx_size: [vec![0; n], vec![0; n], vec![0; n]],
            prev_segment_ids: vec![0; n],
            cdef_idx: vec![-1; cdef_stride * (mi_alloc_rows >> 4)],
            cdef_stride,
            lr: Default::default(),
            cdf,
            saved_cdf: None,
            mf: Vec::new(),
            mf_ref_dist: [0; 8],
            mf_stride,
            avx2: false,
        }
    }

    /// This state, made ready for another frame like `new`, reusing its
    /// buffers when the MI grid is the same size. Everything a frame reads
    /// before writing is reset; palette colours are only read where this
    /// frame's blocks have a palette (so written).
    pub fn reuse(mut self, mi_rows: usize, mi_cols: usize, cur: FrameBuf, cdf: alloc::boxed::Box<CdfContext>) -> FrameState {
        if mi_alloc(mi_rows, mi_cols) != (self.mi_stride, self.mi_alloc_rows) {
            return FrameState::new(mi_rows, mi_cols, cur, cdf);
        }
        self.cur = cur;
        self.mi.fill(MiInfo::default());
        for t in &mut self.lf_tx_size {
            t.fill(0);
        }
        self.prev_segment_ids.fill(0);
        self.cdef_idx.fill(-1);
        self.lr = Default::default();
        self.cdf = cdf;
        self.saved_cdf = None;
        self.mf.clear();
        self.mf_ref_dist = [0; 8];
        self.avx2 = false;
        self
    }

    #[inline]
    pub fn mi(&self, row: usize, col: usize) -> &MiInfo {
        &self.mi[row * self.mi_stride + col]
    }

    #[inline]
    pub fn mi_mut(&mut self, row: usize, col: usize) -> &mut MiInfo {
        &mut self.mi[row * self.mi_stride + col]
    }
}
