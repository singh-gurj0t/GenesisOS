//! The clipboard: text that one program copies and another (or the same
//! one) pastes. It holds one piece of text at a time. Linux programs'
//! windows share it too (see gui/wayland/): each change is numbered, and
//! the Wayland server is woken to offer them the new text.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::sync::Mutex;

/// The most the clipboard holds.
pub const MAX: usize = 1024 * 1024;

static CLIPBOARD: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Which change it's at, and the thread to wake when it changes (plus
/// one; 0: none).
static CHANGES: AtomicU64 = AtomicU64::new(0);
static WATCHER: AtomicUsize = AtomicUsize::new(0);

/// Replaces what's on the clipboard.
pub fn set(text: &[u8]) {
    {
        let mut clipboard = CLIPBOARD.lock();
        clipboard.clear();
        clipboard.extend_from_slice(&text[..text.len().min(MAX)]);
    }
    CHANGES.fetch_add(1, Ordering::SeqCst);
    if let Some(thread) = WATCHER.load(Ordering::SeqCst).checked_sub(1) {
        crate::scheduler::wake(thread);
    }
}

/// Which change the clipboard is at (each `set` is the next).
pub fn changes() -> u64 {
    CHANGES.load(Ordering::SeqCst)
}

/// Wakes `thread` whenever the clipboard changes.
pub fn watch(thread: crate::scheduler::ThreadId) {
    WATCHER.store(thread + 1, Ordering::SeqCst);
}

/// Calls `with` with what's on the clipboard.
pub fn with<T>(with: impl FnOnce(&[u8]) -> T) -> T {
    with(&CLIPBOARD.lock())
}