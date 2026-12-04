//! Code's editing parts that don't need a window: the text buffer, with
//! undo, and the syntax colouring. A library of their own, so their tests
//! run on the build machine.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod buffer;
pub mod syntax;
