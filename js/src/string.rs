//! Strings, as scripts have them: shared, never changed once made, and
//! counted in UTF-16 units (as JavaScript counts) though kept as UTF-8.
//!
//! Joining two long strings doesn't copy them: the result is a "rope" that
//! remembers both halves, and is flattened (copied into one piece) the
//! first time its text is read. So building a string with `+=` in a loop
//! takes time in proportion to its length, not its length squared.
//!
//! A string that isn't all ASCII keeps its UTF-16 units too, once some
//! script has indexed it, so `charCodeAt` and `s[i]` stay quick.
//!
//! Lone surrogates (half of a UTF-16 pair on its own) can't be kept in
//! UTF-8: they become U+FFFD.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, UnsafeCell};
use core::fmt;
use core::ops::Deref;

/// Strings shorter than this are copied when joined, rather than roped.
const ROPE_MIN: usize = 64;

#[derive(Clone)]
pub struct JsStr(Rc<StrBody>);

struct StrBody {
    repr: UnsafeCell<Repr>,
    /// Bytes (UTF-8) and UTF-16 units.
    len8: usize,
    len16: usize,
    /// FNV-1a of the bytes, worked out when first wanted (0: not yet).
    hash: Cell<u32>,
    /// The UTF-16 units, for strings that aren't ASCII, once indexed.
    units: OnceCell<Box<[u16]>>,
}

enum Repr {
    Flat(Box<str>),
    Rope(JsStr, JsStr),
}

impl JsStr {
    pub fn new(text: &str) -> JsStr {
        JsStr::from_box(Box::from(text))
    }

    pub fn from_string(text: String) -> JsStr {
        JsStr::from_box(text.into_boxed_str())
    }

    fn from_box(text: Box<str>) -> JsStr {
        let len8 = text.len();
        let len16 = if text.is_ascii() { len8 } else { text.chars().map(char::len_utf16).sum() };
        JsStr(Rc::new(StrBody { repr: UnsafeCell::new(Repr::Flat(text)), len8, len16, hash: Cell::new(0), units: OnceCell::new() }))
    }

    pub fn empty() -> JsStr {
        JsStr::new("")
    }

    /// A string from UTF-16 units (lone surrogates become U+FFFD).
    pub fn from_units(units: &[u16]) -> JsStr {
        if units.iter().all(|&u| u < 0x80) {
            let text: String = units.iter().map(|&u| u as u8 as char).collect();
            return JsStr::from_string(text);
        }
        JsStr::from_string(String::from_utf16_lossy(units))
    }

    pub fn from_char(c: char) -> JsStr {
        let mut buffer = [0u8; 4];
        JsStr::new(c.encode_utf8(&mut buffer))
    }

    /// Length in UTF-16 units (`s.length`).
    pub fn len16(&self) -> usize {
        self.0.len16
    }

    /// Length in bytes (UTF-8).
    pub fn len8(&self) -> usize {
        self.0.len8
    }

    pub fn is_empty(&self) -> bool {
        self.0.len8 == 0
    }

    pub fn is_ascii(&self) -> bool {
        self.0.len8 == self.0.len16
    }

    pub fn ptr_eq(&self, other: &JsStr) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn as_str(&self) -> &str {
        // SAFETY: the engine runs on one thread (JsStr isn't Send), and a
        // rope's representation is replaced only here, once, by its flat
        // text, which never changes afterwards. No reference into a rope's
        // representation is ever handed out, so none can dangle.
        unsafe {
            if let Repr::Flat(text) = &*self.0.repr.get() {
                return text;
            }
            let flat = self.flatten();
            *self.0.repr.get() = Repr::Flat(flat);
            match &*self.0.repr.get() {
                Repr::Flat(text) => text,
                Repr::Rope(..) => unreachable!(),
            }
        }
    }

    /// Copies a rope's pieces into one string, without recursion.
    fn flatten(&self) -> Box<str> {
        let mut out = String::with_capacity(self.0.len8);
        let mut stack: Vec<&JsStr> = Vec::new();
        // SAFETY: as in as_str; pieces are only read here.
        unsafe {
            if let Repr::Rope(left, right) = &*self.0.repr.get() {
                stack.push(right);
                stack.push(left);
            }
            while let Some(piece) = stack.pop() {
                match &*piece.0.repr.get() {
                    Repr::Flat(text) => out.push_str(text),
                    Repr::Rope(left, right) => {
                        stack.push(right);
                        stack.push(left);
                    }
                }
            }
        }
        out.into_boxed_str()
    }

    /// `a + b`.
    pub fn concat(a: &JsStr, b: &JsStr) -> JsStr {
        if a.is_empty() {
            return b.clone();
        }
        if b.is_empty() {
            return a.clone();
        }
        let len8 = a.0.len8 + b.0.len8;
        if len8 < ROPE_MIN {
            let mut text = String::with_capacity(len8);
            text.push_str(a.as_str());
            text.push_str(b.as_str());
            return JsStr::from_string(text);
        }
        JsStr(Rc::new(StrBody {
            repr: UnsafeCell::new(Repr::Rope(a.clone(), b.clone())),
            len8,
            len16: a.0.len16 + b.0.len16,
            hash: Cell::new(0),
            units: OnceCell::new(),
        }))
    }

    pub fn hash(&self) -> u32 {
        let cached = self.0.hash.get();
        if cached != 0 {
            return cached;
        }
        let hash = hash_str(self.as_str());
        self.0.hash.set(hash);
        hash
    }

    /// The UTF-16 units (worked out once, for strings that aren't ASCII).
    pub fn units(&self) -> &[u16] {
        self.0.units.get_or_init(|| self.as_str().encode_utf16().collect::<Vec<u16>>().into_boxed_slice())
    }

    /// The UTF-16 unit at `i` (`charCodeAt`).
    pub fn unit_at(&self, i: usize) -> Option<u16> {
        if i >= self.0.len16 {
            return None;
        }
        if self.is_ascii() {
            return Some(self.as_str().as_bytes()[i] as u16);
        }
        Some(self.units()[i])
    }

    /// The code point starting at unit `i` (`codePointAt`).
    pub fn code_point_at(&self, i: usize) -> Option<u32> {
        let first = self.unit_at(i)? as u32;
        if (0xD800..0xDC00).contains(&first)
            && let Some(second) = self.unit_at(i + 1)
            && (0xDC00..0xE000).contains(&second)
        {
            return Some(0x10000 + ((first - 0xD800) << 10) + (second as u32 - 0xDC00));
        }
        Some(first)
    }

    /// Units `from..to` (clamped), as a string.
    pub fn slice16(&self, from: usize, to: usize) -> JsStr {
        let to = to.min(self.0.len16);
        let from = from.min(to);
        if from == 0 && to == self.0.len16 {
            return self.clone();
        }
        if self.is_ascii() {
            return JsStr::new(&self.as_str()[from..to]);
        }
        JsStr::from_units(&self.units()[from..to])
    }

    /// The string as the one character at unit `i` (`s[i]`, `charAt`).
    pub fn char_at(&self, i: usize) -> Option<JsStr> {
        if i >= self.0.len16 {
            return None;
        }
        Some(self.slice16(i, i + 1))
    }

    /// Where `needle` first appears at or after unit `from`, in units.
    pub fn index_of(&self, needle: &JsStr, from: usize) -> Option<usize> {
        if self.is_ascii() && needle.is_ascii() {
            let hay = self.as_str();
            if from > hay.len() {
                return if needle.is_empty() && from == hay.len() { Some(from) } else { None };
            }
            return hay[from..].find(needle.as_str()).map(|at| at + from);
        }
        let hay = self.units();
        let needle = needle.units();
        if needle.is_empty() {
            return (from <= hay.len()).then_some(from);
        }
        (from..hay.len().saturating_sub(needle.len() - 1)).find(|&i| hay[i..i + needle.len()] == *needle)
    }

    /// Where `needle` last appears at or before unit `from`.
    pub fn last_index_of(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let hay = self.units16();
        let needle = needle.units16();
        if needle.len() > hay.len() {
            return None;
        }
        let last = from.min(hay.len() - needle.len());
        (0..=last).rev().find(|&i| hay[i..i + needle.len()] == *needle)
    }

    /// UTF-16 units, borrowed or worked out (ASCII strings work them out
    /// each time, so this is for occasional use).
    pub fn units16(&self) -> alloc::borrow::Cow<'_, [u16]> {
        if self.is_ascii() {
            alloc::borrow::Cow::Owned(self.as_str().bytes().map(u16::from).collect())
        } else {
            alloc::borrow::Cow::Borrowed(self.units())
        }
    }

    /// Compares as JavaScript does: by UTF-16 units.
    pub fn cmp16(&self, other: &JsStr) -> core::cmp::Ordering {
        if self.ptr_eq(other) {
            return core::cmp::Ordering::Equal;
        }
        let (a, b) = (self.as_str(), other.as_str());
        if self.is_ascii() || other.is_ascii() {
            // UTF-8 byte order is UTF-16 order unless both have characters
            // above U+FFFF and U+E000..U+FFFF to compare.
            return a.cmp(b);
        }
        a.encode_utf16().cmp(b.encode_utf16())
    }
}

/// FNV-1a, never 0.
pub fn hash_str(text: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for &byte in text.as_bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

impl Drop for StrBody {
    fn drop(&mut self) {
        // Take ropes apart without recursion: a string built a piece at a
        // time can be a very deep tree.
        let repr = core::mem::replace(self.repr.get_mut(), Repr::Flat(Box::from("")));
        let Repr::Rope(left, right) = repr else { return };
        let mut stack = alloc::vec![left, right];
        while let Some(piece) = stack.pop() {
            if let Ok(mut body) = Rc::try_unwrap(piece.0) {
                if let Repr::Rope(left, right) = core::mem::replace(body.repr.get_mut(), Repr::Flat(Box::from(""))) {
                    stack.push(left);
                    stack.push(right);
                }
            }
        }
    }
}

impl Deref for JsStr {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for JsStr {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for JsStr {
    fn eq(&self, other: &JsStr) -> bool {
        if self.ptr_eq(other) {
            return true;
        }
        if self.0.len8 != other.0.len8 {
            return false;
        }
        let (a, b) = (self.0.hash.get(), other.0.hash.get());
        if a != 0 && b != 0 && a != b {
            return false;
        }
        self.as_str() == other.as_str()
    }
}

impl Eq for JsStr {}

impl PartialEq<str> for JsStr {
    fn eq(&self, other: &str) -> bool {
        self.0.len8 == other.len() && self.as_str() == other
    }
}

impl PartialEq<&str> for JsStr {
    fn eq(&self, other: &&str) -> bool {
        self.0.len8 == other.len() && self.as_str() == *other
    }
}

impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl From<&str> for JsStr {
    fn from(text: &str) -> JsStr {
        JsStr::new(text)
    }
}

impl From<String> for JsStr {
    fn from(text: String) -> JsStr {
        JsStr::from_string(text)
    }
}

impl From<JsStr> for Rc<str> {
    fn from(text: JsStr) -> Rc<str> {
        Rc::from(text.as_str())
    }
}

/// A string's length in UTF-16 units, as JavaScript counts.
pub fn length16(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(char::len_utf16).sum() }
}

/// The UTF-16 units `from..to` of `text`, as a string.
pub fn slice16(text: &str, from: usize, to: usize) -> String {
    if text.is_ascii() {
        let to = to.min(text.len());
        return String::from(text.get(from.min(to)..to).unwrap_or(""));
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let to = to.min(units.len());
    String::from_utf16_lossy(&units[from.min(to)..to])
}
