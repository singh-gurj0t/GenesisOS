//! Reading a script's text into tokens, one at a time as the parser asks:
//! names, numbers (with BigInts and `1_000`), strings, template pieces,
//! regular expressions and punctuation. Whether `/` starts a regular
//! expression, and where a template continues after `}`, depend on the
//! grammar, so the parser asks for those to be read again
//! ([`Lexer::regex`], [`Lexer::template_continue`]).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::hashindex::HashIndex;
use crate::string::{JsStr, hash_str};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum P {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Ellipsis,
    Semi,
    Comma,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    Inc,
    Dec,
    Shl,
    Shr,
    UShr,
    Amp,
    Pipe,
    Caret,
    Bang,
    Tilde,
    AndAnd,
    OrOr,
    Nullish,
    Question,
    QuestionDot,
    Colon,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    StarStarAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    AmpAssign,
    PipeAssign,
    CaretAssign,
    AndAssign,
    OrAssign,
    NullishAssign,
    Arrow,
    At,
}

impl P {
    pub fn text(self) -> &'static str {
        use P::*;
        match self {
            LBrace => "{",
            RBrace => "}",
            LParen => "(",
            RParen => ")",
            LBracket => "[",
            RBracket => "]",
            Dot => ".",
            Ellipsis => "...",
            Semi => ";",
            Comma => ",",
            Lt => "<",
            Gt => ">",
            Le => "<=",
            Ge => ">=",
            Eq => "==",
            Ne => "!=",
            StrictEq => "===",
            StrictNe => "!==",
            Plus => "+",
            Minus => "-",
            Star => "*",
            Slash => "/",
            Percent => "%",
            StarStar => "**",
            Inc => "++",
            Dec => "--",
            Shl => "<<",
            Shr => ">>",
            UShr => ">>>",
            Amp => "&",
            Pipe => "|",
            Caret => "^",
            Bang => "!",
            Tilde => "~",
            AndAnd => "&&",
            OrOr => "||",
            Nullish => "??",
            Question => "?",
            QuestionDot => "?.",
            Colon => ":",
            Assign => "=",
            PlusAssign => "+=",
            MinusAssign => "-=",
            StarAssign => "*=",
            SlashAssign => "/=",
            PercentAssign => "%=",
            StarStarAssign => "**=",
            ShlAssign => "<<=",
            ShrAssign => ">>=",
            UShrAssign => ">>>=",
            AmpAssign => "&=",
            PipeAssign => "|=",
            CaretAssign => "^=",
            AndAssign => "&&=",
            OrAssign => "||=",
            NullishAssign => "??=",
            Arrow => "=>",
            At => "@",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Tok {
    /// A name or keyword.
    Ident(JsStr),
    /// `#name`.
    Private(JsStr),
    Num(f64),
    /// A BigInt literal's digits, with its 0x/0o/0b prefix if any.
    BigInt(JsStr),
    Str(JsStr),
    /// A template's piece: its text as read (None if it has a bad escape,
    /// allowed in tagged templates), as written, and whether it ends the
    /// template.
    Template { cooked: Option<JsStr>, raw: JsStr, tail: bool },
    Regex { pattern: JsStr, flags: JsStr },
    Punct(P),
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub start: u32,
    pub end: u32,
    pub line: u32,
    /// A line break came before it (for automatic semicolons).
    pub nl_before: bool,
    /// A name written with escapes (`a`): never a keyword.
    pub escaped: bool,
    /// A string with a legacy octal escape (not allowed in strict code).
    pub octal: bool,
}

pub type Lexed<T> = Result<T, String>;

pub struct Lexer<'a> {
    pub src: &'a str,
    bytes: &'a [u8],
    pub pos: usize,
    pub line: u32,
    /// Names and strings read so far, so the same text is one string.
    names: Vec<JsStr>,
    index: HashIndex,
}

pub fn is_id_start(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphabetic() || c == '$' || c == '_'
    } else {
        in_ranges(&crate::idtables::ID_START, c)
    }
}

pub fn is_id_part(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || c == '$' || c == '_'
    } else {
        c == '\u{200C}' || c == '\u{200D}' || in_ranges(&crate::idtables::ID_CONTINUE, c)
    }
}

fn in_ranges(table: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    let i = table.partition_point(|&(_, hi)| hi < c);
    table.get(i).is_some_and(|&(lo, _)| lo <= c)
}

fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\u{B}' | '\u{C}' | ' ' | '\u{A0}' | '\u{FEFF}') || (!c.is_ascii() && c.is_whitespace() && !is_line_break(c))
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Lexer<'a> {
        let mut lexer = Lexer { src, bytes: src.as_bytes(), pos: 0, line: 1, names: Vec::new(), index: HashIndex::new() };
        // A "#!" line at the very start is a comment.
        if src.starts_with("#!") {
            while lexer.pos < lexer.bytes.len() && !is_line_break(lexer.peek_char()) {
                lexer.pos += lexer.peek_char().len_utf8();
            }
        }
        lexer
    }

    /// The one string for this text (names and strings share them).
    pub fn intern(&mut self, text: &str) -> JsStr {
        let hash = hash_str(text);
        if let Some(at) = self.index.find(hash, |at| self.names[at as usize].as_str() == text) {
            return self.names[at as usize].clone();
        }
        let s = JsStr::new(text);
        self.index.insert(hash, self.names.len() as u32);
        self.names.push(s.clone());
        s
    }

    fn peek_char(&self) -> char {
        self.src[self.pos..].chars().next().unwrap_or('\0')
    }

    fn char_at(&self, at: usize) -> char {
        self.src.get(at..).and_then(|s| s.chars().next()).unwrap_or('\0')
    }

    pub fn error<T>(&self, at: usize, what: &str) -> Lexed<T> {
        let line = self.src[..at.min(self.src.len())].matches('\n').count() + 1;
        Err(format!("line {line}: {what}"))
    }

    /// Skips spaces and comments; returns whether a line break was among
    /// them.
    fn skip(&mut self) -> Lexed<bool> {
        let mut nl = false;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else { return Ok(nl) };
            match b {
                b' ' | b'\t' | 0x0B | 0x0C => self.pos += 1,
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                    nl = true;
                }
                b'\r' => {
                    self.pos += 1;
                    if self.bytes.get(self.pos) != Some(&b'\n') {
                        self.line += 1;
                    }
                    nl = true;
                }
                b'/' if self.bytes.get(self.pos + 1) == Some(&b'/') => self.line_comment(),
                b'/' if self.bytes.get(self.pos + 1) == Some(&b'*') => {
                    let start = self.pos;
                    self.pos += 2;
                    loop {
                        match self.bytes.get(self.pos) {
                            None => return self.error(start, "unterminated comment"),
                            Some(b'*') if self.bytes.get(self.pos + 1) == Some(&b'/') => {
                                self.pos += 2;
                                break;
                            }
                            Some(b'\n') => {
                                self.line += 1;
                                nl = true;
                                self.pos += 1;
                            }
                            Some(_) => {
                                let c = self.peek_char();
                                if is_line_break(c) {
                                    nl = true;
                                }
                                self.pos += c.len_utf8();
                            }
                        }
                    }
                }
                // HTML-like comments, which scripts in pages may have.
                b'<' if self.src[self.pos..].starts_with("<!--") => self.line_comment(),
                b'-' if (nl || self.pos == 0) && self.src[self.pos..].starts_with("-->") => self.line_comment(),
                _ if b >= 0x80 => {
                    let c = self.peek_char();
                    if is_line_break(c) {
                        self.line += 1;
                        nl = true;
                        self.pos += c.len_utf8();
                    } else if is_space(c) {
                        self.pos += c.len_utf8();
                    } else {
                        return Ok(nl);
                    }
                }
                _ => return Ok(nl),
            }
        }
    }

    fn line_comment(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'\n' || b == b'\r' {
                return;
            }
            if b >= 0x80 {
                let c = self.peek_char();
                if is_line_break(c) {
                    return;
                }
                self.pos += c.len_utf8();
            } else {
                self.pos += 1;
            }
        }
    }

    /// The next token.
    pub fn next(&mut self) -> Lexed<Token> {
        let nl_before = self.skip()?;
        let start = self.pos;
        let line = self.line;
        let mut token = Token { tok: Tok::Eof, start: start as u32, end: start as u32, line, nl_before, escaped: false, octal: false };
        let Some(&b) = self.bytes.get(self.pos) else { return Ok(token) };
        token.tok = match b {
            b'0'..=b'9' => {
                // 017 and 08: not allowed in strict code.
                token.octal = b == b'0' && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit);
                self.number()?
            }
            b'.' if self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit) => self.number()?,
            b'"' | b'\'' => {
                let (text, octal) = self.string(b)?;
                token.octal = octal;
                Tok::Str(text)
            }
            b'`' => {
                self.pos += 1;
                self.template_piece(start)?
            }
            b'#' => {
                self.pos += 1;
                let (name, _) = self.name()?;
                if name.is_empty() {
                    return self.error(start, "unexpected '#'");
                }
                Tok::Private(name)
            }
            _ if b.is_ascii_alphabetic() || b == b'$' || b == b'_' || b == b'\\' || b >= 0x80 => {
                let (name, escaped) = self.name()?;
                if name.is_empty() {
                    let c = self.peek_char();
                    return self.error(start, &format!("unexpected character '{c}'"));
                }
                token.escaped = escaped;
                Tok::Ident(name)
            }
            _ => Tok::Punct(self.punct()?),
        };
        token.end = self.pos as u32;
        Ok(token)
    }

    fn name(&mut self) -> Lexed<(JsStr, bool)> {
        let start = self.pos;
        let mut escaped = false;
        let mut text = String::new();
        let mut first = true;
        loop {
            let c = self.peek_char();
            if c == '\\' {
                if self.bytes.get(self.pos + 1) != Some(&b'u') {
                    return self.error(self.pos, "bad escape in a name");
                }
                if !escaped {
                    text.push_str(&self.src[start..self.pos]);
                }
                escaped = true;
                self.pos += 2;
                let c = self.unicode_escape()?;
                let Some(c) = char::from_u32(c) else { return self.error(start, "bad escape in a name") };
                if !(if first { is_id_start(c) } else { is_id_part(c) }) {
                    return self.error(start, "bad escape in a name");
                }
                text.push(c);
            } else if (first && is_id_start(c)) || (!first && is_id_part(c)) {
                if escaped {
                    text.push(c);
                }
                self.pos += c.len_utf8();
            } else {
                break;
            }
            first = false;
        }
        if escaped {
            Ok((self.intern(&text), true))
        } else {
            let s = &self.src[start..self.pos];
            Ok((self.intern(s), false))
        }
    }

    /// After `\u`: `XXXX` or `{X...}`.
    fn unicode_escape(&mut self) -> Lexed<u32> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'{') {
            self.pos += 1;
            let mut value: u32 = 0;
            let mut digits = 0;
            while let Some(d) = self.bytes.get(self.pos).and_then(|&b| (b as char).to_digit(16)) {
                value = value.saturating_mul(16).saturating_add(d);
                self.pos += 1;
                digits += 1;
            }
            if digits == 0 || self.bytes.get(self.pos) != Some(&b'}') || value > 0x10FFFF {
                return self.error(start, "bad Unicode escape");
            }
            self.pos += 1;
            return Ok(value);
        }
        let hex = self.src.get(self.pos..self.pos + 4).unwrap_or("");
        if hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return self.error(start, "bad Unicode escape");
        }
        self.pos += 4;
        Ok(u32::from_str_radix(hex, 16).unwrap())
    }

    fn number(&mut self) -> Lexed<Tok> {
        let start = self.pos;
        let b = self.bytes;
        if b[self.pos] == b'0' && self.pos + 1 < b.len() {
            let radix = match b[self.pos + 1] {
                b'x' | b'X' => 16,
                b'o' | b'O' => 8,
                b'b' | b'B' => 2,
                _ => 0,
            };
            if radix != 0 {
                self.pos += 2;
                let digits_start = self.pos;
                while self.pos < b.len() && ((b[self.pos] as char).is_digit(radix) || b[self.pos] == b'_') {
                    self.pos += 1;
                }
                let digits = &self.src[digits_start..self.pos];
                if digits.is_empty() || digits.ends_with('_') {
                    return self.error(start, "bad number");
                }
                if self.bytes.get(self.pos) == Some(&b'n') {
                    self.pos += 1;
                    let text = format!("{}{}", &self.src[start..start + 2], digits.replace('_', ""));
                    return self.after_number(Tok::BigInt(JsStr::from_string(text)));
                }
                let mut value = 0.0f64;
                for c in digits.chars().filter(|&c| c != '_') {
                    value = value * radix as f64 + c.to_digit(radix).unwrap() as f64;
                }
                return self.after_number(Tok::Num(value));
            }
            // Legacy octal (017) and 08/09 (decimal).
            if b[self.pos + 1].is_ascii_digit() {
                let mut end = self.pos + 1;
                while end < b.len() && b[end].is_ascii_digit() {
                    end += 1;
                }
                let digits = &self.src[self.pos + 1..end];
                if digits.bytes().all(|d| d < b'8') {
                    self.pos = end;
                    let mut value = 0.0;
                    for d in digits.bytes() {
                        value = value * 8.0 + (d - b'0') as f64;
                    }
                    return self.after_number(Tok::Num(value));
                }
            }
        }
        while self.pos < b.len() && (b[self.pos].is_ascii_digit() || b[self.pos] == b'_') {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'n') {
            let digits = self.src[start..self.pos].replace('_', "");
            self.pos += 1;
            return self.after_number(Tok::BigInt(JsStr::from_string(digits)));
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            while self.pos < b.len() && (b[self.pos].is_ascii_digit() || b[self.pos] == b'_') {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            let save = self.pos;
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                while self.pos < b.len() && (b[self.pos].is_ascii_digit() || b[self.pos] == b'_') {
                    self.pos += 1;
                }
            } else {
                self.pos = save;
                return self.error(start, "bad number");
            }
        }
        let text = &self.src[start..self.pos];
        let value = if text.contains('_') { text.replace('_', "").parse::<f64>() } else { text.parse::<f64>() };
        match value {
            Ok(v) => self.after_number(Tok::Num(v)),
            Err(_) => self.error(start, "bad number"),
        }
    }

    fn after_number(&mut self, tok: Tok) -> Lexed<Tok> {
        let c = self.peek_char();
        if is_id_start(c) || c.is_ascii_digit() {
            return self.error(self.pos, "a name can't start right after a number");
        }
        Ok(tok)
    }

    /// Returns the text and whether it had a legacy octal escape.
    fn string(&mut self, quote: u8) -> Lexed<(JsStr, bool)> {
        let start = self.pos;
        self.pos += 1;
        let content_start = self.pos;
        // Fast path: no escapes.
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == quote {
                let text = &self.src[content_start..self.pos];
                self.pos += 1;
                let s = if text.len() <= 32 { self.intern(text) } else { JsStr::new(text) };
                return Ok((s, false));
            }
            if b == b'\\' || b == b'\n' || b == b'\r' {
                break;
            }
            self.pos += 1;
        }
        self.pos = content_start;
        let mut out = String::new();
        let mut pending_high: Option<u32> = None;
        let mut octal = false;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else { return self.error(start, "unterminated string") };
            if b == quote {
                self.pos += 1;
                break;
            }
            match b {
                b'\n' | b'\r' => return self.error(start, "unterminated string"),
                b'\\' => {
                    self.pos += 1;
                    match self.escape(false)? {
                        Escape::Unit(u) => push_unit(&mut out, &mut pending_high, u),
                        Escape::Char(c) => {
                            flush_high(&mut out, &mut pending_high);
                            out.push(c);
                        }
                        Escape::Octal(c) => {
                            flush_high(&mut out, &mut pending_high);
                            octal = true;
                            out.push(c);
                        }
                        Escape::Nothing => {}
                    }
                }
                _ => {
                    flush_high(&mut out, &mut pending_high);
                    let c = self.peek_char();
                    out.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        flush_high(&mut out, &mut pending_high);
        Ok((JsStr::from_string(out), octal))
    }

    /// After a backslash.
    fn escape(&mut self, template: bool) -> Lexed<Escape> {
        let at = self.pos - 1;
        let c = self.peek_char();
        self.pos += c.len_utf8();
        Ok(match c {
            'n' => Escape::Char('\n'),
            't' => Escape::Char('\t'),
            'r' => Escape::Char('\r'),
            'b' => Escape::Char('\u{8}'),
            'f' => Escape::Char('\u{C}'),
            'v' => Escape::Char('\u{B}'),
            '0' if !self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) => Escape::Char('\0'),
            '0'..='7' if !template => {
                let mut value = c as u32 - '0' as u32;
                let max_digits = if c <= '3' { 2 } else { 1 };
                for _ in 0..max_digits {
                    match self.bytes.get(self.pos) {
                        Some(&d @ b'0'..=b'7') => {
                            value = value * 8 + (d - b'0') as u32;
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                Escape::Octal(char::from_u32(value).unwrap_or('\u{FFFD}'))
            }
            '8' | '9' if !template => Escape::Octal(c),
            'x' => {
                let hex = self.src.get(self.pos..self.pos + 2).unwrap_or("");
                if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return self.error(at, "bad \\x escape");
                }
                self.pos += 2;
                Escape::Char(char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap())
            }
            'u' => {
                let value = self.unicode_escape()?;
                if (0xD800..0xE000).contains(&value) {
                    Escape::Unit(value)
                } else {
                    Escape::Char(char::from_u32(value).unwrap_or('\u{FFFD}'))
                }
            }
            '\r' => {
                if self.bytes.get(self.pos) == Some(&b'\n') {
                    self.pos += 1;
                }
                self.line += 1;
                Escape::Nothing
            }
            '\n' | '\u{2028}' | '\u{2029}' => {
                self.line += 1;
                Escape::Nothing
            }
            '\0' if self.pos > self.bytes.len() => return self.error(at, "unterminated string"),
            other => Escape::Char(other),
        })
    }

    /// A template's piece, after "`" or the "}" ending a substitution.
    fn template_piece(&mut self, start: usize) -> Lexed<Tok> {
        let raw_start = self.pos;
        let mut cooked = Some(String::new());
        let mut pending_high: Option<u32> = None;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else { return self.error(start, "unterminated template") };
            match b {
                b'`' => {
                    let raw = self.raw(raw_start, self.pos);
                    self.pos += 1;
                    if let Some(c) = cooked.as_mut() {
                        flush_high(c, &mut pending_high);
                    }
                    return Ok(Tok::Template { cooked: cooked.map(JsStr::from_string), raw, tail: true });
                }
                b'$' if self.bytes.get(self.pos + 1) == Some(&b'{') => {
                    let raw = self.raw(raw_start, self.pos);
                    self.pos += 2;
                    if let Some(c) = cooked.as_mut() {
                        flush_high(c, &mut pending_high);
                    }
                    return Ok(Tok::Template { cooked: cooked.map(JsStr::from_string), raw, tail: false });
                }
                b'\\' => {
                    self.pos += 1;
                    let save = self.pos;
                    match self.escape(true) {
                        Ok(e) => {
                            if let Some(c) = cooked.as_mut() {
                                match e {
                                    Escape::Unit(u) => push_unit(c, &mut pending_high, u),
                                    Escape::Char(ch) | Escape::Octal(ch) => {
                                        flush_high(c, &mut pending_high);
                                        c.push(ch);
                                    }
                                    Escape::Nothing => {}
                                }
                            }
                        }
                        Err(_) => {
                            // Bad escapes are allowed in tagged templates
                            // (the piece then has no cooked text).
                            cooked = None;
                            self.pos = save;
                        }
                    }
                    // Octal-looking escapes (other than \0) are bad too.
                    if cooked.is_some() && self.src[save..].starts_with(|c: char| c.is_ascii_digit()) && self.bytes.get(save) != Some(&b'0') {
                        cooked = None;
                    }
                }
                b'\r' => {
                    // Line ends read as \n.
                    self.pos += 1;
                    if self.bytes.get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    self.line += 1;
                    if let Some(c) = cooked.as_mut() {
                        flush_high(c, &mut pending_high);
                        c.push('\n');
                    }
                }
                _ => {
                    let ch = self.peek_char();
                    if ch == '\n' {
                        self.line += 1;
                    }
                    if let Some(c) = cooked.as_mut() {
                        flush_high(c, &mut pending_high);
                        c.push(ch);
                    }
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn raw(&self, from: usize, to: usize) -> JsStr {
        let text = &self.src[from..to];
        if text.contains('\r') { JsStr::from_string(text.replace("\r\n", "\n").replace('\r', "\n")) } else { JsStr::new(text) }
    }

    /// Reads the template's next piece, where the parser found the "}"
    /// that ends a substitution at `at`.
    pub fn template_continue(&mut self, at: usize) -> Lexed<Token> {
        let line = self.line;
        self.pos = at + 1;
        let tok = self.template_piece(at)?;
        Ok(Token { tok, start: at as u32, end: self.pos as u32, line, nl_before: false, escaped: false, octal: false })
    }

    /// Reads a regular expression starting at `at` (where the parser found
    /// a "/" or "/=" that starts an expression).
    pub fn regex(&mut self, at: usize, nl_before: bool) -> Lexed<Token> {
        let line = self.line;
        self.pos = at + 1;
        let mut in_class = false;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else { return self.error(at, "unterminated regular expression") };
            match b {
                b'\\' => {
                    self.pos += 1;
                    let c = self.peek_char();
                    if c == '\0' || is_line_break(c) {
                        return self.error(at, "unterminated regular expression");
                    }
                    self.pos += c.len_utf8();
                    continue;
                }
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => break,
                b'\n' | b'\r' => return self.error(at, "unterminated regular expression"),
                _ => {}
            }
            self.pos += self.peek_char().len_utf8();
        }
        let pattern = JsStr::new(&self.src[at + 1..self.pos]);
        self.pos += 1;
        let flags_start = self.pos;
        while is_id_part(self.peek_char()) {
            self.pos += self.peek_char().len_utf8();
        }
        let flags = JsStr::new(&self.src[flags_start..self.pos]);
        Ok(Token { tok: Tok::Regex { pattern, flags }, start: at as u32, end: self.pos as u32, line, nl_before, escaped: false, octal: false })
    }

    fn punct(&mut self) -> Lexed<P> {
        use P::*;
        let b = self.bytes;
        let at = self.pos;
        let c0 = b[at];
        let c1 = b.get(at + 1).copied().unwrap_or(0);
        let c2 = b.get(at + 2).copied().unwrap_or(0);
        let c3 = b.get(at + 3).copied().unwrap_or(0);
        let (p, len) = match c0 {
            b'{' => (LBrace, 1),
            b'}' => (RBrace, 1),
            b'(' => (LParen, 1),
            b')' => (RParen, 1),
            b'[' => (LBracket, 1),
            b']' => (RBracket, 1),
            b';' => (Semi, 1),
            b',' => (Comma, 1),
            b':' => (Colon, 1),
            b'~' => (Tilde, 1),
            b'@' => (At, 1),
            b'.' => {
                if c1 == b'.' && c2 == b'.' {
                    (Ellipsis, 3)
                } else {
                    (Dot, 1)
                }
            }
            b'<' => match (c1, c2) {
                (b'<', b'=') => (ShlAssign, 3),
                (b'<', _) => (Shl, 2),
                (b'=', _) => (Le, 2),
                _ => (Lt, 1),
            },
            b'>' => match (c1, c2, c3) {
                (b'>', b'>', b'=') => (UShrAssign, 4),
                (b'>', b'>', _) => (UShr, 3),
                (b'>', b'=', _) => (ShrAssign, 3),
                (b'>', _, _) => (Shr, 2),
                (b'=', _, _) => (Ge, 2),
                _ => (Gt, 1),
            },
            b'=' => match (c1, c2) {
                (b'=', b'=') => (StrictEq, 3),
                (b'=', _) => (Eq, 2),
                (b'>', _) => (Arrow, 2),
                _ => (Assign, 1),
            },
            b'!' => match (c1, c2) {
                (b'=', b'=') => (StrictNe, 3),
                (b'=', _) => (Ne, 2),
                _ => (Bang, 1),
            },
            b'+' => match c1 {
                b'+' => (Inc, 2),
                b'=' => (PlusAssign, 2),
                _ => (Plus, 1),
            },
            b'-' => match c1 {
                b'-' => (Dec, 2),
                b'=' => (MinusAssign, 2),
                _ => (Minus, 1),
            },
            b'*' => match (c1, c2) {
                (b'*', b'=') => (StarStarAssign, 3),
                (b'*', _) => (StarStar, 2),
                (b'=', _) => (StarAssign, 2),
                _ => (Star, 1),
            },
            b'/' => match c1 {
                b'=' => (SlashAssign, 2),
                _ => (Slash, 1),
            },
            b'%' => match c1 {
                b'=' => (PercentAssign, 2),
                _ => (Percent, 1),
            },
            b'&' => match (c1, c2) {
                (b'&', b'=') => (AndAssign, 3),
                (b'&', _) => (AndAnd, 2),
                (b'=', _) => (AmpAssign, 2),
                _ => (Amp, 1),
            },
            b'|' => match (c1, c2) {
                (b'|', b'=') => (OrAssign, 3),
                (b'|', _) => (OrOr, 2),
                (b'=', _) => (PipeAssign, 2),
                _ => (Pipe, 1),
            },
            b'^' => match c1 {
                b'=' => (CaretAssign, 2),
                _ => (Caret, 1),
            },
            b'?' => match (c1, c2) {
                (b'?', b'=') => (NullishAssign, 3),
                (b'?', _) => (Nullish, 2),
                // `a?.5:b` is a conditional, not `?.`.
                (b'.', d) if !d.is_ascii_digit() => (QuestionDot, 2),
                _ => (Question, 1),
            },
            _ => {
                let c = self.char_at(at);
                return self.error(at, &format!("unexpected character '{c}'"));
            }
        };
        self.pos += len;
        Ok(p)
    }
}

enum Escape {
    Char(char),
    /// A UTF-16 surrogate, to pair with the next.
    Unit(u32),
    Octal(char),
    Nothing,
}

fn push_unit(out: &mut String, pending: &mut Option<u32>, unit: u32) {
    if (0xDC00..0xE000).contains(&unit)
        && let Some(high) = pending.take()
    {
        out.push(char::from_u32(0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00)).unwrap_or('\u{FFFD}'));
        return;
    }
    flush_high(out, pending);
    if (0xD800..0xDC00).contains(&unit) {
        *pending = Some(unit);
    } else {
        out.push('\u{FFFD}');
    }
}

fn flush_high(out: &mut String, pending: &mut Option<u32>) {
    if pending.take().is_some() {
        out.push('\u{FFFD}');
    }
}
