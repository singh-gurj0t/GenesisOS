//! Genesis's text: fonts read from their files (OpenType and TrueType,
//! variable ones too), glyphs drawn at any size with exact anti-aliasing,
//! shaping for the world's scripts (Latin, Devanagari, Gurmukhi, Arabic...),
//! bidirectional text (UAX #9) and line breaking (UAX #14).
//!
//! Everything is integer arithmetic: Genesis's programs are built for a
//! target without floating-point registers.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod bidi;
pub mod cache;
pub mod cff;
pub mod data;
pub mod font;
pub mod glyf;
pub mod layout;
pub mod linebreak;
pub mod outline;
pub mod ot;
pub mod raster;
pub mod shape;
pub mod unicode;
pub mod var;

pub use font::Font;
pub use outline::Path;
pub use raster::{Bitmap, Rasterizer, Scale};
pub use var::Coords;
pub use layout::{Canvas, Direction, Family, Fonts, Line, Metrics, Paragraph, Role, Style};
