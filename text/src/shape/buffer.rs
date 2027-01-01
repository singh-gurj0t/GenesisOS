//! The glyph buffer shaping works on.

use alloc::vec::Vec;

use crate::ot::{LIGATURE, MARK, SUBSTITUTED};
use crate::unicode::GeneralCategory;

/// Unicode properties kept per glyph (`Info::uprops`).
pub const GC_MASK: u16 = 0x1F;
pub const IGNORABLE: u16 = 0x20;
pub const HIDDEN: u16 = 0x40;
pub const CONTINUATION: u16 = 0x80;
pub const ZWJ: u16 = 0x100;
pub const ZWNJ: u16 = 0x200;

/// One glyph and what shaping knows about it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Info {
    /// The character it came from (until shaping changes it).
    pub codepoint: u32,
    pub glyph: u16,
    /// Byte offset of the first character it stands for.
    pub cluster: u32,
    /// Which features apply to it.
    pub mask: u32,
    /// GDEF class and substitution history (`crate::ot::BASE`...), with
    /// the mark attachment class in the high byte.
    pub props: u16,
    /// Ligature id (top 3 bits), "is the ligature" flag (0x10), and the
    /// component number or count (low 4 bits).
    pub lig: u8,
    pub syllable: u8,
    /// General category (low 5 bits) and the flags above.
    pub uprops: u16,
    /// Canonical combining class (as modified for shaping).
    pub ccc: u8,
    /// The shaper's category for it (Indic category, Arabic action).
    pub cat: u8,
    /// The Indic shaper's position for it.
    pub pos: u8,
}

impl Info {
    pub fn general_category(&self) -> GeneralCategory {
        GeneralCategory::ALL[(self.uprops & GC_MASK) as usize]
    }
    pub fn set_general_category(&mut self, gc: GeneralCategory) {
        self.uprops = (self.uprops & !GC_MASK) | gc as u16;
    }
    pub fn is_unicode_mark(&self) -> bool {
        matches!(self.general_category(), GeneralCategory::Mn | GeneralCategory::Mc | GeneralCategory::Me)
    }
    pub fn is_mark(&self) -> bool {
        self.props & MARK != 0
    }
    pub fn is_ligature(&self) -> bool {
        self.props & LIGATURE != 0
    }
    pub fn is_base(&self) -> bool {
        self.props & crate::ot::BASE != 0
    }
    pub fn substituted(&self) -> bool {
        self.props & SUBSTITUTED != 0
    }
    pub fn multiplied(&self) -> bool {
        self.props & crate::ot::MULTIPLIED != 0
    }
    pub fn ligated(&self) -> bool {
        self.props & crate::ot::LIGATED != 0
    }
    pub fn is_default_ignorable(&self) -> bool {
        self.uprops & IGNORABLE != 0 && !self.substituted()
    }
    pub fn is_zwj(&self) -> bool {
        self.uprops & ZWJ != 0
    }
    pub fn is_zwnj(&self) -> bool {
        self.uprops & ZWNJ != 0
    }
    pub fn is_hidden(&self) -> bool {
        self.uprops & HIDDEN != 0
    }
    pub fn is_continuation(&self) -> bool {
        self.uprops & CONTINUATION != 0
    }
    pub fn lig_id(&self) -> u8 {
        self.lig >> 5
    }
    fn is_lig_base(&self) -> bool {
        self.lig & 0x10 != 0
    }
    pub fn lig_comp(&self) -> u8 {
        if self.is_lig_base() { 0 } else { self.lig & 0x0F }
    }
    pub fn lig_num_comps(&self) -> u8 {
        if self.props & LIGATURE != 0 && self.is_lig_base() { self.lig & 0x0F } else { 1 }
    }
    pub fn set_lig_for_ligature(&mut self, id: u8, comps: u8) {
        self.lig = (id << 5) | 0x10 | (comps & 0x0F);
    }
    pub fn set_lig_for_mark(&mut self, id: u8, comp: u8) {
        self.lig = (id << 5) | (comp & 0x0F);
    }
    pub fn set_lig_for_component(&mut self, comp: u8) {
        self.set_lig_for_mark(0, comp);
    }
}

/// Where a glyph goes, in font units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pos {
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
    /// Relative index of the glyph this one hangs from (marks, cursive).
    pub attach_chain: i16,
    pub attach_type: u8,
}

pub const ATTACH_MARK: u8 = 1;
pub const ATTACH_CURSIVE: u8 = 2;

#[derive(Default)]
pub struct Buffer {
    pub info: Vec<Info>,
    pub pos: Vec<Pos>,
    pub rtl: bool,
    serial: u8,
}

impl Buffer {
    pub fn new() -> Self {
        Buffer::default()
    }

    pub fn len(&self) -> usize {
        self.info.len()
    }

    pub fn is_empty(&self) -> bool {
        self.info.is_empty()
    }

    /// A new ligature id (1 to 7, round again).
    pub fn next_lig_id(&mut self) -> u8 {
        self.serial = self.serial.wrapping_add(1);
        let mut id = self.serial & 7;
        if id == 0 {
            self.serial = self.serial.wrapping_add(1);
            id = self.serial & 7;
        }
        id
    }

    /// Gives every glyph from `start` to `end` the lowest cluster among
    /// them, widening to whole clusters at either side.
    pub fn merge_clusters(&mut self, mut start: usize, mut end: usize) {
        if end <= start + 1 || end > self.info.len() {
            return;
        }
        let info = &mut self.info;
        let cluster = info[start..end].iter().map(|i| i.cluster).min().unwrap_or(0);
        if cluster != info[end - 1].cluster {
            while end < info.len() && info[end - 1].cluster == info[end].cluster {
                end += 1;
            }
        }
        if cluster != info[start].cluster {
            while start > 0 && info[start - 1].cluster == info[start].cluster {
                start -= 1;
            }
        }
        for i in &mut info[start..end] {
            i.cluster = cluster;
        }
    }

    /// Stable sort of `start..end` by `key`, merging the clusters of what
    /// moved (as HarfBuzz's buffer sort does).
    pub fn sort(&mut self, start: usize, end: usize, key: impl Fn(&Info) -> u32) {
        for i in start + 1..end {
            let k = key(&self.info[i]);
            let mut j = i;
            while j > start && key(&self.info[j - 1]) > k {
                j -= 1;
            }
            if j == i {
                continue;
            }
            self.merge_clusters(j, i + 1);
            let t = self.info[i];
            self.info.copy_within(j..i, j + 1);
            self.info[j] = t;
        }
    }

    pub fn reverse_range(&mut self, start: usize, end: usize) {
        self.info[start..end].reverse();
        if self.pos.len() >= end {
            self.pos[start..end].reverse();
        }
    }
}
