//! Applying GSUB and GPOS lookups to a buffer: every lookup type, context
//! matching that skips what the lookup flags say to, and the ligature and
//! mark bookkeeping HarfBuzz keeps (so results match HarfBuzz's).

use alloc::vec::Vec;

use super::buffer::{Buffer, Info, Pos, ATTACH_CURSIVE, ATTACH_MARK};
use crate::data::Data;
use crate::font::Font;
use crate::ot::{self, Gdef, Layout, Lookup, IGNORE_FLAGS, LIGATED, LIGATURE, MARK, MARK_ATTACHMENT_TYPE, MULTIPLIED,
    PRESERVE, SUBSTITUTED, USE_MARK_FILTERING_SET};
use crate::var::Coords;

const MAX_NESTING: u32 = 64;
const MAX_CONTEXT: usize = 64;

/// One lookup as a stage of the plan applies it.
#[derive(Clone, Copy, Debug)]
pub struct PlannedLookup {
    pub index: u16,
    pub mask: u32,
    pub auto_zwj: bool,
    pub auto_zwnj: bool,
    pub per_syllable: bool,
}

pub struct Ctx<'a, 'b> {
    pub font: &'a Font,
    pub gdef: Gdef<'a>,
    pub coords: &'a Coords,
    pub table: Layout<'a>,
    pub gpos: bool,
    pub buf: &'b mut Buffer,
    pub idx: usize,
    lookup_mask: u32,
    lookup_props: u32,
    auto_zwj: bool,
    auto_zwnj: bool,
    per_syllable: bool,
    nesting: u32,
    has_glyph_classes: bool,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Skip {
    Yes,
    No,
    Maybe,
}

/// How the glyphs of a rule are matched: glyph ids, classes, or coverage
/// tables.
#[derive(Clone, Copy)]
enum Matcher<'a> {
    Glyphs(Data<'a>),
    Classes(Data<'a>, Data<'a>),
    Coverages(Data<'a>, Data<'a>),
}

impl<'a> Matcher<'a> {
    /// Whether `glyph` matches item `k` (counting from 0) of the sequence.
    fn matches(&self, glyph: u16, k: usize) -> bool {
        match *self {
            Matcher::Glyphs(seq) => seq.u16(k * 2) == glyph,
            Matcher::Classes(seq, classdef) => ot::class(classdef, glyph) == seq.u16(k * 2),
            Matcher::Coverages(seq, base) => {
                let off = seq.u16(k * 2) as usize;
                ot::coverage(base.from(off), glyph).is_some()
            }
        }
    }
}

impl<'a, 'b> Ctx<'a, 'b> {
    pub fn new(font: &'a Font, coords: &'a Coords, table: Layout<'a>, gpos: bool, buf: &'b mut Buffer) -> Self {
        let gdef = Gdef::new(font.gdef());
        Ctx {
            font,
            has_glyph_classes: gdef.has_glyph_classes(),
            gdef,
            coords,
            table,
            gpos,
            buf,
            idx: 0,
            lookup_mask: 0,
            lookup_props: 0,
            auto_zwj: true,
            auto_zwnj: true,
            per_syllable: false,
            nesting: 0,
        }
    }

    /// Applies one lookup across the whole buffer.
    pub fn apply_lookup(&mut self, l: &PlannedLookup) {
        let lookup = self.table.lookup(l.index);
        if lookup.count == 0 {
            return;
        }
        self.lookup_mask = l.mask;
        self.auto_zwj = l.auto_zwj;
        self.auto_zwnj = l.auto_zwnj;
        self.per_syllable = l.per_syllable;
        self.lookup_props = lookup.match_props();
        self.nesting = 0;
        let reverse = !self.gpos && {
            let (kind, _) = lookup.subtable(0, 7);
            kind == 8
        };
        if !reverse {
            self.idx = 0;
            while self.idx < self.buf.len() {
                let cur = self.buf.info[self.idx];
                let mut applied = false;
                if cur.mask & self.lookup_mask != 0 && self.check_glyph_property(&cur, self.lookup_props) {
                    applied = self.apply_subtables(&lookup);
                }
                if !applied {
                    self.idx += 1;
                }
            }
        } else {
            let mut i = self.buf.len();
            while i > 0 {
                i -= 1;
                self.idx = i;
                let cur = self.buf.info[i];
                if cur.mask & self.lookup_mask != 0 && self.check_glyph_property(&cur, self.lookup_props) {
                    self.apply_subtables(&lookup);
                }
            }
        }
    }

    fn apply_subtables(&mut self, lookup: &Lookup<'a>) -> bool {
        let ext = if self.gpos { 9 } else { 7 };
        for s in 0..lookup.count {
            let (kind, sub) = lookup.subtable(s, ext);
            let done = if self.gpos { self.apply_gpos(kind, sub) } else { self.apply_gsub(kind, sub) };
            if done {
                return true;
            }
        }
        false
    }

    /// Applies lookup `index` at the current glyph only (from a context
    /// rule).
    fn recurse(&mut self, index: u16) -> bool {
        if self.nesting >= MAX_NESTING {
            return false;
        }
        let lookup = self.table.lookup(index);
        let saved = self.lookup_props;
        self.lookup_props = lookup.match_props();
        self.nesting += 1;
        let r = self.apply_subtables(&lookup);
        self.nesting -= 1;
        self.lookup_props = saved;
        r
    }

    fn check_glyph_property(&self, info: &Info, props: u32) -> bool {
        let gp = info.props as u32;
        if gp & props & IGNORE_FLAGS as u32 != 0 {
            return false;
        }
        if gp & MARK as u32 != 0 {
            if props & USE_MARK_FILTERING_SET as u32 != 0 {
                return self.gdef.mark_set_covers((props >> 16) as u16, info.glyph);
            }
            if props & MARK_ATTACHMENT_TYPE as u32 != 0 {
                return props & MARK_ATTACHMENT_TYPE as u32 == gp & MARK_ATTACHMENT_TYPE as u32;
            }
        }
        true
    }

    fn may_skip(&self, info: &Info, props: u32, ignore_zwnj: bool, ignore_zwj: bool, ignore_hidden: bool) -> Skip {
        if !self.check_glyph_property(info, props) {
            return Skip::Yes;
        }
        if info.is_default_ignorable()
            && (ignore_zwnj || !info.is_zwnj())
            && (ignore_zwj || !info.is_zwj())
            && (ignore_hidden || !info.is_hidden())
        {
            return Skip::Maybe;
        }
        Skip::No
    }

    /// Steps from `from` (forwards or backwards) to the next glyph that
    /// matches `m(glyph)`, skipping what may be skipped. `context`: backtrack
    /// or lookahead (any mask, joiners skipped). Returns its index.
    fn step(&self, from: usize, forward: bool, context: bool, syllable: u8, m: &mut dyn FnMut(&Info) -> bool) -> Option<usize> {
        self.step_with(from, forward, context, syllable, self.lookup_props, Some(m))
    }

    /// The same, with other lookup props; `m: None` takes any glyph that
    /// needn't be skipped (default ignorables then are).
    fn step_with(
        &self,
        from: usize,
        forward: bool,
        context: bool,
        syllable: u8,
        props: u32,
        mut m: Option<&mut dyn FnMut(&Info) -> bool>,
    ) -> Option<usize> {
        let ignore_zwnj = self.gpos || (context && self.auto_zwnj);
        let ignore_zwj = context || self.auto_zwj;
        let ignore_hidden = self.gpos;
        let mask = if context { u32::MAX } else { self.lookup_mask };
        let mut i = from;
        loop {
            if forward {
                i += 1;
                if i >= self.buf.len() {
                    return None;
                }
            } else {
                if i == 0 {
                    return None;
                }
                i -= 1;
            }
            let info = &self.buf.info[i];
            let skip = self.may_skip(info, props, ignore_zwnj, ignore_zwj, ignore_hidden);
            if skip == Skip::Yes {
                continue;
            }
            let fits = info.mask & mask != 0 && (syllable == 0 || syllable == info.syllable);
            match m.as_mut() {
                Some(f) => {
                    if fits && f(info) {
                        return Some(i);
                    }
                }
                None => {
                    if fits && skip == Skip::No {
                        return Some(i);
                    }
                }
            }
            if skip == Skip::No {
                return None;
            }
        }
    }

    fn syllable(&self) -> u8 {
        if self.per_syllable && !self.gpos { self.buf.info[self.idx].syllable } else { 0 }
    }

    /// Matches the input sequence (the current glyph is item 0, already
    /// matched): returns the positions and the total component count.
    fn match_input(&self, count: usize, m: Matcher) -> Option<(Vec<usize>, u8)> {
        if count > MAX_CONTEXT {
            return None;
        }
        let mut positions = Vec::with_capacity(count);
        positions.push(self.idx);
        let first = self.buf.info[self.idx];
        let (first_id, first_comp) = (first.lig_id(), first.lig_comp());
        let mut total = first.lig_num_comps();
        let syllable = self.syllable();
        let mut at = self.idx;
        let mut ligbase: Option<bool> = None;
        for k in 1..count {
            let found = self.step(at, true, false, syllable, &mut |info| m.matches(info.glyph, k - 1))?;
            at = found;
            positions.push(found);
            let this = &self.buf.info[found];
            let (id, comp) = (this.lig_id(), this.lig_comp());
            if first_id != 0 && first_comp != 0 {
                if first_id != id || first_comp != comp {
                    let may_skip = *ligbase.get_or_insert_with(|| {
                        let mut j = self.idx;
                        let mut found_base = None;
                        while j > 0 && self.buf.info[j - 1].lig_id() == first_id {
                            if self.buf.info[j - 1].lig_comp() == 0 {
                                found_base = Some(j - 1);
                                break;
                            }
                            j -= 1;
                        }
                        match found_base {
                            Some(b) => {
                                self.may_skip(&self.buf.info[b], self.lookup_props, false, false, false) == Skip::Yes
                            }
                            None => false,
                        }
                    });
                    if !may_skip {
                        return None;
                    }
                }
            } else if id != 0 && comp != 0 && id != first_id {
                return None;
            }
            total = total.saturating_add(this.lig_num_comps());
        }
        Some((positions, total))
    }

    fn match_backtrack(&self, count: usize, m: Matcher) -> bool {
        let mut at = self.idx;
        for k in 0..count {
            match self.step(at, false, true, 0, &mut |info| m.matches(info.glyph, k)) {
                Some(i) => at = i,
                None => return false,
            }
        }
        true
    }

    fn match_lookahead(&self, count: usize, m: Matcher, after: usize) -> bool {
        let mut at = after;
        for k in 0..count {
            match self.step(at, true, true, 0, &mut |info| m.matches(info.glyph, k)) {
                Some(i) => at = i,
                None => return false,
            }
        }
        true
    }

    /// Applies a rule's nested lookups at the matched positions, keeping
    /// the positions right as the nested lookups change the buffer.
    fn apply_records(&mut self, mut positions: Vec<usize>, records: Data, record_count: usize) {
        let mut count = positions.len();
        let mut end = *positions.last().unwrap() as isize + 1;
        for r in 0..record_count {
            let seq = records.u16(r * 4) as usize;
            let lookup = records.u16(r * 4 + 2);
            if seq >= count {
                continue;
            }
            let orig_len = self.buf.len() as isize;
            self.idx = positions[seq];
            if self.idx >= self.buf.len() || !self.recurse(lookup) {
                continue;
            }
            let new_len = self.buf.len() as isize;
            let mut delta = new_len - orig_len;
            if delta == 0 {
                continue;
            }
            end += delta;
            if end < positions[seq] as isize {
                delta += positions[seq] as isize - end;
                end = positions[seq] as isize;
            }
            let mut next = seq + 1;
            if delta > 0 {
                if delta as usize + count > MAX_CONTEXT {
                    break;
                }
            } else {
                delta = delta.max(next as isize - count as isize);
                next = (next as isize - delta) as usize;
            }
            // Shift the positions after `next` by delta, inserting new ones.
            let tail: Vec<usize> = positions[next..count].to_vec();
            let new_next = (next as isize + delta) as usize;
            positions.truncate(new_next.min(positions.len()));
            positions.resize(new_next, 0);
            positions.extend(tail);
            count = (count as isize + delta) as usize;
            positions.truncate(count);
            for j in seq + 1..new_next {
                positions[j] = positions[j - 1] + 1;
            }
            for p in positions.iter_mut().take(count).skip(new_next) {
                *p = (*p as isize + delta) as usize;
            }
        }
        self.idx = end.max(0) as usize;
    }

    // ----- GSUB ---------------------------------------------------------

    fn set_glyph_props(&mut self, i: usize, glyph: u16, class_guess: u16, ligature: bool, component: bool) {
        let mut props = self.buf.info[i].props | SUBSTITUTED;
        if ligature {
            props |= LIGATED;
            props &= !MULTIPLIED;
        }
        if component {
            props |= MULTIPLIED;
        }
        if self.has_glyph_classes {
            props = (props & PRESERVE) | self.gdef.glyph_props(glyph);
        } else if class_guess != 0 {
            props = (props & PRESERVE) | class_guess;
        }
        self.buf.info[i].props = props;
    }

    fn replace_glyph(&mut self, glyph: u16) {
        let i = self.idx;
        self.set_glyph_props(i, glyph, 0, false, false);
        self.buf.info[i].glyph = glyph;
        self.idx += 1;
    }

    fn apply_gsub(&mut self, kind: u16, s: Data<'a>) -> bool {
        let glyph = self.buf.info[self.idx].glyph;
        match kind {
            1 => {
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                let new = match s.u16(0) {
                    1 => glyph.wrapping_add(s.u16(4)),
                    2 => {
                        if ci >= s.u16(4) {
                            return false;
                        }
                        s.u16(6 + ci as usize * 2)
                    }
                    _ => return false,
                };
                self.replace_glyph(new);
                true
            }
            2 => {
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                if ci >= s.u16(4) {
                    return false;
                }
                let seq = s.from(s.u16(6 + ci as usize * 2) as usize);
                let n = seq.u16(0) as usize;
                self.multiple(seq.from(2), n);
                true
            }
            3 => {
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                if ci >= s.u16(4) {
                    return false;
                }
                let set = s.from(s.u16(6 + ci as usize * 2) as usize);
                if set.u16(0) == 0 {
                    return false;
                }
                // The first alternate (features ask for others by value).
                let new = set.u16(2);
                self.replace_glyph(new);
                true
            }
            4 => {
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                if ci >= s.u16(4) {
                    return false;
                }
                let set = s.from(s.u16(6 + ci as usize * 2) as usize);
                for l in 0..set.u16(0) as usize {
                    let lig = set.from(set.u16(2 + l * 2) as usize);
                    let comps = lig.u16(2) as usize;
                    if comps == 0 {
                        continue;
                    }
                    if comps == 1 {
                        self.replace_glyph(lig.u16(0));
                        return true;
                    }
                    if let Some((positions, total)) = self.match_input(comps, Matcher::Glyphs(lig.from(4))) {
                        self.ligate(&positions, lig.u16(0), total);
                        return true;
                    }
                }
                false
            }
            5 => self.context(s),
            6 => self.chain_context(s),
            8 => {
                // Reverse chaining single substitution: the current glyph only.
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                let back = s.u16(4) as usize;
                let back_d = s.from(6);
                let la_at = 6 + back * 2;
                let la = s.u16(la_at) as usize;
                let la_d = s.from(la_at + 2);
                let sub_at = la_at + 2 + la * 2;
                let n = s.u16(sub_at);
                if ci >= n {
                    return false;
                }
                if !self.match_backtrack(back, Matcher::Coverages(back_d, s))
                    || !self.match_lookahead(la, Matcher::Coverages(la_d, s), self.idx)
                {
                    return false;
                }
                let new = s.u16(sub_at + 2 + ci as usize * 2);
                let i = self.idx;
                self.set_glyph_props(i, new, 0, false, false);
                self.buf.info[i].glyph = new;
                true
            }
            _ => false,
        }
    }

    fn multiple(&mut self, seq: Data, n: usize) {
        let i = self.idx;
        if n == 1 {
            self.replace_glyph(seq.u16(0));
            return;
        }
        if n == 0 {
            self.buf.info.remove(i);
            if self.buf.pos.len() > i {
                self.buf.pos.remove(i);
            }
            return;
        }
        let template = self.buf.info[i];
        let klass = if template.is_ligature() { ot::BASE } else { 0 };
        let lig_id = template.lig_id();
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let mut g = template;
            if lig_id == 0 {
                g.set_lig_for_component(k as u8);
            }
            out.push(g);
        }
        self.buf.info.splice(i..i + 1, out);
        for k in 0..n {
            let glyph = seq.u16(k * 2);
            self.set_glyph_props(i + k, glyph, klass, false, true);
            self.buf.info[i + k].glyph = glyph;
        }
        self.idx = i + n;
    }

    fn ligate(&mut self, positions: &[usize], lig_glyph: u16, total: u8) {
        let count = positions.len();
        let first = positions[0];
        let match_end = positions[count - 1] + 1;
        self.buf.merge_clusters(first, match_end);
        let info = &self.buf.info;
        let mut is_base_ligature = info[first].is_base();
        let mut is_mark_ligature = info[first].is_mark();
        for &p in &positions[1..] {
            if !info[p].is_mark() {
                is_base_ligature = false;
                is_mark_ligature = false;
                break;
            }
        }
        let is_ligature = !is_base_ligature && !is_mark_ligature;
        let klass = if is_ligature { LIGATURE } else { 0 };
        let lig_id = if is_ligature { self.buf.next_lig_id() } else { 0 };
        let mut last_lig_id = self.buf.info[first].lig_id();
        let mut last_num_components = self.buf.info[first].lig_num_comps();
        let mut components_so_far = last_num_components;
        if is_ligature {
            self.buf.info[first].set_lig_for_ligature(lig_id, total);
            if self.buf.info[first].general_category() == crate::unicode::GeneralCategory::Mn {
                self.buf.info[first].set_general_category(crate::unicode::GeneralCategory::Lo);
            }
        }
        self.set_glyph_props(first, lig_glyph, klass, true, false);
        self.buf.info[first].glyph = lig_glyph;
        // Marks between the components join the ligature's components.
        let mut at = first + 1;
        for &p in &positions[1..] {
            while at < p {
                if is_ligature {
                    let mut this_comp = self.buf.info[at].lig_comp();
                    if this_comp == 0 {
                        this_comp = last_num_components;
                    }
                    let new_comp = components_so_far - last_num_components + this_comp.min(last_num_components);
                    self.buf.info[at].set_lig_for_mark(lig_id, new_comp);
                }
                at += 1;
            }
            last_lig_id = self.buf.info[p].lig_id();
            last_num_components = self.buf.info[p].lig_num_comps();
            components_so_far += last_num_components;
            at = p + 1;
        }
        if !is_mark_ligature && last_lig_id != 0 {
            for i in match_end..self.buf.len() {
                if self.buf.info[i].lig_id() != last_lig_id {
                    break;
                }
                let this_comp = self.buf.info[i].lig_comp();
                if this_comp == 0 {
                    break;
                }
                let new_comp = components_so_far - last_num_components + this_comp.min(last_num_components);
                self.buf.info[i].set_lig_for_mark(lig_id, new_comp);
            }
        }
        // Remove the other components.
        for &p in positions[1..].iter().rev() {
            self.buf.info.remove(p);
        }
        self.idx = match_end - (count - 1);
    }

    /// Context lookups (GSUB 5, GPOS 7).
    fn context(&mut self, s: Data<'a>) -> bool {
        let glyph = self.buf.info[self.idx].glyph;
        match s.u16(0) {
            1 => {
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                if ci >= s.u16(4) {
                    return false;
                }
                let set = s.offset16(6 + ci as usize * 2);
                for r in 0..set.u16(0) as usize {
                    let rule = set.from(set.u16(2 + r * 2) as usize);
                    let (n, records) = (rule.u16(0) as usize, rule.u16(2) as usize);
                    if n == 0 {
                        continue;
                    }
                    if let Some((positions, _)) = self.match_input(n, Matcher::Glyphs(rule.from(4))) {
                        self.apply_records(positions, rule.from(4 + (n - 1) * 2), records);
                        return true;
                    }
                }
                false
            }
            2 => {
                if ot::coverage(s.offset16(2), glyph).is_none() {
                    return false;
                }
                let classdef = s.offset16(4);
                let c = ot::class(classdef, glyph);
                if c >= s.u16(6) {
                    return false;
                }
                let set = s.offset16(8 + c as usize * 2);
                for r in 0..set.u16(0) as usize {
                    let rule = set.from(set.u16(2 + r * 2) as usize);
                    let (n, records) = (rule.u16(0) as usize, rule.u16(2) as usize);
                    if n == 0 {
                        continue;
                    }
                    if let Some((positions, _)) = self.match_input(n, Matcher::Classes(rule.from(4), classdef)) {
                        self.apply_records(positions, rule.from(4 + (n - 1) * 2), records);
                        return true;
                    }
                }
                false
            }
            3 => {
                let n = s.u16(2) as usize;
                let records = s.u16(4) as usize;
                if n == 0 || ot::coverage(s.offset16(6), glyph).is_none() {
                    return false;
                }
                if let Some((positions, _)) = self.match_input(n, Matcher::Coverages(s.from(8), s)) {
                    self.apply_records(positions, s.from(6 + n * 2), records);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Chained context lookups (GSUB 6, GPOS 8).
    fn chain_context(&mut self, s: Data<'a>) -> bool {
        let glyph = self.buf.info[self.idx].glyph;
        match s.u16(0) {
            1 | 2 => {
                let format = s.u16(0);
                if ot::coverage(s.offset16(2), glyph).is_none() {
                    return false;
                }
                let (back_cd, input_cd, la_cd, sets_at) = if format == 2 {
                    (s.offset16(4), s.offset16(6), s.offset16(8), 10)
                } else {
                    (Data::default(), Data::default(), Data::default(), 4)
                };
                let key = if format == 2 { ot::class(input_cd, glyph) } else { ot::coverage(s.offset16(2), glyph).unwrap() };
                if key >= s.u16(sets_at) {
                    return false;
                }
                let set = s.offset16(sets_at + 2 + key as usize * 2);
                for r in 0..set.u16(0) as usize {
                    let rule = set.from(set.u16(2 + r * 2) as usize);
                    let back = rule.u16(0) as usize;
                    let back_d = rule.from(2);
                    let in_at = 2 + back * 2;
                    let n = rule.u16(in_at) as usize;
                    if n == 0 {
                        continue;
                    }
                    let in_d = rule.from(in_at + 2);
                    let la_at = in_at + 2 + (n - 1) * 2;
                    let la = rule.u16(la_at) as usize;
                    let la_d = rule.from(la_at + 2);
                    let rec_at = la_at + 2 + la * 2;
                    let records = rule.u16(rec_at) as usize;
                    let (mb, mi, ml) = if format == 2 {
                        (Matcher::Classes(back_d, back_cd), Matcher::Classes(in_d, input_cd), Matcher::Classes(la_d, la_cd))
                    } else {
                        (Matcher::Glyphs(back_d), Matcher::Glyphs(in_d), Matcher::Glyphs(la_d))
                    };
                    if let Some(positions) = self.chain_match(back, mb, n, mi, la, ml) {
                        self.apply_records(positions, rule.from(rec_at + 2), records);
                        return true;
                    }
                }
                false
            }
            3 => {
                let back = s.u16(2) as usize;
                let back_d = s.from(4);
                let in_at = 4 + back * 2;
                let n = s.u16(in_at) as usize;
                let in_d = s.from(in_at + 2);
                let la_at = in_at + 2 + n * 2;
                let la = s.u16(la_at) as usize;
                let la_d = s.from(la_at + 2);
                let rec_at = la_at + 2 + la * 2;
                let records = s.u16(rec_at) as usize;
                if n == 0 || ot::coverage(s.from(in_d.u16(0) as usize), glyph).is_none() {
                    return false;
                }
                let positions = self.chain_match(
                    back,
                    Matcher::Coverages(back_d, s),
                    n,
                    Matcher::Coverages(in_d.from(2), s),
                    la,
                    Matcher::Coverages(la_d, s),
                );
                if let Some(positions) = positions {
                    self.apply_records(positions, s.from(rec_at + 2), records);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn chain_match(&self, back: usize, mb: Matcher, n: usize, mi: Matcher, la: usize, ml: Matcher) -> Option<Vec<usize>> {
        let (positions, _) = self.match_input(n, mi)?;
        let last = *positions.last().unwrap();
        if !self.match_lookahead(la, ml, last) || !self.match_backtrack(back, mb) {
            return None;
        }
        Some(positions)
    }

    // ----- GPOS ---------------------------------------------------------

    fn apply_value(&self, base: Data, v: Data, format: u16, p: &mut Pos) {
        let mut at = 0;
        if format & 1 != 0 {
            p.x_offset += v.i16(at) as i32;
            at += 2;
        }
        if format & 2 != 0 {
            p.y_offset += v.i16(at) as i32;
            at += 2;
        }
        if format & 4 != 0 {
            p.x_advance += v.i16(at) as i32;
            at += 2;
        }
        if format & 8 != 0 {
            at += 2;
        }
        if format & 0xF0 == 0 || self.coords.is_default() {
            return;
        }
        // Device tables: offsets in the record, from `base`.
        let device = |at: usize| match v.u16(at) {
            0 => Data::default(),
            off => base.from(off as usize),
        };
        if format & 0x10 != 0 {
            p.x_offset += self.gdef.delta(device(at), self.coords);
            at += 2;
        }
        if format & 0x20 != 0 {
            p.y_offset += self.gdef.delta(device(at), self.coords);
            at += 2;
        }
        if format & 0x40 != 0 {
            p.x_advance += self.gdef.delta(device(at), self.coords);
        }
    }

    fn anchor(&self, a: Data) -> (i32, i32) {
        let (mut x, mut y) = (a.i16(2) as i32, a.i16(4) as i32);
        if a.u16(0) == 3 && !self.coords.is_default() {
            x += self.gdef.delta(a.offset16(6), self.coords);
            y += self.gdef.delta(a.offset16(8), self.coords);
        }
        (x, y)
    }

    fn apply_gpos(&mut self, kind: u16, s: Data<'a>) -> bool {
        let glyph = self.buf.info[self.idx].glyph;
        match kind {
            1 => {
                let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
                let format = s.u16(4);
                let size = format.count_ones() as usize * 2;
                let v = match s.u16(0) {
                    1 => s.from(6),
                    2 => {
                        if ci >= s.u16(6) {
                            return false;
                        }
                        s.from(8 + ci as usize * size)
                    }
                    _ => return false,
                };
                let mut p = self.buf.pos[self.idx];
                self.apply_value(s, v, format, &mut p);
                self.buf.pos[self.idx] = p;
                self.idx += 1;
                true
            }
            2 => self.pair(s, glyph),
            3 => self.cursive(s, glyph),
            4 | 5 => self.mark_to_base(s, glyph, kind == 5),
            6 => self.mark_to_mark(s, glyph),
            7 => self.context(s),
            8 => self.chain_context(s),
            _ => false,
        }
    }

    fn pair(&mut self, s: Data<'a>, glyph: u16) -> bool {
        let Some(ci) = ot::coverage(s.offset16(2), glyph) else { return false };
        let (f1, f2) = (s.u16(4), s.u16(6));
        let (size1, size2) = (f1.count_ones() as usize * 2, f2.count_ones() as usize * 2);
        let Some(j) = self.step_with(self.idx, true, false, 0, self.lookup_props, None) else { return false };
        let second = self.buf.info[j].glyph;
        let (v1, v2, base) = match s.u16(0) {
            1 => {
                if ci >= s.u16(8) {
                    return false;
                }
                let set = s.offset16(10 + ci as usize * 2);
                let n = set.u16(0) as usize;
                let rec = 2 + size1 + size2;
                let (mut lo, mut hi) = (0usize, n);
                let mut found = None;
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let g = set.u16(2 + mid * rec);
                    if g < second {
                        lo = mid + 1;
                    } else if g > second {
                        hi = mid;
                    } else {
                        found = Some(mid);
                        break;
                    }
                }
                let Some(k) = found else { return false };
                let r = set.from(2 + k * rec + 2);
                (r, r.from(size1), set)
            }
            2 => {
                let c1 = ot::class(s.offset16(8), glyph) as usize;
                let c2 = ot::class(s.offset16(10), second) as usize;
                let (n1, n2) = (s.u16(12) as usize, s.u16(14) as usize);
                if c1 >= n1 || c2 >= n2 {
                    return false;
                }
                let r = s.from(16 + (c1 * n2 + c2) * (size1 + size2));
                (r, r.from(size1), s)
            }
            _ => return false,
        };
        let mut p1 = self.buf.pos[self.idx];
        self.apply_value(base, v1, f1, &mut p1);
        self.buf.pos[self.idx] = p1;
        let mut p2 = self.buf.pos[j];
        self.apply_value(base, v2, f2, &mut p2);
        self.buf.pos[j] = p2;
        self.idx = if f2 != 0 { j + 1 } else { j };
        true
    }

    fn cursive(&mut self, s: Data<'a>, glyph: u16) -> bool {
        let cov = s.offset16(2);
        let Some(ci) = ot::coverage(cov, glyph) else { return false };
        let count = s.u16(4);
        if ci >= count {
            return false;
        }
        let entry = s.u16(6 + ci as usize * 4);
        if entry == 0 {
            return false;
        }
        let Some(i) = self.step_with(self.idx, false, false, 0, self.lookup_props, None) else { return false };
        let Some(pi) = ot::coverage(cov, self.buf.info[i].glyph) else { return false };
        if pi >= count {
            return false;
        }
        let exit = s.u16(8 + pi as usize * 4);
        if exit == 0 {
            return false;
        }
        let j = self.idx;
        let (exit_x, exit_y) = self.anchor(s.from(exit as usize));
        let (entry_x, entry_y) = self.anchor(s.from(entry as usize));
        let pos = &mut self.buf.pos;
        if !self.buf.rtl {
            pos[i].x_advance = exit_x + pos[i].x_offset;
            let d = entry_x + pos[j].x_offset;
            pos[j].x_advance -= d;
            pos[j].x_offset -= d;
        } else {
            let d = exit_x + pos[i].x_offset;
            pos[i].x_advance -= d;
            pos[i].x_offset -= d;
            pos[j].x_advance = entry_x + pos[j].x_offset;
        }
        let (mut child, mut parent) = (i, j);
        let mut y_offset = entry_y - exit_y;
        if self.lookup_props & ot::RIGHT_TO_LEFT as u32 == 0 {
            core::mem::swap(&mut child, &mut parent);
            y_offset = -y_offset;
        }
        pos[child].attach_type = ATTACH_CURSIVE;
        pos[child].attach_chain = (parent as isize - child as isize) as i16;
        pos[child].y_offset = y_offset;
        if pos[parent].attach_chain == -pos[child].attach_chain {
            pos[parent].attach_chain = 0;
            pos[parent].y_offset = 0;
        }
        self.idx += 1;
        true
    }

    fn mark_to_base(&mut self, s: Data<'a>, glyph: u16, ligature: bool) -> bool {
        let Some(mi) = ot::coverage(s.offset16(2), glyph) else { return false };
        // Search back for the base (or ligature), past marks; only the
        // first glyph of a multiple substitution's sequence takes marks.
        let mut at = self.idx;
        let base = loop {
            let Some(b) = self.step_with(at, false, false, 0, ot::MARK as u32, None) else { return false };
            let info = &self.buf.info;
            if ligature
                || !info[b].multiplied()
                || info[b].lig_comp() == 0
                || b == 0
                || info[b - 1].is_mark()
                || !info[b - 1].multiplied()
                || info[b].lig_id() != info[b - 1].lig_id()
                || info[b].lig_comp() != info[b - 1].lig_comp() + 1
            {
                break b;
            }
            at = b;
        };
        let base_glyph = self.buf.info[base].glyph;
        let Some(bi) = ot::coverage(s.offset16(4), base_glyph) else { return false };
        let class_count = s.u16(6) as usize;
        let marks = s.offset16(8);
        if mi >= marks.u16(0) {
            return false;
        }
        let mark_record = 2 + mi as usize * 4;
        let mark_class = marks.u16(mark_record) as usize;
        let mark_anchor = marks.from(marks.u16(mark_record + 2) as usize);
        if mark_class >= class_count {
            return false;
        }
        let anchor_off;
        let anchor_base;
        if !ligature {
            let bases = s.offset16(10);
            if bi >= bases.u16(0) {
                return false;
            }
            anchor_off = bases.u16(2 + (bi as usize * class_count + mark_class) * 2);
            anchor_base = bases;
        } else {
            let ligs = s.offset16(10);
            if bi >= ligs.u16(0) {
                return false;
            }
            let attach = ligs.from(ligs.u16(2 + bi as usize * 2) as usize);
            let comp_count = attach.u16(0) as usize;
            if comp_count == 0 {
                return false;
            }
            let cur = self.buf.info[self.idx];
            let lig_id = self.buf.info[base].lig_id();
            let comp = if lig_id != 0 && lig_id == cur.lig_id() && cur.lig_comp() > 0 {
                (cur.lig_comp() as usize).min(comp_count) - 1
            } else {
                comp_count - 1
            };
            anchor_off = attach.u16(2 + (comp * class_count + mark_class) * 2);
            anchor_base = attach;
        }
        if anchor_off == 0 {
            return false;
        }
        let (bx, by) = self.anchor(anchor_base.from(anchor_off as usize));
        let (mx, my) = self.anchor(mark_anchor);
        let i = self.idx;
        let p = &mut self.buf.pos[i];
        p.x_offset = bx - mx;
        p.y_offset = by - my;
        p.attach_type = ATTACH_MARK;
        p.attach_chain = (base as isize - i as isize) as i16;
        self.idx += 1;
        true
    }

    fn mark_to_mark(&mut self, s: Data<'a>, glyph: u16) -> bool {
        let Some(mi) = ot::coverage(s.offset16(2), glyph) else { return false };
        let props = self.lookup_props & !(IGNORE_FLAGS as u32);
        let Some(j) = self.step_with(self.idx, false, false, 0, props, None) else { return false };
        if !self.buf.info[j].is_mark() {
            return false;
        }
        let cur = self.buf.info[self.idx];
        let prev = self.buf.info[j];
        let (id1, id2) = (cur.lig_id(), prev.lig_id());
        let (c1, c2) = (cur.lig_comp(), prev.lig_comp());
        let good = if id1 == id2 { id1 == 0 || c1 == c2 } else { (id1 > 0 && c1 == 0) || (id2 > 0 && c2 == 0) };
        if !good {
            return false;
        }
        let Some(m2) = ot::coverage(s.offset16(4), prev.glyph) else { return false };
        let class_count = s.u16(6) as usize;
        let marks = s.offset16(8);
        if mi >= marks.u16(0) {
            return false;
        }
        let rec = 2 + mi as usize * 4;
        let mark_class = marks.u16(rec) as usize;
        if mark_class >= class_count {
            return false;
        }
        let mark_anchor = marks.from(marks.u16(rec + 2) as usize);
        let m2s = s.offset16(10);
        if m2 >= m2s.u16(0) {
            return false;
        }
        let off = m2s.u16(2 + (m2 as usize * class_count + mark_class) * 2);
        if off == 0 {
            return false;
        }
        let (bx, by) = self.anchor(m2s.from(off as usize));
        let (mx, my) = self.anchor(mark_anchor);
        let i = self.idx;
        let p = &mut self.buf.pos[i];
        p.x_offset = bx - mx;
        p.y_offset = by - my;
        p.attach_type = ATTACH_MARK;
        p.attach_chain = (j as isize - i as isize) as i16;
        self.idx += 1;
        true
    }
}

/// Whether lookup `index` would substitute exactly `glyphs` (for the Indic
/// shaper's questions: "does this font have a below-base form of...").
pub fn would_substitute(table: Layout, index: u16, glyphs: &[u16], zero_context: bool) -> bool {
    let lookup = table.lookup(index);
    for i in 0..lookup.count {
        let (kind, s) = lookup.subtable(i, 7);
        if would_apply(kind, s, glyphs, zero_context) {
            return true;
        }
    }
    false
}

fn would_apply(kind: u16, s: Data, glyphs: &[u16], zero_context: bool) -> bool {
    let len = glyphs.len();
    let Some(&first) = glyphs.first() else { return false };
    match kind {
        1 | 2 | 3 => len == 1 && ot::coverage(s.offset16(2), first).is_some(),
        4 => {
            let Some(ci) = ot::coverage(s.offset16(2), first) else { return false };
            let set = s.offset16(6 + ci as usize * 2);
            (0..set.u16(0) as usize).any(|l| {
                let lig = set.from(set.u16(2 + l * 2) as usize);
                lig.u16(2) as usize == len && (1..len).all(|k| lig.u16(4 + (k - 1) * 2) == glyphs[k])
            })
        }
        5 => match s.u16(0) {
            1 => {
                let Some(ci) = ot::coverage(s.offset16(2), first) else { return false };
                let set = s.offset16(6 + ci as usize * 2);
                (0..set.u16(0) as usize).any(|r| {
                    let rule = set.from(set.u16(2 + r * 2) as usize);
                    rule.u16(0) as usize == len && (1..len).all(|k| rule.u16(4 + (k - 1) * 2) == glyphs[k])
                })
            }
            2 => {
                let cd = s.offset16(4);
                let c = ot::class(cd, first);
                let set = s.offset16(8 + c as usize * 2);
                (0..set.u16(0) as usize).any(|r| {
                    let rule = set.from(set.u16(2 + r * 2) as usize);
                    rule.u16(0) as usize == len && (1..len).all(|k| rule.u16(4 + (k - 1) * 2) == ot::class(cd, glyphs[k]))
                })
            }
            3 => {
                s.u16(2) as usize == len
                    && (0..len).all(|k| ot::coverage(s.from(s.u16(6 + k * 2) as usize), glyphs[k]).is_some())
            }
            _ => false,
        },
        6 => match s.u16(0) {
            1 | 2 => {
                let format = s.u16(0);
                let Some(ci) = ot::coverage(s.offset16(2), first) else { return false };
                let (input_cd, sets_at) = if format == 2 { (s.offset16(6), 10) } else { (Data::default(), 4) };
                let key = if format == 2 { ot::class(input_cd, first) } else { ci };
                if key >= s.u16(sets_at) {
                    return false;
                }
                let set = s.offset16(sets_at + 2 + key as usize * 2);
                (0..set.u16(0) as usize).any(|r| {
                    let rule = set.from(set.u16(2 + r * 2) as usize);
                    let back = rule.u16(0) as usize;
                    let in_at = 2 + back * 2;
                    let n = rule.u16(in_at) as usize;
                    let la = rule.u16(in_at + 2 + n.saturating_sub(1) * 2) as usize;
                    (!zero_context || (back == 0 && la == 0))
                        && n == len
                        && (1..len).all(|k| {
                            let v = rule.u16(in_at + 2 + (k - 1) * 2);
                            if format == 2 { ot::class(input_cd, glyphs[k]) == v } else { glyphs[k] == v }
                        })
                })
            }
            3 => {
                let back = s.u16(2) as usize;
                let in_at = 4 + back * 2;
                let n = s.u16(in_at) as usize;
                let la = s.u16(in_at + 2 + n * 2) as usize;
                (!zero_context || (back == 0 && la == 0))
                    && n == len
                    && (0..len).all(|k| ot::coverage(s.from(s.u16(in_at + 2 + k * 2) as usize), glyphs[k]).is_some())
            }
            _ => false,
        },
        _ => false,
    }
}

/// After GPOS: marks and cursive attachments take their parents' offsets
/// (and marks are moved back over the advances between them).
pub fn propagate_attachments(pos: &mut [Pos], rtl: bool) {
    for i in 0..pos.len() {
        propagate(pos, i, rtl, MAX_NESTING);
    }
}

fn propagate(pos: &mut [Pos], i: usize, rtl: bool, depth: u32) {
    let chain = pos[i].attach_chain;
    let kind = pos[i].attach_type;
    if chain == 0 {
        return;
    }
    pos[i].attach_chain = 0;
    let j = i as isize + chain as isize;
    if j < 0 || j as usize >= pos.len() || depth == 0 {
        return;
    }
    let j = j as usize;
    propagate(pos, j, rtl, depth - 1);
    if kind & ATTACH_CURSIVE != 0 {
        pos[i].y_offset += pos[j].y_offset;
    } else {
        pos[i].x_offset += pos[j].x_offset;
        pos[i].y_offset += pos[j].y_offset;
        if j < i {
            if !rtl {
                for k in j..i {
                    pos[i].x_offset -= pos[k].x_advance;
                    pos[i].y_offset -= pos[k].y_advance;
                }
            } else {
                for k in j + 1..i + 1 {
                    pos[i].x_offset += pos[k].x_advance;
                    pos[i].y_offset += pos[k].y_advance;
                }
            }
        }
    }
}
