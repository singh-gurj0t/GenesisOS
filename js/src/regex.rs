//! Regular expressions, as JavaScript has them: characters and classes
//! (`[a-z]`, `\d`, `\w`, `\s`), `.`, anchors (`^ $ \b`), groups (capturing,
//! named and not), alternation, greedy and lazy quantifiers (`* + ? {n,m}`),
//! back references, lookahead and lookbehind, and the flags g, i, m, s,
//! u, y and d.
//!
//! A pattern is compiled into a small program, which a backtracking
//! machine runs. The machine keeps its own stack (Genesis's programs have
//! small ones), and gives up after a few million steps, as some patterns
//! take for ever on some text.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// The most instructions a pattern compiles to, steps a search may take,
/// and lookarounds inside lookarounds.
const MAX_PROGRAM: usize = 50_000;
const MAX_STEPS: u64 = 10_000_000;
const MAX_LOOK_DEPTH: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
    pub sticky: bool,
    pub indices: bool,
}

impl Flags {
    pub fn parse(text: &str) -> Result<Flags, String> {
        let mut flags = Flags::default();
        for c in text.chars() {
            let flag = match c {
                'g' => &mut flags.global,
                'i' => &mut flags.ignore_case,
                'm' => &mut flags.multiline,
                's' => &mut flags.dot_all,
                'u' | 'v' => &mut flags.unicode,
                'y' => &mut flags.sticky,
                'd' => &mut flags.indices,
                _ => return Err(format!("Invalid regular expression flags '{text}'")),
            };
            if *flag {
                return Err(format!("Invalid regular expression flags '{text}'"));
            }
            *flag = true;
        }
        Ok(flags)
    }

    /// As `re.flags` gives them.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (on, c) in [(self.indices, 'd'), (self.global, 'g'), (self.ignore_case, 'i'), (self.multiline, 'm'), (self.dot_all, 's'), (self.unicode, 'u'), (self.sticky, 'y')] {
            if on {
                text.push(c);
            }
        }
        text
    }
}

/// Text to search: its characters, and where each starts in UTF-16 units
/// (the indexes JavaScript uses).
pub struct Text {
    pub chars: Vec<char>,
    units: Vec<usize>,
}

impl Text {
    pub fn new(text: &str) -> Text {
        let chars: Vec<char> = text.chars().collect();
        let mut units = Vec::with_capacity(chars.len() + 1);
        let mut at = 0;
        for c in &chars {
            units.push(at);
            at += c.len_utf16();
        }
        units.push(at);
        Text { chars, units }
    }

    /// The UTF-16 index of character `i`.
    pub fn unit(&self, i: usize) -> usize {
        self.units[i.min(self.chars.len())]
    }

    /// The character at (or just after) UTF-16 index `unit`.
    pub fn char_at(&self, unit: usize) -> usize {
        self.units.partition_point(|&u| u < unit)
    }

    pub fn length(&self) -> usize {
        self.units[self.chars.len()]
    }

    pub fn slice(&self, from: usize, to: usize) -> String {
        self.chars[from.min(to)..to.min(self.chars.len())].iter().collect()
    }
}

/// A match: where it is, and where each group is (in characters).
#[derive(Debug, PartialEq, Eq)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    /// Groups 1 and up (group 0 is `start..end`).
    pub groups: Vec<Option<(usize, usize)>>,
}

#[derive(Clone, Debug)]
enum Item {
    Range(char, char),
    /// `\d`, `\w`, `\s`, and (true) their opposites.
    Digit(bool),
    Word(bool),
    Space(bool),
    /// `\p{...}` (and, true, `\P{...}`): a Unicode property's
    /// characters.
    Set(Rc<[(u32, u32)]>, bool),
}

#[derive(Clone, Debug)]
struct Class {
    items: Vec<Item>,
    negated: bool,
}

#[derive(Debug)]
enum Node {
    Empty,
    Char(char),
    Any,
    Class(Class),
    Start,
    End,
    Boundary(bool),
    Group(Box<Node>, Option<usize>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat(Box<Node>, u32, Option<u32>, bool),
    Backref(usize),
    NamedBackref(String),
    /// A lookaround: ahead (or behind), and negated.
    Look(Box<Node>, bool, bool),
}

#[derive(Clone, Copy, Debug)]
enum Inst {
    Char(char),
    Any,
    Class(usize),
    Start,
    End,
    Boundary(bool),
    /// Try the first, and if that fails, the second.
    Split(usize, usize),
    Jmp(usize),
    /// Note where we are in a register (a group's start or end, or a loop's
    /// position).
    Save(usize),
    /// Fail if a loop's body matched nothing (so it can't go round for ever).
    Progress(usize),
    Backref(usize),
    Look(usize),
    Match,
}

struct Look {
    program: Vec<Inst>,
    ahead: bool,
    negate: bool,
}

impl core::fmt::Debug for Regex {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "/{}/{}", self.source, self.flags.text())
    }
}

pub struct Regex {
    pub source: String,
    pub flags: Flags,
    /// Capturing groups (not counting the whole match).
    pub groups: usize,
    /// Named groups, and their numbers.
    pub names: Vec<(String, usize)>,
    program: Vec<Inst>,
    looks: Vec<Look>,
    classes: Vec<Class>,
    registers: usize,
    /// The character every match starts with, when there's one.
    first: Option<char>,
}

fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn lower(c: char) -> char {
    let mut lowered = c.to_lowercase();
    match (lowered.next(), lowered.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

fn upper(c: char) -> char {
    let mut raised = c.to_uppercase();
    match (raised.next(), raised.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

fn in_ranges(ranges: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    let i = ranges.partition_point(|&(_, hi)| hi < c);
    ranges.get(i).is_some_and(|&(lo, _)| lo <= c)
}

/// The characters `\p{body}` names (`General_Category=Lu`, `Lu`,
/// `Script=Latin`, `scx=Grek`, `Alphabetic`...), or None if it names no
/// property ECMAScript has.
fn property(body: &str) -> Option<Rc<[(u32, u32)]>> {
    use crate::uniprops as u;
    fn find<T: Copy>(table: &[(&str, T)], name: &str) -> Option<T> {
        table.binary_search_by(|(n, _)| (*n).cmp(name)).ok().map(|i| table[i].1)
    }
    fn general_category(value: &str) -> Option<Rc<[(u32, u32)]>> {
        let parts = find(&u::GC_NAMES, value)?;
        let mut all: Vec<(u32, u32)> = Vec::new();
        for p in parts {
            all.extend_from_slice(find(&u::GENERAL_CATEGORY, p)?);
        }
        all.sort_unstable();
        // Merge neighbours.
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(all.len());
        for (a, b) in all {
            match merged.last_mut() {
                Some(last) if a <= last.1 + 1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        Some(merged.into())
    }
    match body.split_once('=') {
        Some((name, value)) => match name {
            "General_Category" | "gc" => general_category(value),
            "Script" | "sc" => find(&u::SCRIPT, find(&u::SCRIPT_NAMES, value)?).map(Rc::from),
            "Script_Extensions" | "scx" => find(&u::SCRIPT_EXTENSIONS, find(&u::SCRIPT_NAMES, value)?).map(Rc::from),
            _ => None,
        },
        None => general_category(body).or_else(|| {
            let name = find(&u::BINARY_ALIASES, body).unwrap_or(body);
            find(&u::BINARY, name).map(Rc::from)
        }),
    }
}

fn same(a: char, b: char, ignore_case: bool) -> bool {
    a == b || (ignore_case && (lower(a) == lower(b) || upper(a) == upper(b)))
}

impl Class {
    fn matches(&self, c: char, ignore_case: bool) -> bool {
        let test = |c: char| {
            self.items.iter().any(|item| match *item {
                Item::Range(from, to) => from <= c && c <= to,
                Item::Digit(not) => c.is_ascii_digit() != not,
                Item::Word(not) => is_word(c) != not,
                Item::Space(not) => is_space(c) != not,
                Item::Set(ref ranges, not) => in_ranges(ranges, c) != not,
            })
        };
        let hit = test(c) || (ignore_case && (test(lower(c)) || test(upper(c))));
        hit != self.negated
    }
}

struct Parser<'a> {
    source: &'a str,
    chars: Vec<char>,
    at: usize,
    groups: usize,
    names: Vec<(String, usize)>,
    depth: usize,
    /// The u (or v) flag: `\p{...}` allowed.
    unicode: bool,
}

type Parsed<T> = Result<T, String>;

impl Parser<'_> {
    fn error<T>(&self, what: &str) -> Parsed<T> {
        Err(format!("Invalid regular expression: /{}/: {what}", self.source))
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.at += 1;
        }
        found
    }

    fn eat_str(&mut self, text: &str) -> bool {
        let found = text.chars().enumerate().all(|(i, c)| self.peek_at(i) == Some(c));
        if found {
            self.at += text.chars().count();
        }
        found
    }

    fn next(&mut self) -> Parsed<char> {
        let c = self.peek().ok_or_else(|| format!("Invalid regular expression: /{}/: \\ at end of pattern", self.source))?;
        self.at += 1;
        Ok(c)
    }

    fn disjunction(&mut self) -> Parsed<Node> {
        self.depth += 1;
        if self.depth > 100 {
            return self.error("it nests too deeply");
        }
        let mut branches = vec![self.alternative()?];
        while self.eat('|') {
            branches.push(self.alternative()?);
        }
        self.depth -= 1;
        Ok(if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alt(branches) })
    }

    fn alternative(&mut self) -> Parsed<Node> {
        let mut terms = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            terms.push(self.term()?);
        }
        Ok(match terms.len() {
            0 => Node::Empty,
            1 => terms.pop().unwrap(),
            _ => Node::Concat(terms),
        })
    }

    fn term(&mut self) -> Parsed<Node> {
        if self.eat('^') {
            return Ok(Node::Start);
        }
        if self.eat('$') {
            return Ok(Node::End);
        }
        if self.peek() == Some('\\') && matches!(self.peek_at(1), Some('b' | 'B')) {
            self.at += 2;
            return Ok(Node::Boundary(self.chars[self.at - 1] == 'b'));
        }
        for (start, ahead, negate) in [("(?=", true, false), ("(?!", true, true), ("(?<=", false, false), ("(?<!", false, true)] {
            if self.eat_str(start) {
                let inner = self.disjunction()?;
                if !self.eat(')') {
                    return self.error("Unterminated group");
                }
                let look = Node::Look(Box::new(inner), ahead, negate);
                // (A lookahead may be repeated, in old scripts.)
                return if ahead { self.quantified(look) } else { Ok(look) };
            }
        }
        let atom = self.atom()?;
        self.quantified(atom)
    }

    /// `{n}`, `{n,}` or `{n,m}`, if that's what's here.
    fn braces(&mut self) -> Option<(u32, Option<u32>)> {
        let start = self.at;
        let number = |p: &mut Self| {
            let from = p.at;
            while p.peek().is_some_and(|c| c.is_ascii_digit()) {
                p.at += 1;
            }
            (p.at > from).then(|| p.chars[from..p.at].iter().collect::<String>().parse::<u32>().unwrap_or(u32::MAX))
        };
        if !self.eat('{') {
            return None;
        }
        let found = number(self).and_then(|min| {
            if self.eat('}') {
                return Some((min, Some(min)));
            }
            if !self.eat(',') {
                return None;
            }
            if self.eat('}') {
                return Some((min, None));
            }
            let max = number(self)?;
            self.eat('}').then_some((min, Some(max)))
        });
        if found.is_none() {
            self.at = start;
        }
        found
    }

    fn quantified(&mut self, atom: Node) -> Parsed<Node> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.at += 1;
                (0, None)
            }
            Some('+') => {
                self.at += 1;
                (1, None)
            }
            Some('?') => {
                self.at += 1;
                (0, Some(1))
            }
            Some('{') => match self.braces() {
                Some(range) => range,
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        if max.is_some_and(|max| max < min) {
            return self.error("numbers out of order in {} quantifier");
        }
        if matches!(atom, Node::Start | Node::End | Node::Boundary(_)) {
            return self.error("Nothing to repeat");
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat(Box::new(atom), min, max, greedy))
    }

    fn atom(&mut self) -> Parsed<Node> {
        let c = self.next()?;
        Ok(match c {
            '.' => Node::Any,
            '(' => {
                let index = if self.eat_str("?:") {
                    None
                } else if self.peek() == Some('?') && self.peek_at(1) == Some('<') {
                    self.at += 2;
                    let mut name = String::new();
                    while let Some(c) = self.peek().filter(|&c| c != '>') {
                        name.push(c);
                        self.at += 1;
                    }
                    if !self.eat('>') || name.is_empty() {
                        return self.error("Invalid capture group name");
                    }
                    self.groups += 1;
                    if self.names.iter().any(|(n, _)| *n == name) {
                        return self.error("Duplicate capture group name");
                    }
                    self.names.push((name, self.groups));
                    Some(self.groups)
                } else if self.peek() == Some('?') {
                    return self.error("Invalid group");
                } else {
                    self.groups += 1;
                    Some(self.groups)
                };
                let inner = self.disjunction()?;
                if !self.eat(')') {
                    return self.error("Unterminated group");
                }
                Node::Group(Box::new(inner), index)
            }
            '[' => Node::Class(self.class()?),
            '\\' => self.atom_escape()?,
            '*' | '+' | '?' => return self.error("Nothing to repeat"),
            '{' => {
                self.at -= 1;
                if self.braces().is_some() {
                    return self.error("Nothing to repeat");
                }
                self.at += 1;
                Node::Char('{')
            }
            ')' => return self.error("Unmatched ')'"),
            other => Node::Char(other),
        })
    }

    fn atom_escape(&mut self) -> Parsed<Node> {
        let c = self.next()?;
        Ok(match c {
            'd' | 'D' | 'w' | 'W' | 's' | 'S' => Node::Class(Class { items: vec![shorthand(c)], negated: false }),
            'p' | 'P' if self.unicode => Node::Class(Class { items: vec![self.property_escape(c == 'P')?], negated: false }),
            '1'..='9' => {
                let mut number = c.to_digit(10).unwrap() as usize;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    number = number * 10 + d as usize;
                    self.at += 1;
                }
                Node::Backref(number)
            }
            'k' if self.eat('<') => {
                let mut name = String::new();
                while let Some(c) = self.peek().filter(|&c| c != '>') {
                    name.push(c);
                    self.at += 1;
                }
                if !self.eat('>') {
                    return self.error("Invalid named reference");
                }
                Node::NamedBackref(name)
            }
            other => Node::Char(self.character_escape(other)?),
        })
    }

    /// After `\p` or `\P`: `{name}` or `{name=value}`.
    fn property_escape(&mut self, negated: bool) -> Parsed<Item> {
        if !self.eat('{') {
            return self.error("Invalid property name");
        }
        let close = self.chars[self.at..].iter().position(|&c| c == '}').map(|n| n + self.at);
        let Some(close) = close else { return self.error("Invalid property name") };
        let body: String = self.chars[self.at..close].iter().collect();
        self.at = close + 1;
        match property(&body) {
            Some(ranges) => Ok(Item::Set(ranges, negated)),
            None => self.error("Invalid property name"),
        }
    }

    /// The character an escape like `\n` or `\x41` stands for.
    fn character_escape(&mut self, c: char) -> Parsed<char> {
        let hex = |p: &mut Self, len: usize| -> Option<char> {
            let digits: String = p.chars.get(p.at..p.at + len)?.iter().collect();
            let code = u32::from_str_radix(&digits, 16).ok()?;
            p.at += len;
            char::from_u32(code)
        };
        Ok(match c {
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            'v' => '\u{B}',
            'f' => '\u{C}',
            '0' if !self.peek().is_some_and(|c| c.is_ascii_digit()) => '\0',
            'c' if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) => {
                let letter = self.next()?;
                char::from_u32(letter as u32 % 32).unwrap_or(letter)
            }
            'x' => hex(self, 2).unwrap_or('x'),
            'u' if self.peek() == Some('{') => {
                let close = self.chars[self.at..].iter().position(|&c| c == '}').map(|n| n + self.at);
                match close {
                    Some(close) => {
                        let digits: String = self.chars[self.at + 1..close].iter().collect();
                        self.at = close + 1;
                        u32::from_str_radix(&digits, 16).ok().and_then(char::from_u32).unwrap_or('\u{FFFD}')
                    }
                    None => 'u',
                }
            }
            'u' => {
                let Some(first) = hex(self, 4) else { return Ok('u') };
                // A surrogate pair, 😀, is one character.
                let high = first as u32;
                if (0xD800..0xDC00).contains(&high) && self.peek() == Some('\\') && self.peek_at(1) == Some('u') {
                    let saved = self.at;
                    self.at += 2;
                    if let Some(low) = hex(self, 4).map(|c| c as u32).filter(|l| (0xDC00..0xE000).contains(l)) {
                        return Ok(char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)).unwrap_or('\u{FFFD}'));
                    }
                    self.at = saved;
                }
                first
            }
            other => other,
        })
    }

    fn class(&mut self) -> Parsed<Class> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.error("missing /"),
            };
            self.at += 1;
            if c == ']' {
                break;
            }
            let first = if c == '\\' { self.class_escape()? } else { Err(c) };
            match first {
                Ok(item) => {
                    // With u, a set can't be a range's end (`[\d-z]`).
                    if self.unicode && self.peek() == Some('-') && self.peek_at(1).is_some_and(|c| c != ']') {
                        return self.error("Invalid character class");
                    }
                    items.push(item)
                }
                Err(from) => {
                    if self.peek() == Some('-') && self.peek_at(1).is_some_and(|c| c != ']') {
                        self.at += 1;
                        let c = self.next()?;
                        let to = if c == '\\' {
                            match self.class_escape()? {
                                Err(to) => to,
                                Ok(_) if self.unicode => return self.error("Invalid character class"),
                                Ok(item) => {
                                    // `[a-\d]`: a, -, and digits.
                                    items.extend([Item::Range(from, from), Item::Range('-', '-'), item]);
                                    continue;
                                }
                            }
                        } else {
                            c
                        };
                        if to < from {
                            return self.error("Range out of order in character class");
                        }
                        items.push(Item::Range(from, to));
                    } else {
                        items.push(Item::Range(from, from));
                    }
                }
            }
        }
        Ok(Class { items, negated })
    }

    /// An escape in a class: a set (`\d`), or a character (`Err`).
    fn class_escape(&mut self) -> Parsed<Result<Item, char>> {
        let c = self.next()?;
        Ok(match c {
            'd' | 'D' | 'w' | 'W' | 's' | 'S' => Ok(shorthand(c)),
            'p' | 'P' if self.unicode => Ok(self.property_escape(c == 'P')?),
            'b' => Err('\u{8}'),
            '-' => Err('-'),
            other => Err(self.character_escape(other)?),
        })
    }
}

fn shorthand(c: char) -> Item {
    match c {
        'd' => Item::Digit(false),
        'D' => Item::Digit(true),
        'w' => Item::Word(false),
        'W' => Item::Word(true),
        's' => Item::Space(false),
        _ => Item::Space(true),
    }
}

struct Compiler<'a> {
    classes: Vec<Class>,
    looks: Vec<Look>,
    loops: usize,
    groups: usize,
    names: &'a [(String, usize)],
}

impl Compiler<'_> {
    fn emit(&mut self, node: &Node, out: &mut Vec<Inst>) -> Result<(), &'static str> {
        if out.len() > MAX_PROGRAM {
            return Err("it is too big");
        }
        match node {
            Node::Empty => {}
            Node::Char(c) => out.push(Inst::Char(*c)),
            Node::Any => out.push(Inst::Any),
            Node::Class(class) => {
                self.classes.push(class.clone());
                out.push(Inst::Class(self.classes.len() - 1));
            }
            Node::Start => out.push(Inst::Start),
            Node::End => out.push(Inst::End),
            Node::Boundary(b) => out.push(Inst::Boundary(*b)),
            Node::Group(inner, index) => {
                if let Some(i) = index {
                    out.push(Inst::Save(2 * i));
                }
                self.emit(inner, out)?;
                if let Some(i) = index {
                    out.push(Inst::Save(2 * i + 1));
                }
            }
            Node::Concat(parts) => {
                for part in parts {
                    self.emit(part, out)?;
                }
            }
            Node::Alt(branches) => {
                let mut ends = Vec::new();
                for (k, branch) in branches.iter().enumerate() {
                    if k + 1 < branches.len() {
                        let split = out.len();
                        out.push(Inst::Split(0, 0));
                        self.emit(branch, out)?;
                        ends.push(out.len());
                        out.push(Inst::Jmp(0));
                        out[split] = Inst::Split(split + 1, out.len());
                    } else {
                        self.emit(branch, out)?;
                    }
                }
                let end = out.len();
                for at in ends {
                    out[at] = Inst::Jmp(end);
                }
            }
            Node::Repeat(inner, min, max, greedy) => {
                for _ in 0..*min {
                    self.emit(inner, out)?;
                    if out.len() > MAX_PROGRAM {
                        return Err("it is too big");
                    }
                }
                match max {
                    None => {
                        let mark = 2 * (self.groups + 1) + self.loops;
                        self.loops += 1;
                        let split = out.len();
                        out.push(Inst::Split(0, 0));
                        out.push(Inst::Save(mark));
                        self.emit(inner, out)?;
                        out.push(Inst::Progress(mark));
                        out.push(Inst::Jmp(split));
                        let end = out.len();
                        out[split] = if *greedy { Inst::Split(split + 1, end) } else { Inst::Split(end, split + 1) };
                    }
                    Some(max) => {
                        let mut splits = Vec::new();
                        for _ in *min..*max {
                            splits.push(out.len());
                            out.push(Inst::Split(0, 0));
                            self.emit(inner, out)?;
                            if out.len() > MAX_PROGRAM {
                                return Err("it is too big");
                            }
                        }
                        let end = out.len();
                        for at in splits {
                            out[at] = if *greedy { Inst::Split(at + 1, end) } else { Inst::Split(end, at + 1) };
                        }
                    }
                }
            }
            Node::Backref(n) => out.push(Inst::Backref(*n)),
            Node::NamedBackref(name) => {
                let index = self.names.iter().find(|(n, _)| n == name).map(|(_, i)| *i).ok_or("Invalid named capture referenced")?;
                out.push(Inst::Backref(index));
            }
            Node::Look(inner, ahead, negate) => {
                let mut program = Vec::new();
                self.emit(inner, &mut program)?;
                program.push(Inst::Match);
                self.looks.push(Look { program, ahead: *ahead, negate: *negate });
                out.push(Inst::Look(self.looks.len() - 1));
            }
        }
        Ok(())
    }
}

enum Frame {
    Branch(usize, usize),
    Restore(usize, Option<usize>),
}

impl Regex {
    pub fn new(source: &str, flags: &str) -> Result<Regex, String> {
        let flags = Flags::parse(flags)?;
        let mut parser = Parser { source, chars: source.chars().collect(), at: 0, groups: 0, names: Vec::new(), depth: 0, unicode: flags.unicode };
        let root = parser.disjunction()?;
        if parser.at < parser.chars.len() {
            return parser.error("Unmatched ')'");
        }
        let (groups, names) = (parser.groups, parser.names);
        let mut compiler = Compiler { classes: Vec::new(), looks: Vec::new(), loops: 0, groups, names: &names };
        let mut program = vec![Inst::Save(0)];
        compiler.emit(&root, &mut program).map_err(|why| format!("Invalid regular expression: /{source}/: {why}"))?;
        program.push(Inst::Save(1));
        program.push(Inst::Match);
        let first = match program.get(1) {
            Some(Inst::Char(c)) if !flags.ignore_case => Some(*c),
            _ => None,
        };
        let Compiler { classes, looks, loops, .. } = compiler;
        let registers = 2 * (groups + 1) + loops;
        Ok(Regex { source: String::from(source), flags, groups, names, program, looks, classes, registers, first })
    }

    /// The first match starting at or after character `from` (only at
    /// `from`, if the regex is sticky). An error if it took too long.
    pub fn find_at(&self, text: &[char], from: usize) -> Result<Option<Match>, String> {
        let mut steps = 0;
        let mut registers = vec![None; self.registers];
        let mut start = from;
        while start <= text.len() {
            if let Some(first) = self.first
                && !self.flags.sticky
            {
                match text[start..].iter().position(|&c| c == first) {
                    Some(offset) => start += offset,
                    None => return Ok(None),
                }
            }
            registers.iter_mut().for_each(|r| *r = None);
            let found = self.run(&self.program, text, start, &mut registers, None, &mut steps, 0).map_err(|()| String::from("the regular expression took too long on this text"))?;
            if let Some(end) = found {
                let groups = (1..=self.groups)
                    .map(|g| match (registers[2 * g], registers[2 * g + 1]) {
                        (Some(s), Some(e)) if s <= e => Some((s, e)),
                        _ => None,
                    })
                    .collect();
                return Ok(Some(Match { start, end, groups }));
            }
            if self.flags.sticky {
                break;
            }
            start += 1;
        }
        Ok(None)
    }

    /// Runs `program` from `start`. Returns where the match ends (it must
    /// end at `must_end`, when that's given), or `Err` if it took too long.
    #[allow(clippy::too_many_arguments)]
    fn run(&self, program: &[Inst], text: &[char], start: usize, registers: &mut [Option<usize>], must_end: Option<usize>, steps: &mut u64, depth: usize) -> Result<Option<usize>, ()> {
        let ignore_case = self.flags.ignore_case;
        let mut stack: Vec<Frame> = Vec::new();
        let (mut pc, mut pos) = (0usize, start);
        loop {
            *steps += 1;
            if *steps > MAX_STEPS {
                return Err(());
            }
            let ok = match program[pc] {
                Inst::Char(c) => pos < text.len() && same(text[pos], c, ignore_case) && {
                    pos += 1;
                    true
                },
                Inst::Any => pos < text.len() && (self.flags.dot_all || !is_line_end(text[pos])) && {
                    pos += 1;
                    true
                },
                Inst::Class(i) => pos < text.len() && self.classes[i].matches(text[pos], ignore_case) && {
                    pos += 1;
                    true
                },
                Inst::Start => pos == 0 || (self.flags.multiline && is_line_end(text[pos - 1])),
                Inst::End => pos == text.len() || (self.flags.multiline && is_line_end(text[pos])),
                Inst::Boundary(want) => {
                    let before = pos > 0 && is_word(text[pos - 1]);
                    let after = pos < text.len() && is_word(text[pos]);
                    (before != after) == want
                }
                Inst::Split(first, second) => {
                    stack.push(Frame::Branch(second, pos));
                    pc = first;
                    continue;
                }
                Inst::Jmp(to) => {
                    pc = to;
                    continue;
                }
                Inst::Save(slot) => {
                    stack.push(Frame::Restore(slot, registers[slot]));
                    registers[slot] = Some(pos);
                    true
                }
                Inst::Progress(slot) => registers[slot] != Some(pos),
                Inst::Backref(group) => match (registers.get(2 * group).copied().flatten(), registers.get(2 * group + 1).copied().flatten()) {
                    (Some(s), Some(e)) if s <= e => {
                        let length = e - s;
                        pos + length <= text.len() && (0..length).all(|k| same(text[s + k], text[pos + k], ignore_case)) && {
                            pos += length;
                            true
                        }
                    }
                    // A group that matched nothing matches nothing here.
                    _ => true,
                },
                Inst::Look(i) => {
                    if depth >= MAX_LOOK_DEPTH {
                        return Err(());
                    }
                    let look = &self.looks[i];
                    let mut trial = registers.to_vec();
                    let found = if look.ahead {
                        self.run(&look.program, text, pos, &mut trial, None, steps, depth + 1)?.is_some()
                    } else {
                        let mut found = false;
                        for from in (0..=pos).rev() {
                            trial.copy_from_slice(registers);
                            if self.run(&look.program, text, from, &mut trial, Some(pos), steps, depth + 1)?.is_some() {
                                found = true;
                                break;
                            }
                        }
                        found
                    };
                    if found && !look.negate {
                        // A lookaround that matched keeps its groups.
                        for slot in 0..registers.len() {
                            if trial[slot] != registers[slot] {
                                stack.push(Frame::Restore(slot, registers[slot]));
                                registers[slot] = trial[slot];
                            }
                        }
                    }
                    found != look.negate
                }
                Inst::Match => {
                    if must_end.is_none_or(|end| end == pos) {
                        return Ok(Some(pos));
                    }
                    false
                }
            };
            if ok {
                pc += 1;
                continue;
            }
            // Back to the last choice, undoing what was noted since.
            loop {
                match stack.pop() {
                    None => return Ok(None),
                    Some(Frame::Restore(slot, value)) => registers[slot] = value,
                    Some(Frame::Branch(to, at)) => {
                        pc = to;
                        pos = at;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first match of `pattern` in `text`: the whole, and each group.
    fn find(pattern: &str, flags: &str, text: &str) -> Option<Vec<Option<String>>> {
        let regex = Regex::new(pattern, flags).unwrap();
        let chars: Vec<char> = text.chars().collect();
        let m = regex.find_at(&chars, 0).unwrap()?;
        let piece = |(s, e): (usize, usize)| chars[s..e].iter().collect::<String>();
        let mut all = vec![Some(piece((m.start, m.end)))];
        all.extend(m.groups.iter().map(|g| g.map(piece)));
        Some(all)
    }

    fn whole(pattern: &str, flags: &str, text: &str) -> Option<String> {
        find(pattern, flags, text).map(|groups| groups[0].clone().unwrap())
    }

    #[test]
    fn matches() {
        assert_eq!(whole("b+", "", "aabbbc").as_deref(), Some("bbb"));
        assert_eq!(whole("b+?", "", "aabbbc").as_deref(), Some("b"));
        assert_eq!(whole("a.c", "", "xa\ncabc").as_deref(), Some("abc"));
        assert_eq!(whole("a.c", "s", "a\nc").as_deref(), Some("a\nc"));
        assert_eq!(whole("^abc$", "", "abc").as_deref(), Some("abc"));
        assert_eq!(whole("^b", "m", "a\nb").as_deref(), Some("b"));
        assert_eq!(whole("^b", "", "a\nb"), None);
        assert_eq!(whole("[a-c]{2,3}", "", "xxabcabc").as_deref(), Some("abc"));
        assert_eq!(whole("[^\\d\\s]+", "", "12 ab3").as_deref(), Some("ab"));
        assert_eq!(whole("\\bcat\\b", "", "concat cat").as_deref(), Some("cat"));
        assert_eq!(whole("HELLO", "i", "say hello").as_deref(), Some("hello"));
        assert_eq!(whole("[A-Z]+", "i", "abc").as_deref(), Some("abc"));
        assert_eq!(whole("colou?r", "", "colour").as_deref(), Some("colour"));
        assert_eq!(whole("a{3}", "", "aaaa").as_deref(), Some("aaa"));
        assert_eq!(whole("x{2,}", "", "xxxxx").as_deref(), Some("xxxxx"));
        assert_eq!(whole("cat|dog|bird", "", "a bird").as_deref(), Some("bird"));
        assert_eq!(whole("a{,2}", "", "a{,2}").as_deref(), Some("a{,2}"));
        assert_eq!(whole("\\u00e9|\\x41", "", "Aé").as_deref(), Some("A"));
        assert_eq!(whole("é+", "", "café é").as_deref(), Some("é"));
    }

    #[test]
    fn groups_and_references() {
        assert_eq!(find("(\\d+)-(\\d+)", "", "tel 555-1234"), Some(vec![Some("555-1234".into()), Some("555".into()), Some("1234".into())]));
        assert_eq!(find("(a)|(b)", "", "b"), Some(vec![Some("b".into()), None, Some("b".into())]));
        assert_eq!(find("(?:ab)+(c)", "", "ababc"), Some(vec![Some("ababc".into()), Some("c".into())]));
        assert_eq!(whole("(\\w)\\1", "", "abccd").as_deref(), Some("cc"));
        assert_eq!(whole("(?<q>['\"]).*?\\k<q>", "", "say 'hi' \"x\"").as_deref(), Some("'hi'"));
        let regex = Regex::new("(?<year>\\d{4})-(?<month>\\d\\d)", "").unwrap();
        assert_eq!(regex.names, vec![(String::from("year"), 1), (String::from("month"), 2)]);
        // A loop whose body can match nothing still ends.
        assert_eq!(whole("(a*)*b", "", "aaab").as_deref(), Some("aaab"));
        assert_eq!(whole("(a|)*c", "", "c").as_deref(), Some("c"));
    }

    #[test]
    fn lookarounds() {
        assert_eq!(whole("\\d+(?=px)", "", "10em 20px").as_deref(), Some("20"));
        assert_eq!(whole("\\d+(?!px|\\d)", "", "20px 30em").as_deref(), Some("30"));
        assert_eq!(whole("(?<=\\$)\\d+", "", "cost: $42").as_deref(), Some("42"));
        assert_eq!(whole("(?<!\\$)\\b\\d+", "", "$42 and 7").as_deref(), Some("7"));
    }

    #[test]
    fn rejects_bad_patterns_and_gives_up_on_slow_ones() {
        assert!(Regex::new("(", "").is_err());
        assert!(Regex::new("a)", "").is_err());
        assert!(Regex::new("[z-a]", "").is_err());
        assert!(Regex::new("*a", "").is_err());
        assert!(Regex::new("a", "gg").is_err());
        assert!(Regex::new("a", "q").is_err());
        assert_eq!(Flags::parse("ygi").unwrap().text(), "giy");
        // Catastrophic backtracking: it stops instead of running for ever.
        let regex = Regex::new("(a+)+$", "").unwrap();
        let text: Vec<char> = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!".chars().collect();
        assert!(regex.find_at(&text, 0).is_err());
    }

    #[test]
    fn indexes_in_utf16() {
        let text = Text::new("a😀b");
        assert_eq!(text.length(), 4);
        assert_eq!(text.unit(2), 3);
        assert_eq!(text.char_at(3), 2);
    }
}
