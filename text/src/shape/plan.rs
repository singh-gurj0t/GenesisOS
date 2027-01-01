//! Which lookups run, in what order, on which glyphs: features are
//! collected in stages (with pauses where a shaper needs to work between
//! them), each feature gets mask bits, and each stage's lookups are
//! applied in the font's lookup order.

use alloc::vec::Vec;

use super::apply::PlannedLookup;
use crate::font::Font;
use crate::ot::Layout;

pub const F_GLOBAL: u8 = 1;
pub const F_MANUAL_ZWJ: u8 = 2;
pub const F_MANUAL_ZWNJ: u8 = 4;
pub const F_PER_SYLLABLE: u8 = 8;
pub const F_HAS_FALLBACK: u8 = 16;
pub const F_MANUAL_JOINERS: u8 = F_MANUAL_ZWJ | F_MANUAL_ZWNJ;
pub const F_GLOBAL_MANUAL_JOINERS: u8 = F_GLOBAL | F_MANUAL_JOINERS;

/// Work a shaper does between stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    None,
    IndicSyllables,
    IndicInitial,
    IndicFinal,
    ClearSyllables,
}

#[derive(Clone, Copy)]
struct FeatureInfo {
    tag: u32,
    seq: usize,
    flags: u8,
    max_value: u32,
    default_value: u32,
    stage: [usize; 2],
}

#[derive(Default)]
pub struct Builder {
    features: Vec<FeatureInfo>,
    stage: [usize; 2],
    pauses: Vec<(usize, Pause)>,
}

pub struct FeatureMap {
    pub tag: u32,
    pub mask: u32,
    /// The mask for value 1.
    pub one: u32,
    /// The feature's own GSUB lookups.
    pub gsub_lookups: Vec<u16>,
}

pub struct Stage {
    pub lookups: Vec<PlannedLookup>,
    pub pause: Pause,
}

pub struct Map {
    pub global_mask: u32,
    pub features: Vec<FeatureMap>,
    pub gsub: Vec<Stage>,
    pub gpos: Vec<PlannedLookup>,
    /// The script tag found in GSUB (0 if none).
    pub gsub_script: u32,
    pub has_gpos_mark: bool,
}

const GLOBAL_BIT: u32 = 1 << 31;

impl Builder {
    pub fn add(&mut self, tag: u32, flags: u8, value: u32) {
        let seq = self.features.len();
        self.features.push(FeatureInfo {
            tag,
            seq,
            flags,
            max_value: value,
            default_value: if flags & F_GLOBAL != 0 { value } else { 0 },
            stage: self.stage,
        });
    }

    pub fn enable(&mut self, tag: u32, flags: u8) {
        self.add(tag, flags | F_GLOBAL, 1);
    }

    pub fn disable(&mut self, tag: u32) {
        self.add(tag, F_GLOBAL, 0);
    }

    pub fn gsub_pause(&mut self, pause: Pause) {
        self.pauses.push((self.stage[0], pause));
        self.stage[0] += 1;
    }

    pub fn compile(mut self, font: &Font, scripts: &[u32], language: u32) -> Map {
        let tables = [Layout::new(font.gsub()), Layout::new(font.gpos())];
        let mut required = [None, None];
        let mut lang_features: [Vec<u16>; 2] = [Vec::new(), Vec::new()];
        let mut gsub_script = 0;
        for t in 0..2 {
            if let Some((script, ls)) = tables[t].lang_sys(scripts, language) {
                if t == 0 {
                    gsub_script = script;
                }
                let (req, list) = Layout::lang_sys_features(ls);
                required[t] = req;
                lang_features[t] = list;
            }
        }
        // Sort by tag (stably) and merge duplicates.
        self.features.sort_by_key(|f| (f.tag, f.seq));
        let mut merged: Vec<FeatureInfo> = Vec::new();
        for f in self.features {
            match merged.last_mut() {
                Some(j) if j.tag == f.tag => {
                    if f.flags & F_GLOBAL != 0 {
                        j.flags |= F_GLOBAL;
                        j.max_value = f.max_value;
                        j.default_value = f.default_value;
                    } else {
                        j.flags &= !F_GLOBAL;
                        j.max_value = j.max_value.max(f.max_value);
                    }
                    j.flags |= f.flags & F_HAS_FALLBACK;
                    j.stage[0] = j.stage[0].min(f.stage[0]);
                    j.stage[1] = j.stage[1].min(f.stage[1]);
                }
                _ => merged.push(f),
            }
        }
        let find = |t: usize, tag: u32| lang_features[t].iter().copied().find(|&i| tables[t].feature_tag(i) == tag);
        let mut map = Map {
            global_mask: GLOBAL_BIT,
            features: Vec::new(),
            gsub: Vec::new(),
            gpos: Vec::new(),
            gsub_script,
            has_gpos_mark: false,
        };
        // (feature index per table, mask, auto_zwnj, auto_zwj, per_syllable, stage)
        let mut planned: Vec<([Option<u16>; 2], u32, bool, bool, bool, [usize; 2])> = Vec::new();
        let mut next_bit = 4u32;
        for f in &merged {
            if f.max_value == 0 {
                continue;
            }
            let index = [find(0, f.tag), find(1, f.tag)];
            if index[0].is_none() && index[1].is_none() && f.flags & F_HAS_FALLBACK == 0 {
                continue;
            }
            let (mask, one) = if f.flags & F_GLOBAL != 0 && f.max_value == 1 {
                (GLOBAL_BIT, GLOBAL_BIT)
            } else {
                let bits = 32 - f.max_value.leading_zeros();
                if next_bit + bits >= 31 {
                    continue;
                }
                let mask = ((1u32 << (next_bit + bits)) - 1) & !((1u32 << next_bit) - 1);
                let shift = next_bit;
                next_bit += bits;
                map.global_mask |= (f.default_value << shift) & mask;
                (mask, 1 << shift)
            };
            if f.tag == crate::data::tag(b"mark") && index[1].is_some() {
                map.has_gpos_mark = true;
            }
            map.features.push(FeatureMap {
                tag: f.tag,
                mask,
                one,
                gsub_lookups: index[0].map(|i| tables[0].feature_lookups(i).collect()).unwrap_or_default(),
            });
            planned.push((
                index,
                mask,
                f.flags & F_MANUAL_ZWNJ == 0,
                f.flags & F_MANUAL_ZWJ == 0,
                f.flags & F_PER_SYLLABLE != 0,
                f.stage,
            ));
        }
        // Lookups, stage by stage.
        for t in 0..2 {
            let stage_count = if t == 0 { self.stage[0] + 1 } else { 1 };
            let mut pause_at = 0;
            for stage in 0..stage_count {
                let mut lookups: Vec<PlannedLookup> = Vec::new();
                if stage == 0 {
                    if let Some(req) = required[t] {
                        for index in tables[t].feature_lookups(req) {
                            lookups.push(PlannedLookup { index, mask: GLOBAL_BIT, auto_zwj: true, auto_zwnj: true, per_syllable: false });
                        }
                    }
                }
                for &(index, mask, auto_zwnj, auto_zwj, per_syllable, st) in &planned {
                    let in_stage = if t == 0 { st[0] == stage } else { true };
                    if !in_stage {
                        continue;
                    }
                    if let Some(fi) = index[t] {
                        for l in tables[t].feature_lookups(fi) {
                            if l < tables[t].lookup_count() {
                                lookups.push(PlannedLookup { index: l, mask, auto_zwj, auto_zwnj, per_syllable });
                            }
                        }
                    }
                }
                lookups.sort_by_key(|l| l.index);
                let mut out: Vec<PlannedLookup> = Vec::new();
                for l in lookups {
                    match out.last_mut() {
                        Some(j) if j.index == l.index => {
                            j.mask |= l.mask;
                            j.auto_zwnj &= l.auto_zwnj;
                            j.auto_zwj &= l.auto_zwj;
                            j.per_syllable |= l.per_syllable;
                        }
                        _ => out.push(l),
                    }
                }
                if t == 1 {
                    map.gpos = out;
                    continue;
                }
                let mut pause = Pause::None;
                if pause_at < self.pauses.len() && self.pauses[pause_at].0 == stage {
                    pause = self.pauses[pause_at].1;
                    pause_at += 1;
                }
                map.gsub.push(Stage { lookups: out, pause });
            }
        }
        map
    }
}

impl Map {
    pub fn mask(&self, tag: u32) -> u32 {
        self.features.iter().find(|f| f.tag == tag).map_or(0, |f| f.one)
    }

    pub fn feature_lookups(&self, tag: u32) -> &[u16] {
        self.features.iter().find(|f| f.tag == tag).map_or(&[], |f| &f.gsub_lookups)
    }
}
