//! Hidden classes ("shapes"): which properties an object has, in which
//! order, and with which attributes, shared by every object built the same
//! way. An object keeps only its values; its shape says which is which.
//! Adding a property moves the object to the next shape along (made once,
//! then shared), so objects made by the same code end up with the same
//! shape, and the code that reads them can remember where a property was
//! for that shape (an inline cache: see `bytecode::Ic`).
//!
//! Shapes along a chain share one table of keys, each using a prefix of
//! it, so a chain of n shapes takes n entries, not n squared.
//!
//! Objects whose properties come and go (deleted, or too many) leave
//! shapes for a dictionary of their own (`value::Props::Dict`).

use alloc::boxed::Box;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::{RefCell, UnsafeCell};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::hashindex::HashIndex;
use crate::value::PropKey;

pub const WRITABLE: u8 = 1;
pub const ENUMERABLE: u8 = 2;
pub const CONFIGURABLE: u8 = 4;
pub const ACCESSOR: u8 = 8;
/// An ordinary property: writable, enumerable and configurable.
pub const DEFAULT: u8 = WRITABLE | ENUMERABLE | CONFIGURABLE;
/// A built-in's method: writable and configurable, not listed.
pub const HIDDEN: u8 = WRITABLE | CONFIGURABLE;

/// Linear search below this many keys; a hash index above.
const LINEAR: u32 = 8;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct Entry {
    pub key: PropKey,
    pub flags: u8,
}

/// Keys in the order they were added. Entries are boxed so references to
/// them stay put while the list grows.
struct KeyTable {
    entries: UnsafeCell<Vec<Box<Entry>>>,
    index: UnsafeCell<HashIndex>,
}

impl KeyTable {
    fn new() -> KeyTable {
        KeyTable { entries: UnsafeCell::new(Vec::new()), index: UnsafeCell::new(HashIndex::new()) }
    }

    fn len(&self) -> usize {
        // SAFETY: one thread; the Vec itself is never borrowed across a push.
        unsafe { (*self.entries.get()).len() }
    }

    fn entry(&self, i: usize) -> &Entry {
        // SAFETY: entries are boxed and never removed while the table
        // lives, so the reference outlives later pushes.
        unsafe {
            let boxed: &Box<Entry> = &(&*self.entries.get())[i];
            &*(&**boxed as *const Entry)
        }
    }

    fn push(&self, key: PropKey, flags: u8) {
        // SAFETY: as above; nothing borrows the Vec or index across this.
        unsafe {
            let entries = &mut *self.entries.get();
            let hash = key.hash();
            entries.push(Box::new(Entry { key, flags }));
            let len = entries.len();
            let index = &mut *self.index.get();
            if len as u32 > LINEAR {
                if index.is_empty() {
                    for (i, e) in entries.iter().enumerate() {
                        index.insert(e.key.hash(), i as u32);
                    }
                } else {
                    index.insert(hash, (len - 1) as u32);
                }
            }
        }
    }

    fn find(&self, key: &PropKey, count: u32) -> Option<usize> {
        if count <= LINEAR {
            return (0..count as usize).find(|&i| self.entry(i).key == *key);
        }
        // SAFETY: as above.
        let index = unsafe { &*self.index.get() };
        let found = index.find(key.hash(), |at| self.entry(at as usize).key == *key)? as usize;
        (found < count as usize).then_some(found)
    }

    fn find_str(&self, key: &str, count: u32) -> Option<usize> {
        let matches = |e: &Entry| matches!(&e.key, PropKey::Str(s) if s.as_str() == key);
        if count <= LINEAR {
            return (0..count as usize).find(|&i| matches(self.entry(i)));
        }
        let index = unsafe { &*self.index.get() };
        let found = index.find(crate::string::hash_str(key), |at| matches(self.entry(at as usize)))? as usize;
        (found < count as usize).then_some(found)
    }
}

pub struct Shape {
    pub id: u64,
    table: Rc<KeyTable>,
    count: u32,
    parent: Option<Rc<Shape>>,
    /// Shapes made from this one by adding a key (with attributes).
    transitions: RefCell<Vec<(PropKey, u8, Weak<Shape>)>>,
}

impl Shape {
    /// A shape with no properties (the start of a chain).
    pub fn root() -> Rc<Shape> {
        Rc::new(Shape { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), table: Rc::new(KeyTable::new()), count: 0, parent: None, transitions: RefCell::new(Vec::new()) })
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Where `key` is (its slot), and its attributes.
    #[inline]
    pub fn find(&self, key: &PropKey) -> Option<(usize, u8)> {
        let at = self.table.find(key, self.count)?;
        Some((at, self.table.entry(at).flags))
    }

    pub fn find_str(&self, key: &str) -> Option<(usize, u8)> {
        let at = self.table.find_str(key, self.count)?;
        Some((at, self.table.entry(at).flags))
    }

    /// The key and attributes in slot `i`.
    pub fn entry(&self, i: usize) -> &Entry {
        debug_assert!(i < self.count as usize);
        self.table.entry(i)
    }

    /// The shape after adding `key` with `flags`.
    pub fn add(self: &Rc<Shape>, key: PropKey, flags: u8) -> Rc<Shape> {
        {
            let mut transitions = self.transitions.borrow_mut();
            let mut i = 0;
            while i < transitions.len() {
                let (k, f, weak) = &transitions[i];
                match weak.upgrade() {
                    Some(shape) if *f == flags && *k == key => return shape,
                    Some(_) => i += 1,
                    None => {
                        transitions.swap_remove(i);
                    }
                }
            }
        }
        let table = if self.table.len() == self.count as usize {
            self.table.clone()
        } else {
            let copy = KeyTable::new();
            for i in 0..self.count as usize {
                let e = self.table.entry(i);
                copy.push(e.key.clone(), e.flags);
            }
            Rc::new(copy)
        };
        table.push(key.clone(), flags);
        let child = Rc::new(Shape { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), table, count: self.count + 1, parent: Some(self.clone()), transitions: RefCell::new(Vec::new()) });
        self.transitions.borrow_mut().push((key, flags, Rc::downgrade(&child)));
        child
    }
}

impl Drop for Shape {
    fn drop(&mut self) {
        // A long chain of shapes is freed a link at a time, not by
        // recursion.
        let mut parent = self.parent.take();
        while let Some(shape) = parent {
            parent = match Rc::try_unwrap(shape) {
                Ok(mut shape) => shape.parent.take(),
                Err(_) => None,
            };
        }
    }
}
