//! A small hash index (open addressing, linear probing): it maps hashes to
//! positions in a list kept elsewhere, and asks the caller whether the
//! entry at a position is the one wanted. Property tables, Map, Set and
//! the like keep their entries in order in a `Vec` and find them with one
//! of these.

use alloc::vec;
use alloc::vec::Vec;

const EMPTY: u32 = u32::MAX;
const GONE: u32 = u32::MAX - 1;

#[derive(Clone, Default)]
pub struct HashIndex {
    /// (hash, position) pairs; position EMPTY or GONE for free slots.
    slots: Vec<(u32, u32)>,
    /// Slots in use, and in use or GONE.
    live: usize,
    used: usize,
}

impl HashIndex {
    pub fn new() -> HashIndex {
        HashIndex { slots: Vec::new(), live: 0, used: 0 }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub fn clear(&mut self) {
        self.slots.clear();
        self.live = 0;
        self.used = 0;
    }

    /// The position of the entry with `hash` that `matches` accepts.
    #[inline]
    pub fn find(&self, hash: u32, mut matches: impl FnMut(u32) -> bool) -> Option<u32> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let (h, at) = self.slots[i];
            if at == EMPTY {
                return None;
            }
            if at != GONE && h == hash && matches(at) {
                return Some(at);
            }
            i = (i + 1) & mask;
        }
    }

    /// Records that the entry at `position` has `hash` (the caller has
    /// checked it isn't there already).
    pub fn insert(&mut self, hash: u32, position: u32) {
        if (self.used + 1) * 2 > self.slots.len() {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let at = self.slots[i].1;
            if at == EMPTY || at == GONE {
                if at == EMPTY {
                    self.used += 1;
                }
                self.slots[i] = (hash, position);
                self.live += 1;
                return;
            }
            i = (i + 1) & mask;
        }
    }

    /// Forgets the entry at `position` (with `hash`).
    pub fn remove(&mut self, hash: u32, position: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let (h, at) = self.slots[i];
            if at == EMPTY {
                return;
            }
            if at == position && h == hash {
                self.slots[i].1 = GONE;
                self.live -= 1;
                return;
            }
            i = (i + 1) & mask;
        }
    }

    /// Moves the entry at `from` to position `to` (when the list it
    /// indexes is compacted).
    #[allow(dead_code)]
    pub fn renumber(&mut self, hash: u32, from: u32, to: u32) {
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let (h, at) = self.slots[i];
            if at == EMPTY {
                return;
            }
            if at == from && h == hash {
                self.slots[i].1 = to;
                return;
            }
            i = (i + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let size = (self.live * 4).max(16).next_power_of_two();
        let old = core::mem::replace(&mut self.slots, vec![(0, EMPTY); size]);
        self.live = 0;
        self.used = 0;
        for (hash, at) in old {
            if at != EMPTY && at != GONE {
                self.insert(hash, at);
            }
        }
    }
}
