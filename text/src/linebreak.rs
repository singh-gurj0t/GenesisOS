//! Where lines may break: the Unicode Line Breaking Algorithm (UAX #14,
//! Unicode 18.0's default rules), checked against Unicode's own
//! LineBreakTest.txt.

use alloc::vec::Vec;

use crate::unicode::{GeneralCategory as Gc, LineBreak as Lb, Props};

/// What may happen after a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Break {
    /// The line can't end here.
    Never,
    /// The line may end here.
    Allowed,
    /// The line must end here (a newline).
    Mandatory,
}

/// A combining sequence, treated as one unit (rules LB9 and LB10).
#[derive(Clone, Copy)]
struct Unit {
    class: Lb,
    gc: Gc,
    wide: bool,
    pictographic_unassigned: bool,
    dotted_circle: bool,
    ends_with_zwj: bool,
    /// Index of its last character.
    last: usize,
}

fn resolve(lb: Lb, gc: Gc) -> Lb {
    match lb {
        Lb::AI | Lb::SG | Lb::XX => Lb::AL,
        Lb::SA => {
            if matches!(gc, Gc::Mn | Gc::Mc) { Lb::CM } else { Lb::AL }
        }
        Lb::CJ => Lb::NS,
        other => other,
    }
}

/// The break opportunity after each character of `text` (one entry per
/// char; the last is always `Mandatory`).
pub fn breaks(text: &str) -> Vec<Break> {
    let chars: Vec<char> = text.chars().collect();
    breaks_chars(&chars)
}

pub fn breaks_chars(chars: &[char]) -> Vec<Break> {
    let n = chars.len();
    let mut out = alloc::vec![Break::Never; n];
    if n == 0 {
        return out;
    }
    // Form units.
    let mut units: Vec<Unit> = Vec::with_capacity(n);
    for (i, &c) in chars.iter().enumerate() {
        let p = Props::of(c);
        let class = resolve(p.line_break(), p.general_category());
        if matches!(class, Lb::CM | Lb::ZWJ) {
            if let Some(u) = units.last_mut() {
                if !matches!(u.class, Lb::BK | Lb::CR | Lb::LF | Lb::NL | Lb::SP | Lb::ZW) && u.last + 1 == i {
                    u.last = i;
                    u.ends_with_zwj = class == Lb::ZWJ;
                    continue;
                }
            }
            // LB10: on its own, it's a letter A.
            units.push(Unit {
                class: Lb::AL,
                gc: Gc::Lu,
                wide: false,
                pictographic_unassigned: false,
                dotted_circle: false,
                ends_with_zwj: class == Lb::ZWJ,
                last: i,
            });
            continue;
        }
        units.push(Unit {
            class,
            gc: p.general_category(),
            wide: p.east_asian_wide(),
            pictographic_unassigned: p.extended_pictographic() && p.general_category() == Gc::Cn,
            dotted_circle: c == '\u{25CC}',
            ends_with_zwj: false,
            last: i,
        });
    }
    for k in 1..units.len() {
        out[units[k - 1].last] = decide(&units, k);
    }
    out[n - 1] = Break::Mandatory;
    out
}

/// The class of the unit before `k` after skipping spaces (and its index).
fn before_spaces(units: &[Unit], k: usize) -> Option<(usize, Lb)> {
    let mut j = k;
    while j > 0 {
        j -= 1;
        if units[j].class != Lb::SP {
            return Some((j, units[j].class));
        }
    }
    None
}

fn decide(u: &[Unit], k: usize) -> Break {
    use Lb::*;
    let a = u[k - 1].class;
    let b = u[k].class;
    let next = u.get(k + 1).map(|x| x.class);
    let ea = |x: &Unit| x.wide;
    let aksara = |x: &Unit| matches!(x.class, AK | AS) || x.dotted_circle;
    // Mandatory breaks.
    if a == BK {
        return Break::Mandatory;
    }
    if a == CR && b == LF {
        return Break::Never;
    }
    if matches!(a, CR | LF | NL) {
        return Break::Mandatory;
    }
    if matches!(b, BK | CR | LF | NL) {
        return Break::Never;
    }
    if matches!(b, SP | ZW) {
        return Break::Never;
    }
    if let Some((_, ZW)) = before_spaces(u, k) {
        return Break::Allowed;
    }
    if u[k - 1].ends_with_zwj {
        return Break::Never;
    }
    if a == WJ || b == WJ {
        return Break::Never;
    }
    if a == GL {
        return Break::Never;
    }
    if b == GL && !matches!(a, SP | HY | HH) {
        return Break::Never;
    }
    if matches!(b, CL | CP | EX | SY) {
        return Break::Never;
    }
    let behind = before_spaces(u, k);
    if let Some((_, OP)) = behind {
        return Break::Never;
    }
    if let Some((j, QU)) = behind {
        if u[j].gc == Gc::Pi && (j == 0 || matches!(u[j - 1].class, BK | CR | LF | NL | OP | QU | GL | SP | ZW)) {
            return Break::Never;
        }
    }
    if b == QU
        && u[k].gc == Gc::Pf
        && match next {
            None => true,
            Some(n) => matches!(n, SP | GL | WJ | CL | QU | CP | EX | IS | SY | BK | CR | LF | NL | ZW),
        }
    {
        return Break::Never;
    }
    if a == SP && b == IS && next == Some(NU) {
        return Break::Allowed;
    }
    if b == IS {
        return Break::Never;
    }
    if b == NS && matches!(behind, Some((_, CL | CP))) {
        return Break::Never;
    }
    if b == B2 && matches!(behind, Some((_, B2))) {
        return Break::Never;
    }
    if a == SP {
        return Break::Allowed;
    }
    if b == QU && u[k].gc != Gc::Pi {
        return Break::Never;
    }
    if a == QU && u[k - 1].gc != Gc::Pf {
        return Break::Never;
    }
    if b == QU && !ea(&u[k - 1]) {
        return Break::Never;
    }
    if b == QU && u.get(k + 1).is_none_or(|x| !ea(x)) {
        return Break::Never;
    }
    if a == QU && !ea(&u[k]) {
        return Break::Never;
    }
    if a == QU && (k < 2 || !ea(&u[k - 2])) {
        return Break::Never;
    }
    if a == CB || b == CB {
        return Break::Allowed;
    }
    if matches!(a, HY | HH)
        && matches!(b, AL | HL)
        && (k < 2 || matches!(u[k - 2].class, BK | CR | LF | NL | SP | ZW | CB | GL))
    {
        return Break::Never;
    }
    if matches!(b, BA | HH | HY | NS) || a == BB {
        return Break::Never;
    }
    if matches!(a, HY | HH) && k >= 2 && u[k - 2].class == HL && b != HL {
        return Break::Never;
    }
    if a == SY && b == HL {
        return Break::Never;
    }
    if b == IN {
        return Break::Never;
    }
    if (matches!(a, AL | HL) && b == NU) || (a == NU && matches!(b, AL | HL)) {
        return Break::Never;
    }
    if (a == PR && matches!(b, ID | EB | EM)) || (matches!(a, ID | EB | EM) && b == PO) {
        return Break::Never;
    }
    if (matches!(a, PR | PO) && matches!(b, AL | HL)) || (matches!(a, AL | HL) && matches!(b, PR | PO)) {
        return Break::Never;
    }
    // LB25: numbers.
    let nu_before = |from: usize| -> bool {
        // NU (SY | IS)* ending at unit `from`.
        let mut j = from + 1;
        while j > 0 {
            j -= 1;
            match u[j].class {
                SY | IS => continue,
                NU => return true,
                _ => return false,
            }
        }
        false
    };
    if matches!(a, CL | CP) && matches!(b, PO | PR) && k >= 2 && nu_before(k - 2) {
        return Break::Never;
    }
    if matches!(b, PO | PR) && nu_before(k - 1) {
        return Break::Never;
    }
    if matches!(a, PO | PR) {
        if b == NU {
            return Break::Never;
        }
        if b == OP && (next == Some(NU) || (next == Some(IS) && u.get(k + 2).map(|x| x.class) == Some(NU))) {
            return Break::Never;
        }
    }
    if matches!(a, HY | IS) && b == NU {
        return Break::Never;
    }
    if b == NU && nu_before(k - 1) {
        return Break::Never;
    }
    // Korean syllables.
    if (a == JL && matches!(b, JL | JV | H2 | H3)) || (matches!(a, JV | H2) && matches!(b, JV | JT)) || (matches!(a, JT | H3) && b == JT) {
        return Break::Never;
    }
    if (matches!(a, JL | JV | JT | H2 | H3) && b == PO) || (a == PR && matches!(b, JL | JV | JT | H2 | H3)) {
        return Break::Never;
    }
    if matches!(a, AL | HL) && matches!(b, AL | HL) {
        return Break::Never;
    }
    // LB28a: Brahmic orthographic syllables.
    if a == AP && aksara(&u[k]) {
        return Break::Never;
    }
    if aksara(&u[k - 1]) && matches!(b, VF | VI) {
        return Break::Never;
    }
    if a == VI && k >= 2 && aksara(&u[k - 2]) && (b == AK || u[k].dotted_circle) {
        return Break::Never;
    }
    if aksara(&u[k - 1]) && aksara(&u[k]) && next == Some(VF) {
        return Break::Never;
    }
    if a == IS && matches!(b, AL | HL) {
        return Break::Never;
    }
    if matches!(a, AL | HL | NU) && b == OP && !ea(&u[k]) {
        return Break::Never;
    }
    if a == CP && !ea(&u[k - 1]) && matches!(b, AL | HL | NU) {
        return Break::Never;
    }
    if a == RI && b == RI {
        let mut count = 0;
        let mut j = k;
        while j > 0 && u[j - 1].class == RI {
            count += 1;
            j -= 1;
        }
        if count % 2 == 1 {
            return Break::Never;
        }
    }
    if b == EM && (a == EB || u[k - 1].pictographic_unassigned) {
        return Break::Never;
    }
    Break::Allowed
}
