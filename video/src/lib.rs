//! Playing video: a VP9 decoder ([`vp9`]), the WebM/Matroska ([`webm`]) and
//! IVF ([`ivf`]) containers that carry it, and MD5 ([`md5`]) for checking
//! decoded frames against the reference decoder's.

#![cfg_attr(not(any(test, feature = "std")), no_std)]

extern crate alloc;

pub mod ivf;
pub mod md5;
#[cfg(feature = "std")]
pub mod pool;
pub mod vp9;
pub mod webm;
pub mod yuv;

pub type Result<T> = core::result::Result<T, &'static str>;
