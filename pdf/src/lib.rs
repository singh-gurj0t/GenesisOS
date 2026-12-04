//! PDF documents (ISO 32000-1): read, and their pages drawn.
//!
//! `Document::open` reads the file's structure; `render` draws a page to
//! pixels. Everything is our own, but the rasterizer (genesis-svg's), the
//! OpenType and TrueType readers (genesis-text's; Type 1 and bare CFF fonts
//! are read here), the image codecs (genesis-image's) and the ciphers and
//! hashes that encrypted files need (genesis-tls's).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod cff;
mod crypt;
pub mod document;
mod encoding_tables;
pub mod filter;
pub mod font;
pub mod object;
pub mod render;
mod type1;

use alloc::string::String;

pub use document::{Document, Page};
pub use font::Fallbacks;
pub use render::{render, render_with};

/// A text string (a title, say): UTF-16 with its byte order mark, UTF-8
/// with one, or else PDFDocEncoding (here, as Latin-1).
pub fn text_string(bytes: &[u8]) -> String {
    match bytes {
        [0xFE, 0xFF, rest @ ..] => char::decode_utf16(rest.chunks(2).map(|p| u16::from_be_bytes([p[0], *p.get(1).unwrap_or(&0)]))).map(|c| c.unwrap_or('\u{FFFD}')).collect(),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => bytes.iter().map(|&b| b as char).collect(),
    }
}
