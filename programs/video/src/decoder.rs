//! The video decoder for the file's codec: VP9 or AV1, and the pictures
//! they make.

use alloc::sync::Arc;
use alloc::vec::Vec;

use genesis_video::vp9;
use genesis_video::yuv::{self, Planes16};

use crate::threads;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Vp9,
    Av1,
}

impl Codec {
    /// From a WebM codec id.
    pub fn from_webm(id: &str) -> Option<Codec> {
        match id {
            "V_VP9" => Some(Codec::Vp9),
            "V_AV1" => Some(Codec::Av1),
            _ => None,
        }
    }

    /// From an IVF fourcc.
    pub fn from_ivf(fourcc: &[u8; 4]) -> Option<Codec> {
        match fourcc {
            b"VP90" => Some(Codec::Vp9),
            b"AV01" => Some(Codec::Av1),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Codec::Vp9 => "VP9",
            Codec::Av1 => "AV1",
        }
    }
}

/// A decoded picture.
#[derive(Clone)]
pub enum Picture {
    Vp9(Arc<vp9::Frame>),
    Av1(Arc<genesis_av1::Frame>),
}

impl Picture {
    pub fn size(&self) -> (usize, usize) {
        match self {
            Picture::Vp9(f) => (f.width, f.height),
            Picture::Av1(f) => (f.width, f.height),
        }
    }

    /// The picture scaled to `w` by `h` pixels (0x00RRGGBB).
    pub fn to_rgb(&self, w: usize, h: usize) -> Vec<u32> {
        match self {
            Picture::Vp9(f) => yuv::to_rgb(f, w, h),
            Picture::Av1(f) => {
                let planes = Planes16 {
                    planes: [f.plane(0), f.plane(1), f.plane(2)],
                    strides: [f.stride(0), f.stride(1), f.stride(2)],
                    width: f.width,
                    height: f.height,
                    bit_depth: f.bit_depth,
                    subsampling_x: f.subsampling_x,
                    subsampling_y: f.subsampling_y,
                    mono_chrome: f.mono_chrome,
                    matrix_coefficients: f.matrix_coefficients,
                    full_range: f.full_range,
                };
                yuv::planes_to_rgb(&planes, w, h)
            }
        }
    }
}

pub enum Decoder {
    Vp9(vp9::Decoder),
    /// With the stream's av1C record, given again on each restart.
    Av1(genesis_av1::Decoder, Vec<u8>),
}

impl Decoder {
    /// A decoder on the shared thread pool. `private` is the WebM track's
    /// CodecPrivate (AV1's av1C; empty for IVF).
    pub fn new(codec: Codec, private: &[u8]) -> Decoder {
        match codec {
            Codec::Vp9 => Decoder::Vp9(threads::decoder()),
            Codec::Av1 => {
                let mut d = threads::av1_decoder();
                // A damaged record: the sequence header comes with the
                // first frame anyway.
                let _ = d.set_codec_private(private);
                Decoder::Av1(d, private.to_vec())
            }
        }
    }

    /// A fresh decoder for the same stream (for seeking).
    pub fn restart(&mut self) {
        *self = match self {
            Decoder::Vp9(_) => Decoder::new(Codec::Vp9, &[]),
            Decoder::Av1(_, private) => Decoder::new(Codec::Av1, &core::mem::take(private)),
        };
    }

    pub fn codec(&self) -> Codec {
        match self {
            Decoder::Vp9(_) => Codec::Vp9,
            Decoder::Av1(..) => Codec::Av1,
        }
    }

    /// Decodes a packet; returns the picture it shows, if any.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>, &'static str> {
        match self {
            Decoder::Vp9(d) => Ok(d.decode(data)?.map(Picture::Vp9)),
            Decoder::Av1(d, _) => Ok(d.decode(data)?.map(|f| Picture::Av1(Arc::new(f)))),
        }
    }
}
