//! An AV1 decoder, written from the AV1 bitstream specification
//! (https://aomediacodec.github.io/av1-spec/), for Genesis's Video app.
//!
//! The constant tables are generated from the specification's source by
//! `tools/gen_tables.py`. The decoder follows the specification's decoding
//! process closely (its variable names are kept where it helps checking),
//! and is checked against libaom's test vectors (`tests/av1_vectors.rs`).
//!
//! Input is a temporal unit (one IVF frame or WebM block: a sequence of
//! OBUs, in the "low overhead" format with sizes); output is the frame it
//! shows, if any.

#![cfg_attr(not(any(test, feature = "std")), no_std)]
// The code follows the specification's processes closely, indexed loops and
// all, so a reader can check it against the text line by line.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments, clippy::if_same_then_else, clippy::manual_is_multiple_of)]

extern crate alloc;

mod bits;
mod cdef;
mod cdf;
mod decode;
mod frame;
mod grain;
mod header;
mod inter;
mod intra;
mod lf;
mod lr;
mod mvpred;
mod par;
pub mod profile;
mod residual;
mod scans;
mod simd;
mod symbol;
#[allow(dead_code)]
pub mod tables;
mod txfm;
#[cfg(feature = "std")]
pub mod pool;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use bits::BitReader;
use cdf::CdfContext;
use frame::{FrameBuf, FrameState, Mv};
pub use header::{FilmGrainParams, FrameHeader, SequenceHeader};
use tables::*;

pub type Result<T> = core::result::Result<T, &'static str>;

/// The most pixels a frame may have (16384 x 16384 would be 1 GiB of
/// samples; more is damage).
pub const MAX_PIXELS: usize = 8192 * 8192;

/// Runs `job(i)` for i in 0..count, possibly on several threads, returning
/// when all have finished.
pub trait Pool: Send + Sync {
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync));
}

/// A decoded picture. Samples are 16-bit whatever the bit depth. The
/// samples are shared with the decoder's reference frames, not copied.
#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u32,
    pub subsampling_x: usize,
    pub subsampling_y: usize,
    pub mono_chrome: bool,
    pic: Arc<FrameBuf>,
    /// Monochrome video's U and V: mid-grey, rows of the chroma width.
    grey: Option<Arc<Vec<u16>>>,
    pub color_primaries: u32,
    pub transfer_characteristics: u32,
    pub matrix_coefficients: u32,
    pub full_range: bool,
}

impl Frame {
    /// Plane `p` (Y, U, V): rows of `stride(p)` samples, `plane_size(p)`
    /// of them visible.
    pub fn plane(&self, p: usize) -> &[u16] {
        match &self.grey {
            Some(grey) if p > 0 => grey,
            _ => &self.pic.planes[p].data,
        }
    }

    pub fn stride(&self, p: usize) -> usize {
        match &self.grey {
            Some(_) if p > 0 => self.plane_size(1).0,
            _ => self.pic.planes[p].stride,
        }
    }

    /// The size of plane `p` in samples.
    pub fn plane_size(&self, p: usize) -> (usize, usize) {
        if p == 0 {
            (self.width, self.height)
        } else {
            ((self.width + self.subsampling_x) >> self.subsampling_x, (self.height + self.subsampling_y) >> self.subsampling_y)
        }
    }

    /// The MD5 libaom's tests take of a frame: each plane's visible rows,
    /// one byte a sample for 8-bit video, two (little-endian) otherwise.
    pub fn md5(&self) -> [u8; 16] {
        let mut m = md5::Md5::new();
        self.hash(&mut m, true);
        m.finish()
    }

    /// Adds the frame to a running MD5 as `md5()` does; without
    /// `mono_chroma`, monochrome frames contribute luma only (as dav1d's
    /// MD5 output, which the Argon conformance suite's references use).
    pub fn hash(&self, m: &mut md5::Md5, mono_chroma: bool) {
        let mut row8 = Vec::new();
        let planes = if self.mono_chrome && !mono_chroma { 1 } else { 3 };
        for p in 0..planes {
            let (w, h) = self.plane_size(p);
            for y in 0..h {
                let stride = self.stride(p);
                let row = &self.plane(p)[y * stride..y * stride + w];
                row8.clear();
                if self.bit_depth == 8 {
                    row8.extend(row.iter().map(|&v| v as u8));
                } else {
                    for &v in row {
                        row8.extend_from_slice(&v.to_le_bytes());
                    }
                }
                m.update(&row8);
            }
        }
    }
}

pub mod md5;

/// Whether a temporal unit (OBUs with size fields) starts a shown key
/// frame, so decoding can start there (for seeking in files that don't mark
/// keyframes, such as IVF). Looks at the first frame header's first bits.
pub fn is_keyframe(tu: &[u8]) -> bool {
    let mut pos = 0;
    while pos < tu.len() {
        let h = tu[pos];
        let obu_type = ((h >> 3) & 15) as usize;
        let ext = ((h >> 2) & 1) as usize;
        if h & 2 == 0 {
            return false;
        }
        let Some(rest) = tu.get(pos + 1 + ext..) else { return false };
        let Ok((size, n)) = bits::leb128(rest) else { return false };
        let start = pos + 1 + ext + n;
        let Some(payload) = tu.get(start..start + size as usize) else { return false };
        match obu_type {
            // A still picture's reduced header: every frame is a key frame.
            OBU_SEQUENCE_HEADER if payload.first().is_some_and(|b| b & 0x08 != 0) => return true,
            OBU_FRAME | OBU_FRAME_HEADER => {
                let Some(&b) = payload.first() else { return false };
                // show_existing_frame, frame_type (2 bits), show_frame.
                return b & 0x80 == 0 && (b >> 5) & 3 == 0 && b & 0x10 != 0;
            }
            _ => {}
        }
        pos = start + size as usize;
    }
    false
}

/// What a reference slot holds (section 7.20).
#[derive(Clone, Default)]
pub(crate) struct RefSlot {
    pub valid: bool,
    pub frame_id: u32,
    pub upscaled_width: usize,
    pub frame_height: usize,
    pub render_width: usize,
    pub render_height: usize,
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub frame_type: u8,
    pub subsampling_x: usize,
    pub subsampling_y: usize,
    pub bit_depth: u32,
    pub order_hint: u32,
    pub saved_order_hints: [u32; 8],
    pub frame: Option<Arc<FrameBuf>>,
    /// SavedRefFrames and SavedMvs, at 8x8 granularity (the odd 4x4
    /// positions, the only ones the decoding process reads).
    pub saved_ref_frames: Option<Arc<Vec<i8>>>,
    pub saved_mvs: Option<Arc<Vec<Mv>>>,
    pub saved_mf_stride: usize,
    pub saved_gm_params: [[i32; 6]; 8],
    pub saved_segment_ids: Option<Arc<Vec<u8>>>,
    pub saved_seg_stride: usize,
    pub cdfs: Option<Arc<CdfContext>>,
    pub film_grain: FilmGrainParams,
    pub loop_filter_ref_deltas: [i32; 8],
    pub loop_filter_mode_deltas: [i32; 2],
    pub feature_enabled: [[bool; 8]; 8],
    pub feature_data: [[i32; 8]; 8],
}

pub struct Decoder {
    seq: Option<SequenceHeader>,
    refs: [RefSlot; 8],
    fh: FrameHeader,
    seen_frame_header: bool,
    operating_point_idc: u32,
    frame: Option<FrameState>,
    tile_num: usize,
    outputs: Vec<Frame>,
    pool: Option<Arc<dyn Pool>>,
    /// AVX2 allowed (it is used when the processor has it).
    simd: bool,
    /// Pictures, the last frame's state and tile buffers, kept for reuse.
    pics: frame::PicturePool,
    spare: Option<FrameState>,
    tile_bufs: Vec<decode::TileBufs>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            seq: None,
            refs: Default::default(),
            fh: FrameHeader::default(),
            seen_frame_header: false,
            operating_point_idc: 0,
            frame: None,
            tile_num: 0,
            outputs: Vec::new(),
            pool: None,
            simd: true,
            pics: Default::default(),
            spare: None,
            tile_bufs: Vec::new(),
        }
    }

    /// Threads to decode with (tiles and loop filters run on them).
    pub fn set_pool(&mut self, pool: Arc<dyn Pool>) {
        self.pool = Some(pool);
    }

    /// Whether to use the AVX2 code where the processor has it (on by
    /// default; off decodes with the plain Rust code only, which gives the
    /// same pictures).
    pub fn set_simd(&mut self, on: bool) {
        self.simd = on;
    }

    /// The sequence header seen last, if any.
    pub fn sequence_header(&self) -> Option<&SequenceHeader> {
        self.seq.as_ref()
    }

    /// Reads an AV1CodecConfigurationRecord (`av1C`: what Matroska/WebM's
    /// CodecPrivate and MP4's av1C box hold) and decodes the configuration
    /// OBUs in it (the sequence header).
    pub fn set_codec_private(&mut self, av1c: &[u8]) -> Result<()> {
        if av1c.len() < 4 || av1c[0] != 0x81 {
            return Err("not an AV1 codec configuration record");
        }
        let mut pos = 4;
        while pos < av1c.len() {
            pos += self.decode_obu(&av1c[pos..], None)?;
        }
        Ok(())
    }

    /// Decodes one temporal unit (OBUs with size fields, as IVF, WebM and
    /// MP4 carry them); returns the frame it shows (the last one, when it
    /// shows several: the highest spatial layer, as libaom does).
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Frame>> {
        self.outputs.clear();
        let mut pos = 0;
        while pos < data.len() {
            pos += self.decode_obu(&data[pos..], None)?;
        }
        Ok(self.outputs.pop())
    }

    /// Like `decode`, but returns every frame shown (all spatial layers).
    pub fn decode_all(&mut self, data: &[u8]) -> Result<Vec<Frame>> {
        self.outputs.clear();
        let mut pos = 0;
        while pos < data.len() {
            pos += self.decode_obu(&data[pos..], None)?;
        }
        Ok(core::mem::take(&mut self.outputs))
    }

    /// Decodes one temporal unit in the length-delimited format of Annex B
    /// (without its leading temporal_unit_size); returns every frame shown.
    pub fn decode_annexb(&mut self, tu: &[u8]) -> Result<Vec<Frame>> {
        self.outputs.clear();
        let mut pos = 0;
        while pos < tu.len() {
            let (frame_unit_size, n) = bits::leb128(&tu[pos..])?;
            pos += n;
            let end = pos.checked_add(frame_unit_size as usize).filter(|&e| e <= tu.len()).ok_or("a frame unit runs past its temporal unit")?;
            while pos < end {
                let (obu_length, n) = bits::leb128(&tu[pos..end])?;
                pos += n;
                let obu_end = pos.checked_add(obu_length as usize).filter(|&e| e <= end).ok_or("an OBU runs past its frame unit")?;
                self.decode_obu(&tu[pos..obu_end], Some(obu_length as usize))?;
                pos = obu_end;
            }
        }
        Ok(core::mem::take(&mut self.outputs))
    }

    /// Decodes the OBU at the start of `data`; returns its length. With
    /// `length` (Annex B's obu_length), the OBU is exactly that long.
    fn decode_obu(&mut self, data: &[u8], length: Option<usize>) -> Result<usize> {
        let r = self.decode_obu_inner(data, length);
        if r.is_err() {
            // Damaged data: whatever frame was being decoded is abandoned.
            self.frame = None;
            self.seen_frame_header = false;
        }
        r
    }

    fn decode_obu_inner(&mut self, data: &[u8], length: Option<usize>) -> Result<usize> {
        let mut br = BitReader::new(data);
        if br.f(1)? != 0 {
            return Err("an OBU's forbidden bit is set");
        }
        let obu_type = br.f(4)? as usize;
        let extension = br.flag()?;
        let has_size = br.flag()?;
        br.f(1)?;
        let (mut temporal_id, mut spatial_id) = (0, 0);
        if extension {
            temporal_id = br.f(3)?;
            spatial_id = br.f(2)?;
            br.f(3)?;
        }
        let mut header_len = 1 + extension as usize;
        let obu_size = if has_size {
            let (v, n) = bits::leb128(data.get(header_len..).ok_or("an OBU header is cut short")?)?;
            header_len += n;
            v as usize
        } else if let Some(len) = length {
            len.checked_sub(header_len).ok_or("an OBU is shorter than its header")?
        } else {
            data.len() - header_len
        };
        let end = header_len.checked_add(obu_size).filter(|&e| e <= data.len()).ok_or("an OBU runs past the end of its data")?;
        let payload = &data[header_len..end];
        let consumed = length.unwrap_or(end);
        if obu_type != OBU_SEQUENCE_HEADER && obu_type != OBU_TEMPORAL_DELIMITER && self.operating_point_idc != 0 && extension {
            let in_t = (self.operating_point_idc >> temporal_id) & 1 != 0;
            let in_s = (self.operating_point_idc >> (spatial_id + 8)) & 1 != 0;
            if !in_t || !in_s {
                return Ok(consumed);
            }
        }
        match obu_type {
            OBU_SEQUENCE_HEADER => {
                let mut br = BitReader::new(payload);
                let seq = SequenceHeader::parse(&mut br)?;
                // Operating point 0: all layers.
                self.operating_point_idc = seq.operating_point_idc[0];
                if self.seq.as_ref() != Some(&seq) {
                    // A new sequence: a frame in progress can't continue.
                    self.frame = None;
                    self.seen_frame_header = false;
                }
                self.seq = Some(seq);
            }
            OBU_TEMPORAL_DELIMITER => self.seen_frame_header = false,
            OBU_FRAME_HEADER | OBU_REDUNDANT_FRAME_HEADER => {
                if obu_type == OBU_FRAME_HEADER {
                    // A new frame: one before it that didn't finish is lost.
                    self.seen_frame_header = false;
                }
                let mut br = BitReader::new(payload);
                self.frame_header_obu(&mut br, temporal_id, spatial_id)?;
            }
            OBU_FRAME => {
                self.seen_frame_header = false;
                let mut br = BitReader::new(payload);
                self.frame_header_obu(&mut br, temporal_id, spatial_id)?;
                br.byte_alignment();
                let rest = payload.get(br.position() / 8..).ok_or("a frame OBU is cut short")?;
                self.tile_group_obu(rest)?;
            }
            OBU_TILE_GROUP => {
                if !self.seen_frame_header || self.frame.is_none() {
                    return Err("tile data without a frame header");
                }
                self.tile_group_obu(payload)?;
            }
            _ => {}
        }
        Ok(consumed)
    }

    fn frame_header_obu(&mut self, br: &mut BitReader, temporal_id: u32, spatial_id: u32) -> Result<()> {
        if self.seen_frame_header {
            // frame_header_copy( ): identical to the one being decoded.
            return Ok(());
        }
        self.seen_frame_header = true;
        self.uncompressed_header(br, temporal_id, spatial_id)?;
        if self.fh.show_existing_frame {
            self.show_existing_frame()?;
            self.seen_frame_header = false;
        } else {
            self.tile_num = 0;
            profile::time(profile::Stage::Setup, || self.start_frame())?;
        }
        Ok(())
    }

    /// Sets up the frame state after the header: CDFs, previous segment
    /// ids, restoration units, motion field estimation.
    fn start_frame(&mut self) -> Result<()> {
        let seq = self.seq.as_ref().unwrap();
        let fh = &self.fh;
        let cdf = if fh.primary_ref_frame == PRIMARY_REF_NONE {
            alloc::boxed::Box::new(CdfContext::new(fh.base_q_idx))
        } else {
            let slot = &self.refs[fh.ref_frame_idx[fh.primary_ref_frame]];
            let mut c = alloc::boxed::Box::new((**slot.cdfs.as_ref().unwrap()).clone());
            c.clear_counts();
            c
        };
        let cur = self.pics.take(
            fh.upscaled_width.max(fh.frame_width).max(fh.mi_cols * 4),
            fh.frame_height.max(fh.mi_rows * 4),
            seq.num_planes,
            seq.bit_depth,
            seq.subsampling_x,
            seq.subsampling_y,
        );
        let mut f = match self.spare.take() {
            Some(s) => s.reuse(fh.mi_rows, fh.mi_cols, cur, cdf),
            None => FrameState::new(fh.mi_rows, fh.mi_cols, cur, cdf),
        };
        f.avx2 = self.simd && simd::avx2();
        // load_previous_segment_ids( )
        if fh.primary_ref_frame != PRIMARY_REF_NONE {
            let slot = &self.refs[fh.ref_frame_idx[fh.primary_ref_frame]];
            if fh.segmentation_enabled && slot.mi_cols == fh.mi_cols && slot.mi_rows == fh.mi_rows
                && let Some(ids) = &slot.saved_segment_ids {
                    for row in 0..fh.mi_rows {
                        for col in 0..fh.mi_cols {
                            f.prev_segment_ids[row * f.mi_stride + col] = ids[row * slot.saved_seg_stride + col];
                        }
                    }
                }
        }
        // Restoration units.
        for plane in 0..seq.num_planes {
            if fh.frame_restoration_type[plane] != RESTORE_NONE as u8 {
                let sub_x = if plane == 0 { 0 } else { seq.subsampling_x };
                let sub_y = if plane == 0 { 0 } else { seq.subsampling_y };
                let unit_size = fh.loop_restoration_size[plane];
                let count = |frame_size: usize| ((frame_size + (unit_size >> 1)) / unit_size).max(1);
                let rows = count((fh.frame_height + (1 << sub_y >> 1)) >> sub_y);
                let cols = count((fh.upscaled_width + (1 << sub_x >> 1)) >> sub_x);
                let lr = &mut f.lr[plane];
                lr.unit_rows = rows;
                lr.unit_cols = cols;
                lr.lr_type = vec![0; rows * cols];
                lr.wiener = vec![[[0; 3]; 2]; rows * cols];
                lr.sgr_set = vec![0; rows * cols];
                lr.sgr_xqd = vec![[0; 2]; rows * cols];
            }
        }
        self.frame = Some(f);
        if self.fh.use_ref_frame_mvs {
            self.motion_field_estimation();
        }
        Ok(())
    }

    fn tile_group_obu(&mut self, data: &[u8]) -> Result<()> {
        if self.frame.is_none() {
            return Err("tile data without a frame header");
        }
        let mut br = BitReader::new(data);
        let num_tiles = self.fh.tile.cols * self.fh.tile.rows;
        let mut tile_start_and_end_present = false;
        if num_tiles > 1 {
            tile_start_and_end_present = br.flag()?;
        }
        let (tg_start, tg_end) = if num_tiles == 1 || !tile_start_and_end_present {
            (0, num_tiles - 1)
        } else {
            let bits = self.fh.tile.cols_log2 + self.fh.tile.rows_log2;
            (br.f(bits)? as usize, br.f(bits)? as usize)
        };
        if tg_start != self.tile_num || tg_end < tg_start || tg_end >= num_tiles {
            return Err("tile groups out of order");
        }
        br.byte_alignment();
        let mut pos = br.position() / 8;
        let mut tiles = Vec::new();
        for tile_num in tg_start..=tg_end {
            let last = tile_num == tg_end;
            let size = if last {
                data.len().checked_sub(pos).ok_or("tile data is cut short")?
            } else {
                let n = self.fh.tile.tile_size_bytes as usize;
                let bytes = data.get(pos..pos + n).ok_or("tile data is cut short")?;
                let mut s = 0usize;
                for (i, &b) in bytes.iter().enumerate() {
                    s |= (b as usize) << (8 * i);
                }
                pos += n;
                s + 1
            };
            let tile = data.get(pos..pos + size).ok_or("tile data is cut short")?;
            tiles.push((tile_num, tile));
            pos += size;
        }
        profile::time(profile::Stage::Tiles, || self.decode_tiles(&tiles))?;
        self.tile_num = tg_end + 1;
        if tg_end == num_tiles - 1 {
            if !self.fh.disable_frame_end_update_cdf {
                // frame_end_update_cdf( )
                let f = self.frame.as_mut().unwrap();
                if let Some(saved) = f.saved_cdf.take() {
                    f.cdf = saved;
                }
            }
            self.decode_frame_wrapup()?;
            self.seen_frame_header = false;
        }
        Ok(())
    }

    fn decode_tiles(&mut self, tiles: &[(usize, &[u8])]) -> Result<()> {
        let seq = self.seq.as_ref().unwrap();
        let fh = &self.fh;
        let f = self.frame.as_mut().unwrap();
        let refs = &self.refs;
        let kept = &mut self.tile_bufs;
        let bufs = par::Slots::from_vec((0..tiles.len()).map(|_| kept.pop().unwrap_or_default()).collect());
        let results = par::Slots::new(tiles.len());
        let shared = par::Shared::new(f);
        let job = |i: usize| {
            let (tile_num, data) = tiles[i];
            let tile_row = tile_num / fh.tile.cols;
            let tile_col = tile_num % fh.tile.cols;
            // SAFETY: a tile reads and writes only the frame state of its
            // own area (every neighbour access is limited to the tile by
            // is_inside), and the frame CDFs, which no tile writes.
            let f = unsafe { shared.get() };
            // SAFETY: job i takes buffer i only.
            let b = unsafe { bufs.take(i) }.unwrap_or_default();
            let mut t = decode::TileDec::new(seq, fh, refs, f, data, tile_row, tile_col, b);
            t.decode_tile();
            let saved = if !fh.disable_frame_end_update_cdf && tile_num == fh.tile.context_update_tile_id {
                Some(core::mem::replace(&mut t.cdf, alloc::boxed::Box::new(CdfContext::new(0))))
            } else {
                None
            };
            let overrun = t.sd.overrun();
            // SAFETY: job i writes slot i only.
            unsafe { results.set(i, (overrun, saved, t.into_bufs())) };
        };
        par::run(self.pool.as_deref(), tiles.len(), &job);
        for r in results.into_vec() {
            let (overrun, saved, b) = r.unwrap();
            if self.tile_bufs.len() < 64 {
                self.tile_bufs.push(b);
            }
            if overrun {
                return Err("a tile's data ran out");
            }
            if let Some(saved) = saved {
                f.saved_cdf = Some(saved);
            }
        }
        Ok(())
    }

    /// decode_frame_wrapup( ) for a decoded frame (section 7.4).
    fn decode_frame_wrapup(&mut self) -> Result<()> {
        let seq = self.seq.clone().unwrap();
        let mut f = self.frame.take().unwrap();
        let fh = &self.fh;
        let pool = self.pool.as_deref();
        // Post-processing: loop filter, CDEF, upscaling, loop restoration.
        if fh.loop_filter_level[0] != 0 || fh.loop_filter_level[1] != 0 {
            profile::time(profile::Stage::LoopFilter, || lf::loop_filter(&seq, fh, &mut f, pool));
        }
        // CDEF writes a new picture (it reads the deblocked one around each
        // block); restoration reads both. Without them, no copies.
        let cdef_on = seq.enable_cdef && !fh.coded_lossless && !fh.allow_intrabc;
        let pics = &mut self.pics;
        let cdef_frame = if cdef_on {
            Some(profile::time(profile::Stage::Cdef, || cdef::cdef(&seq, fh, &f, pics.copy_of(&f.cur), pool)))
        } else {
            None
        };
        let lr_frame = profile::time(profile::Stage::Restoration, || {
            let mut cur = core::mem::replace(&mut f.cur, FrameBuf::empty());
            let mut cdef_frame = cdef_frame;
            if fh.use_superres {
                cdef_frame = cdef_frame.map(|c| {
                    let up = lr::upscale(&seq, fh, &c);
                    pics.give(c);
                    up
                });
                let up = lr::upscale(&seq, fh, &cur);
                pics.give(core::mem::replace(&mut cur, up));
            }
            if fh.uses_lr {
                let src = cdef_frame.as_ref().unwrap_or(&cur);
                let out = lr::loop_restoration(&seq, fh, &f, &cur, src, pics.copy_of(src), pool);
                pics.give(cur);
                if let Some(c) = cdef_frame {
                    pics.give(c);
                }
                out
            } else if let Some(c) = cdef_frame {
                pics.give(cur);
                c
            } else {
                cur
            }
        });
        profile::time(profile::Stage::Wrapup, || self.wrapup_rest(&seq, f, lr_frame))
    }

    fn wrapup_rest(&mut self, seq: &SequenceHeader, f: FrameState, lr_frame: FrameBuf) -> Result<()> {
        let fh = &self.fh;
        let seq = seq.clone();
        // Motion field motion vector storage (section 7.19), at 8x8.
        let mf_stride = f.mi_stride >> 1;
        let mut mf_ref = vec![NONE as i8; mf_stride * (f.mi_alloc_rows >> 1)];
        let mut mf_mvs = vec![[0i32; 2]; mf_stride * (f.mi_alloc_rows >> 1)];
        for row in (1..fh.mi_rows).step_by(2) {
            for col in (1..fh.mi_cols).step_by(2) {
                let mi = f.mi(row, col);
                let idx = (row >> 1) * mf_stride + (col >> 1);
                for list in 0..2 {
                    let r = mi.ref_frame[list];
                    if r > INTRA_FRAME as i8 {
                        let ref_idx = fh.ref_frame_idx[r as usize - LAST_FRAME];
                        let dist = header::get_relative_dist(&seq, self.refs[ref_idx].order_hint, fh.order_hint);
                        if dist < 0 {
                            let mv = mi.mv[list];
                            if mv[0].abs() <= REFMVS_LIMIT as i32 && mv[1].abs() <= REFMVS_LIMIT as i32 {
                                mf_ref[idx] = r;
                                mf_mvs[idx] = mv;
                            }
                        }
                    }
                }
            }
        }
        // Segment ids to keep.
        let mut seg_ids = vec![0u8; f.mi_stride * f.mi_alloc_rows];
        for row in 0..fh.mi_rows {
            for col in 0..fh.mi_cols {
                let i = row * f.mi_stride + col;
                seg_ids[i] = if fh.segmentation_enabled && !fh.segmentation_update_map {
                    f.prev_segment_ids[i]
                } else {
                    f.mi[i].segment_id
                };
            }
        }
        let slot = RefSlot {
            valid: true,
            frame_id: fh.current_frame_id,
            upscaled_width: fh.upscaled_width,
            frame_height: fh.frame_height,
            render_width: fh.render_width,
            render_height: fh.render_height,
            mi_cols: fh.mi_cols,
            mi_rows: fh.mi_rows,
            frame_type: fh.frame_type,
            subsampling_x: seq.subsampling_x,
            subsampling_y: seq.subsampling_y,
            bit_depth: seq.bit_depth,
            order_hint: fh.order_hint,
            saved_order_hints: fh.order_hints,
            frame: Some(Arc::new(lr_frame)),
            saved_ref_frames: Some(Arc::new(mf_ref)),
            saved_mvs: Some(Arc::new(mf_mvs)),
            saved_mf_stride: mf_stride,
            saved_gm_params: fh.gm_params,
            saved_segment_ids: Some(Arc::new(seg_ids)),
            saved_seg_stride: f.mi_stride,
            cdfs: Some(Arc::new((*f.cdf).clone())),
            film_grain: fh.film_grain,
            loop_filter_ref_deltas: fh.loop_filter_ref_deltas,
            loop_filter_mode_deltas: fh.loop_filter_mode_deltas,
            feature_enabled: fh.feature_enabled,
            feature_data: fh.feature_data,
        };
        let show = fh.show_frame;
        for i in 0..NUM_REF_FRAMES {
            if (fh.refresh_frame_flags >> i) & 1 != 0 {
                let old = core::mem::replace(&mut self.refs[i], slot.clone());
                self.pics.give_shared(old.frame);
            }
        }
        self.spare = Some(f);
        if show {
            let out = self.output_frame(&slot, &fh.film_grain);
            self.outputs.push(out);
        }
        Ok(())
    }

    fn show_existing_frame(&mut self) -> Result<()> {
        let slot = self.refs[self.fh.frame_to_show_map_idx].clone();
        let grain = self.fh.film_grain;
        if self.fh.frame_type == header::KEY_FRAME_T {
            // The reference frame loading process, then the update process
            // with refresh_frame_flags = allFrames.
            self.fh.order_hint = slot.order_hint;
            for i in 0..NUM_REF_FRAMES {
                let old = core::mem::replace(&mut self.refs[i], slot.clone());
                self.pics.give_shared(old.frame);
            }
        }
        let out = self.output_frame(&slot, &grain);
        self.outputs.push(out);
        Ok(())
    }

    /// The output process (section 7.18), with film grain: the frame
    /// shares the reference picture unless film grain is added to a copy.
    fn output_frame(&self, slot: &RefSlot, grain: &FilmGrainParams) -> Frame {
        let seq = self.seq.as_ref().unwrap();
        let w = slot.upscaled_width;
        let h = slot.frame_height;
        let mut pic = slot.frame.clone().unwrap();
        if seq.film_grain_params_present && grain.apply_grain {
            let mut copy = (*pic).clone();
            grain::apply(seq, grain, &mut copy, w, h);
            pic = Arc::new(copy);
        }
        let grey = if pic.planes.len() < 3 {
            let cw = (w + slot.subsampling_x) >> slot.subsampling_x;
            let ch = (h + slot.subsampling_y) >> slot.subsampling_y;
            Some(Arc::new(vec![1u16 << (slot.bit_depth - 1); cw * ch]))
        } else {
            None
        };
        Frame {
            width: w,
            height: h,
            bit_depth: slot.bit_depth,
            subsampling_x: slot.subsampling_x,
            subsampling_y: slot.subsampling_y,
            mono_chrome: seq.mono_chrome,
            pic,
            grey,
            color_primaries: seq.color_primaries,
            transfer_characteristics: seq.transfer_characteristics,
            matrix_coefficients: seq.matrix_coefficients,
            full_range: seq.color_range,
        }
    }
}
