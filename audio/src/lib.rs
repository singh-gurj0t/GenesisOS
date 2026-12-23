//! Sound formats, all our own: an Opus decoder ([`opus`]) for the Video
//! app (YouTube pairs VP9 video with Opus audio in WebM).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod opus;
