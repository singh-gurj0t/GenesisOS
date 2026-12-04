//! The clipboard: text that one program copies and another (or the same
//! one) pastes. It holds one piece of text at a time.

use alloc::vec::Vec;

use spin::Mutex;

/// The most the clipboard holds.
pub const MAX: usize = 1024 * 1024;

static CLIPBOARD: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Replaces what's on the clipboard.
pub fn set(text: &[u8]) {
    let mut clipboard = CLIPBOARD.lock();
    clipboard.clear();
    clipboard.extend_from_slice(&text[..text.len().min(MAX)]);
}

/// Calls `with` with what's on the clipboard.
pub fn with<T>(with: impl FnOnce(&[u8]) -> T) -> T {
    with(&CLIPBOARD.lock())
}