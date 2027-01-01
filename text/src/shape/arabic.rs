//! The Arabic shaper: each letter takes its isolated, initial, medial or
//! final form from whether its neighbours join to it (Joining_Type, with
//! transparent marks skipped), as the font's `isol`/`init`/`medi`/`fina`
//! features then draw it.

use super::buffer::{Buffer, Info};
use super::plan::{Builder, Map, Pause, F_HAS_FALLBACK, F_MANUAL_ZWJ};
use crate::data::tag;
use crate::unicode::{JoiningType, Props};

pub const FEATURES: [u32; 7] =
    [tag(b"isol"), tag(b"fina"), tag(b"fin2"), tag(b"fin3"), tag(b"medi"), tag(b"med2"), tag(b"init")];
const ISOL: u8 = 0;
const FINA: u8 = 1;
const MEDI: u8 = 4;
const INIT: u8 = 6;
const NONE: u8 = 7;

pub fn collect_features(b: &mut Builder) {
    b.enable(tag(b"stch"), 0);
    b.gsub_pause(Pause::None);
    b.enable(tag(b"ccmp"), F_MANUAL_ZWJ);
    b.enable(tag(b"locl"), F_MANUAL_ZWJ);
    b.gsub_pause(Pause::None);
    for f in FEATURES {
        b.add(f, F_HAS_FALLBACK, 1);
        b.gsub_pause(Pause::None);
    }
    b.enable(tag(b"rlig"), F_MANUAL_ZWJ | F_HAS_FALLBACK);
    b.gsub_pause(Pause::None);
    b.enable(tag(b"rclt"), F_MANUAL_ZWJ);
    b.enable(tag(b"calt"), F_MANUAL_ZWJ);
    b.gsub_pause(Pause::None);
    b.enable(tag(b"mset"), 0);
}

/// Joining types as the state machine counts them.
fn joining(info: &Info) -> u8 {
    match Props::of(char::from_u32(info.codepoint).unwrap_or('\0')).joining_type() {
        JoiningType::T => 7,
        JoiningType::L => 1,
        JoiningType::R => 2,
        JoiningType::D | JoiningType::C => 3,
        JoiningType::U => 0,
    }
}

/// (action for the previous letter, action for this one, next state),
/// by state and this letter's joining type (U, L, R, D).
const STATES: [[(u8, u8, u8); 4]; 5] = [
    // 0: the previous letter doesn't join.
    [(NONE, NONE, 0), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 2)],
    // 1: the previous letter is R, or isolated: won't join.
    [(NONE, NONE, 0), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 2)],
    // 2: the previous letter is D or L, isolated so far, and would join.
    [(NONE, NONE, 0), (INIT, FINA, 4), (INIT, FINA, 3), (INIT, FINA, 4)],
    // 3: the previous letter is R or L in its final form: won't join.
    [(NONE, NONE, 0), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 2)],
    // 4: the previous letter is D in its final form, and would join.
    [(NONE, NONE, 0), (MEDI, FINA, 4), (MEDI, FINA, 3), (MEDI, FINA, 4)],
];

/// Sets each letter's form; `before` and `after` are the text around the
/// shaped run (letters there join too).
pub fn setup_masks(buf: &mut Buffer, map: &Map, before: Option<char>, after: Option<char>) {
    let masks: [u32; 7] = core::array::from_fn(|i| map.mask(FEATURES[i]));
    let jt = |c: char| {
        let mut i = Info::default();
        i.codepoint = c as u32;
        joining(&i)
    };
    let mut state = 0usize;
    if let Some(c) = before {
        let t = jt(c);
        if t != 7 {
            state = STATES[state][t as usize].2 as usize;
        }
    }
    let mut prev: Option<usize> = None;
    for i in 0..buf.len() {
        let t = joining(&buf.info[i]);
        if t == 7 {
            buf.info[i].cat = NONE;
            continue;
        }
        let (prev_action, cur_action, next) = STATES[state][t as usize];
        if prev_action != NONE {
            if let Some(p) = prev {
                buf.info[p].cat = prev_action;
            }
        }
        buf.info[i].cat = cur_action;
        prev = Some(i);
        state = next as usize;
    }
    if let Some(c) = after {
        let t = jt(c);
        if t != 7 {
            let (prev_action, _, _) = STATES[state][t as usize];
            if prev_action != NONE {
                if let Some(p) = prev {
                    buf.info[p].cat = prev_action;
                }
            }
        }
    }
    for info in &mut buf.info {
        if (info.cat as usize) < 7 {
            info.mask |= masks[info.cat as usize];
        }
    }
}

const MODIFIER_COMBINING_MARKS: [u32; 14] = [
    0x0654, 0x0655, 0x0658, 0x06DC, 0x06E3, 0x06E7, 0x06E8, 0x08CA, 0x08CB, 0x08CD, 0x08CE, 0x08CF, 0x08D3, 0x08F3,
];

/// Moves modifier combining marks (hamza above or below...) to the start
/// of a mark sequence (Unicode's UAX #53).
pub fn reorder_marks(buf: &mut Buffer, mut start: usize, end: usize) {
    let mut i = start;
    for cc in [220u8, 230u8] {
        while i < end && buf.info[i].ccc < cc {
            i += 1;
        }
        if i == end {
            break;
        }
        if buf.info[i].ccc > cc {
            continue;
        }
        let mut j = i;
        while j < end && buf.info[j].ccc == cc && MODIFIER_COMBINING_MARKS.contains(&buf.info[j].codepoint) {
            j += 1;
        }
        if i == j {
            continue;
        }
        buf.merge_clusters(start, j);
        buf.info[start..j].rotate_right(j - i);
        let new_start = start + j - i;
        let new_cc = if cc == 220 { 22 } else { 26 };
        while start < new_start {
            buf.info[start].ccc = new_cc;
            start += 1;
        }
        i = j;
    }
}
