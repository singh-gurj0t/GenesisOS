//! Reading JSON, for the data some pages carry in their scripts (YouTube's
//! pages are all data, which its JavaScript would turn into the page).
//!
//! The reader works without recursion, with a stack of open arrays and
//! objects of its own, so a page nested thousands deep can't overflow a
//! program's stack; it gives up past `MAX_DEPTH` instead.

use alloc::string::String;
use alloc::vec::Vec;

/// How deeply arrays and objects may nest.
pub const MAX_DEPTH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    /// A number, as written.
    Number(String),
    String(String),
    Array(Vec<Value>),
    /// The keys and values in the order written.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// The value under `key`, if this is an object that has it.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries().iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Follows `keys` down from object to object (a number picks from an
    /// array).
    pub fn path(&self, keys: &[&str]) -> Option<&Value> {
        keys.iter().try_fold(self, |value, key| match key.parse::<usize>() {
            Ok(index) if matches!(value, Value::Array(_)) => value.items().get(index),
            _ => value.get(key),
        })
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// An array's values (none for anything else).
    pub fn items(&self) -> &[Value] {
        match self {
            Value::Array(items) => items,
            _ => &[],
        }
    }

    /// An object's keys and values (none for anything else).
    pub fn entries(&self) -> &[(String, Value)] {
        match self {
            Value::Object(entries) => entries,
            _ => &[],
        }
    }
}

/// Reads a whole text as one JSON value (spaces around it are fine).
pub fn parse(text: &str) -> Option<Value> {
    let (value, used) = parse_prefix(text)?;
    text[used..].trim().is_empty().then_some(value)
}

/// An array or object still being read.
enum Open {
    Array(Vec<Value>),
    /// The entries so far, and the key of the value being read.
    Object(Vec<(String, Value)>, String),
}

/// Reads one JSON value from the start of `text` (after any spaces), and
/// says how many bytes it took: what follows it is left alone. `None` if
/// it isn't JSON, or nests deeper than `MAX_DEPTH`.
pub fn parse_prefix(text: &str) -> Option<(Value, usize)> {
    let bytes = text.as_bytes();
    let mut at = 0;
    let mut stack: Vec<Open> = Vec::new();
    loop {
        // A value starts here.
        skip_spaces(bytes, &mut at);
        let mut value = match *bytes.get(at)? {
            b'{' => {
                at += 1;
                skip_spaces(bytes, &mut at);
                if bytes.get(at) == Some(&b'}') {
                    at += 1;
                    Value::Object(Vec::new())
                } else {
                    if stack.len() >= MAX_DEPTH {
                        return None;
                    }
                    let key = key(text, &mut at)?;
                    stack.push(Open::Object(Vec::new(), key));
                    continue;
                }
            }
            b'[' => {
                at += 1;
                skip_spaces(bytes, &mut at);
                if bytes.get(at) == Some(&b']') {
                    at += 1;
                    Value::Array(Vec::new())
                } else {
                    if stack.len() >= MAX_DEPTH {
                        return None;
                    }
                    stack.push(Open::Array(Vec::new()));
                    continue;
                }
            }
            b'"' => Value::String(string(text, &mut at)?),
            b't' => word(bytes, &mut at, b"true", Value::Bool(true))?,
            b'f' => word(bytes, &mut at, b"false", Value::Bool(false))?,
            b'n' => word(bytes, &mut at, b"null", Value::Null)?,
            b'-' | b'0'..=b'9' => Value::Number(number(text, &mut at)?),
            _ => return None,
        };
        // Put it where it belongs, closing whatever ends after it.
        loop {
            let Some(top) = stack.last_mut() else {
                return Some((value, at));
            };
            skip_spaces(bytes, &mut at);
            let next = bytes.get(at).copied();
            at += 1;
            match (top, next) {
                (Open::Array(items), Some(b',')) => {
                    items.push(value);
                    break;
                }
                (Open::Array(items), Some(b']')) => items.push(value),
                (Open::Object(entries, key_now), Some(b',')) => {
                    entries.push((core::mem::take(key_now), value));
                    skip_spaces(bytes, &mut at);
                    *key_now = key(text, &mut at)?;
                    break;
                }
                (Open::Object(entries, key_now), Some(b'}')) => entries.push((core::mem::take(key_now), value)),
                _ => return None,
            }
            value = match stack.pop()? {
                Open::Array(items) => Value::Array(items),
                Open::Object(entries, _) => Value::Object(entries),
            };
        }
    }
}

fn skip_spaces(bytes: &[u8], at: &mut usize) {
    while bytes.get(*at).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')) {
        *at += 1;
    }
}

/// An object's key and the colon after it.
fn key(text: &str, at: &mut usize) -> Option<String> {
    if text.as_bytes().get(*at) != Some(&b'"') {
        return None;
    }
    let key = string(text, at)?;
    skip_spaces(text.as_bytes(), at);
    (text.as_bytes().get(*at) == Some(&b':')).then(|| *at += 1)?;
    Some(key)
}

fn word(bytes: &[u8], at: &mut usize, word: &[u8], value: Value) -> Option<Value> {
    bytes[*at..].starts_with(word).then(|| *at += word.len())?;
    Some(value)
}

fn number(text: &str, at: &mut usize) -> Option<String> {
    let bytes = text.as_bytes();
    let start = *at;
    let digits = |at: &mut usize| {
        let from = *at;
        while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        *at > from
    };
    if bytes.get(*at) == Some(&b'-') {
        *at += 1;
    }
    if !digits(at) {
        return None;
    }
    if bytes.get(*at) == Some(&b'.') {
        *at += 1;
        if !digits(at) {
            return None;
        }
    }
    if bytes.get(*at).is_some_and(|b| matches!(b, b'e' | b'E')) {
        *at += 1;
        if bytes.get(*at).is_some_and(|b| matches!(b, b'+' | b'-')) {
            *at += 1;
        }
        if !digits(at) {
            return None;
        }
    }
    Some(String::from(&text[start..*at]))
}

/// A string, from its opening quote, with its escapes undone.
fn string(text: &str, at: &mut usize) -> Option<String> {
    let bytes = text.as_bytes();
    *at += 1;
    let mut out = String::new();
    let mut start = *at;
    loop {
        match *bytes.get(*at)? {
            b'"' => {
                out.push_str(&text[start..*at]);
                *at += 1;
                return Some(out);
            }
            b'\\' => {
                out.push_str(&text[start..*at]);
                let escape = *bytes.get(*at + 1)?;
                *at += 2;
                out.push(match escape {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'u' => {
                        let first = hex4(bytes, at)?;
                        // Characters beyond the first 65,536 come as two
                        // halves (a surrogate pair).
                        let pair = (0xD800..0xDC00).contains(&first) && bytes[*at..].starts_with(b"\\u");
                        let second = pair.then(|| {
                            let mut after = *at + 2;
                            let low = hex4(bytes, &mut after).filter(|low| (0xDC00..0xE000).contains(low))?;
                            *at = after;
                            Some(low)
                        });
                        match second.flatten() {
                            Some(low) => char::from_u32(0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)),
                            None => char::from_u32(first),
                        }
                        .unwrap_or('\u{FFFD}')
                    }
                    _ => return None,
                });
                start = *at;
            }
            _ => *at += 1,
        }
    }
}

fn hex4(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let digits = core::str::from_utf8(bytes.get(*at..*at + 4)?).ok()?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    *at += 4;
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn text(s: &str) -> Value {
        Value::String(s.to_string())
    }

    #[test]
    fn reads_every_kind_of_value() {
        let value = parse(r#" {"a": [1, -2.5e3, true, false, null], "b": {"c": "d"}, "e": [], "f": {}} "#).unwrap();
        assert_eq!(value.path(&["a", "1"]), Some(&Value::Number("-2.5e3".to_string())));
        assert_eq!(value.path(&["a", "2"]).and_then(Value::as_bool), Some(true));
        assert_eq!(value.path(&["a", "4"]), Some(&Value::Null));
        assert_eq!(value.path(&["b", "c"]), Some(&text("d")));
        assert_eq!(value.get("e"), Some(&Value::Array(Vec::new())));
        assert_eq!(value.get("f"), Some(&Value::Object(Vec::new())));
        assert_eq!(value.get("missing"), None);
        assert_eq!(value.entries().len(), 4);
    }

    #[test]
    fn undoes_escapes() {
        let value = parse(r#""a\"b\\c\/d\n\u00e9\ud83d\ude00\u0026""#).unwrap();
        assert_eq!(value, text("a\"b\\c/d\né😀&"));
        // Half a pair alone becomes a replacement character.
        assert_eq!(parse(r#""\ud83d!""#).unwrap(), text("\u{FFFD}!"));
        assert_eq!(parse(r#""caf\u00e9 ☕""#).unwrap(), text("café ☕"));
    }

    #[test]
    fn stops_after_one_value() {
        let (value, used) = parse_prefix(r#"{"a":1};var b = 2;"#).unwrap();
        assert_eq!(value.get("a"), Some(&Value::Number("1".to_string())));
        assert_eq!(used, 7);
        assert_eq!(parse(r#"{"a":1} x"#), None);
    }

    #[test]
    fn refuses_what_isnt_json() {
        for bad in ["", "{", "[1,]", "{\"a\" 1}", "{\"a\":}", "[1 2]", "tru", "-", "1.", "\"open", "{a:1}", "\"\\x\"", "]"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn gives_up_when_nested_too_deep() {
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(&deep(MAX_DEPTH)).is_some());
        assert_eq!(parse(&deep(MAX_DEPTH + 2)), None);
        // Far deeper than any stack would allow, without crashing.
        assert_eq!(parse(&"[".repeat(1_000_000)), None);
        assert_eq!(parse(&"{\"a\":".repeat(100_000)), None);
    }
}
