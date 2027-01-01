//! Bidirectional text: the Unicode Bidirectional Algorithm (UAX #9),
//! checked against Unicode's BidiTest.txt and BidiCharacterTest.txt.
//!
//! `resolve` gives each character an embedding level (even: left to
//! right, odd: right to left); `line_levels` applies rule L1 to one line,
//! and `visual_order` reorders a line for display (rule L2).

use alloc::vec::Vec;

use crate::unicode::{self, BidiClass as B};

const MAX_DEPTH: u8 = 125;

/// A paragraph's resolved levels.
pub struct Paragraph {
    /// The paragraph's own level (0 or 1).
    pub level: u8,
    /// One level per character. Characters rule X9 removes (embedding
    /// controls, BN) take the level of what's before them.
    pub levels: Vec<u8>,
    /// Each character's original class.
    pub classes: Vec<B>,
}

fn is_removed(c: B) -> bool {
    matches!(c, B::RLE | B::LRE | B::RLO | B::LRO | B::PDF | B::BN)
}

fn is_isolate_initiator(c: B) -> bool {
    matches!(c, B::LRI | B::RLI | B::FSI)
}

fn is_ni(c: B) -> bool {
    matches!(c, B::B | B::S | B::WS | B::ON | B::LRI | B::RLI | B::FSI | B::PDI)
}

/// The first strong direction in `classes[start..end]`, skipping isolates
/// (rules P2 and P3): 0 for L, 1 for R or AL.
fn first_strong(classes: &[B], start: usize, end: usize) -> Option<u8> {
    let mut depth = 0usize;
    for &c in &classes[start..end] {
        match c {
            B::LRI | B::RLI | B::FSI => depth += 1,
            B::PDI => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            B::L if depth == 0 => return Some(0),
            B::R | B::AL if depth == 0 => return Some(1),
            B::B => break,
            _ => {}
        }
    }
    None
}

/// For each isolate initiator, the index of its matching PDI (BD9).
fn matching_pdis(classes: &[B]) -> Vec<Option<usize>> {
    let n = classes.len();
    let mut out = alloc::vec![None; n];
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..n {
        match classes[i] {
            B::LRI | B::RLI | B::FSI => stack.push(i),
            B::PDI => {
                if let Some(open) = stack.pop() {
                    out[open] = Some(i);
                }
            }
            B::B => stack.clear(),
            _ => {}
        }
    }
    out
}

/// Resolves a paragraph's levels. `chars` (the text, for brackets) may be
/// empty when only classes are known. `level`: Some(0) or Some(1) to set
/// the paragraph's direction, None to take it from the text.
pub fn resolve_classes(classes: &[B], chars: &[char], level: Option<u8>) -> Paragraph {
    let n = classes.len();
    let para = level.unwrap_or_else(|| first_strong(classes, 0, n).unwrap_or(0));
    let pdis = matching_pdis(classes);
    let mut types: Vec<B> = classes.to_vec();
    let mut levels = alloc::vec![para; n];

    // X1-X8: explicit levels.
    #[derive(Clone, Copy)]
    struct Entry {
        level: u8,
        override_: Option<B>,
        isolate: bool,
    }
    let mut stack: Vec<Entry> = alloc::vec![Entry { level: para, override_: None, isolate: false }];
    let (mut overflow_isolate, mut overflow_embedding, mut valid_isolate) = (0usize, 0usize, 0usize);
    for i in 0..n {
        let top = *stack.last().unwrap();
        match classes[i] {
            B::RLE | B::LRE | B::RLO | B::LRO => {
                let rtl = matches!(classes[i], B::RLE | B::RLO);
                let new = if rtl { (top.level + 1) | 1 } else { (top.level + 2) & !1 };
                levels[i] = top.level;
                if new <= MAX_DEPTH && overflow_isolate == 0 && overflow_embedding == 0 {
                    let override_ = match classes[i] {
                        B::RLO => Some(B::R),
                        B::LRO => Some(B::L),
                        _ => None,
                    };
                    stack.push(Entry { level: new, override_, isolate: false });
                } else if overflow_isolate == 0 {
                    overflow_embedding += 1;
                }
            }
            B::RLI | B::LRI | B::FSI => {
                levels[i] = top.level;
                if let Some(o) = top.override_ {
                    types[i] = o;
                }
                let rtl = match classes[i] {
                    B::RLI => true,
                    B::LRI => false,
                    _ => {
                        let end = pdis[i].unwrap_or(n);
                        first_strong(classes, i + 1, end) == Some(1)
                    }
                };
                let new = if rtl { (top.level + 1) | 1 } else { (top.level + 2) & !1 };
                if new <= MAX_DEPTH && overflow_isolate == 0 && overflow_embedding == 0 {
                    valid_isolate += 1;
                    stack.push(Entry { level: new, override_: None, isolate: true });
                } else {
                    overflow_isolate += 1;
                }
            }
            B::PDI => {
                if overflow_isolate > 0 {
                    overflow_isolate -= 1;
                } else if valid_isolate > 0 {
                    overflow_embedding = 0;
                    while !stack.last().unwrap().isolate {
                        stack.pop();
                    }
                    stack.pop();
                    valid_isolate -= 1;
                }
                let top = *stack.last().unwrap();
                levels[i] = top.level;
                if let Some(o) = top.override_ {
                    types[i] = o;
                }
            }
            B::PDF => {
                levels[i] = top.level;
                if overflow_isolate > 0 {
                } else if overflow_embedding > 0 {
                    overflow_embedding -= 1;
                } else if !top.isolate && stack.len() >= 2 {
                    stack.pop();
                }
            }
            B::B => {
                levels[i] = para;
                stack.truncate(1);
                overflow_isolate = 0;
                overflow_embedding = 0;
                valid_isolate = 0;
            }
            B::BN => levels[i] = top.level,
            _ => {
                levels[i] = top.level;
                if let Some(o) = top.override_ {
                    types[i] = o;
                }
            }
        }
    }

    // X9-X10: level runs of the characters that remain, linked into
    // isolating run sequences.
    let kept: Vec<usize> = (0..n).filter(|&i| !is_removed(classes[i])).collect();
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for &i in &kept {
        match runs.last_mut() {
            Some(r) if levels[*r.last().unwrap()] == levels[i] => r.push(i),
            _ => runs.push(alloc::vec![i]),
        }
    }
    let mut run_of = alloc::vec![usize::MAX; n];
    for (r, run) in runs.iter().enumerate() {
        for &i in run {
            run_of[i] = r;
        }
    }
    let mut is_matched_pdi = alloc::vec![false; n];
    for i in 0..n {
        if is_isolate_initiator(classes[i]) {
            if let Some(p) = pdis[i] {
                is_matched_pdi[p] = true;
            }
        }
    }
    let mut sequences: Vec<Vec<usize>> = Vec::new();
    for run in &runs {
        if is_matched_pdi[run[0]] {
            continue;
        }
        let mut seq: Vec<usize> = Vec::new();
        let mut r = run;
        loop {
            seq.extend_from_slice(r);
            let last = *r.last().unwrap();
            match (is_isolate_initiator(classes[last]), pdis[last]) {
                (true, Some(p)) if run_of[p] != usize::MAX => r = &runs[run_of[p]],
                _ => break,
            }
        }
        sequences.push(seq);
    }
    let prev_kept = |i: usize| -> Option<usize> { (0..i).rev().find(|&j| !is_removed(classes[j])) };
    let next_kept = |i: usize| -> Option<usize> { (i + 1..n).find(|&j| !is_removed(classes[j])) };

    // sos and eos come from the explicit levels, before any sequence's
    // implicit levels change them.
    let explicit = levels.clone();
    for seq in &sequences {
        let levels_before = &explicit;
        let level = levels[seq[0]];
        let first = seq[0];
        let last = *seq.last().unwrap();
        let before = prev_kept(first).map_or(para, |j| levels_before[j]);
        let after = if is_isolate_initiator(classes[last]) {
            para
        } else {
            next_kept(last).map_or(para, |j| levels_before[j])
        };
        let sos = if level.max(before) & 1 == 1 { B::R } else { B::L };
        let eos = if level.max(after) & 1 == 1 { B::R } else { B::L };
        resolve_sequence(seq, &mut types, classes, chars, level, sos, eos);
        // I1-I2.
        for &i in seq {
            let t = types[i];
            if levels[i] & 1 == 0 {
                match t {
                    B::R => levels[i] += 1,
                    B::AN | B::EN => levels[i] += 2,
                    _ => {}
                }
            } else if matches!(t, B::L | B::EN | B::AN) {
                levels[i] += 1;
            }
        }
    }
    // Removed characters take the level of what's before them.
    for i in 0..n {
        if is_removed(classes[i]) {
            levels[i] = if i == 0 { para } else { levels[i - 1] };
        }
    }
    Paragraph { level: para, levels, classes: classes.to_vec() }
}

/// Resolves the levels of `text` (characters).
pub fn resolve(text: &[char], level: Option<u8>) -> Paragraph {
    let classes: Vec<B> = text.iter().map(|&c| unicode::bidi_class(c)).collect();
    resolve_classes(&classes, text, level)
}

fn strong(t: B) -> Option<B> {
    match t {
        B::L => Some(B::L),
        B::R | B::AL | B::EN | B::AN => Some(B::R),
        _ => None,
    }
}

fn resolve_sequence(seq: &[usize], types: &mut [B], orig: &[B], chars: &[char], level: u8, sos: B, eos: B) {
    let len = seq.len();
    // W1: NSM takes the type before it (ON after an isolate initiator or PDI).
    for k in 0..len {
        if types[seq[k]] == B::NSM {
            types[seq[k]] = if k == 0 {
                sos
            } else {
                match types[seq[k - 1]] {
                    B::LRI | B::RLI | B::FSI | B::PDI => B::ON,
                    t => t,
                }
            };
        }
    }
    // W2: EN after AL becomes AN.
    let mut last_strong = sos;
    for k in 0..len {
        match types[seq[k]] {
            B::L | B::R | B::AL => last_strong = types[seq[k]],
            B::EN if last_strong == B::AL => types[seq[k]] = B::AN,
            _ => {}
        }
    }
    // W3: AL is R.
    for &i in seq {
        if types[i] == B::AL {
            types[i] = B::R;
        }
    }
    // W4: a single separator between numbers.
    for k in 1..len.saturating_sub(1) {
        let (p, c, nx) = (types[seq[k - 1]], types[seq[k]], types[seq[k + 1]]);
        if c == B::ES && p == B::EN && nx == B::EN {
            types[seq[k]] = B::EN;
        } else if c == B::CS && p == nx && matches!(p, B::EN | B::AN) {
            types[seq[k]] = p;
        }
    }
    // W5: terminators next to European numbers.
    let mut k = 0;
    while k < len {
        if types[seq[k]] == B::ET {
            let start = k;
            while k < len && types[seq[k]] == B::ET {
                k += 1;
            }
            let touches = (start > 0 && types[seq[start - 1]] == B::EN) || (k < len && types[seq[k]] == B::EN);
            if touches {
                for j in start..k {
                    types[seq[j]] = B::EN;
                }
            }
        } else {
            k += 1;
        }
    }
    // W6: other separators and terminators are neutral.
    for &i in seq {
        if matches!(types[i], B::ES | B::ET | B::CS) {
            types[i] = B::ON;
        }
    }
    // W7: European numbers after L are L.
    let mut last_strong = sos;
    for &i in seq {
        match types[i] {
            B::L | B::R => last_strong = types[i],
            B::EN if last_strong == B::L => types[i] = B::L,
            _ => {}
        }
    }
    let e = if level & 1 == 1 { B::R } else { B::L };
    // N0: bracket pairs.
    if !chars.is_empty() {
        let canonical = |c: char| match c {
            '\u{2329}' => '\u{3008}',
            '\u{232A}' => '\u{3009}',
            c => c,
        };
        let mut stack: Vec<(char, usize)> = Vec::new();
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        'scan: for k in 0..len {
            let i = seq[k];
            if types[i] != B::ON {
                continue;
            }
            let Some((pair, open)) = unicode::bracket(chars[i]) else { continue };
            if open {
                if stack.len() >= 63 {
                    break 'scan;
                }
                stack.push((canonical(pair), k));
            } else {
                let c = canonical(chars[i]);
                if let Some(at) = stack.iter().rposition(|&(p, _)| p == c) {
                    pairs.push((stack[at].1, k));
                    stack.truncate(at);
                }
            }
        }
        pairs.sort();
        for &(o, c) in &pairs {
            let mut found_e = false;
            let mut found_other = false;
            for k in o + 1..c {
                match strong(types[seq[k]]) {
                    Some(t) if t == e => found_e = true,
                    Some(_) => found_other = true,
                    None => {}
                }
            }
            let new = if found_e {
                Some(e)
            } else if found_other {
                let mut context = sos;
                for k in (0..o).rev() {
                    if let Some(t) = strong(types[seq[k]]) {
                        context = t;
                        break;
                    }
                }
                Some(if context != e { context } else { e })
            } else {
                None
            };
            if let Some(t) = new {
                for k in [o, c] {
                    types[seq[k]] = t;
                    // NSMs after the bracket follow it.
                    let mut j = k + 1;
                    while j < len && orig[seq[j]] == B::NSM {
                        types[seq[j]] = t;
                        j += 1;
                    }
                }
            }
        }
    }
    // N1-N2: neutrals between strong types of one direction take it;
    // others take the embedding direction.
    let mut k = 0;
    while k < len {
        if !is_ni(types[seq[k]]) {
            k += 1;
            continue;
        }
        let start = k;
        while k < len && is_ni(types[seq[k]]) {
            k += 1;
        }
        let before = if start == 0 { sos } else { strong(types[seq[start - 1]]).unwrap_or(e) };
        let after = if k == len { eos } else { strong(types[seq[k]]).unwrap_or(e) };
        let t = if before == after { before } else { e };
        for j in start..k {
            types[seq[j]] = t;
        }
    }
}

/// The levels for one line (`start..end` of the paragraph) after rule L1:
/// separators, and whitespace and isolate controls before them or at the
/// line's end, go back to the paragraph's level.
pub fn line_levels(p: &Paragraph, start: usize, end: usize) -> Vec<u8> {
    let mut levels = p.levels[start..end].to_vec();
    let mut trailing = true;
    for k in (0..levels.len()).rev() {
        let c = p.classes[start + k];
        match c {
            B::S | B::B => {
                levels[k] = p.level;
                trailing = true;
            }
            B::WS | B::FSI | B::LRI | B::RLI | B::PDI | B::BN | B::RLE | B::LRE | B::RLO | B::LRO | B::PDF => {
                if trailing {
                    levels[k] = p.level;
                }
            }
            _ => trailing = false,
        }
    }
    levels
}

/// The order to show a line's characters in (rule L2): `out[k]` is the
/// index (into `levels`) of the k-th character from the left.
pub fn visual_order(levels: &[u8]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..levels.len()).collect();
    let Some(&max) = levels.iter().max() else { return order };
    let min_odd = levels.iter().copied().filter(|l| l & 1 == 1).min().unwrap_or(max + 1);
    let mut level = max;
    while level >= min_odd && level > 0 {
        let mut k = 0;
        while k < order.len() {
            if levels[order[k]] >= level {
                let start = k;
                while k < order.len() && levels[order[k]] >= level {
                    k += 1;
                }
                order[start..k].reverse();
            } else {
                k += 1;
            }
        }
        level -= 1;
    }
    order
}
