//! What the Browser needs that doesn't touch the screen:
//!
//! - [`url`]: web addresses, and following a link from one page to another.
//! - [`http`]: taking an HTTP response apart.
//! - [`dom`]: a page as a tree of elements and text, read from its HTML,
//!   which scripts change; and [`css`]: its style sheets, and each
//!   element's style.
//! - [`html`]: reading a page's tree into a [`html::Document`]: blocks
//!   (paragraphs, headings, list items...) of styled text and links.
//!   Style sheets are skipped.
//! - [`script`]: running a page's JavaScript (on the genesis-js engine),
//!   with `document`, its elements and their events; [`fetch`]: what
//!   scripts reach the network with, under browsers' rules (CORS); and
//!   [`network`]: their requests in flight, answered later.
//! - [`layout`]: breaking a document into lines that fit a width.
//! - [`form`]: what a form sends, and where.
//! - [`cookies`]: what sites ask to be sent back, kept and sent again.
//! - [`cache`]: the HTTP cache's rules, and the answers it keeps.
//! - [`websocket`]: WebSockets' handshake and frames; [`gzip`]: unpacking
//!   what servers send compressed, as it arrives.
//! - [`json`] and [`youtube`]: reading the data a page's scripts carry, for
//!   sites that are only scripts and data (YouTube).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod boxes;
pub mod cache;
pub mod cookies;
pub mod css;
pub mod dom;
pub mod fetch;
pub mod form;
pub mod geometry;
pub mod gzip;
pub mod html;
pub mod http;
pub mod json;
pub mod layout;
pub mod measure;
pub mod media;
pub mod network;
pub mod script;
pub mod url;
pub mod websocket;
pub mod youtube;
