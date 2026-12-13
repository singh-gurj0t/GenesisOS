//! Breaking a script into tokens: names, numbers, strings, template
//! literals and punctuation, skipping spaces and comments, and noting which
//! tokens start a new line (for automatic semicolons).

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Number(f64),
    String(String),
    /// A template literal: its text pieces, and the source of the
    /// expressions between them (one fewer).
    Template(Vec<String>, Vec<String>),
    Name(String),
    Punct(&'static str),
    /// A regular expression literal: its pattern and flags.
    Regex(String, String),
    End,
}

/// Whether a `/` after `previous` starts a regular expression (where an
/// expression can start) rather than being division.
fn regex_allowed(previous: Option<&Token>) -> bool {
    match previous {
        None | Some(Token::End) => true,
        Some(Token::Number(_) | Token::String(_) | Token::Template(..) | Token::Regex(..)) => false,
        Some(Token::Name(n)) => matches!(n.as_str(), "return" | "typeof" | "instanceof" | "in" | "of" | "new" | "delete" | "void" | "throw" | "case" | "do" | "else" | "yield" | "await"),
        Some(Token::Punct(p)) => !matches!(*p, ")" | "]" | "}" | "++" | "--"),
    }
}

/// A regular expression literal from its opening `/`: pattern, flags, and
/// where it ends.
fn regex_literal(source: &str, start: usize) -> Result<(String, String, usize), String> {
    let mut at = start + 1;
    let mut in_class = false;
    loop {
        let c = source[at..].chars().next().ok_or("a regular expression that never ends")?;
        match c {
            '\n' | '\r' => return Err(String::from("a regular expression that runs onto the next line")),
            '\\' => {
                at += 1;
                at += source[at..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => break,
            _ => {}
        }
        at += c.len_utf8();
    }
    let pattern = String::from(&source[start + 1..at]);
    let flags_end = source[at + 1..].find(|c: char| !c.is_ascii_alphanumeric()).map_or(source.len(), |n| at + 1 + n);
    Ok((pattern, String::from(&source[at + 1..flags_end]), flags_end))
}

#[derive(Clone, Debug)]
pub struct Lexed {
    pub token: Token,
    /// A line break came before it.
    pub newline: bool,
    /// Where it starts, in bytes.
    pub at: usize,
}

/// Longest first, so ">>>=" isn't read as ">>" and ">=".
const PUNCTUATION: [&str; 51] = [
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=", "<=", ">=", "&&", "||", "??", "?.", "++",
    "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**", "<<", ">>", "{", "}", "(", ")", "[", "]", ";", ",", "<", ">", "+", "-", "*",
    "/", "%", "&", "|", "^",
];
const SINGLE: [&str; 6] = ["!", "~", "?", ":", "=", "."];

pub fn tokenize(source: &str) -> Result<Vec<Lexed>, String> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut at = 0;
    let mut newline = false;
    while at < bytes.len() {
        let c = bytes[at];
        match c {
            b'\n' | b'\r' => {
                newline = true;
                at += 1;
                continue;
            }
            b' ' | b'\t' | 0x0B | 0x0C => {
                at += 1;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let end = source[at + 2..].find("*/").ok_or("a comment that never ends")? + at + 2;
                newline |= source[at..end].contains('\n');
                at = end + 2;
                continue;
            }
            _ => {}
        }
        let start = at;
        let token = if c.is_ascii_digit() || (c == b'.' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)) {
            let (number, end) = number(source, at)?;
            at = end;
            Token::Number(number)
        } else if c == b'"' || c == b'\'' {
            let (text, end) = string(source, at)?;
            at = end;
            Token::String(text)
        } else if c == b'`' {
            let (pieces, expressions, end) = template(source, at)?;
            at = end;
            Token::Template(pieces, expressions)
        } else if c == b'/' && regex_allowed(tokens.last().map(|t: &Lexed| &t.token)) {
            let (pattern, flags, end) = regex_literal(source, at)?;
            at = end;
            Token::Regex(pattern, flags)
        } else if c == b'_' || c == b'$' || c.is_ascii_alphabetic() || c >= 0x80 {
            let end = source[at..].find(|ch: char| !(ch == '_' || ch == '$' || ch.is_alphanumeric())).map_or(source.len(), |n| at + n);
            if end == at {
                // A character that's neither a letter nor anything else.
                let ch = source[at..].chars().next().unwrap_or('?');
                if ch.is_whitespace() {
                    at += ch.len_utf8();
                    newline |= ch == '\u{2028}' || ch == '\u{2029}';
                    continue;
                }
                return Err(alloc::format!("an unexpected character, '{ch}'"));
            }
            at = end;
            Token::Name(String::from(&source[start..end]))
        } else {
            let rest = &source[at..];
            let punct = PUNCTUATION.iter().chain(SINGLE.iter()).find(|p| rest.starts_with(**p)).ok_or_else(|| alloc::format!("an unexpected character, '{}'", rest.chars().next().unwrap_or('?')))?;
            // "?.5" is a question mark and a number.
            let punct = if *punct == "?." && bytes.get(at + 2).is_some_and(u8::is_ascii_digit) { "?" } else { *punct };
            at += punct.len();
            Token::Punct(punct)
        };
        tokens.push(Lexed { token, newline, at: start });
        newline = false;
    }
    tokens.push(Lexed { token: Token::End, newline: true, at: source.len() });
    Ok(tokens)
}

fn number(source: &str, start: usize) -> Result<(f64, usize), String> {
    let bytes = source.as_bytes();
    let rest = &source[start..];
    let radix = match rest.get(..2).map(str::to_ascii_lowercase).as_deref() {
        Some("0x") => 16,
        Some("0o") => 8,
        Some("0b") => 2,
        _ => 10,
    };
    if radix != 10 {
        let digits_end = rest[2..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).map_or(rest.len(), |n| n + 2);
        let mut value = 0f64;
        for c in rest[2..digits_end].chars().filter(|&c| c != '_') {
            let digit = c.to_digit(radix).ok_or("a number with a digit that doesn't belong")?;
            value = value * radix as f64 + digit as f64;
        }
        return Ok((value, start + digits_end));
    }
    let mut at = start;
    let digits = |at: &mut usize| {
        while *at < bytes.len() && (bytes[*at].is_ascii_digit() || bytes[*at] == b'_') {
            *at += 1;
        }
    };
    digits(&mut at);
    if at < bytes.len() && bytes[at] == b'.' {
        at += 1;
        digits(&mut at);
    }
    if at < bytes.len() && (bytes[at] == b'e' || bytes[at] == b'E') {
        let mut after = at + 1;
        if after < bytes.len() && (bytes[after] == b'+' || bytes[after] == b'-') {
            after += 1;
        }
        if after < bytes.len() && bytes[after].is_ascii_digit() {
            at = after;
            digits(&mut at);
        }
    }
    if at < bytes.len() && bytes[at] == b'n' {
        return Err(String::from("big integers (123n) aren't supported yet"));
    }
    let text: String = source[start..at].chars().filter(|&c| c != '_').collect();
    let value = text.parse::<f64>().map_err(|_| alloc::format!("'{text}' isn't a number"))?;
    Ok((value, at))
}

/// Reads an escape after a backslash at `at`; returns what it stands for
/// (nothing for a line continuation) and where it ends.
fn escape(source: &str, at: usize) -> Result<(Option<char>, usize), String> {
    let c = source[at..].chars().next().ok_or("a string that never ends")?;
    let hex = |from: usize, len: usize| -> Result<(char, usize), String> {
        let digits = source.get(from..from + len).ok_or("a broken escape")?;
        let code = u32::from_str_radix(digits, 16).map_err(|_| "a broken escape")?;
        Ok((char::from_u32(code).unwrap_or('\u{FFFD}'), from + len))
    };
    Ok(match c {
        'n' => (Some('\n'), at + 1),
        't' => (Some('\t'), at + 1),
        'r' => (Some('\r'), at + 1),
        'b' => (Some('\u{8}'), at + 1),
        'f' => (Some('\u{C}'), at + 1),
        'v' => (Some('\u{B}'), at + 1),
        '0' if !source[at + 1..].starts_with(|d: char| d.is_ascii_digit()) => (Some('\0'), at + 1),
        'x' => {
            let (ch, end) = hex(at + 1, 2)?;
            (Some(ch), end)
        }
        'u' if source[at + 1..].starts_with('{') => {
            let close = source[at..].find('}').ok_or("a broken escape")? + at;
            let (ch, _) = hex(at + 2, close - at - 2)?;
            (Some(ch), close + 1)
        }
        'u' => {
            let (ch, end) = hex(at + 1, 4)?;
            // A surrogate pair: 😀.
            let high = ch as u32;
            if (0xD800..0xDC00).contains(&high) && source[end..].starts_with("\\u") {
                let low = u32::from_str_radix(source.get(end + 2..end + 6).unwrap_or(""), 16).unwrap_or(0);
                if (0xDC00..0xE000).contains(&low) {
                    let code = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                    return Ok((char::from_u32(code), end + 6));
                }
            }
            (Some(ch), end)
        }
        '\r' if source[at + 1..].starts_with('\n') => (None, at + 2),
        '\n' | '\r' | '\u{2028}' | '\u{2029}' => (None, at + c.len_utf8()),
        other => (Some(other), at + other.len_utf8()),
    })
}

fn string(source: &str, start: usize) -> Result<(String, usize), String> {
    let quote = source.as_bytes()[start] as char;
    let mut text = String::new();
    let mut at = start + 1;
    loop {
        let c = source[at..].chars().next().ok_or("a string that never ends")?;
        match c {
            _ if c == quote => return Ok((text, at + 1)),
            '\\' => {
                let (ch, end) = escape(source, at + 1)?;
                text.extend(ch);
                at = end;
            }
            '\n' => return Err(String::from("a string that runs onto the next line")),
            _ => {
                text.push(c);
                at += c.len_utf8();
            }
        }
    }
}

fn template(source: &str, start: usize) -> Result<(Vec<String>, Vec<String>, usize), String> {
    let (mut pieces, mut expressions) = (Vec::new(), Vec::new());
    let mut text = String::new();
    let mut at = start + 1;
    loop {
        let c = source[at..].chars().next().ok_or("a template literal that never ends")?;
        match c {
            '`' => {
                pieces.push(text);
                return Ok((pieces, expressions, at + 1));
            }
            '\\' => {
                let (ch, end) = escape(source, at + 1)?;
                text.extend(ch);
                at = end;
            }
            '$' if source[at + 1..].starts_with('{') => {
                pieces.push(core::mem::take(&mut text));
                // To the matching brace, past strings and nested braces.
                let (mut depth, mut end) = (1, at + 2);
                let bytes = source.as_bytes();
                while depth > 0 {
                    let b = *bytes.get(end).ok_or("a template literal that never ends")?;
                    match b {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        b'"' | b'\'' => end = string(source, end)?.1 - 1,
                        b'`' => end = template(source, end)?.2 - 1,
                        _ => {}
                    }
                    end += 1;
                }
                expressions.push(String::from(&source[at + 2..end - 1]));
                at = end;
            }
            _ => {
                text.push(c);
                at += c.len_utf8();
            }
        }
    }
}
