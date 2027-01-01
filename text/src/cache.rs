//! Glyph pictures, drawn once and kept: by font, glyph, size, weight,
//! quarter-pixel offset and slant.

use alloc::collections::BTreeMap;

use crate::raster::Bitmap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub font: u16,
    pub glyph: u16,
    /// Pixels per em, 1/64ths.
    pub size: u32,
    pub weight: u16,
    /// 0 to 3: the glyph's x offset in quarter pixels.
    pub quarter: u8,
    pub oblique: bool,
}

pub struct GlyphCache {
    map: BTreeMap<Key, Bitmap>,
    bytes: usize,
    /// When the pictures pass this many bytes, the cache starts again.
    pub budget: usize,
    pub hits: u64,
    pub misses: u64,
}

impl Default for GlyphCache {
    fn default() -> Self {
        GlyphCache { map: BTreeMap::new(), bytes: 0, budget: 4 << 20, hits: 0, misses: 0 }
    }
}

impl GlyphCache {
    pub fn get(&mut self, key: &Key) -> Option<&Bitmap> {
        let r = self.map.get(key);
        if r.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        r
    }

    pub fn insert(&mut self, key: Key, bitmap: Bitmap) -> &Bitmap {
        let size = bitmap.data.len() + 32;
        if self.bytes + size > self.budget {
            self.map.clear();
            self.bytes = 0;
        }
        self.bytes += size;
        self.map.entry(key).or_insert(bitmap)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}
