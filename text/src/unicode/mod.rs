//! Unicode's character properties, from tables generated out of the
//! Unicode Character Database by `text/tools/unicode.py`.

pub mod tables;

pub use tables::{
    BidiClass, GeneralCategory, GraphemeBreak, IndicConjunctBreak, IndicPositionalCategory, IndicSyllabicCategory,
    JoiningType, LineBreak, Script,
};

#[inline]
fn record(c: u32) -> u64 {
    if c >= 0x110000 {
        return tables::RECORDS[0];
    }
    let block = tables::STAGE1[(c >> tables::BLOCK_SHIFT) as usize] as usize;
    let index = tables::STAGE2[(block << tables::BLOCK_SHIFT) + (c as usize & ((1 << tables::BLOCK_SHIFT) - 1))];
    tables::RECORDS[index as usize]
}

#[inline]
fn field(c: u32, (shift, bits): (u32, u32)) -> u8 {
    ((record(c) >> shift) & ((1 << bits) - 1)) as u8
}

/// All of a character's properties at once.
#[derive(Clone, Copy, Debug)]
pub struct Props(u64);

impl Props {
    pub fn of(c: char) -> Props {
        Props(record(c as u32))
    }
    #[inline]
    fn f(&self, (shift, bits): (u32, u32)) -> u8 {
        ((self.0 >> shift) & ((1 << bits) - 1)) as u8
    }
    pub fn general_category(&self) -> GeneralCategory {
        GeneralCategory::ALL[self.f(tables::GC) as usize]
    }
    pub fn bidi_class(&self) -> BidiClass {
        BidiClass::ALL[self.f(tables::BC) as usize]
    }
    pub fn line_break(&self) -> LineBreak {
        LineBreak::ALL[self.f(tables::LB) as usize]
    }
    pub fn script(&self) -> Script {
        Script::ALL[self.f(tables::SC) as usize]
    }
    pub fn joining_type(&self) -> JoiningType {
        JoiningType::ALL[self.f(tables::JT) as usize]
    }
    pub fn indic_syllabic(&self) -> IndicSyllabicCategory {
        IndicSyllabicCategory::ALL[self.f(tables::INSC) as usize]
    }
    pub fn indic_positional(&self) -> IndicPositionalCategory {
        IndicPositionalCategory::ALL[self.f(tables::INPC) as usize]
    }
    pub fn combining_class(&self) -> u8 {
        self.f(tables::CCC)
    }
    pub fn grapheme_break(&self) -> GraphemeBreak {
        GraphemeBreak::ALL[self.f(tables::GCB) as usize]
    }
    pub fn conjunct_break(&self) -> IndicConjunctBreak {
        IndicConjunctBreak::ALL[self.f(tables::INCB) as usize]
    }
    /// East_Asian_Width is Fullwidth, Wide or Halfwidth.
    pub fn east_asian_wide(&self) -> bool {
        self.f(tables::WIDE) != 0
    }
    pub fn extended_pictographic(&self) -> bool {
        self.f(tables::EXTPICT) != 0
    }
    pub fn default_ignorable(&self) -> bool {
        self.f(tables::IGNORABLE) != 0
    }
    pub fn bidi_mirrored(&self) -> bool {
        self.f(tables::MIRRORED) != 0
    }
    /// Shown as an emoji (in colour) unless asked otherwise.
    pub fn emoji_presentation(&self) -> bool {
        self.f(tables::EMOJI) != 0
    }
    /// A combining mark (Mn, Mc or Me).
    pub fn is_mark(&self) -> bool {
        matches!(
            self.general_category(),
            GeneralCategory::Mn | GeneralCategory::Mc | GeneralCategory::Me
        )
    }
}

pub fn general_category(c: char) -> GeneralCategory {
    GeneralCategory::ALL[field(c as u32, tables::GC) as usize]
}
pub fn bidi_class(c: char) -> BidiClass {
    BidiClass::ALL[field(c as u32, tables::BC) as usize]
}
pub fn line_break(c: char) -> LineBreak {
    LineBreak::ALL[field(c as u32, tables::LB) as usize]
}
pub fn script(c: char) -> Script {
    Script::ALL[field(c as u32, tables::SC) as usize]
}
pub fn combining_class(c: char) -> u8 {
    field(c as u32, tables::CCC)
}

/// The character's mirror image (for right-to-left text), if it has one.
pub fn mirror(c: char) -> Option<char> {
    let c = c as u32;
    tables::MIRRORS.binary_search_by_key(&c, |&(a, _)| a).ok().and_then(|i| char::from_u32(tables::MIRRORS[i].1))
}

/// If `c` is a paired bracket: its pair, and whether it opens.
pub fn bracket(c: char) -> Option<(char, bool)> {
    let c = c as u32;
    let i = tables::BRACKETS.binary_search_by_key(&c, |&(a, _, _)| a).ok()?;
    let (_, pair, open) = tables::BRACKETS[i];
    Some((char::from_u32(pair)?, open))
}

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

/// The canonical decomposition of `c` one step deep: (first, second).
pub fn decompose(c: char) -> Option<(char, Option<char>)> {
    let u = c as u32;
    if (S_BASE..S_BASE + S_COUNT).contains(&u) {
        let s = u - S_BASE;
        let t = s % T_COUNT;
        if t == 0 {
            let l = L_BASE + s / N_COUNT;
            let v = V_BASE + (s % N_COUNT) / T_COUNT;
            return Some((char::from_u32(l)?, char::from_u32(v)));
        }
        return Some((char::from_u32(u - t)?, char::from_u32(T_BASE + t)));
    }
    let i = tables::DECOMPOSITIONS.binary_search_by_key(&u, |&(a, _, _)| a).ok()?;
    let (_, a, b) = tables::DECOMPOSITIONS[i];
    Some((char::from_u32(a)?, if b == 0 { None } else { char::from_u32(b) }))
}

/// The canonical composition of `a` followed by `b`, if NFC makes one.
pub fn compose(a: char, b: char) -> Option<char> {
    let (a, b) = (a as u32, b as u32);
    if (L_BASE..L_BASE + L_COUNT).contains(&a) && (V_BASE..V_BASE + V_COUNT).contains(&b) {
        return char::from_u32(S_BASE + ((a - L_BASE) * V_COUNT + (b - V_BASE)) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&a) && (a - S_BASE) % T_COUNT == 0 && (T_BASE + 1..T_BASE + T_COUNT).contains(&b) {
        return char::from_u32(a + (b - T_BASE));
    }
    let i = tables::COMPOSITIONS.binary_search_by_key(&(a, b), |&(x, y, _)| (x, y)).ok()?;
    char::from_u32(tables::COMPOSITIONS[i].2)
}

impl Script {
    /// The OpenType script tags to look for in a font, newest first (for
    /// Indic scripts, the "version 2" tag).
    pub fn opentype_tags(self) -> [u32; 2] {
        use crate::data::tag;
        let t = |s: &[u8; 4]| tag(s);
        match self {
            Script::Latn => [t(b"latn"), 0],
            Script::Grek => [t(b"grek"), 0],
            Script::Cyrl => [t(b"cyrl"), 0],
            Script::Arab => [t(b"arab"), 0],
            Script::Hebr => [t(b"hebr"), 0],
            Script::Deva => [t(b"dev2"), t(b"deva")],
            Script::Beng => [t(b"bng2"), t(b"beng")],
            Script::Guru => [t(b"gur2"), t(b"guru")],
            Script::Gujr => [t(b"gjr2"), t(b"gujr")],
            Script::Orya => [t(b"ory2"), t(b"orya")],
            Script::Taml => [t(b"tml2"), t(b"taml")],
            Script::Telu => [t(b"tel2"), t(b"telu")],
            Script::Knda => [t(b"knd2"), t(b"knda")],
            Script::Mlym => [t(b"mlm2"), t(b"mlym")],
            Script::Hani => [t(b"hani"), 0],
            Script::Hira | Script::Kana => [t(b"kana"), 0],
            Script::Hang => [t(b"hang"), 0],
            Script::Thai => [t(b"thai"), 0],
            Script::Zyyy | Script::Zinh | Script::Zzzz => [t(b"DFLT"), 0],
            other => {
                // Most scripts' tags are their ISO 15924 codes in lower case.
                let name = other.iso_code();
                [u32::from_be_bytes([name[0].to_ascii_lowercase(), name[1], name[2], name[3]]), 0]
            }
        }
    }

    /// Common or Inherited: takes the script of the text around it.
    pub fn is_neutral(self) -> bool {
        matches!(self, Script::Zyyy | Script::Zinh | Script::Zzzz)
    }

    /// Written right to left.
    pub fn is_rtl(self) -> bool {
        matches!(
            self,
            Script::Arab | Script::Hebr | Script::Syrc | Script::Thaa | Script::Nkoo | Script::Samr | Script::Mand
                | Script::Adlm | Script::Rohg | Script::Yezi
        )
    }

    /// The four-letter ISO 15924 code, as written in Unicode's tables.
    pub fn iso_code(self) -> [u8; 4] {
        let name = alloc::format!("{self:?}");
        let b = name.as_bytes();
        [b[0], b[1], b[2], b[3]]
    }
}
