//! Sound formats, all our own: an Opus decoder ([`opus`]) for the Video
//! app (YouTube pairs VP9 video with Opus audio in WebM), and for the Music
//! app FLAC ([`flac`]), WAV ([`wav`]) and Opus in Ogg ([`ogg`]), changed to
//! the sound card's rate ([`resample`]), behind one [`music::Song`].

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod flac;
pub mod mp3;
pub mod music;
pub mod ogg;
pub mod opus;
pub mod resample;
pub mod tags;
pub mod wav;
