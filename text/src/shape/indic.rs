//! The Indic shaper, for Devanagari (Hindi, Marathi...), Gurmukhi
//! (Punjabi), Bengali, Gujarati, Oriya, Tamil, Telugu, Kannada and
//! Malayalam, as Microsoft's "version 2" Indic specifications and
//! HarfBuzz describe it:
//!
//! 1. Each character gets a category (consonant, vowel sign, virama...)
//!    and a position (from Unicode's Indic_Syllabic_Category and
//!    Indic_Positional_Category).
//! 2. The text is cut into syllables (a regular grammar over categories).
//! 3. Initial reordering, per syllable: find the base consonant (the last
//!    one without a below- or post-base form in this font), mark a leading
//!    Ra+virama to become a reph, move pre-base vowel signs (ि) before the
//!    base, and say which glyphs get which forms (half, below, above,
//!    post-base).
//! 4. The basic features (nukt, akhn, rphf, rkrf, pref, blwf, abvf, half,
//!    pstf, vatu, cjct) run one at a time.
//! 5. Final reordering: the reph moves to its place, pre-base vowel signs
//!    move closer to the base past half forms.
//! 6. The presentation features (init, pres, abvs, blws, psts, haln) run.

use alloc::vec::Vec;

use super::apply::would_substitute;
use super::buffer::{Buffer, Info};
use super::plan::{Builder, Pause, F_GLOBAL, F_GLOBAL_MANUAL_JOINERS, F_MANUAL_JOINERS, F_PER_SYLLABLE};
use super::Plan;
use crate::data::tag;
use crate::font::Font;
use crate::ot::Layout;
use crate::unicode::{IndicPositionalCategory as Ipc, IndicSyllabicCategory as Isc, Props, Script};

// Categories.
const X: u8 = 0;
const C: u8 = 1;
const V: u8 = 2;
const N: u8 = 3;
const H: u8 = 4;
const ZWNJ: u8 = 5;
const ZWJ: u8 = 6;
const M: u8 = 7;
const SM: u8 = 8;
const A: u8 = 9;
const PLACEHOLDER: u8 = 10;
const DOTTEDCIRCLE: u8 = 11;
const RS: u8 = 12;
const MPST: u8 = 13;
const REPHA: u8 = 14;
const RA: u8 = 15;
const CM: u8 = 16;
const SYMBOL: u8 = 17;
const CS: u8 = 18;

const fn flag(c: u8) -> u32 {
    1 << c
}
const CONSONANT_FLAGS: u32 = flag(C) | flag(CS) | flag(RA) | flag(CM) | flag(V) | flag(PLACEHOLDER) | flag(DOTTEDCIRCLE);
const JOINER_FLAGS: u32 = flag(ZWJ) | flag(ZWNJ);

// Positions (their order matters: syllables are sorted by them).
const POS_START: u8 = 0;
const POS_RA_TO_BECOME_REPH: u8 = 1;
const POS_PRE_M: u8 = 2;
const POS_PRE_C: u8 = 3;
const POS_BASE_C: u8 = 4;
const POS_AFTER_MAIN: u8 = 5;
const POS_ABOVE_C: u8 = 6;
const POS_BEFORE_SUB: u8 = 7;
const POS_BELOW_C: u8 = 8;
const POS_AFTER_SUB: u8 = 9;
const POS_BEFORE_POST: u8 = 10;
const POS_POST_C: u8 = 11;
const POS_AFTER_POST: u8 = 12;
const POS_SMVD: u8 = 13;
const POS_END: u8 = 14;

// Syllable types.
const CONSONANT_SYLLABLE: u8 = 0;
const VOWEL_SYLLABLE: u8 = 1;
const STANDALONE_CLUSTER: u8 = 2;
const SYMBOL_CLUSTER: u8 = 3;
const BROKEN_CLUSTER: u8 = 4;
const NON_INDIC: u8 = 5;

// The features (indices into FEATURES) the reordering sets masks for.
const RPHF: usize = 2;
const PREF: usize = 4;
const BLWF: usize = 5;
const ABVF: usize = 6;
const HALF: usize = 7;
const PSTF: usize = 8;
const INIT: usize = 11;
const BASIC_FEATURES: usize = 11;
const FEATURES: [(&[u8; 4], u8); 17] = [
    (b"nukt", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"akhn", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"rphf", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"rkrf", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"pref", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"blwf", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"abvf", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"half", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"pstf", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"vatu", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"cjct", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"init", F_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"pres", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"abvs", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"blws", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"psts", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
    (b"haln", F_GLOBAL_MANUAL_JOINERS | F_PER_SYLLABLE),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum RephMode {
    Implicit,
    Explicit,
    LogRepha,
}

/// How a script's syllables are shaped.
pub struct Config {
    pub script: Script,
    virama: char,
    reph_pos: u8,
    reph_mode: RephMode,
    blwf_pre_and_post: bool,
    old_spec: bool,
}

impl Config {
    pub fn for_script(script: Script, gsub_script: u32) -> Config {
        let (virama, reph_pos, reph_mode, blwf_pre_and_post) = match script {
            Script::Deva => ('\u{094D}', POS_BEFORE_POST, RephMode::Implicit, true),
            Script::Beng => ('\u{09CD}', POS_AFTER_SUB, RephMode::Implicit, true),
            Script::Guru => ('\u{0A4D}', POS_BEFORE_SUB, RephMode::Implicit, true),
            Script::Gujr => ('\u{0ACD}', POS_BEFORE_POST, RephMode::Implicit, true),
            Script::Orya => ('\u{0B4D}', POS_AFTER_MAIN, RephMode::Implicit, true),
            Script::Taml => ('\u{0BCD}', POS_AFTER_POST, RephMode::Implicit, true),
            Script::Telu => ('\u{0C4D}', POS_AFTER_POST, RephMode::Explicit, false),
            Script::Knda => ('\u{0CCD}', POS_AFTER_POST, RephMode::Implicit, false),
            Script::Mlym => ('\u{0D4D}', POS_AFTER_MAIN, RephMode::LogRepha, true),
            _ => ('\0', POS_BEFORE_POST, RephMode::Implicit, true),
        };
        Config { script, virama, reph_pos, reph_mode, blwf_pre_and_post, old_spec: gsub_script & 0xFF != b'2' as u32 }
    }
}

/// Characters the Indic shaper keeps whole.
pub fn blocks_decomposition(c: char) -> bool {
    matches!(c as u32, 0x0931 | 0x09DC | 0x09DD | 0x0B94)
}

pub fn decompose(_c: char) -> Option<(char, Option<char>)> {
    None
}

pub fn collect_features(b: &mut Builder) {
    b.gsub_pause(Pause::IndicSyllables);
    b.enable(tag(b"locl"), F_PER_SYLLABLE);
    b.enable(tag(b"ccmp"), F_PER_SYLLABLE);
    b.gsub_pause(Pause::IndicInitial);
    for (i, &(t, flags)) in FEATURES.iter().enumerate() {
        if i < BASIC_FEATURES {
            b.add(tag(t), flags, 1);
            b.gsub_pause(Pause::None);
        }
    }
    b.gsub_pause(Pause::IndicFinal);
    for &(t, flags) in &FEATURES[BASIC_FEATURES..] {
        b.add(tag(t), flags, 1);
    }
}

pub fn override_features(b: &mut Builder) {
    b.disable(tag(b"liga"));
    b.gsub_pause(Pause::ClearSyllables);
}

fn matra_position(script: Script, u: u32, pos: u8) -> u8 {
    use Script::*;
    match pos {
        POS_PRE_C => POS_PRE_M,
        POS_POST_C => match script {
            Deva => POS_AFTER_SUB,
            Beng | Guru | Gujr | Orya | Taml | Mlym => POS_AFTER_POST,
            Telu => {
                if u <= 0x0C42 { POS_BEFORE_SUB } else { POS_AFTER_SUB }
            }
            Knda => {
                if !(0x0CC3..=0x0CD6).contains(&u) { POS_BEFORE_SUB } else { POS_AFTER_SUB }
            }
            _ => POS_AFTER_SUB,
        },
        POS_ABOVE_C => match script {
            Deva | Gujr | Taml => POS_AFTER_SUB,
            Guru => POS_AFTER_POST,
            Orya => POS_AFTER_MAIN,
            Telu | Knda => POS_BEFORE_SUB,
            _ => POS_AFTER_SUB,
        },
        POS_BELOW_C => match script {
            Deva | Beng | Orya => POS_AFTER_SUB,
            Guru | Gujr | Taml | Mlym => POS_AFTER_POST,
            Telu | Knda => POS_BEFORE_SUB,
            _ => POS_AFTER_SUB,
        },
        other => other,
    }
}

/// A character's Indic category and position.
fn properties(c: u32) -> (u8, u8) {
    let ch = char::from_u32(c).unwrap_or('\0');
    let p = Props::of(ch);
    let mut cat = match p.indic_syllabic() {
        Isc::Avagraha => SYMBOL,
        Isc::Bindu => SM,
        Isc::BrahmiJoiningNumber => PLACEHOLDER,
        Isc::CantillationMark => A,
        Isc::Consonant | Isc::ConsonantDead | Isc::ConsonantHeadLetter | Isc::ConsonantInitialPostfixed => C,
        Isc::ConsonantFinal | Isc::ConsonantMedial | Isc::ConsonantSubjoined | Isc::ConsonantSucceedingRepha => CM,
        Isc::ConsonantKiller | Isc::PureKiller | Isc::VowelDependent => M,
        Isc::ConsonantPlaceholder | Isc::Number | Isc::NumberJoiner => PLACEHOLDER,
        Isc::ConsonantPrecedingRepha => REPHA,
        Isc::ConsonantWithStacker => CS,
        Isc::GeminationMark | Isc::SyllableModifier | Isc::Visarga => SM,
        Isc::InvisibleStacker | Isc::Virama => H,
        Isc::Joiner => ZWJ,
        Isc::NonJoiner => ZWNJ,
        Isc::Nukta | Isc::ToneMark => N,
        Isc::RegisterShifter => RS,
        Isc::Vowel | Isc::VowelIndependent => V,
        _ => X,
    };
    let mut pos = match p.indic_positional() {
        Ipc::Left => POS_PRE_C,
        Ipc::Top | Ipc::TopAndLeft => POS_ABOVE_C,
        Ipc::Bottom | Ipc::TopAndBottom | Ipc::TopAndBottomAndLeft => POS_BELOW_C,
        Ipc::Right
        | Ipc::BottomAndRight
        | Ipc::LeftAndRight
        | Ipc::TopAndBottomAndRight
        | Ipc::TopAndLeftAndRight
        | Ipc::TopAndRight => POS_POST_C,
        Ipc::Overstruck => POS_AFTER_MAIN,
        Ipc::VisualOrderLeft => POS_PRE_M,
        _ => POS_END,
    };
    match c {
        0x0930 | 0x09B0 | 0x09F0 | 0x0A30 | 0x0AB0 | 0x0B30 | 0x0BB0 | 0x0C30 | 0x0CB0 | 0x0D30 => cat = RA,
        0x0953 | 0x0954 => cat = SM,
        0x25CC => cat = DOTTEDCIRCLE,
        0x00A0 | 0x00D7 | 0x2010..=0x2015 | 0x2022 | 0x25FB..=0x25FE => cat = PLACEHOLDER,
        0x200C => cat = ZWNJ,
        0x200D => cat = ZWJ,
        _ => {}
    }
    if c == 0x0A51 {
        pos = POS_BELOW_C;
    }
    if flag(cat) & CONSONANT_FLAGS != 0 {
        pos = POS_BASE_C;
    } else if cat == M {
        pos = matra_position(p.script(), c, pos);
    } else if flag(cat) & (flag(SM) | flag(A) | flag(SYMBOL)) != 0 {
        pos = POS_SMVD;
    }
    if c == 0x0B01 {
        pos = POS_BEFORE_SUB;
    }
    (cat, pos)
}

pub fn setup_masks(buf: &mut Buffer) {
    for info in &mut buf.info {
        let (cat, pos) = properties(info.codepoint);
        info.cat = cat;
        info.pos = pos;
    }
}

// ----- Syllables --------------------------------------------------------

/// Positions (bit k: k characters into the syllable) reachable by the
/// grammar, run on a window of categories.
struct Grammar<'a> {
    cats: &'a [u8],
}

type Set = u128;

impl Grammar<'_> {
    fn sym(&self, s: Set, mask: u32) -> Set {
        let mut out = 0;
        let mut bits = s;
        while bits != 0 {
            let p = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if p < self.cats.len() && p < 127 && mask & flag(self.cats[p]) != 0 {
                out |= 1 << (p + 1);
            }
        }
        out
    }
    fn star(&self, s: Set, f: impl Fn(Set) -> Set) -> Set {
        let mut all = s;
        let mut frontier = s;
        loop {
            let next = f(frontier) & !all;
            if next == 0 {
                return all;
            }
            all |= next;
            frontier = next;
        }
    }
    fn c(&self, s: Set) -> Set {
        self.sym(s, flag(C) | flag(RA))
    }
    fn n(&self, s: Set) -> Set {
        let t = s | self.sym(s | self.sym(s, flag(ZWNJ)), flag(RS));
        let u = self.sym(t, flag(N));
        t | u | self.sym(u, flag(N))
    }
    fn z(&self, s: Set) -> Set {
        self.sym(s, flag(ZWJ) | flag(ZWNJ))
    }
    fn reph(&self, s: Set) -> Set {
        self.sym(self.sym(s, flag(RA)), flag(H)) | self.sym(s, flag(REPHA))
    }
    fn cn(&self, s: Set) -> Set {
        let a = self.c(s);
        self.n(a | self.sym(a, flag(ZWJ)))
    }
    fn matra_group(&self, s: Set) -> Set {
        let a = self.star(s, |x| self.z(x));
        let b = self.sym(a, flag(M)) | self.sym(a | self.sym(a, flag(SM)), flag(MPST));
        let c = b | self.sym(b, flag(N));
        c | self.sym(c, flag(H))
    }
    fn syllable_tail(&self, s: Set) -> Set {
        let x = s | self.z(s);
        let y = self.sym(x, flag(SM));
        let y = y | self.sym(y, flag(SM));
        let y = y | self.sym(y, flag(ZWNJ));
        self.star(s | y, |t| self.sym(t, flag(A)))
    }
    fn halant_group(&self, s: Set) -> Set {
        let b = self.sym(s | self.z(s), flag(H));
        let c = self.sym(b, flag(ZWJ));
        b | c | self.sym(c, flag(N))
    }
    fn final_halant_group(&self, s: Set) -> Set {
        self.halant_group(s) | self.sym(self.sym(s, flag(H)), flag(ZWNJ))
    }
    fn complex_syllable_tail(&self, s: Set) -> Set {
        let a = self.star(s, |x| self.cn(self.halant_group(x)));
        let b = a | self.sym(a, flag(CM));
        let c = self.final_halant_group(b) | self.star(b, |x| self.matra_group(x));
        self.syllable_tail(c)
    }
    fn consonant_syllable(&self, s: Set) -> Set {
        self.complex_syllable_tail(self.cn(s | self.sym(s, flag(REPHA) | flag(CS))))
    }
    fn vowel_syllable(&self, s: Set) -> Set {
        let c = self.n(self.sym(s | self.reph(s), flag(V)));
        self.sym(c, flag(ZWJ)) | self.complex_syllable_tail(c)
    }
    fn standalone_cluster(&self, s: Set) -> Set {
        let a = self.sym(s | self.sym(s, flag(REPHA) | flag(CS)), flag(PLACEHOLDER));
        let b = self.sym(s | self.reph(s), flag(DOTTEDCIRCLE));
        self.complex_syllable_tail(self.n(a | b))
    }
    fn symbol_cluster(&self, s: Set) -> Set {
        let a = self.sym(s, flag(SYMBOL));
        self.syllable_tail(a | self.sym(a, flag(N)))
    }
    fn broken_cluster(&self, s: Set) -> Set {
        self.complex_syllable_tail(self.n(s | self.reph(s)))
    }
}

fn find_syllables(buf: &mut Buffer) {
    let cats: Vec<u8> = buf.info.iter().map(|i| i.cat).collect();
    let mut serial = 1u8;
    let mut at = 0;
    while at < cats.len() {
        let g = Grammar { cats: &cats[at..(at + 127).min(cats.len())] };
        let longest = |s: Set| if s & !1 == 0 { 0 } else { 127 - (s & !1).leading_zeros() as usize };
        let candidates = [
            (longest(g.consonant_syllable(1)), CONSONANT_SYLLABLE),
            (longest(g.vowel_syllable(1)), VOWEL_SYLLABLE),
            (longest(g.standalone_cluster(1)), STANDALONE_CLUSTER),
            (longest(g.symbol_cluster(1)), SYMBOL_CLUSTER),
            (longest(g.broken_cluster(1)), BROKEN_CLUSTER),
        ];
        let mut best = (1usize, NON_INDIC);
        let mut best_len = 0;
        for (len, kind) in candidates {
            if len > best_len {
                best_len = len;
                best = (len, kind);
            }
        }
        let (len, kind) = best;
        for i in &mut buf.info[at..at + len] {
            i.syllable = (serial << 4) | kind;
        }
        at += len;
        serial += 1;
        if serial == 16 {
            serial = 1;
        }
    }
}

fn syllables(buf: &Buffer) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..=buf.len() {
        if i == buf.len() || buf.info[i].syllable != buf.info[start].syllable {
            out.push((start, i));
            start = i;
        }
    }
    out
}

// ----- Reordering -------------------------------------------------------

struct Ctx<'a> {
    config: &'a Config,
    font: &'a Font,
    gsub: Layout<'a>,
    masks: [u32; 17],
    rphf: &'a [u16],
    pref: &'a [u16],
    blwf: &'a [u16],
    pstf: &'a [u16],
    vatu: &'a [u16],
    virama: u16,
}

impl Ctx<'_> {
    fn would(&self, lookups: &[u16], glyphs: &[u16]) -> bool {
        lookups.iter().any(|&l| would_substitute(self.gsub, l, glyphs, !self.config.old_spec))
    }
}

fn is_one_of(info: &Info, flags: u32) -> bool {
    !info.ligated() && flags & flag(info.cat) != 0
}
fn is_joiner(info: &Info) -> bool {
    is_one_of(info, JOINER_FLAGS)
}
fn is_consonant(info: &Info) -> bool {
    is_one_of(info, CONSONANT_FLAGS)
}
fn is_halant(info: &Info) -> bool {
    is_one_of(info, flag(H))
}

pub fn pause(p: Pause, config: &Config, font: &Font, plan: &Plan, buf: &mut Buffer) {
    match p {
        Pause::IndicSyllables => find_syllables(buf),
        Pause::IndicInitial | Pause::IndicFinal => {
            let map = &plan.map;
            let masks: [u32; 17] = core::array::from_fn(|i| {
                let (t, flags) = FEATURES[i];
                if flags & F_GLOBAL != 0 { 0 } else { map.mask(tag(t)) }
            });
            let ctx = Ctx {
                config,
                font,
                gsub: Layout::new(font.gsub()),
                masks,
                rphf: map.feature_lookups(tag(b"rphf")),
                pref: map.feature_lookups(tag(b"pref")),
                blwf: map.feature_lookups(tag(b"blwf")),
                pstf: map.feature_lookups(tag(b"pstf")),
                vatu: map.feature_lookups(tag(b"vatu")),
                virama: if config.virama != '\0' { font.glyph_id(config.virama) } else { 0 },
            };
            if p == Pause::IndicInitial {
                initial_reordering(&ctx, buf);
            } else {
                for (start, end) in syllables(buf) {
                    final_reordering_syllable(&ctx, buf, start, end);
                }
            }
        }
        _ => {}
    }
}

fn consonant_position_from_face(ctx: &Ctx, consonant: u16) -> u8 {
    let v = ctx.virama;
    let pairs = [[v, consonant], [consonant, v]];
    if pairs.iter().any(|g| ctx.would(ctx.blwf, g) || ctx.would(ctx.vatu, g)) {
        return POS_BELOW_C;
    }
    if pairs.iter().any(|g| ctx.would(ctx.pstf, g) || ctx.would(ctx.pref, g)) {
        return POS_POST_C;
    }
    POS_BASE_C
}

fn initial_reordering(ctx: &Ctx, buf: &mut Buffer) {
    if ctx.virama != 0 {
        for i in 0..buf.len() {
            if buf.info[i].pos == POS_BASE_C {
                buf.info[i].pos = consonant_position_from_face(ctx, buf.info[i].glyph);
            }
        }
    }
    insert_dotted_circles(ctx.font, buf);
    for (start, end) in syllables(buf) {
        match buf.info[start].syllable & 0x0F {
            CONSONANT_SYLLABLE | VOWEL_SYLLABLE | BROKEN_CLUSTER | STANDALONE_CLUSTER => {
                initial_reordering_syllable(ctx, buf, start, end)
            }
            _ => {}
        }
    }
}

fn insert_dotted_circles(font: &Font, buf: &mut Buffer) {
    if !buf.info.iter().any(|i| i.syllable & 0x0F == BROKEN_CLUSTER) {
        return;
    }
    let glyph = font.glyph_id('\u{25CC}');
    if glyph == 0 {
        return;
    }
    let mut out = Vec::with_capacity(buf.len() + 4);
    let mut last = 0u8;
    let mut i = 0;
    while i < buf.len() {
        let cur = buf.info[i];
        if cur.syllable != last && cur.syllable & 0x0F == BROKEN_CLUSTER {
            last = cur.syllable;
            let circle = Info {
                codepoint: 0x25CC,
                glyph,
                cluster: cur.cluster,
                mask: cur.mask,
                syllable: cur.syllable,
                cat: DOTTEDCIRCLE,
                pos: POS_END,
                ..Info::default()
            };
            while i < buf.len() && buf.info[i].syllable == last && buf.info[i].cat == REPHA {
                out.push(buf.info[i]);
                i += 1;
            }
            out.push(circle);
        } else {
            out.push(cur);
            i += 1;
        }
    }
    buf.info = out;
}

fn initial_reordering_syllable(ctx: &Ctx, buf: &mut Buffer, start: usize, end: usize) {
    let config = ctx.config;
    let info = &mut buf.info;
    // 1. Find the base consonant.
    let mut base = end;
    let mut has_reph = false;
    {
        let mut limit = start;
        if ctx.masks[RPHF] != 0
            && start + 3 <= end
            && ((config.reph_mode == RephMode::Implicit && !is_joiner(&info[start + 2]))
                || (config.reph_mode == RephMode::Explicit && info[start + 2].cat == ZWJ))
        {
            let glyphs = [info[start].glyph, info[start + 1].glyph, info[start + 2].glyph];
            if ctx.would(ctx.rphf, &glyphs[..2])
                || (config.reph_mode == RephMode::Explicit && ctx.would(ctx.rphf, &glyphs))
            {
                limit += 2;
                while limit < end && is_joiner(&info[limit]) {
                    limit += 1;
                }
                base = start;
                has_reph = true;
            }
        } else if config.reph_mode == RephMode::LogRepha && info[start].cat == REPHA {
            limit += 1;
            while limit < end && is_joiner(&info[limit]) {
                limit += 1;
            }
            base = start;
            has_reph = true;
        }
        let mut i = end;
        let mut seen_below = false;
        loop {
            i -= 1;
            if is_consonant(&info[i]) {
                if info[i].pos != POS_BELOW_C && (info[i].pos != POS_POST_C || seen_below) {
                    base = i;
                    break;
                }
                if info[i].pos == POS_BELOW_C {
                    seen_below = true;
                }
                base = i;
            } else if start < i && info[i].cat == ZWJ && info[i - 1].cat == H {
                break;
            }
            if i <= limit {
                break;
            }
        }
        if has_reph && base == start && limit - base <= 2 {
            has_reph = false;
        }
    }
    // Pre-base characters, the base, and a leading Ra that becomes a reph.
    for i in &mut info[start..base] {
        i.pos = i.pos.min(POS_PRE_C);
    }
    if base < end {
        info[base].pos = POS_BASE_C;
    }
    if has_reph {
        info[start].pos = POS_RA_TO_BECOME_REPH;
    }
    // Marks, joiners and viramas move with what's before them.
    {
        let mut last_pos = POS_START;
        for i in start..end {
            let cat = info[i].cat;
            if flag(cat) & (JOINER_FLAGS | flag(N) | flag(RS) | flag(CM) | flag(H)) != 0 {
                info[i].pos = last_pos;
                if cat == H && info[i].pos == POS_PRE_M {
                    for j in (start + 1..=i).rev() {
                        if info[j - 1].pos != POS_PRE_M {
                            info[i].pos = info[j - 1].pos;
                            break;
                        }
                    }
                }
            } else if info[i].pos != POS_SMVD {
                if cat == MPST && i > start && info[i - 1].cat == SM {
                    info[i - 1].pos = info[i].pos;
                }
                last_pos = info[i].pos;
            }
        }
    }
    // Post-base consonants own what's before them since the last consonant
    // or vowel sign.
    {
        let mut last = base;
        for i in base + 1..end {
            if is_consonant(&info[i]) {
                for j in last + 1..i {
                    if info[j].pos < POS_SMVD {
                        info[j].pos = info[i].pos;
                    }
                }
                last = i;
            } else if flag(info[i].cat) & (flag(M) | flag(MPST)) != 0 {
                last = i;
            }
        }
    }
    // Sort by position, keeping track of where each glyph came from (in
    // `syllable`, for now) to merge clusters.
    {
        let syllable = info[start].syllable;
        for (k, i) in info[start..end].iter_mut().enumerate() {
            i.syllable = k as u8;
        }
        // Stable insertion sort (syllables are short).
        for i in start + 1..end {
            let t = info[i];
            let mut j = i;
            while j > start && info[j - 1].pos > t.pos {
                info[j] = info[j - 1];
                j -= 1;
            }
            info[j] = t;
        }
        // Find the base again; flip runs of left vowel signs.
        let mut first_left = end;
        let mut last_left = end;
        base = end;
        for i in start..end {
            if info[i].pos == POS_BASE_C {
                base = i;
                break;
            } else if info[i].pos == POS_PRE_M {
                if first_left == end {
                    first_left = i;
                }
                last_left = i;
            }
        }
        if first_left < last_left {
            info[first_left..=last_left].reverse();
            let mut i = first_left;
            for j in first_left..=last_left {
                if flag(info[j].cat) & (flag(M) | flag(MPST)) != 0 {
                    info[i..=j].reverse();
                    i = j + 1;
                }
            }
        }
        if config.old_spec || end - start > 127 {
            buf.merge_clusters(base, end);
        } else {
            for i in base..end {
                if buf.info[i].syllable != 255 {
                    let (mut min, mut max) = (i, i);
                    let mut j = start + buf.info[i].syllable as usize;
                    while j != i {
                        min = min.min(j);
                        max = max.max(j);
                        let next = start + buf.info[j].syllable as usize;
                        buf.info[j].syllable = 255;
                        j = next;
                    }
                    buf.merge_clusters(base.max(min), max + 1);
                }
            }
        }
        for i in &mut buf.info[start..end] {
            i.syllable = syllable;
        }
    }
    let info = &mut buf.info;
    // Masks.
    for i in start..end {
        if info[i].pos != POS_RA_TO_BECOME_REPH {
            break;
        }
        info[i].mask |= ctx.masks[RPHF];
    }
    let mut pre = ctx.masks[HALF];
    if !config.old_spec && config.blwf_pre_and_post {
        pre |= ctx.masks[BLWF];
    }
    for i in &mut info[start..base.min(end)] {
        i.mask |= pre;
    }
    let post = ctx.masks[BLWF] | ctx.masks[ABVF] | ctx.masks[PSTF];
    for i in &mut info[(base + 1).min(end)..end] {
        i.mask |= post;
    }
    if ctx.masks[PREF] != 0 && base + 2 < end {
        let mut i = base + 1;
        while i + 1 < end {
            let glyphs = [info[i].glyph, info[i + 1].glyph];
            if ctx.would(ctx.pref, &glyphs) {
                info[i].mask |= ctx.masks[PREF];
                info[i + 1].mask |= ctx.masks[PREF];
                break;
            }
            i += 1;
        }
    }
    // ZWNJ stops half forms before it.
    for i in start + 1..end {
        if is_joiner(&info[i]) {
            let non_joiner = info[i].cat == ZWNJ;
            let mut j = i;
            loop {
                j -= 1;
                if non_joiner {
                    info[j].mask &= !ctx.masks[HALF];
                }
                if j <= start || is_consonant(&info[j]) {
                    break;
                }
            }
        }
    }
}

fn final_reordering_syllable(ctx: &Ctx, buf: &mut Buffer, start: usize, end: usize) {
    let config = ctx.config;
    // A virama that ligation turned into a multiplied glyph is a virama again.
    if ctx.virama != 0 {
        for i in &mut buf.info[start..end] {
            if i.glyph == ctx.virama && i.ligated() && i.multiplied() {
                i.cat = H;
                i.props &= !(crate::ot::LIGATED | crate::ot::MULTIPLIED);
            }
        }
    }
    let mut try_pref = ctx.masks[PREF] != 0;
    // Find the base again.
    let mut base = start;
    {
        let info = &mut buf.info;
        while base < end {
            if info[base].pos >= POS_BASE_C {
                if try_pref && base + 1 < end {
                    for i in base + 1..end {
                        if info[i].mask & ctx.masks[PREF] != 0 {
                            if !(info[i].substituted() && info[i].ligated() && !info[i].multiplied()) {
                                base = i;
                                while base < end && is_halant(&info[base]) {
                                    base += 1;
                                }
                                if base < end {
                                    info[base].pos = POS_BASE_C;
                                }
                                try_pref = false;
                            }
                            break;
                        }
                    }
                    if base == end {
                        break;
                    }
                }
                if config.script == Script::Mlym {
                    let mut i = base + 1;
                    while i < end {
                        while i < end && is_joiner(&info[i]) {
                            i += 1;
                        }
                        if i == end || !is_halant(&info[i]) {
                            break;
                        }
                        i += 1;
                        while i < end && is_joiner(&info[i]) {
                            i += 1;
                        }
                        if i < end && is_consonant(&info[i]) && info[i].pos == POS_BELOW_C {
                            base = i;
                            info[base].pos = POS_BASE_C;
                        }
                        i += 1;
                    }
                }
                if start < base && info[base].pos > POS_BASE_C {
                    base -= 1;
                }
                break;
            }
            base += 1;
        }
        if base == end && start < base && is_one_of(&info[base - 1], flag(ZWJ)) {
            base -= 1;
        }
        if base < end {
            while start < base && is_one_of(&info[base], flag(N) | flag(H)) {
                base -= 1;
            }
        }
    }
    // Move pre-base vowel signs closer to the base, past half forms.
    if start + 1 < end && start < base {
        let info = &buf.info;
        let mut new_pos = if base == end { base - 2 } else { base - 1 };
        if config.script != Script::Mlym && config.script != Script::Taml {
            loop {
                while new_pos > start && !is_one_of(&info[new_pos], flag(M) | flag(MPST) | flag(H)) {
                    new_pos -= 1;
                }
                if is_halant(&info[new_pos]) && info[new_pos].pos != POS_PRE_M {
                    if new_pos + 1 < end && info[new_pos + 1].cat == ZWJ && new_pos > start {
                        new_pos -= 1;
                        continue;
                    }
                } else {
                    new_pos = start;
                }
                break;
            }
        }
        if start < new_pos && buf.info[new_pos].pos != POS_PRE_M {
            let mut i = new_pos;
            while i > start {
                if buf.info[i - 1].pos == POS_PRE_M {
                    let old = i - 1;
                    if old < base && base <= new_pos {
                        base -= 1;
                    }
                    let t = buf.info[old];
                    buf.info.copy_within(old + 1..new_pos + 1, old);
                    buf.info[new_pos] = t;
                    buf.merge_clusters(new_pos, end.min(base + 1));
                    new_pos -= 1;
                }
                i -= 1;
            }
        } else {
            for i in start..base {
                if buf.info[i].pos == POS_PRE_M {
                    buf.merge_clusters(i, end.min(base + 1));
                    break;
                }
            }
        }
    }
    // Move the reph.
    let first = buf.info[start];
    if start + 1 < end
        && first.pos == POS_RA_TO_BECOME_REPH
        && ((first.cat == REPHA) ^ (first.ligated() && !first.multiplied()))
    {
        let info = &buf.info;
        let reph_pos = config.reph_pos;
        let step2 = |info: &[Info]| -> Option<usize> {
            let mut p = start + 1;
            while p < base && !is_halant(&info[p]) {
                p += 1;
            }
            if p < base && is_halant(&info[p]) {
                if p + 1 < base && is_joiner(&info[p + 1]) {
                    p += 1;
                }
                return Some(p);
            }
            None
        };
        let mut target = None;
        if reph_pos != POS_AFTER_POST {
            target = step2(info);
            if target.is_none() && reph_pos == POS_AFTER_MAIN {
                let mut p = base;
                while p + 1 < end && info[p + 1].pos <= POS_AFTER_MAIN {
                    p += 1;
                }
                if p < end {
                    target = Some(p);
                }
            }
            if target.is_none() && reph_pos == POS_AFTER_SUB {
                let mut p = base;
                while p + 1 < end
                    && !matches!(info[p + 1].pos, POS_POST_C | POS_AFTER_POST | POS_SMVD)
                {
                    p += 1;
                }
                if p < end {
                    target = Some(p);
                }
            }
        }
        if target.is_none() {
            target = step2(info);
        }
        let new_pos = match target {
            Some(p) => p,
            None => {
                let mut p = end - 1;
                while p > start && info[p].pos == POS_SMVD {
                    p -= 1;
                }
                if is_halant(&info[p]) {
                    for i in base + 1..p {
                        if flag(info[i].cat) & (flag(M) | flag(MPST)) != 0 {
                            p -= 1;
                        }
                    }
                }
                p
            }
        };
        buf.merge_clusters(start, new_pos + 1);
        let reph = buf.info[start];
        buf.info.copy_within(start + 1..new_pos + 1, start);
        buf.info[new_pos] = reph;
        if start < base && base <= new_pos {
            base -= 1;
        }
    }
    // Pre-base reordering consonants (pref).
    if try_pref && base + 1 < end {
        for i in base + 1..end {
            if buf.info[i].mask & ctx.masks[PREF] != 0 {
                if buf.info[i].ligated() && !buf.info[i].multiplied() {
                    let mut new_pos = base;
                    if config.script != Script::Mlym && config.script != Script::Taml {
                        while new_pos > start && !is_one_of(&buf.info[new_pos - 1], flag(M) | flag(MPST) | flag(H)) {
                            new_pos -= 1;
                        }
                    }
                    if new_pos > start && is_halant(&buf.info[new_pos - 1]) && new_pos < end && is_joiner(&buf.info[new_pos]) {
                        new_pos += 1;
                    }
                    let old = i;
                    buf.merge_clusters(new_pos, old + 1);
                    let t = buf.info[old];
                    buf.info.copy_within(new_pos..old, new_pos + 1);
                    buf.info[new_pos] = t;
                }
                break;
            }
        }
    }
    // 'init' on a left vowel sign at the start of a word.
    if buf.info[start].pos == POS_PRE_M {
        let starts_word = start == 0 || {
            let gc = buf.info[start - 1].general_category() as u8;
            !(1..=12).contains(&gc)
        };
        if starts_word {
            buf.info[start].mask |= ctx.masks[INIT];
        }
    }
}

/// Vowel letters written with a vowel sign where Unicode has a letter of
/// their own (ੳ + ੁ for ਉ, अ + ा for आ...): a dotted circle goes between,
/// so they can't pass for the real letter. (The Unicode Standard's tables
/// of Devanagari and Gurmukhi vowel letters, "do not use" columns.)
pub fn vowel_constraints(buf: &mut Buffer, script: Script) {
    let bad = |a: u32, b: u32, c: Option<u32>| -> usize {
        match script {
            Script::Deva => match (a, b) {
                (0x0905, 0x0946 | 0x093A | 0x093B | 0x093E | 0x0945 | 0x0949 | 0x094A | 0x094B | 0x094C | 0x094F | 0x0956 | 0x0957) => 1,
                (0x0906, 0x093A | 0x0945 | 0x0946 | 0x0947 | 0x0948) => 1,
                (0x0909, 0x0941) => 1,
                (0x090F, 0x0945 | 0x0946 | 0x0947) => 1,
                (0x0930, 0x094D) if c == Some(0x0907) => 2,
                _ => 0,
            },
            Script::Guru => match (a, b) {
                (0x0A05, 0x0A3E | 0x0A48 | 0x0A4C) => 1,
                (0x0A72, 0x0A3F | 0x0A40 | 0x0A47) => 1,
                (0x0A73, 0x0A41 | 0x0A42 | 0x0A4B) => 1,
                _ => 0,
            },
            _ => 0,
        }
    };
    let mut i = 0;
    while i + 1 < buf.len() {
        let c = buf.info.get(i + 2).map(|x| x.codepoint);
        let n = bad(buf.info[i].codepoint, buf.info[i + 1].codepoint, c);
        if n == 0 {
            i += 1;
            continue;
        }
        let mut circle = buf.info[i + n];
        circle.codepoint = 0x25CC;
        circle.uprops &= !super::buffer::CONTINUATION;
        buf.info.insert(i + n, circle);
        i += n + 1;
    }
}
