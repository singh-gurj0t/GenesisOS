//! A VP9 decoder: profile 0 (8-bit 4:2:0), the profile YouTube serves.
//!
//! Written from the VP9 bitstream specification and checked bit-for-bit
//! against libvpx, the reference decoder, using its conformance vectors
//! (`tests/vp9_vectors.rs`). The constant tables are generated from libvpx's
//! source by `video/tools/`.
//!
//! A packet (one WebM block) holds one frame or a "superframe" of several,
//! typically a hidden frame used only for reference plus a shown one. Each
//! frame has an uncompressed header (plain bits), a compressed header
//! (probability updates, read with the boolean decoder) and tile data. A
//! frame is 64x64 superblocks, split recursively down to 4x4 blocks, each
//! predicted (from neighbouring pixels or from up to two of the 8 reference
//! frames) and corrected by an inverse-transformed residual. After the
//! frame, a loop filter smooths block edges and the probabilities adapt to
//! the symbols the frame used.

#[allow(dead_code)]
pub mod tables;

mod bool;
mod decode;
pub mod profile;
mod idct;
mod inter;
mod intra;
mod lf;
mod probs;
pub mod simd;
mod txfm1d;
mod txfm_avx2;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use bool::{BitReader, BoolDecoder};
use probs::{Counts, FrameContext};
use tables::*;

pub type Result<T> = core::result::Result<T, &'static str>;

/// The most pixels a frame may have: 8192x8192, beyond 8K. (VP9 allows
/// 65536 each way; bigger than this is damage, and would ask for
/// gigabytes. Thin frames can be wide: a conformance vector is 20400x120.)
pub const MAX_PIXELS: usize = 8192 * 8192;

pub(crate) const BLOCK_8X8: u8 = 3;
pub(crate) const BLOCK_64X64: u8 = 12;

pub(crate) const TX_MODE_SELECT: u8 = 4;

pub(crate) const INTRA_FRAME: i8 = 0;
pub(crate) const LAST_FRAME: i8 = 1;
pub(crate) const GOLDEN_FRAME: i8 = 2;
pub(crate) const ALTREF_FRAME: i8 = 3;
pub(crate) const NO_FRAME: i8 = -1;

pub(crate) const NEARESTMV: u8 = 10;
pub(crate) const NEARMV: u8 = 11;
pub(crate) const ZEROMV: u8 = 12;
pub(crate) const NEWMV: u8 = 13;

pub(crate) const SWITCHABLE: u8 = 4;

pub(crate) const SEG_LVL_ALT_Q: usize = 0;
pub(crate) const SEG_LVL_ALT_LF: usize = 1;
pub(crate) const SEG_LVL_REF_FRAME: usize = 2;
pub(crate) const SEG_LVL_SKIP: usize = 3;

/// A motion vector in 1/8 luma pixels.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Mv {
    pub row: i16,
    pub col: i16,
}

/// What was decoded about a block; every 8x8 cell it covers holds a copy.
#[derive(Clone, Copy)]
pub(crate) struct Mi {
    pub sb_type: u8,
    /// The luma intra mode, or the inter mode (for blocks under 8x8, the
    /// last sub-block's).
    pub mode: u8,
    pub uv_mode: u8,
    pub ref_frame: [i8; 2],
    pub mv: [Mv; 2],
    /// Blocks under 8x8: each 4x4's motion vectors...
    pub bmv: [[Mv; 2]; 4],
    /// ...or intra modes.
    pub bmode: [u8; 4],
    pub skip: bool,
    pub tx_size: u8,
    pub segment_id: u8,
    pub seg_id_predicted: bool,
    pub interp_filter: u8,
}

impl Default for Mi {
    fn default() -> Self {
        Mi {
            sb_type: 0,
            mode: 0,
            uv_mode: 0,
            ref_frame: [INTRA_FRAME, NO_FRAME],
            mv: [Mv::default(); 2],
            bmv: [[Mv::default(); 2]; 4],
            bmode: [0; 4],
            skip: false,
            tx_size: 0,
            segment_id: 0,
            seg_id_predicted: false,
            interp_filter: 3,
        }
    }
}

impl Mi {
    pub fn is_inter(&self) -> bool {
        self.ref_frame[0] > INTRA_FRAME
    }

    pub fn has_second_ref(&self) -> bool {
        self.ref_frame[1] > INTRA_FRAME
    }

    /// The luma intra mode of 4x4 sub-block `b`.
    pub fn y_mode(&self, b: usize) -> u8 {
        if self.sb_type < BLOCK_8X8 { self.bmode[b] } else { self.mode }
    }
}

/// A block's motion, kept per 8x8 cell for the next frame's predictions.
#[derive(Clone, Copy, Default)]
pub(crate) struct MvRef {
    pub ref_frame: [i8; 2],
    pub mv: [Mv; 2],
}

/// One plane of a decoded picture.
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    /// Visible size.
    pub width: usize,
    pub height: usize,
    /// Rows allocated (enough for whole 64x64 blocks).
    pub rows: usize,
}

/// A decoded picture, 4:2:0: planes Y, U, V.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub planes: [Plane; 3],
    /// The colour space the stream declares (VP9's numbering: 0 unknown,
    /// 1 BT.601, 2 BT.709, 3 SMPTE-170, 4 SMPTE-240, 5 BT.2020, 6 reserved,
    /// 7 sRGB).
    pub color_space: u8,
    /// Full-range (0-255) values rather than studio range (16-235).
    pub full_range: bool,
}

impl Frame {
    fn new(width: usize, height: usize) -> Frame {
        let aw = (width + 63) & !63;
        let ah = (height + 63) & !63;
        // A spare 64-pixel margin keeps libvpx-style reads just past a
        // block's edge inside the buffer.
        let plane = |w: usize, h: usize, cw: usize, ch: usize| Plane {
            data: vec![0; (w + 64) * (h + 8)],
            stride: w + 64,
            width: cw,
            height: ch,
            rows: h + 8,
        };
        Frame {
            width,
            height,
            color_space: 0,
            full_range: false,
            planes: [
                plane(aw, ah, width, height),
                plane(aw / 2, ah / 2, width.div_ceil(2), height.div_ceil(2)),
                plane(aw / 2, ah / 2, width.div_ceil(2), height.div_ceil(2)),
            ],
        }
    }

    /// A frame of this size, all zero (for tests and tools).
    pub fn blank(width: usize, height: usize) -> Frame {
        Frame::new(width, height)
    }

    /// The MD5 libvpx's tests take of a frame: each plane's visible rows.
    pub fn md5(&self) -> [u8; 16] {
        let mut m = crate::md5::Md5::new();
        for p in &self.planes {
            for row in 0..p.height {
                m.update(&p.data[row * p.stride..row * p.stride + p.width]);
            }
        }
        m.finish()
    }
}

#[derive(Clone, Default)]
pub(crate) struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal_update: bool,
    pub abs_delta: bool,
    pub tree_probs: [u8; 7],
    pub pred_probs: [u8; 3],
    pub feature_enabled: [[bool; 4]; 8],
    pub feature_data: [[i16; 4]; 8],
}

impl Segmentation {
    pub fn active(&self, seg: usize, feature: usize) -> bool {
        self.enabled && self.feature_enabled[seg][feature]
    }
}

/// The frame header, uncompressed and compressed parts.
#[derive(Clone, Default)]
pub(crate) struct Header {
    pub show_existing_frame: bool,
    pub key_frame: bool,
    pub show_frame: bool,
    pub error_resilient: bool,
    pub intra_only: bool,
    pub reset_frame_context: u32,
    pub refresh_frame_flags: u8,
    pub ref_index: [usize; 3],
    /// Indexed by reference frame (LAST..ALTREF; [0] unused).
    pub sign_bias: [bool; 4],
    pub width: usize,
    pub height: usize,
    pub allow_hp: bool,
    pub interp_filter: u8,
    pub refresh_frame_context: bool,
    pub frame_parallel: bool,
    pub frame_context_idx: usize,
    pub filter_level: u8,
    pub sharpness: u8,
    pub base_q: i32,
    pub y_dc_delta: i32,
    pub uv_dc_delta: i32,
    pub uv_ac_delta: i32,
    pub lossless: bool,
    pub tile_cols_log2: u32,
    pub tile_rows_log2: u32,
    pub tx_mode: u8,
    /// 0 single, 1 compound, 2 chosen per block.
    pub reference_mode: u8,
    pub comp_fixed_ref: i8,
    pub comp_var_ref: [i8; 2],
}

impl Header {
    pub fn intra(&self) -> bool {
        self.key_frame || self.intra_only
    }
}

/// Runs a decoder's work on several threads. The decoder is `no_std` and
/// can't start threads itself, so whoever uses it supplies them (Genesis's
/// `genesis::thread`, or `std::thread` on the build machine).
pub trait Pool: Send + Sync {
    /// Calls `job(i)` once for each `i` in `0..count`, on as many threads
    /// as it likes at once, and returns when every call has.
    ///
    /// A job may wait for lower-numbered jobs to make progress (the loop
    /// filter's rows do), so jobs must start in increasing order, and a
    /// job may only be run after every lower one has started (running them
    /// one by one in order is fine).
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync));

    /// Called while a job waits for another: spin, or let another thread
    /// run (on a machine with fewer cores than threads).
    fn relax(&self) {
        core::hint::spin_loop();
    }
}

pub struct Decoder {
    refs: [Option<Arc<Frame>>; 8],
    contexts: [FrameContext; 4],
    seg: Segmentation,
    ref_deltas: [i8; 4],
    mode_deltas: [i8; 2],
    mode_ref_delta_enabled: bool,
    // State carried from the previous frame.
    width: usize,
    height: usize,
    last_width: usize,
    last_height: usize,
    last_show_frame: bool,
    last_key_frame: bool,
    key_frame: bool,
    intra_only: bool,
    last_intra_only: bool,
    prev_mvs: Vec<MvRef>,
    seg_map: Vec<u8>,
    last_seg_map: Vec<u8>,
    comp_fixed_ref: i8,
    comp_var_ref: [i8; 2],
    sign_bias: [bool; 4],
    started: bool,
    color_space: u8,
    full_range: bool,
    /// Frames to reuse once nothing else holds them.
    frames: Vec<Arc<Frame>>,
    /// Threads for tile columns, if given.
    pool: Option<Arc<dyn Pool>>,
    /// Each tile column's working memory, kept between frames.
    strips: Vec<decode::Strip>,
    /// Use the AVX2 code (when the processor has it).
    simd: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            refs: Default::default(),
            contexts: core::array::from_fn(|_| FrameContext::defaults()),
            seg: Segmentation::default(),
            ref_deltas: [1, 0, -1, -1],
            mode_deltas: [0, 0],
            mode_ref_delta_enabled: false,
            width: 0,
            height: 0,
            last_width: 0,
            last_height: 0,
            last_show_frame: false,
            last_key_frame: false,
            key_frame: false,
            intra_only: false,
            last_intra_only: false,
            prev_mvs: Vec::new(),
            seg_map: Vec::new(),
            last_seg_map: Vec::new(),
            comp_fixed_ref: ALTREF_FRAME,
            comp_var_ref: [LAST_FRAME, GOLDEN_FRAME],
            sign_bias: [false; 4],
            started: false,
            color_space: 0,
            full_range: false,
            frames: Vec::new(),
            pool: None,
            strips: Vec::new(),
            simd: simd::avx2(),
        }
    }

    /// Decodes tile columns on `pool`'s threads from now on. (Streams of
    /// 1080p and up usually have 4 or more tile columns.)
    pub fn set_pool(&mut self, pool: Arc<dyn Pool>) {
        self.pool = Some(pool);
    }

    /// Whether to use the AVX2 code where the processor has it (it does by
    /// default; tests compare both).
    pub fn set_simd(&mut self, on: bool) {
        self.simd = on && simd::avx2();
    }

    /// Decodes a packet (one frame, or a superframe of several) and returns
    /// the frame to show, if any. Like libvpx, a packet shows at most one
    /// frame: its last, if that one is shown (a superframe of spatial layers
    /// shows its largest).
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Arc<Frame>>> {
        let mut shown = Vec::new();
        match superframe_index(data) {
            Some(sizes) => {
                let mut pos = 0;
                for size in sizes {
                    let frame = data.get(pos..pos + size).ok_or("damaged superframe")?;
                    self.decode_frame(frame, &mut shown)?;
                    pos += size;
                }
            }
            None => {
                let mut pos = 0;
                while pos < data.len() {
                    let used = self.decode_frame(&data[pos..], &mut shown)?;
                    pos += used.max(1);
                    // Skip zero padding after a frame.
                    while pos < data.len() && data[pos] == 0 {
                        pos += 1;
                    }
                }
            }
        }
        Ok(shown.pop().flatten())
    }

    /// Decodes one frame; returns how many bytes it used.
    fn decode_frame(&mut self, data: &[u8], shown: &mut Vec<Option<Arc<Frame>>>) -> Result<usize> {
        let mut h = Header::default();
        let mut br = BitReader::new(data);
        self.last_key_frame = self.key_frame;
        self.last_intra_only = self.intra_only;

        if br.literal(2) != 2 {
            return Err("not a VP9 frame");
        }
        let profile = br.bit() | (br.bit() << 1);
        if profile == 3 {
            br.bit();
        }
        if profile != 0 {
            return Err("only VP9 profile 0 (8-bit 4:2:0) is supported");
        }
        h.show_existing_frame = br.flag();
        if h.show_existing_frame {
            let index = br.literal(3) as usize;
            let frame = self.refs[index].clone().ok_or("the frame to show was never decoded")?;
            shown.push(Some(frame));
            self.last_width = self.width;
            self.last_height = self.height;
            return Ok(1);
        }
        h.key_frame = br.bit() == 0;
        h.show_frame = br.flag();
        h.error_resilient = br.flag();

        if h.key_frame {
            sync_code(&mut br)?;
            (self.color_space, self.full_range) = color_config(&mut br)?;
            h.refresh_frame_flags = 0xff;
            self.frame_size(&mut br, &mut h);
            self.started = true;
        } else {
            h.intra_only = if h.show_frame { false } else { br.flag() };
            if !self.started && !h.intra_only {
                return Err("the video doesn't start with a keyframe");
            }
            h.reset_frame_context = if h.error_resilient { 0 } else { br.literal(2) };
            if h.intra_only {
                sync_code(&mut br)?;
                // Profile 0's intra-only frames are BT.601, studio range.
                (self.color_space, self.full_range) = (1, false);
                if !self.started {
                    // Starting from an intra-only frame: no references yet.
                    self.refs = Default::default();
                    self.started = true;
                }
                h.refresh_frame_flags = br.literal(8) as u8;
                self.frame_size(&mut br, &mut h);
            } else {
                h.refresh_frame_flags = br.literal(8) as u8;
                for i in 0..3 {
                    h.ref_index[i] = br.literal(3) as usize;
                    if self.refs[h.ref_index[i]].is_none() {
                        return Err("a reference frame is missing");
                    }
                    h.sign_bias[1 + i] = br.flag();
                }
                // Frame size, possibly copied from a reference.
                let mut found = false;
                for i in 0..3 {
                    if br.flag() {
                        let r = self.refs[h.ref_index[i]].as_ref().unwrap();
                        h.width = r.width;
                        h.height = r.height;
                        found = true;
                        break;
                    }
                }
                if !found {
                    h.width = br.literal(16) as usize + 1;
                    h.height = br.literal(16) as usize + 1;
                }
                if br.flag() {
                    br.literal(32); // render size
                }
                self.resize(h.width, h.height);
                h.allow_hp = br.flag();
                h.interp_filter = if br.flag() { SWITCHABLE } else { [1, 0, 2, 3][br.literal(2) as usize] };
            }
        }
        self.key_frame = h.key_frame;
        self.intra_only = h.intra_only;

        if !h.error_resilient {
            h.refresh_frame_context = br.flag();
            h.frame_parallel = br.flag();
        } else {
            h.refresh_frame_context = false;
            h.frame_parallel = true;
        }
        h.frame_context_idx = br.literal(2) as usize;

        if h.intra() || h.error_resilient {
            self.setup_past_independence(&h);
            h.frame_context_idx = 0;
        }
        if h.intra() {
            self.sign_bias = [false; 4];
        } else {
            self.sign_bias = h.sign_bias;
        }
        h.sign_bias = self.sign_bias;

        // Loop filter.
        h.filter_level = br.literal(6) as u8;
        h.sharpness = br.literal(3) as u8;
        self.mode_ref_delta_enabled = br.flag();
        if self.mode_ref_delta_enabled && br.flag() {
            for i in 0..4 {
                if br.flag() {
                    self.ref_deltas[i] = br.signed(6) as i8;
                }
            }
            for i in 0..2 {
                if br.flag() {
                    self.mode_deltas[i] = br.signed(6) as i8;
                }
            }
        }
        // Quantizers.
        h.base_q = br.literal(8) as i32;
        let delta = |br: &mut BitReader| if br.flag() { br.signed(4) } else { 0 };
        h.y_dc_delta = delta(&mut br);
        h.uv_dc_delta = delta(&mut br);
        h.uv_ac_delta = delta(&mut br);
        h.lossless = h.base_q == 0 && h.y_dc_delta == 0 && h.uv_dc_delta == 0 && h.uv_ac_delta == 0;
        // Segmentation.
        self.read_segmentation(&mut br);
        // Tiles.
        let mi_cols = h.width.div_ceil(8);
        let sb_cols = mi_cols.div_ceil(8);
        let mut min_log2 = 0;
        while (64 << min_log2) < sb_cols {
            min_log2 += 1;
        }
        let mut max_log2 = 1;
        while (sb_cols >> max_log2) >= 4 {
            max_log2 += 1;
        }
        max_log2 -= 1;
        h.tile_cols_log2 = min_log2;
        while h.tile_cols_log2 < max_log2 && br.flag() {
            h.tile_cols_log2 += 1;
        }
        h.tile_rows_log2 = br.bit();
        if h.tile_rows_log2 != 0 {
            h.tile_rows_log2 += br.bit();
        }
        let header_size = br.literal(16) as usize;
        if header_size == 0 || br.overran() {
            return Err("damaged frame header");
        }
        let start = br.bytes_read();
        let compressed = data.get(start..start + header_size).ok_or("truncated frame")?;

        // Probabilities: this frame starts from a saved context, updated by
        // the compressed header.
        let mut fc = self.contexts[h.frame_context_idx].clone();
        self.read_compressed_header(compressed, &mut h, &mut fc)?;

        let use_prev_mvs = !h.error_resilient
            && h.width == self.last_width
            && h.height == self.last_height
            && !self.last_intra_only
            && self.last_show_frame
            && !self.last_key_frame;

        if h.width * h.height > MAX_PIXELS {
            return Err("the video is too big (over 64 megapixels a frame)");
        }
        let mut frame = self.new_frame(h.width, h.height);
        frame.color_space = self.color_space;
        frame.full_range = self.full_range;
        let mut counts = Counts::new();
        let tiles = &data[start + header_size..];
        let (mvs, end) = decode::decode_tiles(self, &h, &fc, use_prev_mvs, tiles, &mut frame, &mut counts)?;

        // Adapt the probabilities to what this frame used.
        if !h.error_resilient && !h.frame_parallel {
            let pre = &self.contexts[h.frame_context_idx];
            probs::adapt_coef(&mut fc, pre, &counts, h.intra(), self.last_key_frame);
            if !h.intra() {
                probs::adapt_modes(&mut fc, pre, &counts, h.interp_filter == SWITCHABLE, h.tx_mode == TX_MODE_SELECT);
                probs::adapt_mv(&mut fc, pre, &counts, h.allow_hp);
            }
        }
        if h.refresh_frame_context {
            self.contexts[h.frame_context_idx] = fc;
        }

        let frame = Arc::new(frame);
        self.frames.push(frame.clone());
        for i in 0..8 {
            if h.refresh_frame_flags & (1 << i) != 0 {
                self.refs[i] = Some(frame.clone());
            }
        }
        shown.push(h.show_frame.then_some(frame));
        self.last_show_frame = h.show_frame;
        if !h.intra() {
            self.prev_mvs = mvs;
        } else {
            // An intra frame's motion is never used (use_prev_mvs).
            self.prev_mvs = mvs;
        }
        if self.seg.enabled {
            core::mem::swap(&mut self.seg_map, &mut self.last_seg_map);
        }
        self.last_width = self.width;
        self.last_height = self.height;
        Ok(start + header_size + end)
    }

    /// A frame to decode into: a pooled one nothing else uses any more, or
    /// a new one. Every pixel a frame's decoding reads, it writes first, so
    /// reused frames needn't be cleared.
    fn new_frame(&mut self, width: usize, height: usize) -> Frame {
        // Forget pooled frames of another size, and keep a few.
        self.frames.retain(|f| f.width == width && f.height == height);
        if let Some(i) = self.frames.iter().position(|f| Arc::strong_count(f) == 1) {
            if let Ok(frame) = Arc::try_unwrap(self.frames.swap_remove(i)) {
                return frame;
            }
        }
        Frame::new(width, height)
    }

    fn frame_size(&mut self, br: &mut BitReader, h: &mut Header) {
        h.width = br.literal(16) as usize + 1;
        h.height = br.literal(16) as usize + 1;
        if br.flag() {
            br.literal(32); // render size
        }
        self.resize(h.width, h.height);
    }

    /// A new frame size resets the per-cell state that depends on it.
    fn resize(&mut self, width: usize, height: usize) {
        if width * height > MAX_PIXELS {
            return; // refused before decoding (see MAX_PIXELS)
        }
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
            let cells = width.div_ceil(8) * height.div_ceil(8);
            self.last_seg_map = vec![0; cells];
            self.seg_map.resize(cells, 0);
        }
    }

    fn setup_past_independence(&mut self, h: &Header) {
        self.seg.feature_enabled = [[false; 4]; 8];
        self.seg.feature_data = [[0; 4]; 8];
        self.seg.abs_delta = false;
        self.last_seg_map.fill(0);
        self.seg_map.fill(0);
        self.ref_deltas = [1, 0, -1, -1];
        self.mode_deltas = [0, 0];
        let defaults = FrameContext::defaults();
        if h.key_frame || h.error_resilient || h.reset_frame_context == 3 {
            for c in &mut self.contexts {
                *c = defaults.clone();
            }
        } else if h.reset_frame_context == 2 {
            self.contexts[h.frame_context_idx] = defaults;
        }
    }

    fn read_segmentation(&mut self, br: &mut BitReader) {
        let seg = &mut self.seg;
        seg.update_map = false;
        seg.enabled = br.flag();
        if !seg.enabled {
            return;
        }
        seg.update_map = br.flag();
        if seg.update_map {
            for p in seg.tree_probs.iter_mut() {
                *p = if br.flag() { br.literal(8) as u8 } else { 255 };
            }
            seg.temporal_update = br.flag();
            for p in seg.pred_probs.iter_mut() {
                *p = if seg.temporal_update && br.flag() { br.literal(8) as u8 } else { 255 };
            }
        }
        if br.flag() {
            seg.abs_delta = br.flag();
            seg.feature_enabled = [[false; 4]; 8];
            seg.feature_data = [[0; 4]; 8];
            const BITS: [u32; 4] = [8, 6, 2, 0];
            const MAX: [i32; 4] = [255, 63, 3, 0];
            const SIGNED: [bool; 4] = [true, true, false, false];
            for i in 0..8 {
                for j in 0..4 {
                    let mut data = 0;
                    if br.flag() {
                        seg.feature_enabled[i][j] = true;
                        data = (br.literal(BITS[j]) as i32).min(MAX[j]);
                        if SIGNED[j] && br.flag() {
                            data = -data;
                        }
                    }
                    seg.feature_data[i][j] = data as i16;
                }
            }
        }
    }

    fn read_compressed_header(&mut self, data: &[u8], h: &mut Header, fc: &mut FrameContext) -> Result<()> {
        let mut r = BoolDecoder::new(data).ok_or("damaged compressed header")?;
        h.tx_mode = if h.lossless {
            0
        } else {
            let mut m = r.literal(2) as u8;
            if m == 3 {
                m += r.bit() as u8;
            }
            m
        };
        if h.tx_mode == TX_MODE_SELECT {
            for i in 0..2 {
                diff_update(&mut r, &mut fc.tx8[i][0]);
            }
            for i in 0..2 {
                for j in 0..2 {
                    diff_update(&mut r, &mut fc.tx16[i][j]);
                }
            }
            for i in 0..2 {
                for j in 0..3 {
                    diff_update(&mut r, &mut fc.tx32[i][j]);
                }
            }
        }
        // Coefficient probabilities, for each transform size in use.
        let max_tx = [0, 1, 2, 3, 3][h.tx_mode as usize];
        for t in 0..=max_tx {
            if r.bit() != 0 {
                for i in 0..2 {
                    for j in 0..2 {
                        for k in 0..6 {
                            for l in 0..if k == 0 { 3 } else { 6 } {
                                for m in 0..3 {
                                    diff_update(&mut r, &mut fc.coef[t][i][j][k][l][m]);
                                }
                            }
                        }
                    }
                }
            }
        }
        for i in 0..3 {
            diff_update(&mut r, &mut fc.skip[i]);
        }
        if !h.intra() {
            for i in 0..7 {
                for j in 0..3 {
                    diff_update(&mut r, &mut fc.inter_mode[i][j]);
                }
            }
            if h.interp_filter == SWITCHABLE {
                for j in 0..4 {
                    for i in 0..2 {
                        diff_update(&mut r, &mut fc.interp_filter[j][i]);
                    }
                }
            }
            for i in 0..4 {
                diff_update(&mut r, &mut fc.is_inter[i]);
            }
            // Reference mode: compound prediction needs references on both
            // sides in time.
            let compound_allowed = (2..4).any(|i| h.sign_bias[i] != h.sign_bias[1]);
            h.reference_mode = if compound_allowed && r.bit() != 0 { if r.bit() != 0 { 2 } else { 1 } } else { 0 };
            if h.reference_mode != 0 {
                let sb = &h.sign_bias;
                let (fixed, var) = if sb[1] == sb[2] {
                    (ALTREF_FRAME, [LAST_FRAME, GOLDEN_FRAME])
                } else if sb[1] == sb[3] {
                    (GOLDEN_FRAME, [LAST_FRAME, ALTREF_FRAME])
                } else {
                    (LAST_FRAME, [GOLDEN_FRAME, ALTREF_FRAME])
                };
                self.comp_fixed_ref = fixed;
                self.comp_var_ref = var;
            }
            h.comp_fixed_ref = self.comp_fixed_ref;
            h.comp_var_ref = self.comp_var_ref;
            if h.reference_mode == 2 {
                for i in 0..5 {
                    diff_update(&mut r, &mut fc.comp_inter[i]);
                }
            }
            if h.reference_mode != 1 {
                for i in 0..5 {
                    diff_update(&mut r, &mut fc.single_ref[i][0]);
                    diff_update(&mut r, &mut fc.single_ref[i][1]);
                }
            }
            if h.reference_mode != 0 {
                for i in 0..5 {
                    diff_update(&mut r, &mut fc.comp_ref[i]);
                }
            }
            for j in 0..4 {
                for i in 0..9 {
                    diff_update(&mut r, &mut fc.y_mode[j][i]);
                }
            }
            for j in 0..16 {
                for i in 0..3 {
                    diff_update(&mut r, &mut fc.partition[j][i]);
                }
            }
            // Motion vector probabilities.
            let mv_update = |r: &mut BoolDecoder, p: &mut u8| {
                if r.read(252) {
                    *p = ((r.literal(7) << 1) | 1) as u8;
                }
            };
            for p in fc.mv_joints.iter_mut() {
                mv_update(&mut r, p);
            }
            for c in fc.mv.iter_mut() {
                mv_update(&mut r, &mut c.sign);
                for p in c.classes.iter_mut() {
                    mv_update(&mut r, p);
                }
                mv_update(&mut r, &mut c.class0[0]);
                for p in c.bits.iter_mut() {
                    mv_update(&mut r, p);
                }
            }
            for c in fc.mv.iter_mut() {
                for fp in c.class0_fp.iter_mut() {
                    for p in fp.iter_mut() {
                        mv_update(&mut r, p);
                    }
                }
                for p in c.fp.iter_mut() {
                    mv_update(&mut r, p);
                }
            }
            if h.allow_hp {
                for c in fc.mv.iter_mut() {
                    mv_update(&mut r, &mut c.class0_hp);
                    mv_update(&mut r, &mut c.hp);
                }
            }
        }
        Ok(())
    }
}

fn sync_code(br: &mut BitReader) -> Result<()> {
    if br.literal(24) != 0x498342 {
        return Err("damaged VP9 keyframe (bad sync code)");
    }
    Ok(())
}

/// Profile 0's colour config: 8-bit; the colour space, then the range
/// (4:2:0 implied).
fn color_config(br: &mut BitReader) -> Result<(u8, bool)> {
    let color_space = br.literal(3) as u8;
    if color_space == 7 {
        return Err("RGB VP9 video isn't supported in profile 0");
    }
    Ok((color_space, br.flag()))
}

/// A probability update in the compressed header: rare (probability 252
/// of no update), coded as a sub-exponential delta from the old value.
fn diff_update(r: &mut BoolDecoder, p: &mut u8) {
    if !r.read(252) {
        return;
    }
    let delp = if r.bit() == 0 {
        r.literal(4)
    } else if r.bit() == 0 {
        r.literal(4) + 16
    } else if r.bit() == 0 {
        r.literal(5) + 32
    } else {
        let v = r.literal(7);
        (if v < 65 { v } else { (v << 1) - 65 + r.bit() }) + 64
    };
    *p = inv_remap_prob(delp as usize, *p as i32) as u8;
}

fn inv_recenter_nonneg(v: i32, m: i32) -> i32 {
    if v > 2 * m {
        v
    } else if v & 1 != 0 {
        m - ((v + 1) >> 1)
    } else {
        m + (v >> 1)
    }
}

fn inv_remap_prob(v: usize, m: i32) -> i32 {
    let v = INV_MAP_TABLE[v.min(254)] as i32;
    let m = m - 1;
    if (m << 1) <= 255 {
        1 + inv_recenter_nonneg(v, m)
    } else {
        255 - inv_recenter_nonneg(v, 255 - 1 - m)
    }
}

/// The sizes of the frames in a superframe, from the index at its end.
fn superframe_index(data: &[u8]) -> Option<Vec<usize>> {
    let marker = *data.last()?;
    if marker & 0xe0 != 0xc0 {
        return None;
    }
    let frames = (marker & 7) as usize + 1;
    let mag = ((marker >> 3) & 3) as usize + 1;
    let index_size = 2 + mag * frames;
    if data.len() < index_size || data[data.len() - index_size] != marker {
        return None;
    }
    let index = &data[data.len() - index_size + 1..];
    let mut sizes = Vec::with_capacity(frames);
    for f in 0..frames {
        let mut size = 0usize;
        for b in 0..mag {
            size |= (index[f * mag + b] as usize) << (8 * b);
        }
        sizes.push(size);
    }
    // libvpx decodes frames of size 0 as nothing; keep them out.
    sizes.retain(|&s| s > 0);
    let total: usize = sizes.iter().sum();
    if total > data.len() - index_size {
        return None;
    }
    Some(sizes)
}
