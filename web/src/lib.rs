//! What the Browser needs that doesn't touch the screen:
//!
//! - [`url`]: web addresses, and following a link from one page to another.
//! - [`http`]: taking an HTTP response apart.
//! - [`html`]: reading a page's HTML into a [`html::Document`]: blocks
//!   (paragraphs, headings, list items...) of styled text and links.
//!   Scripts and style sheets are skipped.
//! - [`layout`]: breaking a document into lines that fit a width.
//! - [`form`]: what a form sends, and where.
//! - [`cookies`]: what sites ask to be sent back, kept and sent again.
//! - [`json`] and [`youtube`]: reading the data a page's scripts carry, for
//!   sites that are only scripts and data (YouTube).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod cookies;
pub mod form;
pub mod html;
pub mod http;
pub mod json;
pub mod layout;
pub mod url;
pub mod youtube;
